//! Compensation touches only the model column of the originally selected IDs.
//! Never restore session bodies, titles, new rows, or the database/WAL file.
use super::{Cell, Column, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    workbuddy_schema: String,
    workbuddy_columns: Vec<Column>,
    workbuddy_rows: Vec<Vec<Cell>>,
}

fn schema(connection: &Connection) -> Result<String> {
    let mut statement = connection.prepare("SELECT type,name,sql FROM sqlite_master WHERE tbl_name='sessions' AND type IN ('table','index') ORDER BY type,name")?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(serde_json::to_string(&rows)?)
}

fn columns(connection: &Connection) -> Result<Vec<Column>> {
    let triggers: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND tbl_name='sessions'",
        [],
        |row| row.get(0),
    )?;
    if triggers != 0 {
        return Err("client_workbuddy_unsupported_schema".into());
    }
    let tables = connection
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for table in tables {
        let mut statement = connection.prepare(&format!(
            "PRAGMA foreign_key_list({})",
            super::quoted(&table)
        ))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let target: String = row.get(2)?;
            let from: String = row.get(3)?;
            let to: Option<String> = row.get(4)?;
            if (table.eq_ignore_ascii_case("sessions") && from.eq_ignore_ascii_case("model"))
                || (target.eq_ignore_ascii_case("sessions")
                    && to
                        .as_deref()
                        .is_some_and(|to| to.eq_ignore_ascii_case("model")))
            {
                return Err("client_workbuddy_unsupported_schema".into());
            }
        }
    }
    let mut statement = connection.prepare("PRAGMA table_xinfo(sessions)")?;
    let mut rows = statement.query([])?;
    let mut selected = Vec::new();
    let mut primary = Vec::new();
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if row.get::<_, i64>(5)? != 0 {
            primary.push(name.clone());
        }
        if name == "id" || name == "model" {
            if row.get::<_, i64>(6)? != 0 {
                return Err("client_workbuddy_unsupported_schema".into());
            }
            selected.push(Column {
                name,
                declared_type: row.get(2)?,
            });
        }
    }
    selected.sort_by(|left, right| left.name.cmp(&right.name));
    if primary.len() != 1 || primary[0] != "id" || selected.len() != 2 {
        return Err("client_workbuddy_unsupported_schema".into());
    }
    Ok(selected)
}

fn cell(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Cell> {
    use rusqlite::types::ValueRef;
    Ok(match row.get_ref(index)? {
        ValueRef::Null => Cell::Null,
        ValueRef::Integer(value) => Cell::Integer(value),
        ValueRef::Real(value) => Cell::Real(value.to_bits()),
        ValueRef::Text(value) => Cell::Text(value.to_vec()),
        ValueRef::Blob(value) => Cell::Blob(value.to_vec()),
    })
}

fn checked_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Vec<Cell>> {
    Ok(vec![cell(row, 0)?, cell(row, 1)?])
}

pub(super) fn snapshot(connection: &Connection, mappings: &[(String, String)]) -> Result<Snapshot> {
    let schema = schema(connection)?;
    let columns = columns(connection)?;
    let mut statement =
        connection.prepare("SELECT id, model FROM sessions WHERE model = ?1 OR model = ?2")?;
    let mut rows = Vec::new();
    for (legacy, _) in mappings {
        let query = statement.query_map(
            rusqlite::params![legacy, format!("custom-local:{legacy}")],
            checked_row,
        )?;
        for row in query {
            let row = row?;
            if row[0] == Cell::Null {
                return Err("client_workbuddy_unaddressable_session".into());
            }
            rows.push(row);
        }
    }
    rows.sort_by_cached_key(|row| serde_json::to_vec(row).expect("SQL cells serialize"));
    rows.dedup();
    Ok(Snapshot {
        workbuddy_schema: schema,
        workbuddy_columns: columns,
        workbuddy_rows: rows,
    })
}

/// Keep the initial identity set: newly created sessions never join recovery.
pub(super) fn reread(connection: &Connection, original: &Snapshot) -> Result<Snapshot> {
    let schema = schema(connection)?;
    let columns = columns(connection)?;
    if columns != original.workbuddy_columns || schema != original.workbuddy_schema {
        return Err("client_workbuddy_schema_changed".into());
    }
    let mut statement = connection.prepare("SELECT id, model FROM sessions WHERE id = ?1")?;
    let mut rows = Vec::new();
    for row in &original.workbuddy_rows {
        if row.len() != 2 || row[0] == Cell::Null {
            return Err("client_workbuddy_invalid_snapshot".into());
        }
        let current = statement
            .query_row(rusqlite::params![&row[0]], checked_row)
            .map_err(|_| "client_workbuddy_session_changed")?;
        rows.push(current);
    }
    rows.sort_by_cached_key(|row| serde_json::to_vec(row).expect("SQL cells serialize"));
    Ok(Snapshot {
        workbuddy_schema: schema,
        workbuddy_columns: columns,
        workbuddy_rows: rows,
    })
}

pub(super) fn restore(connection: &Connection, original: &Snapshot) -> Result<()> {
    if reread(connection, original)? != *original {
        let mut update = connection.prepare("UPDATE sessions SET model = ?1 WHERE id = ?2")?;
        for row in &original.workbuddy_rows {
            if row.len() != 2 || update.execute(rusqlite::params![&row[1], &row[0]])? != 1 {
                return Err("client_workbuddy_restore_mismatch".into());
            }
        }
        if reread(connection, original)? != *original {
            return Err("client_workbuddy_restore_mismatch".into());
        }
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::app::ai_provider_import as importer;
    use std::{collections::BTreeMap, env, ffi::OsString, fs, path::PathBuf};

    struct Fixture {
        root: PathBuf,
        options: crate::Options,
        previous: Vec<(&'static str, Option<OsString>)>,
    }

    impl Fixture {
        fn open(root: PathBuf) -> Self {
            fs::create_dir_all(&root).unwrap();
            let mut previous = Vec::new();
            for (key, path) in [
                ("HIMIND_AGENT_HOME", root.join("agent")),
                ("HIMIND_WORKBUDDY_MODELS_CONFIG", root.join("models.json")),
                ("HIMIND_CC_SWITCH_DATABASE", root.join("cc-switch.db")),
                ("USERPROFILE", root.join("native")),
                ("HOME", root.join("native")),
                ("LOCALAPPDATA", root.join("local")),
                ("APPDATA", root.join("roaming")),
                ("ProgramFiles", root.join("programs")),
            ] {
                previous.push((key, env::var_os(key)));
                env::set_var(key, path);
            }
            let mut options = crate::Options::from_env();
            options.state_path = root.join("state.json");
            Self {
                root,
                options,
                previous,
            }
        }

        fn new() -> Self {
            let fixture = Self::open(env::temp_dir().join(format!(
                "workbuddy-compensation-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            )));
            fs::write(fixture.models(), br#"{"models":[],"theme":"keep"}"#).unwrap();
            importer::save_import_bindings(&fixture.options, &Default::default()).unwrap();
            let connection = fixture.connection();
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .unwrap();
            connection.execute_batch("CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT, title TEXT, message BLOB, updated INTEGER); INSERT INTO sessions VALUES ('bare','himind-glm-5-2','old-title',X'0001',1),('namespaced','custom-local:himind-glm-5-2','other-title',X'0203',2),('personal','custom-local:personal','personal-title',X'0405',3);").unwrap();
            fixture
        }

        fn models(&self) -> PathBuf {
            self.root.join("models.json")
        }
        fn bindings(&self) -> PathBuf {
            importer::import_bindings_path(&self.options)
        }
        fn journal(&self) -> PathBuf {
            self.bindings().with_extension("transaction.json")
        }
        fn connection(&self) -> Connection {
            Connection::open(self.root.join("workbuddy.db")).unwrap()
        }
        fn model(&self, id: &str) -> String {
            self.connection()
                .query_row("SELECT model FROM sessions WHERE id=?1", [id], |row| {
                    row.get(0)
                })
                .unwrap()
        }
        fn credential() -> importer::AIClientCredential {
            importer::AIClientCredential {
                access: crate::api::ai::AIUserCredential {
                    status: "active".into(),
                    base_url: "http://127.0.0.1:48123".into(),
                    model: "glm-5.2".into(),
                    models: vec!["glm-5.2".into()],
                    protocol: "openai-chat".into(),
                    active_entitlement_id: String::new(),
                    active_personal_connection_id: String::new(),
                    created_at: String::new(),
                    updated_at: String::new(),
                    rotated_at: String::new(),
                    model_metadata: BTreeMap::new(),
                },
                api_key: "synthetic-workbuddy-compensation-secret".into(),
                model_metadata: BTreeMap::new(),
            }
        }
        fn import(&self) -> Result<importer::AIProviderImportResult> {
            let _override =
                importer::set_gateway_override("custom:workbuddy-fixture", Self::credential());
            importer::import(
                &self.options,
                "",
                &importer::AIProviderImportRequest {
                    target: "workbuddy".into(),
                    service: "custom:workbuddy-fixture".into(),
                    replace: true,
                },
            )
        }
        fn crash(&self, mode: &str, point: &str) {
            let status = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", "app::ai_provider_import::client_sqlite::workbuddy::tests::workbuddy_crash_process_helper", "--test-threads=1"])
                .env("HIMIND_WORKBUDDY_TRANSACTION_ROOT", &self.root)
                .env("HIMIND_WORKBUDDY_TRANSACTION_MODE", mode)
                .env("HIMIND_CONFIG_INTERRUPT", point)
                .stdout(std::process::Stdio::null()).status().unwrap();
            assert_eq!(status.code(), Some(86), "{mode}/{point}");
        }
        fn assert_original(&self) {
            let bindings = importer::load_import_bindings(&self.options).unwrap();
            assert!(!bindings.clients.contains_key("workbuddy"));
            assert_eq!(
                fs::read(self.models()).unwrap(),
                br#"{"models":[],"theme":"keep"}"#
            );
            assert_eq!(self.model("bare"), "himind-glm-5-2");
            assert_eq!(self.model("namespaced"), "custom-local:himind-glm-5-2");
            assert_eq!(self.model("personal"), "custom-local:personal");
            assert!(!self.journal().exists());
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            for (key, value) in &self.previous {
                if let Some(value) = value {
                    env::set_var(key, value);
                } else {
                    env::remove_var(key);
                }
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn workbuddy_crash_process_helper() {
        let Ok(root) = env::var("HIMIND_WORKBUDDY_TRANSACTION_ROOT") else {
            return;
        };
        let fixture = std::mem::ManuallyDrop::new(Fixture::open(root.into()));
        if env::var("HIMIND_WORKBUDDY_TRANSACTION_MODE").as_deref() == Ok("read") {
            importer::load_import_bindings(&fixture.options).unwrap();
        } else {
            fixture.import().unwrap();
        }
    }

    #[test]
    fn workbuddy_restart_compensates_sql_and_binding_boundaries() {
        for point in [
            "client_intent_saved",
            "client_file_written",
            "client_sqlite_intent_saved",
            "workbuddy_sqlite_committed",
            "client_binding_written",
            "client_before_commit",
        ] {
            let fixture = Fixture::new();
            fixture.crash("import", point);
            let journal = fs::read_to_string(fixture.journal()).unwrap();
            assert!(!journal.contains("synthetic-workbuddy-compensation-secret"));
            fixture.assert_original();
        }
    }

    #[test]
    fn workbuddy_recovery_preserves_wal_other_columns_and_new_rows() {
        let fixture = Fixture::new();
        fixture.crash("import", "workbuddy_sqlite_committed");
        let connection = fixture.connection();
        connection.execute_batch("UPDATE sessions SET title='external-title',message=X'101112',updated=99 WHERE id='bare'; UPDATE sessions SET title='new-personal' WHERE id='personal'; INSERT INTO sessions VALUES ('new-external','himind-glm-5-2','new-row',X'F0',44);").unwrap();
        fixture.assert_original();
        let changed: (String, Vec<u8>, i64) = connection
            .query_row(
                "SELECT title,message,updated FROM sessions WHERE id='bare'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(changed, ("external-title".into(), vec![16, 17, 18], 99));
        assert_eq!(fixture.model("new-external"), "himind-glm-5-2");
        assert_eq!(
            connection
                .query_row("SELECT title FROM sessions WHERE id='personal'", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
            "new-personal"
        );
    }

    #[test]
    fn workbuddy_external_model_delete_and_schema_changes_refuse_all_compensation() {
        for sql in ["UPDATE sessions SET model='external-model' WHERE id='bare'", "DELETE FROM sessions WHERE id='bare'", "ALTER TABLE sessions RENAME COLUMN model TO changed_model", "CREATE TRIGGER external_trigger AFTER UPDATE OF model ON sessions BEGIN UPDATE sessions SET title='changed-by-trigger' WHERE id=NEW.id; END"] {
            let fixture = Fixture::new();
            fixture.crash("import", "workbuddy_sqlite_committed");
            fixture.connection().execute_batch(sql).unwrap();
            let models = fs::read(fixture.models()).unwrap();
            let bindings = fs::read(fixture.bindings()).unwrap();
            assert!(importer::load_import_bindings(&fixture.options).is_err());
            assert_eq!(fs::read(fixture.models()).unwrap(), models);
            assert_eq!(fs::read(fixture.bindings()).unwrap(), bindings);
            assert!(fixture.journal().exists());
            if sql.contains("external-model") { assert_eq!(fixture.model("bare"), "external-model"); }
            if sql.starts_with("DELETE") { assert_eq!(fixture.connection().query_row("SELECT COUNT(*) FROM sessions WHERE id='bare'", [], |r| r.get::<_,i64>(0)).unwrap(),0); }
            if sql.starts_with("ALTER") { assert_eq!(fixture.connection().query_row("SELECT changed_model FROM sessions WHERE id='bare'", [], |r| r.get::<_,String>(0)).unwrap(),"glm-5.2"); }
        }
    }

    #[test]
    fn workbuddy_binding_replace_failure_restores_sql_without_replacing_session_rows() {
        use std::os::windows::fs::OpenOptionsExt;
        let fixture = Fixture::new();
        let _lease = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(fixture.bindings())
            .unwrap();
        assert!(fixture.import().is_err());
        fixture.assert_original();
        assert_eq!(
            fixture
                .connection()
                .query_row("SELECT message FROM sessions WHERE id='bare'", [], |row| {
                    row.get::<_, Vec<u8>>(0)
                })
                .unwrap(),
            vec![0, 1]
        );
    }

    #[test]
    fn workbuddy_recovery_can_crash_after_sql_commit_and_resume() {
        let fixture = Fixture::new();
        fixture.crash("import", "workbuddy_sqlite_committed");
        fixture.crash("read", "client_recovery_sqlite_restored");
        assert!(fixture.journal().exists());
        fixture.assert_original();
    }

    #[test]
    fn workbuddy_success_keeps_migrated_models_and_repeated_import_is_idempotent() {
        let fixture = Fixture::new();
        fixture.import().unwrap();
        assert_eq!(fixture.model("bare"), "glm-5.2");
        assert_eq!(fixture.model("namespaced"), "custom-local:glm-5.2");
        assert_eq!(fixture.model("personal"), "custom-local:personal");
        assert!(!fixture.journal().exists());
        assert_eq!(
            importer::load_import_bindings(&fixture.options)
                .unwrap()
                .clients["workbuddy"]
                .service,
            "custom:workbuddy-fixture"
        );
        fixture.import().unwrap();
        assert_eq!(fixture.model("bare"), "glm-5.2");
        assert_eq!(
            fixture
                .connection()
                .query_row("SELECT title FROM sessions WHERE id='bare'", [], |row| {
                    row.get::<_, String>(0)
                })
                .unwrap(),
            "old-title"
        );
    }

    #[test]
    fn workbuddy_directory_database_refuses_registration_and_preserves_originals() {
        let fixture = Fixture::new();
        let database = fixture.root.join("workbuddy.db");
        let saved = fixture.root.join("saved-sessions.db");
        fs::rename(&database, &saved).unwrap();
        fs::create_dir(&database).unwrap();
        let models = fs::read(fixture.models()).unwrap();
        let bindings = fs::read(fixture.bindings()).unwrap();
        let saved_bytes = fs::read(&saved).unwrap();
        assert!(fixture.import().is_err());
        assert_eq!(fs::read(fixture.models()).unwrap(), models);
        assert_eq!(fs::read(fixture.bindings()).unwrap(), bindings);
        assert_eq!(fs::read(&saved).unwrap(), saved_bytes);
        assert!(database.is_dir());
        assert!(!fixture.journal().exists());
        fs::remove_dir(&database).unwrap();
        fs::rename(&saved, &database).unwrap();
        fixture.assert_original();
    }

    #[test]
    fn workbuddy_exclusively_open_database_refuses_registration_without_data_loss() {
        use std::os::windows::fs::OpenOptionsExt;
        let fixture = Fixture::new();
        let database = fixture.root.join("workbuddy.db");
        let bytes = fs::read(&database).unwrap();
        let models = fs::read(fixture.models()).unwrap();
        let bindings = fs::read(fixture.bindings()).unwrap();
        let lease = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&database)
            .unwrap();
        assert!(fixture.import().is_err());
        assert_eq!(fs::read(fixture.models()).unwrap(), models);
        assert_eq!(fs::read(fixture.bindings()).unwrap(), bindings);
        assert!(!fixture.journal().exists());
        drop(lease);
        assert_eq!(fs::read(&database).unwrap(), bytes);
        fixture.assert_original();
    }

    #[test]
    fn workbuddy_absent_database_allows_registration_without_creating_an_empty_database() {
        let fixture = Fixture::new();
        let database = fixture.root.join("workbuddy.db");
        fs::remove_file(&database).unwrap();
        fixture.import().unwrap();
        assert!(!database.exists());
        assert!(!fixture.journal().exists());
        assert_eq!(
            importer::load_import_bindings(&fixture.options)
                .unwrap()
                .clients["workbuddy"]
                .service,
            "custom:workbuddy-fixture"
        );
    }

    #[test]
    fn workbuddy_check_constraint_refuses_recovery_before_any_client_file_is_restored() {
        let fixture = Fixture::new();
        fixture.connection().execute_batch("ALTER TABLE sessions ADD COLUMN guard INTEGER NOT NULL DEFAULT 100 CHECK(length(model)<=guard)").unwrap();
        fixture.crash("import", "workbuddy_sqlite_committed");
        fixture
            .connection()
            .execute_batch("UPDATE sessions SET guard=length(model) WHERE id='bare'")
            .unwrap();
        let models = fs::read(fixture.models()).unwrap();
        let bindings = fs::read(fixture.bindings()).unwrap();
        let journal = fs::read(fixture.journal()).unwrap();
        let state = || {
            fixture
                .connection()
                .query_row(
                    "SELECT model,guard,title,message,updated FROM sessions WHERE id='bare'",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Vec<u8>>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    },
                )
                .unwrap()
        };
        let expected = state();
        assert_eq!(expected.0, "glm-5.2");
        assert!("himind-glm-5-2".len() as i64 > expected.1);
        for _ in 0..2 {
            assert!(importer::load_import_bindings(&fixture.options).is_err());
            assert_eq!(fs::read(fixture.models()).unwrap(), models);
            assert_eq!(fs::read(fixture.bindings()).unwrap(), bindings);
            assert_eq!(fs::read(fixture.journal()).unwrap(), journal);
            assert_eq!(state(), expected);
        }
        // Once the external constraint permits restoration, the retained journal
        // remains recoverable; a failed preflight committed no SQL or file undo.
        fixture
            .connection()
            .execute_batch("UPDATE sessions SET guard=100 WHERE id='bare'")
            .unwrap();
        fixture.assert_original();
    }

    #[test]
    fn cc_switch_legacy_snapshot_encoding_remains_byte_compatible() {
        let legacy = r#"{"providers":{"columns":[{"name":"id","declared_type":"TEXT"},{"name":"app_type","declared_type":"TEXT"}],"rows":[]},"endpoints":{"columns":[{"name":"provider_id","declared_type":"TEXT"},{"name":"app_type","declared_type":"TEXT"}],"rows":[]}}"#;
        let snapshot: super::super::Snapshot = serde_json::from_str(legacy).unwrap();
        assert_eq!(serde_json::to_string(&snapshot).unwrap(), legacy);
        assert!(
            serde_json::from_str::<super::super::Snapshot>(&legacy.replacen(
                "\"providers\":",
                "\"future\":true,\"providers\":",
                1
            ))
            .is_err()
        );
    }
}
