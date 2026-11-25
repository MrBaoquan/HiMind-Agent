mod lock_wait;
pub(crate) use lock_wait::LockWaitScope;

use fs4::fs_std::FileExt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn backup_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("state");
    path.with_file_name(format!("{file_name}.bak"))
}

pub(crate) fn lock_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("state");
    path.with_file_name(format!("{file_name}.lock"))
}

pub(crate) fn lock(path: &Path) -> io::Result<AtomicFileLock> {
    lock_wait::checkpoint()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(lock_path(path))?;
    lock_wait::acquire_exclusive(&file)?;
    Ok(AtomicFileLock(file))
}

pub(crate) struct AtomicFileLock(fs::File);

impl Drop for AtomicFileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) fn atomic_write(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.is_file() {
        let current = fs::read(path)?;
        atomic_write_inner(&backup_path(path), &current)?;
    }
    atomic_write_inner(path, content)
}

pub(crate) fn restore_backup(path: &Path) -> io::Result<bool> {
    let backup = backup_path(path);
    if !backup.is_file() {
        return Ok(false);
    }
    let content = fs::read(backup)?;
    atomic_write_inner(path, &content)?;
    Ok(true)
}

pub(crate) fn write_without_backup(path: &Path, content: &[u8]) -> io::Result<()> {
    atomic_write_inner(path, content)
}

// Test-only process termination: no unwinding or cleanup, so restart exercises
// exactly the on-disk state at each boundary (including leftover staging files).
#[cfg(test)]
pub(crate) fn interruption_point(point: &str) {
    if std::env::var("HIMIND_CONFIG_INTERRUPT").as_deref() == Ok(point) {
        std::process::exit(86);
    }
}

fn atomic_write_inner(path: &Path, content: &[u8]) -> io::Result<()> {
    let temporary = temporary_path(path);
    let result = (|| {
        #[cfg(test)]
        if path.file_name().and_then(|s| s.to_str()) == Some("ai-services.json") {
            interruption_point("before_temporary");
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        #[cfg(test)]
        let interrupt = |point| {
            if path.file_name().and_then(|s| s.to_str()) == Some("ai-services.json") {
                interruption_point(point);
            }
        };
        #[cfg(test)]
        interrupt("temporary_created");
        file.write_all(content)?;
        #[cfg(test)]
        interrupt("temporary_written");
        file.sync_all()?;
        #[cfg(test)]
        interrupt("temporary_flushed");
        drop(file);
        #[cfg(test)]
        interrupt("before_replace");
        replace_file(&temporary, path)?;
        #[cfg(not(windows))]
        if let Some(parent) = path.parent() {
            fs::File::open(parent)?.sync_all()?;
        }
        #[cfg(test)]
        interrupt("after_replace");
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn temporary_path(path: &Path) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default();
    // Keep the staging name independent of the destination name. Long semantic
    // names (for example a 64-character SHA plus `.extension-lock.json`) can
    // otherwise push the temporary path over Windows MAX_PATH only when the
    // existing file also needs a `.bak` copy.
    path.with_file_name(format!(".himind-tmp-{}-{nonce}", std::process::id()))
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new_name: *const u16, flags: u32) -> i32;
    }

    #[cfg(test)]
    if fail_before_replace_enabled() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "injected replace failure",
        ));
    }

    // Unlike std::fs, raw Win32 calls do not add extended-length syntax.
    // Resolve both existing parents so long ordinary/relative paths and UNC
    // roots use the same canonical directory as the temporary file writes.
    let source = source.canonicalize()?;
    let destination = std::path::absolute(destination)?;
    let destination = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "replacement has no parent"))?
        .canonicalize()?
        .join(destination.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "replacement has no file name")
        })?);
    let source_wide = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination_wide = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            source_wide.as_ptr(),
            destination_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(test)]
    if fail_before_replace_enabled() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "injected replace failure",
        ));
    }
    fs::rename(source, destination)
}

#[cfg(test)]
thread_local! {
    static FAIL_BEFORE_REPLACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn fail_before_replace_enabled() -> bool {
    FAIL_BEFORE_REPLACE.with(std::cell::Cell::get)
}

#[cfg(test)]
mod tests {
    use super::{atomic_write, backup_path, restore_backup, temporary_path, FAIL_BEFORE_REPLACE};
    use std::fs;

    fn test_path(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "himind-atomic-{label}-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn replacement_keeps_last_good_backup() {
        let path = test_path("backup");
        atomic_write(&path, b"first").unwrap();
        atomic_write(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert_eq!(fs::read(backup_path(&path)).unwrap(), b"first");
        fs::write(&path, b"corrupt").unwrap();
        assert!(restore_backup(&path).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"first");
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(backup_path(&path));
    }

    #[test]
    fn failed_replace_preserves_destination() {
        let path = test_path("failure");
        atomic_write(&path, b"stable").unwrap();
        FAIL_BEFORE_REPLACE.with(|value| value.set(true));
        let result = atomic_write(&path, b"next");
        FAIL_BEFORE_REPLACE.with(|value| value.set(false));
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"stable");
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(backup_path(&path));
    }

    #[test]
    fn temporary_path_stays_short_for_long_destination_names() {
        let destination = std::path::PathBuf::from(r"C:\very\long\agent\state")
            .join(format!("{}.extension-lock.json", "a".repeat(64)));
        let temporary = temporary_path(&destination);
        assert_eq!(temporary.parent(), destination.parent());
        let name = temporary
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap();
        assert!(
            name.len() <= 64,
            "temporary file name should stay bounded: {name}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn long_windows_paths_preserve_atomic_replacement_backup_and_restore() {
        use std::os::windows::ffi::OsStrExt;
        let root = test_path("long-root").with_extension("");
        let directory = root
            .join("中文 long directory-".repeat(6))
            .join("nested-directory-".repeat(7));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("state.json");
        assert!(path.as_os_str().encode_wide().count() > 260);
        atomic_write(&path, b"first").unwrap();
        atomic_write(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert_eq!(fs::read(backup_path(&path)).unwrap(), b"first");
        assert!(restore_backup(&path).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"first");
        FAIL_BEFORE_REPLACE.with(|value| value.set(true));
        let failed = atomic_write(&path, b"rejected");
        FAIL_BEFORE_REPLACE.with(|value| value.set(false));
        assert!(failed.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"first");
        fs::remove_dir_all(root).unwrap();
    }
}
