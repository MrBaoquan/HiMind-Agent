//! Binding bookkeeping must never confuse unreadable state with first use.
//!
//! Only this module restores or replaces the file. Its unlocked operations are
//! kept private so a later mutation cannot accidentally bypass validation.

use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::AIProviderImportBindings;
use crate::store::atomic_file;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReadState {
    Missing,
    Ready,
    Recovered,
    Unreadable,
}

pub(super) struct Snapshot {
    pub state: ReadState,
    pub bindings: AIProviderImportBindings,
    pub revision: String,
}

// Do not retain a serde error: its message can quote a value from the file.
#[derive(Clone)]
pub(super) struct StoreError {
    pub code: &'static str,
    kind: Option<io::ErrorKind>,
}

impl StoreError {
    fn new(code: &'static str, error: Option<&io::Error>) -> Self {
        Self {
            code,
            kind: error.map(io::Error::kind),
        }
    }

    pub fn state(&self) -> ReadState {
        ReadState::Unreadable
    }
}

impl fmt::Debug for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BindingStoreError")
            .field("code", &self.code)
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AI 客户端绑定记录不可用，已停止相关变更，请检查文件权限或恢复有效备份（{}）",
            self.code
        )
    }
}

impl Error for StoreError {}

fn revision(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn parse(bytes: &[u8]) -> Result<AIProviderImportBindings, StoreError> {
    // Valid JSON with an unknown shape may belong to a newer Agent. Never
    // downgrade it to an older backup merely because this binary cannot read it.
    serde_json::from_slice::<serde_json::Value>(bytes)
        .map_err(|_| StoreError::new("binding_store_invalid_snapshot", None))?;
    let mut bindings: AIProviderImportBindings = serde_json::from_slice(bytes)
        .map_err(|_| StoreError::new("binding_store_unsupported_snapshot", None))?;
    bindings.store_revision = Some(revision(bytes));
    Ok(bindings)
}

fn recovery_path(path: &Path) -> PathBuf {
    path.with_extension("recovery.json")
}

fn recovered_revision(path: &Path, expected: &str) -> bool {
    fs::read(recovery_path(path))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|notice| {
            notice.get("code").and_then(|v| v.as_str()) == Some("previous_valid_version_restored")
                && notice.get("revision").and_then(|v| v.as_str()) == Some(expected)
        })
}

pub(super) fn read(path: &Path) -> Result<Snapshot, StoreError> {
    lock(path)?.read()
}

/// Own the primary lock when a use case also writes another client-owned file.
/// Keeping the path together with the guard prevents reading under the wrong lock.
pub(super) struct LockedStore<'a> {
    path: &'a Path,
    _guard: atomic_file::AtomicFileLock,
    _registry: crate::store::ai_registry::RegistryGuard,
}

pub(super) fn lock(path: &Path) -> Result<LockedStore<'_>, StoreError> {
    let registry = crate::store::ai_registry::lock()
        .map_err(|e| StoreError::new("binding_registry_lock_unavailable", Some(&e)))?;
    Ok(LockedStore {
        path,
        _guard: atomic_file::lock(path)
            .map_err(|e| StoreError::new("binding_store_lock_unavailable", Some(&e)))?,
        _registry: registry,
    })
}

impl LockedStore<'_> {
    pub fn read(&self) -> Result<Snapshot, StoreError> {
        read_unlocked(self.path)
    }
}

fn read_unlocked(path: &Path) -> Result<Snapshot, StoreError> {
    super::client_transaction::recover(path)
        .map_err(|_| StoreError::new("binding_store_transaction_recovery_required", None))?;
    let current = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        // A permissions/sharing failure must not be masked by a backup.
        Err(error) => {
            return Err(StoreError::new("binding_store_read_failed", Some(&error)));
        }
    };
    if let Some(bytes) = current.as_ref() {
        match parse(bytes) {
            Ok(bindings) => {
                let revision = revision(bytes);
                return Ok(Snapshot {
                    state: if recovered_revision(path, &revision) {
                        ReadState::Recovered
                    } else {
                        ReadState::Ready
                    },
                    bindings,
                    revision,
                });
            }
            Err(error) if error.code == "binding_store_unsupported_snapshot" => return Err(error),
            Err(_) => {}
        }
    }

    let backup = match fs::read(atomic_file::backup_path(path)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound && current.is_none() => {
            return Ok(Snapshot {
                state: ReadState::Missing,
                bindings: AIProviderImportBindings::default(),
                revision: "missing".into(),
            });
        }
        Err(error) => {
            return Err(StoreError::new(
                "binding_store_no_valid_backup",
                Some(&error),
            ));
        }
    };
    let bindings =
        parse(&backup).map_err(|_| StoreError::new("binding_store_no_valid_backup", None))?;
    let revision = revision(&backup);
    // Preserve every corrupt version, rather than replacing a previous .corrupt.
    let corrupt_file = if let Some(bytes) = current.as_ref() {
        let name = format!(
            "{}.corrupt-{}-{:016x}",
            path.file_name()
                .and_then(|v| v.to_str())
                .unwrap_or("bindings"),
            std::process::id(),
            rand::random::<u64>()
        );
        let destination = path.with_file_name(&name);
        atomic_file::write_without_backup(&destination, bytes)
            .map_err(|e| StoreError::new("binding_store_preserve_failed", Some(&e)))?;
        Some(name)
    } else {
        None
    };
    let notice = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "code": "previous_valid_version_restored",
        "revision": revision,
        "corrupt_file": corrupt_file,
    }))
    .map_err(|_| StoreError::new("binding_store_notice_failed", None))?;
    // A notice only applies if its digest matches the valid primary bytes.
    atomic_file::write_without_backup(&recovery_path(path), &notice)
        .map_err(|e| StoreError::new("binding_store_notice_failed", Some(&e)))?;
    // Never rotate invalid primary bytes into the last valid backup.
    atomic_file::write_without_backup(path, &backup)
        .map_err(|e| StoreError::new("binding_store_recovery_failed", Some(&e)))?;
    Ok(Snapshot {
        state: ReadState::Recovered,
        bindings,
        revision,
    })
}

pub(super) fn save(path: &Path, bindings: &AIProviderImportBindings) -> Result<(), StoreError> {
    let store = lock(path)?;
    let current = store.read()?;
    if bindings.store_revision.as_deref().unwrap_or("missing") != current.revision {
        return Err(StoreError::new("binding_store_revision_conflict", None));
    }
    let bytes = serde_json::to_vec_pretty(bindings)
        .map_err(|_| StoreError::new("binding_store_serialize_failed", None))?;
    super::client_transaction::record(path, Some(&bytes))
        .map_err(|_| StoreError::new("binding_store_transaction_failed", None))?;
    atomic_file::atomic_write(path, &bytes)
        .map_err(|e| StoreError::new("binding_store_write_failed", Some(&e)))?;
    #[cfg(test)]
    atomic_file::interruption_point("client_binding_written");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "himind-bindings-store-{}-{:016x}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn path(&self) -> PathBuf {
            self.0.join("bindings.json")
        }

        fn write(&self, bytes: &[u8]) {
            fs::write(self.path(), bytes).unwrap();
        }

        fn corrupt_files(&self) -> Vec<PathBuf> {
            fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.to_string_lossy().contains(".corrupt-"))
                .collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn bytes(target: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "clients": {target: {"service": "custom:fixture"}}
        }))
        .unwrap()
    }

    #[test]
    fn missing_is_only_returned_when_primary_and_backup_are_absent() {
        let f = Fixture::new();
        let snapshot = read(&f.path()).unwrap();
        assert_eq!(snapshot.state, ReadState::Missing);
        assert_eq!(snapshot.revision, "missing");
        assert!(snapshot.bindings.clients.is_empty());
        assert!(!f.path().exists());
        fs::write(atomic_file::backup_path(&f.path()), b"broken").unwrap();
        assert_eq!(
            read(&f.path()).err().unwrap().state(),
            ReadState::Unreadable
        );
    }

    #[test]
    fn valid_primary_is_ready_even_if_backup_is_invalid() {
        let f = Fixture::new();
        let good = bytes("codex");
        f.write(&good);
        fs::write(atomic_file::backup_path(&f.path()), b"broken").unwrap();
        let snapshot = read(&f.path()).unwrap();
        assert_eq!(snapshot.state, ReadState::Ready);
        assert_eq!(snapshot.revision, revision(&good));
        assert!(snapshot.bindings.clients.contains_key("codex"));
    }

    #[test]
    fn malformed_empty_zero_and_foreign_snapshots_remain_unreadable() {
        for bad in [
            b"".as_slice(),
            b"\0\0\0".as_slice(),
            b"{\"clients\":".as_slice(),
            b"{}".as_slice(),
            b"{\"clients\":null}".as_slice(),
            b"{\"clients\":[]}".as_slice(),
            b"{\"clients\":{},\"future_version\":99}".as_slice(),
            br#"{"clients":{"codex":{"service":"managed","future_version":99}}}"#.as_slice(),
            br#"{"clients":{"codex":{"service":"managed","gateway":{"future_version":99}}}}"#
                .as_slice(),
        ] {
            let f = Fixture::new();
            f.write(bad);
            assert_eq!(
                read(&f.path()).err().unwrap().state(),
                ReadState::Unreadable
            );
            assert!(save(&f.path(), &AIProviderImportBindings::default()).is_err());
            assert_eq!(fs::read(f.path()).unwrap(), bad);
            assert!(!atomic_file::backup_path(&f.path()).exists());
            assert!(f.corrupt_files().is_empty());
        }
    }

    #[test]
    fn valid_empty_directory_is_distinct_from_an_empty_file() {
        let f = Fixture::new();
        f.write(br#"{"clients":{}}"#);
        let snapshot = read(&f.path()).unwrap();
        assert_eq!(snapshot.state, ReadState::Ready);
        assert!(snapshot.bindings.clients.is_empty());
    }

    #[test]
    fn recovery_preserves_bad_bytes_and_keeps_the_valid_backup() {
        let f = Fixture::new();
        let good = bytes("claude-code");
        let bad = b"{truncated-private-fixture";
        f.write(bad);
        fs::write(atomic_file::backup_path(&f.path()), &good).unwrap();
        let snapshot = read(&f.path()).unwrap();
        assert_eq!(snapshot.state, ReadState::Recovered);
        assert!(snapshot.bindings.clients.contains_key("claude-code"));
        assert_eq!(fs::read(f.path()).unwrap(), good);
        assert_eq!(fs::read(atomic_file::backup_path(&f.path())).unwrap(), good);
        let preserved = f.corrupt_files();
        assert_eq!(preserved.len(), 1);
        assert_eq!(fs::read(&preserved[0]).unwrap(), bad);
        assert_eq!(read(&f.path()).unwrap().state, ReadState::Recovered);
    }

    #[test]
    fn recovery_after_primary_disappearance_is_not_first_use() {
        let f = Fixture::new();
        let good = bytes("codex");
        fs::write(atomic_file::backup_path(&f.path()), &good).unwrap();
        assert_eq!(read(&f.path()).unwrap().state, ReadState::Recovered);
        assert_eq!(fs::read(f.path()).unwrap(), good);
    }

    #[test]
    fn invalid_primary_and_backup_are_not_replaced_by_save() {
        let f = Fixture::new();
        f.write(b"bad primary");
        fs::write(atomic_file::backup_path(&f.path()), b"bad backup").unwrap();
        assert!(save(&f.path(), &AIProviderImportBindings::default()).is_err());
        assert_eq!(fs::read(f.path()).unwrap(), b"bad primary");
        assert_eq!(
            fs::read(atomic_file::backup_path(&f.path())).unwrap(),
            b"bad backup"
        );
    }

    #[test]
    fn save_rotates_only_a_valid_previous_version_and_clears_recovery_by_digest() {
        let f = Fixture::new();
        let first = bytes("codex");
        f.write(b"broken");
        fs::write(atomic_file::backup_path(&f.path()), &first).unwrap();
        let mut snapshot = read(&f.path()).unwrap();
        let extra = parse(&bytes("claude-code")).unwrap();
        snapshot.bindings.clients.extend(extra.clients);
        save(&f.path(), &snapshot.bindings).unwrap();
        assert_eq!(
            fs::read(atomic_file::backup_path(&f.path())).unwrap(),
            first
        );
        let snapshot = read(&f.path()).unwrap();
        assert_eq!(snapshot.state, ReadState::Ready);
        assert_eq!(snapshot.bindings.clients.len(), 2);
    }

    #[test]
    fn repeated_recovery_does_not_overwrite_previous_corrupt_evidence() {
        let f = Fixture::new();
        fs::write(atomic_file::backup_path(&f.path()), bytes("codex")).unwrap();
        f.write(b"bad one");
        read(&f.path()).unwrap();
        f.write(b"bad two");
        read(&f.path()).unwrap();
        let mut preserved = f
            .corrupt_files()
            .iter()
            .map(|p| fs::read(p).unwrap())
            .collect::<Vec<_>>();
        preserved.sort();
        assert_eq!(preserved, vec![b"bad one".to_vec(), b"bad two".to_vec()]);
    }

    #[test]
    fn diagnostics_never_quote_content_from_an_invalid_snapshot() {
        let f = Fixture::new();
        let private = "fixture-private-marker-do-not-log";
        f.write(format!("{{\"clients\":\"{private}\"}}").as_bytes());
        let error = read(&f.path()).err().unwrap();
        assert!(!format!("{error} {error:?}").contains(private));
    }

    #[test]
    fn stale_snapshot_cannot_remove_a_concurrent_update() {
        let f = Fixture::new();
        let mut first = read(&f.path()).unwrap().bindings;
        let mut stale = read(&f.path()).unwrap().bindings;
        first
            .clients
            .extend(parse(&bytes("codex")).unwrap().clients);
        stale
            .clients
            .extend(parse(&bytes("opencode")).unwrap().clients);
        save(&f.path(), &first).unwrap();
        assert_eq!(
            save(&f.path(), &stale).err().unwrap().code,
            "binding_store_revision_conflict"
        );
        assert_eq!(read(&f.path()).unwrap().bindings.clients.len(), 1);
    }

    #[test]
    fn future_shape_is_not_replaced_with_a_legacy_backup() {
        let f = Fixture::new();
        let future = br#"{"clients":{},"schema_version":999}"#;
        f.write(future);
        fs::write(atomic_file::backup_path(&f.path()), bytes("codex")).unwrap();
        assert_eq!(
            read(&f.path()).err().unwrap().code,
            "binding_store_unsupported_snapshot"
        );
        assert_eq!(fs::read(f.path()).unwrap(), future);
        assert!(f.corrupt_files().is_empty());
    }

    #[test]
    fn registry_process_mutation_helper() {
        let Ok(root) = std::env::var("HIMIND_BINDING_CONCURRENCY_ROOT") else {
            return;
        };
        let key = std::env::var("HIMIND_BINDING_CONCURRENCY_KEY").unwrap();
        let _registry = crate::store::ai_registry::lock().unwrap();
        let path = Path::new(&root).join("bindings.json");
        let mut snapshot = read(&path).unwrap().bindings;
        std::thread::sleep(std::time::Duration::from_millis(75));
        snapshot
            .clients
            .extend(parse(&bytes(&key)).unwrap().clients);
        save(&path, &snapshot).unwrap();
    }

    #[test]
    fn two_processes_preserve_both_client_updates() {
        let f = Fixture::new();
        let mut children = ["codex", "opencode"].map(|key| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "app::ai_provider_import::bindings_store::tests::registry_process_mutation_helper", "--test-threads=1"])
                .env("HIMIND_AGENT_HOME", &f.0)
                .env("HIMIND_BINDING_CONCURRENCY_ROOT", &f.0)
                .env("HIMIND_BINDING_CONCURRENCY_KEY", key)
                .stdout(std::process::Stdio::null())
                .spawn().unwrap()
        });
        for child in &mut children {
            assert!(child.wait().unwrap().success());
        }
        let final_state = read(&f.path()).unwrap();
        assert!(final_state.bindings.clients.contains_key("codex"));
        assert!(final_state.bindings.clients.contains_key("opencode"));
    }

    #[cfg(windows)]
    #[test]
    fn sharing_denied_is_unreadable_even_with_a_valid_backup() {
        use std::os::windows::fs::OpenOptionsExt;

        let f = Fixture::new();
        let good = bytes("codex");
        f.write(&good);
        fs::write(atomic_file::backup_path(&f.path()), &good).unwrap();
        let exclusive = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(f.path())
            .unwrap();
        let error = read(&f.path()).err().unwrap();
        assert_eq!(error.code, "binding_store_read_failed");
        assert_eq!(error.state(), ReadState::Unreadable);
        assert!(save(&f.path(), &AIProviderImportBindings::default()).is_err());
        drop(exclusive);
        assert_eq!(fs::read(f.path()).unwrap(), good);
    }
}
