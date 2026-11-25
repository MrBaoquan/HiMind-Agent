//! Write-ahead compensation for client files plus binding bookkeeping.
//!
//! This is deliberately not a multi-file atomic commit. Every intended write is
//! recorded before it happens. On restart we restore the pre-operation bytes,
//! but only if ALL files still match a version written by this operation.
//! Snapshots may contain client credentials, so the journal uses current-user
//! DPAPI rather than storing another plaintext copy.
use std::cell::RefCell;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: PathBuf,
    before_protected: Option<String>,
    before_digest: Option<String>,
    written_digests: Vec<Option<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sqlite_entries: Vec<SqliteEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SqliteEntry {
    path: PathBuf,
    before_protected: String,
    before_digest: String,
    written_digests: Vec<String>,
}

struct Active {
    path: PathBuf,
    journal: Journal,
    after_commit: Vec<CommitAction>,
    rollback_only: bool,
}

struct CommitAction {
    key: &'static str,
    action: Box<dyn FnOnce() -> Result<()>>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
}

fn journal_path(bindings: &Path) -> PathBuf {
    std::path::absolute(bindings)
        .unwrap_or_else(|_| bindings.to_path_buf())
        .with_extension("transaction.json")
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("client_transaction_read_failed".into()),
    }
}

fn digest(bytes: Option<&[u8]>) -> Option<String> {
    bytes.map(|bytes| format!("{:x}", Sha256::digest(bytes)))
}

pub(super) fn is_active() -> bool {
    ACTIVE.with(|active| active.borrow().is_some())
}

/// External effects cannot be compensated by restoring files. Defer them until
/// the root transaction commits; the latest desired effect for a target wins.
pub(super) fn after_commit(
    key: &'static str,
    action: impl FnOnce() -> Result<()> + 'static,
) -> Result<()> {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let active = active.as_mut().ok_or("client_transaction_scope_required")?;
        active.after_commit.retain(|pending| pending.key != key);
        active.after_commit.push(CommitAction {
            key,
            action: Box::new(action),
        });
        Ok(())
    })
}

/// Called inside the registry lease, before any client or binding read.
pub(super) fn recover(bindings: &Path) -> Result<()> {
    let path = journal_path(bindings);
    if ACTIVE.with(|active| active.borrow().as_ref().is_some_and(|v| v.path == path)) {
        return Ok(());
    }
    let Some(bytes) = read(&path)? else {
        return Ok(());
    };
    let journal: Journal =
        serde_json::from_slice(&bytes).map_err(|_| "client_transaction_invalid_journal")?;
    if journal.version != 1 {
        return Err("client_transaction_unsupported_version".into());
    }
    // Preflight the entire set; one external edit must not cause partial undo.
    let mut originals = Vec::with_capacity(journal.entries.len());
    for entry in &journal.entries {
        let current = digest(read(&entry.path)?.as_deref());
        if current != entry.before_digest && !entry.written_digests.contains(&current) {
            return Err("client_transaction_external_change: 客户端配置存在后续修改，请先核对事务与备份；未覆盖新内容".into());
        }
        let original = entry
            .before_protected
            .as_deref()
            .map(|value| -> Result<Vec<u8>> {
                let plain = crate::store::credentials::unprotect_secret_for_current_user(value)
                    .map_err(|_| "client_transaction_snapshot_unavailable")?;
                STANDARD
                    .decode(plain)
                    .map_err(|_| "client_transaction_invalid_snapshot".into())
            })
            .transpose()?;
        if digest(original.as_deref()) != entry.before_digest {
            return Err("client_transaction_snapshot_digest_mismatch".into());
        }
        originals.push(original);
    }
    let mut databases = Vec::with_capacity(journal.sqlite_entries.len());
    for entry in &journal.sqlite_entries {
        let plain =
            crate::store::credentials::unprotect_secret_for_current_user(&entry.before_protected)
                .map_err(|_| "client_transaction_snapshot_unavailable")?;
        let original: super::client_sqlite::Snapshot =
            serde_json::from_str(&plain).map_err(|_| "client_sqlite_invalid_snapshot")?;
        if super::client_sqlite::digest(&original)? != entry.before_digest {
            return Err("client_transaction_snapshot_digest_mismatch".into());
        }
        databases.push(super::client_sqlite::Recovery::prepare(
            &entry.path,
            original,
            &entry.written_digests,
        )?);
    }
    for (entry, original) in journal.entries.iter().zip(originals) {
        let current = digest(read(&entry.path)?.as_deref());
        if current == entry.before_digest {
            continue;
        }
        if !entry.written_digests.contains(&current) {
            return Err("client_transaction_external_change".into());
        }
        match original {
            Some(bytes) => crate::store::atomic_file::write_without_backup(&entry.path, &bytes)?,
            None => match fs::remove_file(&entry.path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err("client_transaction_restore_failed".into()),
            },
        }
        #[cfg(test)]
        crate::store::atomic_file::interruption_point("client_recovery_file_restored");
    }
    for database in databases {
        database.restore()?;
    }
    fs::remove_file(path).map_err(|_| "client_transaction_cleanup_failed")?;
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::super::{bindings_store, AIProviderImportBinding};
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "ai-client-transaction-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("client.json"), b"original-private-fixture").unwrap();
            fs::write(
                root.join("bindings.json"),
                br#"{"clients":{"existing":{"service":"custom:existing"}}}"#,
            )
            .unwrap();
            Self(root)
        }
        fn bindings(&self) -> PathBuf {
            self.0.join("bindings.json")
        }
        fn child(&self, point: &str, recovery: bool) {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app::ai_provider_import::client_transaction::tests::crash_process_helper",
                    "--test-threads=1",
                ])
                .env("HIMIND_CLIENT_TRANSACTION_ROOT", &self.0)
                .env(
                    "HIMIND_CLIENT_TRANSACTION_RECOVER",
                    if recovery { "1" } else { "0" },
                )
                .env("HIMIND_CONFIG_INTERRUPT", point)
                .env("HIMIND_AGENT_HOME", &self.0)
                .env("HIMIND_CC_SWITCH_DATABASE", self.0.join("cc-switch.db"))
                .env(
                    "HIMIND_CLIENT_TRANSACTION_SQLITE",
                    if self.0.join("cc-switch.db").exists() {
                        if self.0.join("cancel").exists() {
                            "cancel"
                        } else {
                            "import"
                        }
                    } else {
                        ""
                    },
                )
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(86));
        }
        fn assert_original(&self) {
            let snapshot = bindings_store::read(&self.bindings()).unwrap();
            assert_eq!(snapshot.bindings.clients.len(), 1);
            assert!(snapshot.bindings.clients.contains_key("existing"));
            assert_eq!(
                fs::read(self.0.join("client.json")).unwrap(),
                b"original-private-fixture"
            );
            assert!(!journal_path(&self.bindings()).exists());
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn crash_process_helper() {
        let Ok(root) = std::env::var("HIMIND_CLIENT_TRANSACTION_ROOT") else {
            return;
        };
        let bindings = Path::new(&root).join("bindings.json");
        if std::env::var("HIMIND_CLIENT_TRANSACTION_RECOVER").as_deref() == Ok("1") {
            bindings_store::read(&bindings).unwrap();
            return;
        }
        run(&bindings, || {
            let mut snapshot = bindings_store::read(&bindings)?.bindings;
            match std::env::var("HIMIND_CLIENT_TRANSACTION_SQLITE").as_deref() {
                Ok("import") => {
                    super::super::write_cc_switch_provider(
                        &Path::new(&root).join("cc-switch.db"),
                        "fixture-sqlite-new-secret",
                        "https://fixture.invalid",
                    )?;
                }
                Ok("cancel") => {
                    super::super::cancel_cc_switch()?;
                }
                _ => {}
            }
            super::super::backup_and_write(
                &Path::new(&root).join("client.json"),
                b"written-private-fixture",
            )?;
            snapshot.clients.insert(
                "new".into(),
                AIProviderImportBinding {
                    service: "custom:new".into(),
                    ..Default::default()
                },
            );
            bindings_store::save(&bindings, &snapshot)?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn restart_recovers_every_file_and_bookkeeping_boundary() {
        for point in [
            "client_intent_saved",
            "client_file_written",
            "client_binding_written",
            "client_before_commit",
        ] {
            let f = Fixture::new();
            f.child(point, false);
            let journal = fs::read_to_string(journal_path(&f.bindings())).unwrap();
            assert!(!journal.contains("original-private-fixture"));
            assert!(!journal.contains("written-private-fixture"));
            f.assert_original();
        }
    }

    #[test]
    fn recovery_can_itself_be_interrupted_and_restarted() {
        let f = Fixture::new();
        f.child("client_before_commit", false);
        f.child("client_recovery_file_restored", true);
        f.assert_original();
    }

    #[test]
    fn restart_preserves_a_subsequent_external_edit_and_retains_the_journal() {
        let f = Fixture::new();
        f.child("client_file_written", false);
        let external = b"newer-external-content";
        fs::write(f.0.join("client.json"), external).unwrap();
        assert!(bindings_store::read(&f.bindings()).is_err());
        assert_eq!(fs::read(f.0.join("client.json")).unwrap(), external);
        assert!(journal_path(&f.bindings()).exists());
        // After explicit reconciliation to a known version, recovery is safe.
        fs::write(f.0.join("client.json"), b"original-private-fixture").unwrap();
        f.assert_original();
    }

    struct SqlFixture {
        files: Fixture,
        original: String,
    }

    impl SqlFixture {
        fn new(cancel: bool, empty: bool) -> Self {
            let files = Fixture::new();
            let connection = rusqlite::Connection::open(files.0.join("cc-switch.db")).unwrap();
            connection.execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA foreign_keys=ON;
                 CREATE TABLE providers (
                    id TEXT, app_type TEXT, name TEXT NOT NULL, settings_config TEXT,
                    website_url TEXT, created_at INTEGER, is_current INTEGER,
                    extra_blob BLOB, extra_real REAL, extra_null TEXT,
                    PRIMARY KEY(id, app_type));
                 CREATE TABLE provider_endpoints (
                    app_type TEXT, provider_id TEXT, url TEXT, extra BLOB,
                    FOREIGN KEY(provider_id, app_type) REFERENCES providers(id, app_type));
                 INSERT INTO providers VALUES
                    ('himind-legacy','codex','HiMind','fixture-sqlite-original-secret','original',7,1,x'0001ff',1.25,NULL),
                    ('himind-duplicate','codex','HiMind','duplicate','other',8,0,x'02',2.5,NULL),
                    ('external','codex','External','external-before','external',9,0,NULL,3.5,NULL),
                    ('himind-other-app','anthropic','HiMind','other-app-before','external',10,0,NULL,4.5,NULL);
                 INSERT INTO provider_endpoints VALUES
                    ('codex','himind-legacy','https://original.invalid',x'0002ff'),
                    ('codex','himind-duplicate','https://duplicate.invalid',NULL),
                    ('codex','external','https://external.invalid',x'03'),
                    ('anthropic','himind-other-app','https://other-app.invalid',x'04');"
            ).unwrap();
            if empty {
                connection.execute_batch("DELETE FROM provider_endpoints WHERE app_type='codex' AND provider_id LIKE 'himind-%'; DELETE FROM providers WHERE app_type='codex' AND id LIKE 'himind-%';").unwrap();
            }
            let original = super::super::client_sqlite::digest(
                &super::super::client_sqlite::snapshot(&connection).unwrap(),
            )
            .unwrap();
            if cancel {
                fs::write(files.0.join("cancel"), b"fixture").unwrap();
            }
            Self { files, original }
        }

        fn connection(&self) -> rusqlite::Connection {
            rusqlite::Connection::open(self.files.0.join("cc-switch.db")).unwrap()
        }

        fn assert_original(&self) {
            self.files.assert_original();
            let snapshot = super::super::client_sqlite::snapshot(&self.connection()).unwrap();
            assert_eq!(
                super::super::client_sqlite::digest(&snapshot).unwrap(),
                self.original
            );
        }
    }

    #[test]
    fn sqlite_restart_compensates_import_and_cancel_at_every_boundary() {
        for cancel in [false, true] {
            for point in [
                "client_sqlite_intent_saved",
                "client_sqlite_committed",
                "client_file_written",
                "client_binding_written",
                "client_before_commit",
            ] {
                let f = SqlFixture::new(cancel, false);
                f.files.child(point, false);
                let journal = fs::read_to_string(journal_path(&f.files.bindings())).unwrap();
                assert!(!journal.contains("fixture-sqlite-original-secret"));
                assert!(!journal.contains("fixture-sqlite-new-secret"));
                f.assert_original();
            }
        }
    }

    #[test]
    fn sqlite_recovery_is_restartable_before_and_after_database_commit() {
        for point in [
            "client_recovery_file_restored",
            "client_recovery_sqlite_restored",
        ] {
            let f = SqlFixture::new(false, false);
            f.files.child("client_before_commit", false);
            f.files.child(point, true);
            f.assert_original();
        }
    }

    #[test]
    fn sqlite_compensation_removes_a_new_owned_provider_without_touching_other_rows() {
        let f = SqlFixture::new(false, true);
        f.files.child("client_before_commit", false);
        f.assert_original();
        let count: i64 = f
            .connection()
            .query_row("SELECT COUNT(*) FROM providers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn sqlite_recovery_preserves_unrelated_wal_edits() {
        let f = SqlFixture::new(false, false);
        f.files.child("client_before_commit", false);
        // Keep an external WAL connection open throughout recovery.
        let other = f.connection();
        other.execute_batch("UPDATE providers SET settings_config='newer-external' WHERE id IN ('external','himind-other-app'); UPDATE provider_endpoints SET url='https://newer.invalid' WHERE provider_id='external';").unwrap();
        f.assert_original();
        let count: i64 = other
            .query_row(
                "SELECT COUNT(*) FROM providers WHERE settings_config='newer-external'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
        let url: String = other
            .query_row(
                "SELECT url FROM provider_endpoints WHERE provider_id='external'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(url, "https://newer.invalid");
    }

    #[test]
    fn sqlite_owned_external_edit_refuses_all_file_and_database_compensation() {
        let f = SqlFixture::new(false, false);
        f.files.child("client_before_commit", false);
        let before_files =
            ["client.json", "bindings.json"].map(|p| fs::read(f.files.0.join(p)).unwrap());
        let other = f.connection();
        other.execute("UPDATE providers SET settings_config='newer-owned-external' WHERE id='himind-legacy'", []).unwrap();
        assert!(bindings_store::read(&f.files.bindings()).is_err());
        for (name, before) in ["client.json", "bindings.json"].iter().zip(before_files) {
            assert_eq!(fs::read(f.files.0.join(name)).unwrap(), before);
        }
        let value: String = other
            .query_row(
                "SELECT settings_config FROM providers WHERE id='himind-legacy'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(value, "newer-owned-external");
        assert!(journal_path(&f.files.bindings()).exists());
    }

    #[test]
    fn sqlite_schema_change_is_not_silently_overwritten() {
        let f = SqlFixture::new(false, false);
        f.files.child("client_before_commit", false);
        f.connection()
            .execute_batch("ALTER TABLE providers ADD COLUMN future_column TEXT")
            .unwrap();
        assert!(bindings_store::read(&f.files.bindings()).is_err());
        assert!(journal_path(&f.files.bindings()).exists());
    }

    #[test]
    fn sqlite_normal_error_compensates_committed_rows_and_success_keeps_them() {
        let f = SqlFixture::new(false, false);
        let result: Result<()> = run(&f.files.bindings(), || {
            super::super::write_cc_switch_provider(
                &f.files.0.join("cc-switch.db"),
                "committed-error",
                "fixture",
            )?;
            Err("fixture-after-sqlite-commit".into())
        });
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("fixture-after-sqlite-commit"));
        f.assert_original();
        run(&f.files.bindings(), || {
            super::super::write_cc_switch_provider(
                &f.files.0.join("cc-switch.db"),
                "successful-secret",
                "fixture",
            )?;
            Ok(())
        })
        .unwrap();
        let value: String = f
            .connection()
            .query_row(
                "SELECT settings_config FROM providers WHERE id='himind-legacy'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(value, "successful-secret");
        assert!(!journal_path(&f.files.bindings()).exists());
    }

    #[test]
    fn external_effects_wait_for_the_root_commit_and_latest_target_wins() {
        let f = Fixture::new();
        let marker = f.0.join("launched");
        run(&f.bindings(), || {
            let old = marker.clone();
            after_commit("fixture", move || {
                fs::write(old, b"old")?;
                Ok(())
            })?;
            run(&f.bindings(), || {
                let new = marker.clone();
                let journal = journal_path(&f.bindings());
                after_commit("fixture", move || {
                    assert!(!is_active());
                    assert!(!journal.exists());
                    fs::write(new, b"new")?;
                    Ok(())
                })
            })?;
            assert!(!marker.exists());
            super::super::backup_and_write(&f.0.join("client.json"), b"committed")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(marker).unwrap(), b"new");
        assert_eq!(fs::read(f.0.join("client.json")).unwrap(), b"committed");
    }

    #[test]
    fn external_effect_is_discarded_on_rollback_and_requires_a_scope() {
        let f = Fixture::new();
        assert!(after_commit("fixture", || panic!("must not run without a transaction")).is_err());
        let result: Result<()> = run(&f.bindings(), || {
            after_commit("fixture", || panic!("must not run on rollback"))?;
            super::super::backup_and_write(&f.0.join("client.json"), b"rolled-back")?;
            Err("fixture-rollback".into())
        });
        assert!(result.is_err());
        f.assert_original();
    }

    #[test]
    fn caught_nested_failure_makes_root_rollback_only_and_discards_external_effects() {
        let f = Fixture::new();
        let outcome = run(&f.bindings(), || {
            let inner: Result<()> = run(&f.bindings(), || {
                super::super::backup_and_write(&f.0.join("client.json"), b"partial-inner")?;
                after_commit("fixture", || panic!("failed inner must not launch"))?;
                Err("private-inner-error".into())
            });
            assert!(inner.is_err());
            // Catching an inner error must not commit partial files or effects.
            super::super::backup_and_write(&f.0.join("client.json"), b"partial-outer")?;
            after_commit("other", || panic!("rollback-only root must not launch"))?;
            Ok(())
        });
        let message = outcome.unwrap_err().to_string();
        assert!(message.contains("client_transaction_nested_failed"));
        assert!(!message.contains("private-inner-error"));
        f.assert_original();
    }

    #[test]
    fn external_effect_failure_reports_committed_state_without_rollback_or_secret() {
        let f = Fixture::new();
        let result = run(&f.bindings(), || {
            super::super::backup_and_write(&f.0.join("client.json"), b"durable-commit")?;
            after_commit("fixture", || Err("private-enrollment-url-and-key".into()))
        });
        let message = result.unwrap_err().to_string();
        assert!(message.contains("配置已提交") && message.contains("尚未验证"));
        assert!(!message.contains("private-enrollment-url-and-key"));
        assert_eq!(
            fs::read(f.0.join("client.json")).unwrap(),
            b"durable-commit"
        );
        assert!(!journal_path(&f.bindings()).exists());
        bindings_store::read(&f.bindings()).unwrap();
        assert_eq!(
            fs::read(f.0.join("client.json")).unwrap(),
            b"durable-commit"
        );
    }
}

/// Must be called BEFORE the actual replacement or deletion.
pub(super) fn record(path: &Path, after: Option<&[u8]>) -> Result<()> {
    let path = std::path::absolute(path).map_err(|_| "client_transaction_invalid_path")?;
    let path = path.as_path();
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let Some(active) = active.as_mut() else {
            return Ok(());
        };
        let before = read(path)?;
        let current = digest(before.as_deref());
        let index = match active.journal.entries.iter().position(|e| e.path == path) {
            Some(index) => {
                let entry = &active.journal.entries[index];
                if current != entry.before_digest && !entry.written_digests.contains(&current) {
                    return Err("client_transaction_external_change".into());
                }
                index
            }
            None => {
                let before_protected = before
                    .map(|bytes| -> Result<String> {
                        crate::store::credentials::protect_secret_for_current_user(
                            &STANDARD.encode(bytes),
                        )
                        .map_err(|_| "client_transaction_snapshot_failed".into())
                    })
                    .transpose()?;
                active.journal.entries.push(Entry {
                    path: path.to_path_buf(),
                    before_protected,
                    before_digest: current,
                    written_digests: Vec::new(),
                });
                active.journal.entries.len() - 1
            }
        };
        let expected = digest(after);
        if !active.journal.entries[index]
            .written_digests
            .contains(&expected)
        {
            active.journal.entries[index].written_digests.push(expected);
        }
        let bytes =
            serde_json::to_vec(&active.journal).map_err(|_| "client_transaction_encode_failed")?;
        crate::store::atomic_file::write_without_backup(&active.path, &bytes)?;
        #[cfg(test)]
        crate::store::atomic_file::interruption_point("client_intent_saved");
        Ok(())
    })
}

/// The caller holds BEGIN IMMEDIATE and must persist this intention before its
/// SQLite commit. Only owned rows are captured; credentials remain DPAPI sealed.
pub(super) fn record_sqlite(
    path: &Path,
    before: &super::client_sqlite::Snapshot,
    after: &super::client_sqlite::Snapshot,
) -> Result<()> {
    let path = std::path::absolute(path).map_err(|_| "client_transaction_invalid_path")?;
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let Some(active) = active.as_mut() else {
            return Ok(());
        };
        let current = super::client_sqlite::digest(before)?;
        let entry = match active
            .journal
            .sqlite_entries
            .iter_mut()
            .find(|e| e.path == path)
        {
            Some(entry) => {
                if entry.before_digest != current && !entry.written_digests.contains(&current) {
                    return Err("client_sqlite_external_change".into());
                }
                entry
            }
            None => {
                let before_protected = crate::store::credentials::protect_secret_for_current_user(
                    &serde_json::to_string(before)?,
                )
                .map_err(|_| "client_transaction_snapshot_failed")?;
                active.journal.sqlite_entries.push(SqliteEntry {
                    path,
                    before_protected,
                    before_digest: current,
                    written_digests: Vec::new(),
                });
                active
                    .journal
                    .sqlite_entries
                    .last_mut()
                    .expect("entry just inserted")
            }
        };
        let expected = super::client_sqlite::digest(after)?;
        if !entry.written_digests.contains(&expected) {
            entry.written_digests.push(expected);
        }
        crate::store::atomic_file::write_without_backup(
            &active.path,
            &serde_json::to_vec(&active.journal)?,
        )?;
        #[cfg(test)]
        crate::store::atomic_file::interruption_point("client_sqlite_intent_saved");
        Ok(())
    })
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            active.borrow_mut().take();
        });
    }
}

pub(super) fn run<T>(bindings: &Path, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let _registry = crate::store::ai_registry::lock()?;
    let path = journal_path(bindings);
    let nested = ACTIVE.with(|active| active.borrow().as_ref().map(|v| v.path == path));
    if let Some(same) = nested {
        return if same {
            let outcome = operation();
            if outcome.is_err() {
                ACTIVE.with(|active| {
                    if let Some(active) = active.borrow_mut().as_mut() {
                        active.rollback_only = true;
                    }
                });
            }
            outcome
        } else {
            Err("client_transaction_conflicting_scope".into())
        };
    }
    recover(bindings)?;
    ACTIVE.with(|active| {
        *active.borrow_mut() = Some(Active {
            path: path.clone(),
            journal: Journal {
                version: 1,
                entries: Vec::new(),
                sqlite_entries: Vec::new(),
            },
            after_commit: Vec::new(),
            rollback_only: false,
        });
    });
    let reset = Reset;
    let mut outcome = operation();
    if outcome.is_ok()
        && ACTIVE.with(|active| active.borrow().as_ref().is_some_and(|v| v.rollback_only))
    {
        outcome = Err(
            "client_transaction_nested_failed: 嵌套配置操作失败，本次事务已回滚，请核对后重试"
                .into(),
        );
    }
    let actions = ACTIVE.with(|active| {
        active
            .borrow_mut()
            .as_mut()
            .map(|active| std::mem::take(&mut active.after_commit))
            .unwrap_or_default()
    });
    drop(reset);
    match outcome {
        Ok(value) => {
            #[cfg(test)]
            crate::store::atomic_file::interruption_point("client_before_commit");
            match fs::remove_file(path) {
                Ok(()) => {},
                Err(error) if error.kind() == io::ErrorKind::NotFound => {},
                Err(_) => return Err("client_transaction_cleanup_failed".into()),
            }
            #[cfg(test)]
            crate::store::atomic_file::interruption_point("client_after_commit");
            drop(_registry);
            for pending in actions {
                if (pending.action)().is_err() {
                    // Do not call recover here: the binding commit is durable.
                    // Neither CLI errors nor authorization URLs enter diagnostics.
                    return Err("client_transaction_post_commit_pending: 配置已提交，外部客户端交接未完成；来源已准备，客户端加载尚未验证，请核对状态后重试同一来源".into());
                }
            }
            Ok(value)
        }
        Err(error) => match recover(bindings) {
            Ok(()) => Err(error),
            Err(_) => Err("client_transaction_recovery_required: 操作失败，事务保留，未覆盖新内容；请核对客户端配置和备份".into()),
        },
    }
}
