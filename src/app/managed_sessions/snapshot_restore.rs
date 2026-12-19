//! Explicit byte-level undo. The caller owns desktop identity and confirmation.
use serde_json::Value;
use std::path::Path;

pub(super) fn restore(
    root: &Path,
    session: &str,
    turn: &str,
    path: Option<&str>,
) -> Result<Value, String> {
    static BUSY: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _busy = BUSY.try_lock().map_err(|_| "Undo unavailable or busy")?;
    if session.trim().is_empty() || turn.trim().is_empty() {
        return Err("Missing snapshot identity".into());
    }
    #[cfg(windows)]
    let _root = guarded::pin(root)?;
    #[cfg(windows)]
    let _switch = {
        // Match session_service::switch_executor::lock (service-private).
        use sha2::{Digest, Sha256};
        let key = format!("{:x}", Sha256::digest(session));
        let path = crate::store::paths::agent_home()
            .join("data")
            .join("session-switches")
            .join(key);
        crate::store::atomic_file::lock(&path).map_err(|_| "SESSION_WORKSPACE_RECOVERY_BUSY")?
    };
    crate::session_service::turn_snapshots::with_recovery(session, root, |data| {
        let plan = select(&data, turn, path)?;
        #[cfg(windows)]
        {
            let active =
                authorize(root, session).map_err(|_| "SESSION_WORKSPACE_WRITE_REQUIRED")?;
            let _lease = crate::workspace_lease::RuntimeLeaseGuard::acquire_for_target(
                root,
                &active,
                &format!("conversation:{active}"),
                120,
            )
            .map_err(|_| "SESSION_WORKSPACE_RECOVERY_BUSY")?;
            if authorize(root, session).as_deref().ok() != Some(active.as_str()) {
                return Err("SESSION_WORKSPACE_WRITE_REQUIRED".into());
            }
            guarded::apply(root, &plan)?;
            Ok(serde_json::json!({"restored":plan.len()}))
        }
        #[cfg(not(windows))]
        {
            let _ = plan;
            Err("Exclusive snapshot restore requires Windows".into())
        }
    })
}

fn writes_allowed(access: Option<&str>) -> bool {
    matches!(access, Some("workspace_write" | "full_access"))
}

#[cfg(windows)]
fn authorize(root: &Path, session: &str) -> Result<String, Box<dyn std::error::Error>> {
    let workspace = super::registered_workspace(root.to_str().ok_or("Invalid workspace")?)?;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let active = crate::session_service::active_desktop_session(session)?;
    for id in [session, active.as_str()] {
        let binding = ledger
            .get_public_session_binding(id)?
            .ok_or("SESSION_NOT_FOUND")?;
        if ledger.session_is_deleted(id)?
            || ledger.is_plugin_proposal_session(id)?
            || !binding
                .workspace_ref
                .as_deref()
                .is_some_and(|p| crate::workspace_registry::paths_equal(p, &workspace))
        {
            return Err("SESSION_WORKSPACE_REQUIRED".into());
        }
    }
    if !writes_allowed(ledger.session_execution_access(&active)?.as_deref()) {
        return Err("SESSION_WORKSPACE_WRITE_REQUIRED".into());
    }
    Ok(active)
}

#[derive(serde::Serialize)]
struct Change<'a> {
    path: &'a str,
    before: &'a str,
    after: &'a str,
}

fn ordinary(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*~".contains(c))
    {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    if matches!(upper.as_str(), ".GIT" | ".HG" | ".SVN") || upper.starts_with(".HIMIND-UNDO-") {
        return false;
    }
    let stem = upper.split('.').next().unwrap_or_default().trim_end();
    !matches!(stem, "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
        && !["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(*p)
                .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
        })
}

fn select<'a>(data: &'a Value, turn: &str, path: Option<&str>) -> Result<Vec<Change<'a>>, String> {
    let turns = data["turns"].as_array().ok_or("Invalid snapshots")?;
    let mut matches = turns.iter().filter(|t| t["turnId"].as_str() == Some(turn));
    let entry = matches.next().ok_or("Snapshot unavailable")?;
    if entry["restoreEligible"].as_bool() != Some(true)
        || matches.next().is_some()
        || entry["partial"].as_bool() != Some(false)
        || entry
            .get("concurrent")
            .is_some_and(|v| v.as_bool() != Some(false))
    {
        return Err("Ambiguous, partial or concurrent snapshot".into());
    }
    let mut seen = std::collections::HashSet::new();
    let mut plan = Vec::new();
    for item in entry["files"].as_array().ok_or("Invalid snapshot files")? {
        let name = item["path"].as_str().ok_or("Missing path")?;
        if !name.split('/').all(ordinary) || !seen.insert(name.to_uppercase()) {
            return Err("Unsafe or ambiguous snapshot path".into());
        }
        if path.is_some_and(|p| p != name) {
            continue;
        }
        let (Some(before), Some(after)) = (item["before"].as_str(), item["after"].as_str()) else {
            return Err("Creation and deletion undo unsupported".into());
        };
        if before == after || before.contains('\0') || after.contains('\0') {
            return Err("Invalid text change".into());
        }
        plan.push(Change {
            path: name,
            before,
            after,
        });
    }
    if plan.is_empty() {
        return Err("No matching changes".into());
    }
    Ok(plan)
}

#[cfg(windows)]
mod guarded {
    use super::*;
    use std::{
        fs::{File, OpenOptions},
        io::{self, Read, Seek, Write},
        os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
        path::{Component, Prefix},
    };
    use windows_sys::Win32::Storage::FileSystem::*;

    // Like runtime_resources, hold each ancestor without write/delete sharing.
    fn directory(path: &Path) -> Result<File, String> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|_| "Cannot guard directory")?;
        let meta = file.metadata().map_err(|_| "Cannot inspect directory")?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("Unsafe directory".into());
        }
        Ok(file)
    }

    pub(super) fn pin(root: &Path) -> Result<Vec<File>, String> {
        let mut parts = root.components();
        let Some(Component::Prefix(prefix)) = parts.next() else {
            return Err("Expected local workspace".into());
        };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
            return Err("Expected drive path".into());
        };
        if parts.next() != Some(Component::RootDir) {
            return Err("Expected absolute workspace".into());
        }
        let drive = [letter as u16, 58, 92, 0];
        // SAFETY: drive is a terminated UTF-16 drive root. 3 = DRIVE_FIXED.
        if unsafe { GetDriveTypeW(drive.as_ptr()) } != 3 {
            return Err("Fixed local drive required".into());
        }
        let mut guards = Vec::new();
        let mut current = std::path::PathBuf::from(prefix.as_os_str());
        current.push("\\");
        for part in parts {
            let Component::Normal(name) = part else {
                return Err("Unsafe workspace".into());
            };
            if !name.to_str().is_some_and(ordinary) {
                return Err("Unsafe workspace component".into());
            }
            current.push(name);
            guards.push(directory(&current)?);
        }
        if guards.is_empty() {
            return Err("Drive root unsupported".into());
        }
        Ok(guards)
    }

    fn verify(file: &mut File, expected: &[u8]) -> io::Result<()> {
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: live borrowed handle and writable output, read only on success.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: GetFileInformationByHandle succeeded.
        let info = unsafe { info.assume_init() };
        if info.nNumberOfLinks != 1
            || info.dwFileAttributes
                & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE)
                != 0
            || file.metadata()?.len() != expected.len() as u64
        {
            return Err(io::Error::other("Unsafe or changed file"));
        }
        file.rewind()?;
        let mut bytes = vec![0; expected.len()];
        file.read_exact(&mut bytes)?;
        if bytes != expected {
            return Err(io::Error::other("Content changed"));
        }
        Ok(())
    }

    pub(super) fn replace(file: &mut File, bytes: &[u8]) -> io::Result<()> {
        file.rewind()?;
        file.write_all(bytes)?;
        file.set_len(bytes.len() as u64)?;
        file.sync_all()?;
        verify(file, bytes)
    }

    // Delete only our still-open recovery file, never a path reopened after close.
    fn discard(file: &File) -> bool {
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        // SAFETY: handle stays live; pointer and size match FileDispositionInfo.
        unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                std::ptr::from_ref(&disposition).cast(),
                std::mem::size_of_val(&disposition) as u32,
            ) != 0
        }
    }

    pub(super) fn apply(root: &Path, plan: &[Change<'_>]) -> Result<(), String> {
        transaction(root, plan, replace)
    }

    pub(super) fn transaction(
        root: &Path,
        plan: &[Change<'_>],
        mut write: impl FnMut(&mut File, &[u8]) -> io::Result<()>,
    ) -> Result<(), String> {
        let mut guards = pin(root)?;
        let mut files = Vec::new();
        for change in plan {
            let mut path = root.to_owned();
            let mut names = change.path.split('/').peekable();
            while let Some(name) = names.next() {
                path.push(name);
                if names.peek().is_some() {
                    guards.push(directory(&path)?);
                }
            }
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
                .map_err(|_| "File missing, busy or inaccessible")?;
            verify(&mut file, change.after.as_bytes())
                .map_err(|_| "Unsafe file or edit conflict")?;
            files.push(file);
        }
        // Cache is volatile. Persist current-user DPAPI(JSON changes) before the
        // first mutation; after an interrupted undo recover from each `after`.
        let json = serde_json::to_vec(plan).map_err(|_| "Cannot encode backup")?;
        let protected = crate::store::credentials::protect_bytes_for_current_user(
            &json,
            "HiMind snapshot undo",
        )
        .map_err(|_| "Cannot protect backup")?;
        let name = format!(".himind-undo-{:032x}.dpapi", rand::random::<u128>());
        let mut backup = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(0)
            .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
            .open(root.join(&name))
            .map_err(|_| "Cannot create recovery file")?;
        if replace(&mut backup, &protected).is_err() {
            let _ = discard(&backup);
            return Err("Cannot verify recovery file; undo not started".into());
        }
        for (index, change) in plan.iter().enumerate() {
            let mut touched = index;
            let result = verify(&mut files[index], change.after.as_bytes()).and_then(|()| {
                touched += 1;
                write(&mut files[index], change.before.as_bytes())
            });
            if result.is_err() {
                let mut complete = true;
                for i in (0..touched).rev() {
                    complete &= replace(&mut files[i], plan[i].after.as_bytes()).is_ok();
                }
                if !complete {
                    return Err(format!(
                        "Rollback incomplete; retain workspace recovery file {name}"
                    ));
                }
                if !discard(&backup) {
                    return Err(format!(
                        "Undo rolled back; encrypted backup retained: {name}"
                    ));
                }
                return Err("Undo failed; all attempted writes rolled back".into());
            }
        }
        if !discard(&backup) {
            return Err(format!("Undo committed; encrypted backup retained: {name}"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "snapshot_restore_tests.rs"]
mod tests;
