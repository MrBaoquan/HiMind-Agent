use super::*;
use crate::session_service::runtime::control::SessionRuntimeReference;

fn ledger() -> LocalRunLedger {
    let root = std::env::temp_dir().join(format!(
        "himind-access-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    LocalRunLedger::new(root.join("ledger.sqlite3"))
}

fn reference(native: &str) -> SessionRuntimeReference {
    SessionRuntimeReference::new_managed(
        crate::runtime::PROVIDER_CODEX,
        native,
        Some("C:/synthetic workspace".into()),
        None,
    )
    .unwrap()
}

#[test]
fn old_and_default_bindings_stay_text_only_and_new_access_survives_reopen() {
    let ledger = ledger();
    let old = ledger.register_session_binding(&reference("old")).unwrap();
    assert_eq!(
        ledger.session_execution_access(&old.session_id).unwrap(),
        None
    );
    let tools = ledger
        .register_session_binding_with_access(&reference("tools"), Some("workspace_tools"))
        .unwrap();
    let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
    assert_eq!(
        reopened
            .session_execution_access(&tools.session_id)
            .unwrap()
            .as_deref(),
        Some("workspace_tools")
    );
    assert_eq!(
        reopened.session_execution_access(&old.session_id).unwrap(),
        None
    );
}

#[test]
fn aliases_and_history_attachment_cannot_widen_or_reset_access() {
    let ledger = ledger();
    let old = ledger.register_session_binding(&reference("old")).unwrap();
    assert!(ledger
        .register_session_binding_with_access(&reference("old"), Some("workspace_tools"))
        .is_err());
    assert_eq!(
        ledger.session_execution_access(&old.session_id).unwrap(),
        None
    );
    let tools = ledger
        .register_session_binding_with_access(&reference("tools"), Some("workspace_tools"))
        .unwrap();
    let mut alias = reference("tools");
    alias.history_session_id = Some("codex:tools".into());
    assert_eq!(
        ledger.register_session_binding(&alias).unwrap().session_id,
        tools.session_id
    );
    assert_eq!(
        ledger
            .session_execution_access(&tools.session_id)
            .unwrap()
            .as_deref(),
        Some("workspace_tools")
    );
    assert!(ledger
        .register_session_binding_with_access(&alias, Some("workspace_tools_unelevated"))
        .is_err());
}

#[test]
fn invalid_access_rolls_back_binding_and_other_providers_cannot_receive_codex_tools() {
    let ledger = ledger();
    for value in [
        "dangerFullAccess",
        "danger-full-access",
        "text_suggestions",
        "",
        " full_access",
    ] {
        assert!(ledger
            .register_session_binding_with_access(&reference("invalid-access"), Some(value))
            .is_err());
    }
    let other =
        SessionRuntimeReference::new_managed(crate::runtime::PROVIDER_BUILTIN, "dsh", None, None)
            .unwrap();
    assert!(ledger
        .register_session_binding_with_access(&other, Some("workspace_tools"))
        .is_err());
    assert_eq!(ledger.list_session_bindings(10, 0).unwrap().1, 0);
}

#[test]
fn explicit_native_access_survives_reopen_and_cannot_upgrade_or_reset_a_binding() {
    let ledger = ledger();
    let old = ledger
        .register_session_binding(&reference("legacy-text"))
        .unwrap();
    for mode in ["read_only", "workspace_write", "full_access"] {
        assert!(ledger
            .register_session_binding_with_access(&reference("legacy-text"), Some(mode))
            .is_err());
        let native = reference(&format!("native-{mode}"));
        let bound = ledger
            .register_session_binding_with_access(&native, Some(mode))
            .unwrap();
        for _ in 0..2 {
            let reopened = LocalRunLedger::new(ledger.path());
            assert_eq!(
                reopened
                    .session_execution_access(&bound.session_id)
                    .unwrap()
                    .as_deref(),
                Some(mode)
            );
            assert_eq!(
                reopened.session_execution_access(&old.session_id).unwrap(),
                None
            );
            assert_eq!(reopened.register_session_binding(&native).unwrap(), bound);
            for other in [
                "read_only",
                "workspace_write",
                "full_access",
                "workspace_tools",
            ] {
                if other != mode {
                    assert!(reopened
                        .register_session_binding_with_access(&native, Some(other))
                        .is_err());
                }
            }
        }
    }
}

#[test]
fn claude_native_access_is_immutable_and_legacy_bindings_do_not_upgrade() {
    assert_two_mode_native_access("personal.claude");
}

#[test]
fn opencode_native_access_is_immutable_and_legacy_bindings_do_not_upgrade() {
    assert_two_mode_native_access("acp.opencode");
}

#[test]
fn antigravity_access_is_explicit_full_access_and_survives_reopen() {
    let ledger = ledger();
    let native = |id| {
        SessionRuntimeReference::new_managed(
            "acp.antigravity",
            id,
            Some("C:/synthetic workspace".into()),
            None,
        )
        .unwrap()
    };
    let bound = ledger
        .register_session_binding_with_access(&native("agy-full"), Some("full_access"))
        .unwrap();
    let reopened = LocalRunLedger::new(ledger.path());
    assert_eq!(
        reopened
            .session_execution_access(&bound.session_id)
            .unwrap()
            .as_deref(),
        Some("full_access")
    );
    for mode in ["read_only", "workspace_write", "workspace_tools"] {
        assert!(reopened
            .register_session_binding_with_access(&native(mode), Some(mode))
            .is_err());
        assert!(reopened
            .register_session_binding_with_access(&bound, Some(mode))
            .is_err());
    }
}

fn assert_two_mode_native_access(provider: &str) {
    let ledger = ledger();
    let reference = |native: &str| {
        SessionRuntimeReference::new_managed(
            provider,
            native,
            Some("C:/synthetic workspace".into()),
            None,
        )
        .unwrap()
    };
    let old = ledger
        .register_session_binding(&reference("old-claude"))
        .unwrap();
    for mode in ["read_only", "full_access"] {
        assert!(ledger
            .register_session_binding_with_access(&old, Some(mode))
            .is_err());
        let session = reference(&format!("claude-{mode}"));
        let bound = ledger
            .register_session_binding_with_access(&session, Some(mode))
            .unwrap();
        let reopened = LocalRunLedger::new(ledger.path());
        assert_eq!(
            reopened
                .session_execution_access(&bound.session_id)
                .unwrap()
                .as_deref(),
            Some(mode)
        );
        assert_eq!(reopened.register_session_binding(&session).unwrap(), bound);
        let other = if mode == "read_only" {
            "full_access"
        } else {
            "read_only"
        };
        assert!(reopened
            .register_session_binding_with_access(&session, Some(other))
            .is_err());
        assert_eq!(
            reopened.session_execution_access(&old.session_id).unwrap(),
            None
        );
    }
    for invalid in [
        "workspace_write",
        "workspace_tools",
        "workspace_tools_unelevated",
        "text_suggestions",
    ] {
        let session = reference(&format!("claude-invalid-{invalid}"));
        assert!(ledger
            .register_session_binding_with_access(&session, Some(invalid))
            .is_err());
        assert!(ledger
            .get_session_binding(&session.session_id)
            .unwrap()
            .is_none());
    }
}

#[test]
fn dsh_native_modes_survive_reopen_without_upgrading_old_bindings_or_aliases() {
    let ledger = ledger();
    let reference = |native: &str| {
        SessionRuntimeReference::new_managed(
            "acp.deepseek-harness",
            native,
            Some("C:/synthetic workspace".into()),
            None,
        )
        .unwrap()
    };
    let old = ledger
        .register_session_binding(&reference("dsh-legacy"))
        .unwrap();
    for mode in ["read_only", "workspace_write", "full_access"] {
        assert!(ledger
            .register_session_binding_with_access(&old, Some(mode))
            .is_err());
        let native = reference(&format!("dsh-{mode}"));
        let bound = ledger
            .register_session_binding_with_access(&native, Some(mode))
            .unwrap();
        let reopened = LocalRunLedger::new(ledger.path());
        assert_eq!(
            reopened
                .session_execution_access(&bound.session_id)
                .unwrap()
                .as_deref(),
            Some(mode)
        );
        assert_eq!(reopened.register_session_binding(&native).unwrap(), bound);
        for other in ["read_only", "workspace_write", "full_access"] {
            if other != mode {
                assert!(reopened
                    .register_session_binding_with_access(&native, Some(other))
                    .is_err());
            }
        }
        assert_eq!(
            reopened.session_execution_access(&old.session_id).unwrap(),
            None
        );
    }
    for invalid in [
        "workspace_tools",
        "workspace_tools_unelevated",
        "selected_workspace_files",
        "danger-full-access",
    ] {
        let native = reference(&format!("dsh-invalid-{invalid}"));
        assert!(ledger
            .register_session_binding_with_access(&native, Some(invalid))
            .is_err());
        assert!(ledger
            .get_session_binding(&native.session_id)
            .unwrap()
            .is_none());
    }
}

fn old_access_database(
    ledger: &LocalRunLedger,
    corrupt: bool,
) -> (SessionRuntimeReference, SessionRuntimeReference) {
    std::fs::create_dir_all(ledger.path().parent().unwrap()).unwrap();
    let connection = Connection::open(ledger.path()).unwrap();
    connection.execute_batch(
        "CREATE TABLE managed_sessions(
            session_id TEXT PRIMARY KEY,runtime_provider TEXT NOT NULL,provider_session_id TEXT NOT NULL,
            history_session_id TEXT UNIQUE,workspace_ref TEXT NOT NULL DEFAULT '',project_id TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,updated_at TEXT NOT NULL,UNIQUE(runtime_provider,provider_session_id));
         CREATE TABLE managed_session_execution_access(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            execution_access TEXT NOT NULL CHECK(execution_access IN ('workspace_tools','workspace_tools_unelevated')));"
    ).unwrap();
    let text = reference("migration-text");
    let tools = reference("migration-tools");
    for item in [&text, &tools] {
        connection
            .execute(
                "INSERT INTO managed_sessions VALUES(?1,?2,?3,NULL,?4,'','before','before')",
                params![
                    item.session_id,
                    item.runtime_provider,
                    item.provider_session_id,
                    item.workspace_ref
                ],
            )
            .unwrap();
    }
    if corrupt {
        connection
            .pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO managed_session_execution_access VALUES(?1,?2)",
            params![
                tools.session_id,
                if corrupt {
                    "unknown_access"
                } else {
                    "workspace_tools"
                }
            ],
        )
        .unwrap();
    (text, tools)
}

#[test]
fn old_access_table_copy_upgrades_twice_without_regranting_or_losing_bindings() {
    let ledger = ledger();
    let (text, tools) = old_access_database(&ledger, false);
    let connection = Connection::open(ledger.path()).unwrap();
    channel_session_profiles::migrate(&connection).unwrap();
    connection.execute_batch(
        "CREATE INDEX access_policy_index ON managed_session_execution_access(execution_access);
         CREATE TRIGGER access_policy_guard BEFORE UPDATE ON managed_session_execution_access
         WHEN NEW.execution_access='full_access'
         BEGIN SELECT RAISE(ABORT,'TEST_ACCESS_POLICY'); END;",
    ).unwrap();
    let schema_objects = |connection: &Connection| {
        connection.prepare(
            "SELECT name,sql FROM sqlite_master WHERE tbl_name='managed_session_execution_access'
             AND sql IS NOT NULL AND type IN ('index','trigger') ORDER BY name",
        ).unwrap().query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .unwrap().collect::<Result<Vec<_>, _>>().unwrap()
    };
    let original_objects = schema_objects(&connection);
    assert_eq!(original_objects.len(), 4);
    drop(connection);
    for _ in 0..2 {
        let connection = Connection::open(ledger.path()).unwrap();
        initialize_schema(&connection).unwrap();
        assert_eq!(schema_objects(&connection), original_objects);
        assert!(connection.execute(
            "UPDATE managed_session_execution_access SET execution_access='full_access' WHERE session_id=?1",
            params![tools.session_id],
        ).unwrap_err().to_string().contains("TEST_ACCESS_POLICY"));
        assert_eq!(connection.query_row("SELECT execution_access FROM managed_session_execution_access WHERE session_id=?1",
            params![tools.session_id], |row| row.get::<_,String>(0)).unwrap(), "workspace_tools");
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM managed_session_execution_access WHERE session_id=?1",
                    params![text.session_id],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        let sql: String = connection
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name='managed_session_execution_access'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(sql.contains("'full_access'"));
    }
    let full = ledger
        .register_session_binding_with_access(&reference("migration-new-full"), Some("full_access"))
        .unwrap();
    assert_eq!(
        ledger
            .session_execution_access(&full.session_id)
            .unwrap()
            .as_deref(),
        Some("full_access")
    );
    assert_eq!(ledger.list_session_bindings(10, 0).unwrap().1, 3);
}

#[test]
fn invalid_old_access_row_fails_the_table_upgrade_without_destroying_its_evidence() {
    let ledger = ledger();
    let (_, tools) = old_access_database(&ledger, true);
    let connection = Connection::open(ledger.path()).unwrap();
    assert!(initialize_schema(&connection).is_err());
    assert_eq!(
        connection
            .query_row(
                "SELECT execution_access FROM managed_session_execution_access WHERE session_id=?1",
                params![tools.session_id],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "unknown_access"
    );
    let temporary: i64 = connection.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='managed_session_execution_access_upgrade'",
        [], |row| row.get(0)).unwrap();
    assert_eq!(
        temporary, 0,
        "failed table transaction must roll back its temporary table"
    );
}
