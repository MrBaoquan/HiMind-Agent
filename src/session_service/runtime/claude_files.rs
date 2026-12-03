//! File capabilities for one Claude Code turn. The model can address only the
//! files opened by the host from the desktop selection.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_BYTES: usize = 16 * 1024;
const MAX_FILES: usize = 8;
const GRANT_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    pub files: Vec<PathBuf>,
    pub writable: bool,
}

struct Selection {
    session_id: String,
    grant: Grant,
    expires: Instant,
}

static SELECTIONS: OnceLock<Mutex<HashMap<String, Selection>>> = OnceLock::new();

pub(super) fn select(
    session_id: &str,
    workspace: &Path,
    grant: Grant,
) -> Result<serde_json::Value, String> {
    let mut readable = grant.clone();
    readable.writable = false;
    let mut scope = Scope::open(workspace, &readable, "")?;
    for entry in &mut scope.entries {
        read_text(&mut entry.file)?;
    }
    let names = scope.names().collect::<Vec<_>>();
    let id = super::claude_wire::session_uuid()?;
    let mut all = SELECTIONS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| "CLAUDE_FILE_SELECTION_INVALID")?;
    let now = Instant::now();
    all.retain(|_, selection| selection.expires > now && selection.session_id != session_id);
    if all.len() >= 64 {
        return Err("CLAUDE_FILE_SELECTION_INVALID".into());
    }
    let writable = grant.writable;
    all.insert(
        id.clone(),
        Selection {
            session_id: session_id.to_owned(),
            grant,
            expires: now + GRANT_TTL,
        },
    );
    Ok(serde_json::json!({"id":id, "files":names, "writable":writable}))
}

pub(super) fn take(session_id: &str, id: &str) -> Result<Grant, &'static str> {
    let missing = "CLAUDE_FILE_SELECTION_EXPIRED";
    let mut all = SELECTIONS
        .get()
        .ok_or(missing)?
        .lock()
        .map_err(|_| missing)?;
    let selection = all.get(id).ok_or(missing)?;
    if selection.expires <= Instant::now() || selection.session_id != session_id {
        return Err(missing);
    }
    Ok(all.remove(id).ok_or(missing)?.grant)
}

pub(super) struct Scope {
    entries: Vec<Entry>,
    writable: bool,
    // Standalone file scopes own the lease until the owned bridge takes it.
    _lease: Option<crate::workspace_lease::RuntimeLeaseGuard>,
}

#[cfg(windows)]
pub(crate) struct PinnedWorkspaceRead {
    bytes: Vec<u8>,
    _entry: Entry,
}

#[cfg(windows)]
pub(crate) fn workspace_file_identity(
    workspace: &Path,
    selected: &Path,
) -> Result<(String, String), &'static str> {
    let unavailable = "SESSION_FILE_REFERENCE_STALE";
    let root = workspace.canonicalize().map_err(|_| unavailable)?;
    let entry = open_entry_with_limit(workspace, &root, selected, false, usize::MAX, unavailable)
        .map_err(|_| unavailable)?;
    Ok((entry.name, entry.identity))
}

#[cfg(windows)]
impl PinnedWorkspaceRead {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(windows)]
pub(crate) fn read_selected_pinned_bytes(
    workspace: &Path,
    selected: &Path,
    max_bytes: usize,
) -> Result<PinnedWorkspaceRead, &'static str> {
    read_pinned_bytes(workspace, selected, max_bytes, false)
}

#[cfg(windows)]
pub(crate) fn read_workspace_preview(
    workspace: &Path,
    selected: &Path,
    max_bytes: usize,
) -> Result<PinnedWorkspaceRead, &'static str> {
    read_pinned_bytes(workspace, selected, max_bytes, true)
}

#[cfg(windows)]
fn read_pinned_bytes(
    workspace: &Path,
    selected: &Path,
    max_bytes: usize,
    allow_empty: bool,
) -> Result<PinnedWorkspaceRead, &'static str> {
    let error = "PERSONAL_INDEX_SCOPED_READ_FAILED";
    let canonical = workspace.canonicalize().map_err(|_| error)?;
    let mut entry = open_entry_with_limit(workspace, &canonical, selected, false, max_bytes, error)
        .map_err(|_| error)?;
    let mut bytes = Vec::with_capacity(max_bytes.min(32 * 1024));
    (&mut entry.file)
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error)?;
    if (!allow_empty && bytes.is_empty()) || bytes.len() > max_bytes {
        return Err(error);
    }
    Ok(PinnedWorkspaceRead {
        bytes,
        _entry: entry,
    })
}

/// Read one desktop-selected binary file through the same pinned-handle
/// workspace boundary used by Claude's text tools.
pub(super) fn read_selected_bytes(
    workspace: &Path,
    selected: &Path,
    max_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    #[cfg(windows)]
    {
        let root = workspace
            .canonicalize()
            .map_err(|_| "CODEX_IMAGE_OUTSIDE_WORKSPACE")?;
        let mut entry = open_entry_with_limit(
            workspace,
            &root,
            selected,
            false,
            max_bytes,
            "CODEX_IMAGE_INVALID",
        )
        .map_err(|error| match error {
            "CLAUDE_FILE_OUTSIDE_WORKSPACE" => "CODEX_IMAGE_OUTSIDE_WORKSPACE",
            "CLAUDE_FILE_PLATFORM_UNAVAILABLE" => "CODEX_IMAGE_PLATFORM_UNAVAILABLE",
            _ => "CODEX_IMAGE_INVALID",
        })?;
        let mut bytes = Vec::with_capacity(max_bytes.min(1024 * 1024));
        entry
            .file
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "CODEX_IMAGE_INVALID")?;
        if bytes.is_empty() || bytes.len() > max_bytes {
            return Err("CODEX_IMAGE_INVALID");
        }
        Ok(bytes)
    }
    #[cfg(not(windows))]
    {
        let _ = (workspace, selected, max_bytes);
        Err("CODEX_IMAGE_PLATFORM_UNAVAILABLE")
    }
}

struct Entry {
    name: String,
    file: File,
    #[cfg(windows)]
    identity: String,
    read_hash: Option<String>,
    _directories: Vec<File>,
}

#[derive(Debug, PartialEq)]
pub(super) struct VerifiedChange {
    pub sha256: String,
    pub changed: bool,
    pub review: serde_json::Value,
}

impl Scope {
    pub(super) fn open(workspace: &Path, grant: &Grant, turn: &str) -> Result<Self, &'static str> {
        if grant.files.is_empty() || grant.files.len() > MAX_FILES {
            return Err("CLAUDE_FILE_SELECTION_INVALID");
        }
        let root = workspace
            .canonicalize()
            .map_err(|_| "CLAUDE_FILE_OUTSIDE_WORKSPACE")?;
        let lease = grant
            .writable
            .then(|| crate::workspace_lease::RuntimeLeaseGuard::acquire(&root, turn, 900))
            .transpose()
            .map_err(|_| "CLAUDE_WORKSPACE_WRITE_BUSY")?;
        let mut entries: Vec<Entry> = Vec::with_capacity(grant.files.len());
        for path in &grant.files {
            let entry = open_entry(workspace, &root, path, grant.writable)?;
            if entries.iter().any(|old| old.name == entry.name) {
                return Err("CLAUDE_FILE_SELECTION_INVALID");
            }
            entries.push(entry);
        }
        Ok(Self {
            entries,
            writable: grant.writable,
            _lease: lease,
        })
    }

    pub(super) fn take_runtime_lease(
        &mut self,
    ) -> Option<crate::workspace_lease::RuntimeLeaseGuard> {
        self._lease.take()
    }

    pub(super) fn writable(&self) -> bool {
        self.writable
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.name.as_str())
    }

    pub(super) fn read(&mut self, name: &str) -> Result<(String, String), &'static str> {
        let entry = self.entry(name)?;
        let content = read_text(&mut entry.file)?;
        let hash = digest(&content);
        entry.read_hash = Some(hash.clone());
        Ok((content, hash))
    }

    pub(super) fn replace(
        &mut self,
        name: &str,
        expected: &str,
        replacement: &str,
    ) -> Result<VerifiedChange, &'static str> {
        if !self.writable {
            return Err("CLAUDE_FILE_WRITE_DENIED");
        }
        if replacement.len() > MAX_BYTES || replacement.contains('\0') {
            return Err("CLAUDE_FILE_CONTENT_INVALID");
        }
        let entry = self.entry(name)?;
        if entry.read_hash.as_deref() != Some(expected) {
            return Err("CLAUDE_FILE_READ_REQUIRED");
        }
        let original = read_text(&mut entry.file)?;
        if digest(&original) != expected {
            entry.read_hash = None;
            return Err("CLAUDE_FILE_CONTENT_CHANGED");
        }
        let changed = original != replacement;
        if changed && write_text(&mut entry.file, replacement).is_err() {
            entry.read_hash = None;
            return if write_text(&mut entry.file, &original).is_ok() {
                Err("CLAUDE_FILE_WRITE_FAILED")
            } else {
                Err("CLAUDE_FILE_WRITE_OUTCOME_UNKNOWN")
            };
        }
        entry.read_hash = None;
        // Hash the bytes actually read back from the pinned handle. A planned
        // replacement is not evidence that the persisted content matches.
        let persisted =
            read_text(&mut entry.file).map_err(|_| "CLAUDE_FILE_WRITE_OUTCOME_UNKNOWN")?;
        if persisted != replacement {
            return Err("CLAUDE_FILE_WRITE_OUTCOME_UNKNOWN");
        }
        let hash = digest(&persisted);
        let review =
            super::file_review::verified_change(name, &original, &persisted, expected, &hash);
        Ok(VerifiedChange {
            sha256: hash,
            changed,
            review,
        })
    }

    fn entry(&mut self, name: &str) -> Result<&mut Entry, &'static str> {
        self.entries
            .iter_mut()
            .find(|entry| entry.name == name)
            .ok_or("CLAUDE_FILE_NOT_GRANTED")
    }
}

fn read_text(file: &mut File) -> Result<String, &'static str> {
    file.seek(SeekFrom::Start(0))
        .map_err(|_| "CLAUDE_FILE_READ_FAILED")?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "CLAUDE_FILE_READ_FAILED")?;
    if bytes.len() > MAX_BYTES || bytes.contains(&0) {
        return Err("CLAUDE_FILE_CONTENT_INVALID");
    }
    String::from_utf8(bytes).map_err(|_| "CLAUDE_FILE_CONTENT_INVALID")
}

fn write_text(file: &mut File, value: &str) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(value.as_bytes())?;
    file.set_len(value.len() as u64)?;
    file.sync_all()
}

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

#[cfg(windows)]
fn open_entry(
    workspace: &Path,
    root: &Path,
    selected: &Path,
    writable: bool,
) -> Result<Entry, &'static str> {
    open_entry_with_limit(
        workspace,
        root,
        selected,
        writable,
        MAX_BYTES,
        "CLAUDE_FILE_CONTENT_INVALID",
    )
}

#[cfg(windows)]
fn open_entry_with_limit(
    workspace: &Path,
    root: &Path,
    selected: &Path,
    writable: bool,
    max_bytes: usize,
    oversized_error: &'static str,
) -> Result<Entry, &'static str> {
    use std::fs::OpenOptions;
    use std::os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    };
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ,
    };

    let rejected = "CLAUDE_FILE_OUTSIDE_WORKSPACE";
    let unavailable = "CLAUDE_FILE_UNAVAILABLE";
    // Start from the selected literal spelling. Canonicalizing first would
    // conceal a junction or a symlink used by the selection.
    if !selected.is_absolute()
        || !matches!(selected.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        || selected.components().any(|component| match component {
            Component::ParentDir => true,
            Component::Normal(name) => name.to_str().is_none_or(|name| {
                name.ends_with(['.', ' '])
                    || name.contains([':', '<', '>', '"', '|', '?', '*'])
                    || name.chars().any(char::is_control)
            }),
            _ => false,
        })
    {
        return Err(rejected);
    }
    let mut directories = Vec::new();
    let parent = selected.parent().ok_or(rejected)?;
    for directory in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let handle = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(directory)
            .map_err(|_| unavailable)?;
        let metadata = handle.metadata().map_err(|_| unavailable)?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(rejected);
        }
        directories.push(handle);
    }
    // The pinned parent gives a stable location while the file is opened. Open
    // the leaf without following links and deny write/delete sharing.
    let canonical_parent = parent.canonicalize().map_err(|_| unavailable)?;
    let relative = canonical_parent.strip_prefix(root).map_err(|_| rejected)?;
    if workspace.canonicalize().map_err(|_| unavailable)? != root {
        return Err(rejected);
    }
    let leaf = selected.file_name().ok_or(rejected)?;
    let canonical = canonical_parent.join(leaf);
    // Avoid DOS devices and other aliases that do not name an ordinary file.
    let metadata = canonical.symlink_metadata().map_err(|_| unavailable)?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(rejected);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(writable)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&canonical)
        .map_err(|_| unavailable)?;
    let metadata = file.metadata().map_err(|_| unavailable)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: The live File owns the handle, and info is a valid output buffer.
    let found = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    if found == 0
        || !metadata.is_file()
        || info.nNumberOfLinks != 1
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(rejected);
    }
    if metadata.len() > max_bytes as u64 {
        return Err(oversized_error);
    }
    let name = relative
        .join(leaf)
        .to_str()
        .ok_or(rejected)?
        .replace('\\', "/");
    Ok(Entry {
        name,
        file,
        identity: format!(
            "{:x}",
            Sha256::digest(format!(
                "{}:{}:{}:{}:{}",
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
                info.ftCreationTime.dwHighDateTime,
                info.ftCreationTime.dwLowDateTime
            ))
        ),
        read_hash: None,
        _directories: directories,
    })
}

#[cfg(not(windows))]
fn open_entry(
    _workspace: &Path,
    _root: &Path,
    _selected: &Path,
    _writable: bool,
) -> Result<Entry, &'static str> {
    Err("CLAUDE_FILE_PLATFORM_UNAVAILABLE")
}

#[cfg(not(windows))]
fn open_entry_with_limit(
    _workspace: &Path,
    _root: &Path,
    _selected: &Path,
    _writable: bool,
    _max_bytes: usize,
    _oversized_error: &'static str,
) -> Result<Entry, &'static str> {
    Err("CLAUDE_FILE_PLATFORM_UNAVAILABLE")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn selected_write_records_actual_diff_and_readback_without_reusing_read_grant() {
        let root =
            std::env::temp_dir().join(format!("himind-scope-review-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("fixture.py");
        std::fs::write(&path, "STATUS = 'before'\n").unwrap();
        let grant = Grant {
            files: vec![path.clone()],
            writable: true,
        };
        let mut scope = Scope::open(&root, &grant, "review-test").unwrap();
        assert_eq!(
            scope.replace("fixture.py", "fake", "bad"),
            Err("CLAUDE_FILE_READ_REQUIRED")
        );
        let (_, before) = scope.read("fixture.py").unwrap();
        let change = scope
            .replace("fixture.py", &before, "STATUS = 'after'\n")
            .unwrap();
        assert!(change.changed);
        assert_eq!(
            change.sha256,
            digest(&std::fs::read_to_string(&path).unwrap())
        );
        assert_eq!(change.review["before_sha256"], before);
        assert_eq!(change.review["check"]["sha256"], change.sha256);
        assert!(change.review["unified_diff"]
            .as_str()
            .unwrap()
            .contains("-STATUS = 'before'\n+STATUS = 'after'\n"));
        assert_eq!(
            scope.replace("fixture.py", &before, "again"),
            Err("CLAUDE_FILE_READ_REQUIRED")
        );
        let (_, current) = scope.read("fixture.py").unwrap();
        let unchanged = scope
            .replace("fixture.py", &current, "STATUS = 'after'\n")
            .unwrap();
        assert!(!unchanged.changed);
        assert_eq!(unchanged.review["unified_diff"], "");
        drop(scope);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn files_can_only_be_selected_inside_the_bound_directory() {
        let root = std::env::temp_dir().join(format!("himind-scope-{}", rand::random::<u64>()));
        let workspace = root.join("项目");
        std::fs::create_dir_all(&workspace).unwrap();
        let selected = workspace.join("范围.txt");
        let outside = root.join("outside.txt");
        let unselected = workspace.join("unselected.txt");
        for path in [&selected, &outside, &unselected] {
            std::fs::write(path, "fixture").unwrap();
        }
        let hardlink = workspace.join("alias.txt");
        std::fs::hard_link(&outside, &hardlink).unwrap();
        for path in [hardlink, outside] {
            let denied = Grant {
                files: vec![path],
                writable: false,
            };
            assert!(matches!(
                Scope::open(&workspace, &denied, ""),
                Err("CLAUDE_FILE_OUTSIDE_WORKSPACE")
            ));
        }
        let grant = Grant {
            files: vec![selected.clone()],
            writable: false,
        };
        let mut scope = Scope::open(&workspace, &grant, "").unwrap();
        assert_eq!(scope.read("unselected.txt"), Err("CLAUDE_FILE_NOT_GRANTED"));
        assert_eq!(scope.read("../outside.txt"), Err("CLAUDE_FILE_NOT_GRANTED"));
        assert_eq!(
            scope.read("范围.txt"),
            Ok(("fixture".into(), digest("fixture")))
        );
        assert_eq!(
            scope.replace("范围.txt", &digest("fixture"), "change"),
            Err("CLAUDE_FILE_WRITE_DENIED")
        );
        drop(scope);
        let selected = select("session-a", &workspace, grant).unwrap();
        let token = selected["id"].as_str().unwrap();
        assert!(take("session-b", token).is_err());
        assert!(take("session-a", token).is_ok());
        assert!(take("session-a", token).is_err());
    }
}
