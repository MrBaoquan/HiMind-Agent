use super::session_executor::*;
use super::*;
use crate::session_service::runtime::control::SessionRuntimeReference;

struct Fixture(LocalRunLedger);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "himind-executor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Self(LocalRunLedger::new(root.join("ledger.sqlite3")))
    }

    fn binding(&self) -> SessionExecutorBinding {
        SessionExecutorBinding {
            schema_version: BindingSchema::V1,
            instance: ExecutorInstance {
                provider_id: "acp.opencode".into(),
                instance_id: "opencode-explicit".into(),
                execution_type: ExecutionType::Acp,
                configuration_source: "explicit_profile".into(),
                configuration_sha256: "a".repeat(64),
                // Ledger reads intentionally do not require the old executable
                // to remain installed. Adapters validate actual files at launch.
                executable: self.0.path().parent().unwrap().join("absent 目录.exe"),
                executable_sha256: "b".repeat(64),
                executable_hash_scope: ExecutableHashScope::LauncherFileOnly,
            },
            version: ExecutorVersion {
                configured: Some("user-entered-version".into()),
                reported_name: Some("OpenCode".into()),
                reported_version: Some("observed-version".into()),
                source: Some(VersionSource::AcpInitialize),
            },
            observed_at: "2026-11-25T11:45:00Z".into(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let root = self.0.path().parent().unwrap();
        if root.exists() {
            fs::remove_dir_all(root).unwrap();
        }
    }
}

fn reference(native: &str) -> SessionRuntimeReference {
    SessionRuntimeReference::new_managed(
        "acp.opencode",
        native,
        Some("C:/synthetic workspace".into()),
        None,
    )
    .unwrap()
}

#[test]
fn opencode_migration_retains_previous_identity_and_rejects_unknown_delivery() {
    let fixture = Fixture::new();
    let ledger = &fixture.0;
    let mut previous = fixture.binding();
    previous.version.reported_version = Some("2.2.7".into());
    let mut replacement = previous.clone();
    replacement.instance.executable = previous
        .instance
        .executable
        .with_file_name("replacement.exe");
    replacement.instance.executable_sha256 = "c".repeat(64);
    replacement.version.reported_version = Some("2.4.4".into());

    let blocked = reference("migration-unknown");
    ledger
        .register_session_binding_with_executor(&blocked, Some("read_only"), Some(&previous))
        .unwrap();
    let request = "migration-unknown-send";
    let intent = serde_json::json!({"session_id":blocked.session_id});
    ledger
        .reserve_session_request(request, "send", &"a".repeat(64), &intent)
        .unwrap();
    ledger
        .update_session_request(request, "prepared", "indeterminate", &intent)
        .unwrap();
    assert_eq!(
        ledger
            .migrate_opencode_executor(&blocked, &previous, &replacement, Some("read_only"))
            .unwrap_err()
            .to_string(),
        "SESSION_DELIVERY_RECONCILE_REQUIRED"
    );
    assert_eq!(
        ledger
            .session_executor_binding(&blocked.session_id)
            .unwrap(),
        Some(previous.clone())
    );
    assert_eq!(
        ledger.session_request(request).unwrap().unwrap().state,
        "indeterminate"
    );

    let resumed = reference("migration-resumed");
    ledger
        .register_session_binding_with_executor(&resumed, Some("read_only"), Some(&previous))
        .unwrap();
    assert!(ledger
        .migrate_opencode_executor(&resumed, &previous, &replacement, Some("full_access"))
        .is_err());
    ledger
        .migrate_opencode_executor(&resumed, &previous, &replacement, Some("read_only"))
        .unwrap();
    assert!(ledger
        .migrate_opencode_executor(&resumed, &previous, &replacement, Some("read_only"))
        .is_err());

    let reopened = LocalRunLedger::new(ledger.path());
    assert_eq!(
        reopened
            .session_executor_binding(&resumed.session_id)
            .unwrap(),
        Some(replacement.clone())
    );
    assert_eq!(
        reopened
            .session_execution_access(&resumed.session_id)
            .unwrap()
            .as_deref(),
        Some("read_only")
    );
    let events = reopened
        .list_session_events(&resumed.session_id, 0, 30)
        .unwrap()
        .0;
    let migrations: Vec<_> = events
        .iter()
        .filter(|row| row.event.event_type == "host.executor.migrated")
        .collect();
    assert_eq!(migrations.len(), 1);
    let migration = &migrations[0].event;
    assert_eq!(migration.provider_session_id, resumed.provider_session_id);
    assert_eq!(
        migration.payload["previous"],
        serde_json::to_value(previous).unwrap()
    );
    assert_eq!(
        migration.payload["current"],
        serde_json::to_value(replacement).unwrap()
    );
}

#[test]
fn codex_next_turn_access_leaves_creation_and_previous_requests_intact() {
    let fixture = Fixture::new();
    let ledger = &fixture.0;
    let codex = crate::runtime::PROVIDER_CODEX;
    let mut binding = fixture.binding();
    binding.instance.provider_id = codex.into();
    binding.instance.instance_id = codex.into();
    binding.instance.execution_type = ExecutionType::AppServer;
    binding.version.reported_name = None;
    binding.version.reported_version = None;
    binding.version.source = None;
    let session = SessionRuntimeReference::new_managed(
        codex,
        "access-change-native",
        Some("C:/synthetic workspace".into()),
        None,
    )
    .unwrap();
    let id = &session.session_id;
    ledger
        .register_session_binding_with_executor(&session, Some("read_only"), Some(&binding))
        .unwrap();
    ledger
        .record_managed_turn_access(id, "original-turn-request", "read_only")
        .unwrap();
    ledger
        .update_codex_native_access(id, "full_access")
        .unwrap();
    ledger
        .record_managed_turn_access(id, "new-turn-request", "full_access")
        .unwrap();
    assert!(ledger
        .record_managed_turn_access(id, "original-turn-request", "full_access")
        .is_err());

    let reopened = LocalRunLedger::new(ledger.path());
    assert_eq!(
        reopened.session_execution_access(id).unwrap().as_deref(),
        Some("full_access")
    );
    let original: String = reopened
        .connection()
        .unwrap()
        .query_row(
            "SELECT execution_access FROM managed_session_execution_access WHERE session_id=?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(original, "read_only");
    reopened
        .pause_managed_session_inbox(id, "outcome_unknown")
        .unwrap();
    assert!(reopened
        .update_codex_native_access(id, "workspace_write")
        .is_err());
    assert_eq!(
        reopened.session_execution_access(id).unwrap().as_deref(),
        Some("full_access")
    );
}

#[test]
fn executor_and_access_commit_together_and_first_observation_survives_reopen() {
    let fixture = Fixture::new();
    let binding = fixture.binding();
    let reference = reference("native-created");
    fixture
        .0
        .register_session_binding_with_executor(&reference, Some("full_access"), Some(&binding))
        .unwrap();
    let mut later = binding.clone();
    later.observed_at = "2026-11-25T12:45:00Z".into();
    for _ in 0..2 {
        let ledger = LocalRunLedger::new(fixture.0.path());
        assert_eq!(
            ledger
                .verify_session_executor(&reference.session_id, &later)
                .unwrap(),
            binding
        );
        assert_eq!(
            ledger
                .register_session_binding_with_executor(
                    &reference,
                    Some("full_access"),
                    Some(&later)
                )
                .unwrap(),
            reference
        );
        assert_eq!(
            ledger
                .session_execution_access(&reference.session_id)
                .unwrap()
                .as_deref(),
            Some("full_access")
        );
        assert_eq!(
            ledger
                .session_executor_binding(&reference.session_id)
                .unwrap(),
            Some(binding.clone())
        );
    }
}

#[test]
fn legacy_and_history_aliases_remain_unbound_without_implicit_repair_or_upgrade() {
    let fixture = Fixture::new();
    let binding = fixture.binding();
    let original = reference("legacy");
    fixture.0.register_session_binding(&original).unwrap();
    let mut alias = reference("legacy");
    alias.history_session_id = Some("opencode:legacy".into());
    let attached = fixture.0.register_session_binding(&alias).unwrap();
    assert_eq!(attached.session_id, original.session_id);
    for access in [None, Some("full_access")] {
        assert_eq!(
            fixture
                .0
                .register_session_binding_with_executor(&alias, access, Some(&binding))
                .unwrap_err()
                .to_string(),
            "SESSION_EXECUTOR_UNBOUND"
        );
    }
    assert_eq!(
        fixture
            .0
            .verify_session_executor(&original.session_id, &binding)
            .unwrap_err()
            .to_string(),
        "SESSION_EXECUTOR_UNBOUND"
    );
    assert_eq!(
        fixture.0.get_session_binding(&original.session_id).unwrap(),
        Some(attached)
    );
    assert_eq!(
        fixture
            .0
            .session_executor_binding(&original.session_id)
            .unwrap(),
        None
    );
    assert_eq!(
        fixture
            .0
            .session_execution_access(&original.session_id)
            .unwrap(),
        None
    );
}

#[test]
fn changed_configuration_launcher_or_reported_peer_cannot_rebind_a_native_alias() {
    let fixture = Fixture::new();
    let binding = fixture.binding();
    let original = reference("bound");
    fixture
        .0
        .register_session_binding_with_executor(&original, Some("full_access"), Some(&binding))
        .unwrap();
    let mut alias = reference("bound");
    alias.history_session_id = Some("opencode:bound".into());
    alias.workspace_ref = Some("C:/must not be persisted".into());
    let mut variants = Vec::new();
    let mut changed = binding.clone();
    changed.instance.instance_id = "another-instance".into();
    variants.push(changed);
    let mut changed = binding.clone();
    changed.instance.configuration_source = "another-profile".into();
    variants.push(changed);
    let mut changed = binding.clone();
    changed.instance.configuration_sha256 = "c".repeat(64);
    variants.push(changed);
    let mut changed = binding.clone();
    changed.instance.executable.set_file_name("replacement.exe");
    variants.push(changed);
    let mut changed = binding.clone();
    changed.instance.executable_sha256 = "d".repeat(64);
    variants.push(changed);
    let mut changed = binding.clone();
    changed.version.reported_name = Some("different-peer".into());
    variants.push(changed);
    let mut changed = binding.clone();
    changed.version.reported_version = Some("different-version".into());
    variants.push(changed);
    let mut changed = binding.clone();
    changed.version = ExecutorVersion {
        configured: None,
        reported_name: None,
        reported_version: None,
        source: None,
    };
    variants.push(changed);
    for changed in variants {
        assert_eq!(
            fixture
                .0
                .register_session_binding_with_executor(&alias, Some("full_access"), Some(&changed))
                .unwrap_err()
                .to_string(),
            "SESSION_EXECUTOR_BINDING_CONFLICT"
        );
        assert_eq!(
            fixture
                .0
                .verify_session_executor(&original.session_id, &changed)
                .unwrap_err()
                .to_string(),
            "SESSION_EXECUTOR_BINDING_CONFLICT"
        );
        assert_eq!(
            fixture.0.get_session_binding(&original.session_id).unwrap(),
            Some(original.clone())
        );
        assert_eq!(
            fixture
                .0
                .session_executor_binding(&original.session_id)
                .unwrap(),
            Some(binding.clone())
        );
    }
    let attached = fixture.0.register_session_binding(&alias).unwrap();
    assert_eq!(attached.session_id, original.session_id);
    assert_eq!(
        fixture
            .0
            .session_executor_binding(&original.session_id)
            .unwrap(),
        Some(binding)
    );
}

#[test]
fn invalid_identity_or_permission_never_leaves_a_partial_native_binding() {
    let fixture = Fixture::new();
    let binding = fixture.binding();
    let original = reference("invalid");
    let mut values = Vec::new();
    let mut changed = binding.clone();
    changed.instance.provider_id = "personal.claude".into();
    values.push(changed);
    let mut changed = binding.clone();
    changed.instance.instance_id = " bad ".into();
    values.push(changed);
    let mut changed = binding.clone();
    changed.instance.executable = PathBuf::from("relative.exe");
    values.push(changed);
    let mut changed = binding.clone();
    changed.instance.executable = changed
        .instance
        .executable
        .parent()
        .unwrap()
        .join("..")
        .join("other.exe");
    values.push(changed);
    let mut changed = binding.clone();
    changed.instance.executable_sha256 = "B".repeat(64);
    values.push(changed);
    let mut changed = binding.clone();
    changed.instance.configuration_sha256 = "short".into();
    values.push(changed);
    let mut changed = binding.clone();
    changed.observed_at = "yesterday".into();
    values.push(changed);
    let mut changed = binding.clone();
    changed.version.source = None;
    values.push(changed);
    let mut changed = binding.clone();
    changed.version.source = Some(VersionSource::CliVersion);
    values.push(changed);
    let mut changed = binding.clone();
    changed.version.reported_version = Some("control\ncharacter".into());
    values.push(changed);
    for changed in values {
        assert_eq!(
            fixture
                .0
                .register_session_binding_with_executor(
                    &original,
                    Some("full_access"),
                    Some(&changed)
                )
                .unwrap_err()
                .to_string(),
            "SESSION_EXECUTOR_BINDING_INVALID"
        );
    }
    assert!(fixture
        .0
        .register_session_binding_with_executor(&original, Some("workspace_write"), Some(&binding))
        .is_err());
    assert_eq!(fixture.0.list_session_bindings(10, 0).unwrap().1, 0);
    assert_eq!(
        fixture
            .0
            .session_executor_binding(&original.session_id)
            .unwrap(),
        None
    );
    assert_eq!(
        fixture
            .0
            .session_execution_access(&original.session_id)
            .unwrap(),
        None
    );
}

#[test]
fn late_executor_insert_failure_rolls_back_parent_and_permission_in_one_transaction() {
    let fixture = Fixture::new();
    let connection = fixture.0.connection().unwrap();
    connection.execute_batch("CREATE TRIGGER reject_executor BEFORE INSERT ON managed_session_executors BEGIN SELECT RAISE(ABORT,'synthetic storage failure'); END;").unwrap();
    let binding = fixture.binding();
    let original = reference("late-failure");
    assert!(fixture
        .0
        .register_session_binding_with_executor(&original, Some("full_access"), Some(&binding))
        .unwrap_err()
        .to_string()
        .contains("synthetic storage failure"));
    assert_eq!(
        fixture.0.get_session_binding(&original.session_id).unwrap(),
        None
    );
    assert_eq!(
        fixture
            .0
            .session_execution_access(&original.session_id)
            .unwrap(),
        None
    );
    assert_eq!(
        fixture
            .0
            .session_executor_binding(&original.session_id)
            .unwrap(),
        None
    );
    connection
        .execute_batch("DROP TRIGGER reject_executor;")
        .unwrap();
    fixture
        .0
        .register_session_binding_with_executor(&original, Some("full_access"), Some(&binding))
        .unwrap();
}

#[test]
fn stored_corruption_is_rejected_without_returning_or_repairing_opaque_json() {
    let fixture = Fixture::new();
    let binding = fixture.binding();
    let original = reference("corrupt");
    fixture
        .0
        .register_session_binding_with_executor(&original, None, Some(&binding))
        .unwrap();
    let valid = serde_json::to_value(&binding).unwrap();
    let mut values = vec!["{broken".into()];
    let mut changed = valid.clone();
    changed["unrecognized"] = serde_json::json!(true);
    values.push(changed.to_string());
    let mut changed = valid.clone();
    changed["instance"]["arguments"] = serde_json::json!(["must-not-persist"]);
    values.push(changed.to_string());
    let mut changed = valid.clone();
    changed["schema_version"] = serde_json::json!("session_executor.v999");
    values.push(changed.to_string());
    let mut changed = valid.clone();
    changed["instance"]["provider_id"] = serde_json::json!("personal.claude");
    values.push(changed.to_string());
    let mut changed = valid;
    changed["instance"]["executable_hash_scope"] = serde_json::json!("all_dependencies");
    values.push(changed.to_string());
    let connection = fixture.0.connection().unwrap();
    for value in values {
        connection
            .execute(
                "UPDATE managed_session_executors SET binding_json=?2 WHERE session_id=?1",
                params![original.session_id, value],
            )
            .unwrap();
        assert_eq!(
            fixture
                .0
                .session_executor_binding(&original.session_id)
                .unwrap_err()
                .to_string(),
            "SESSION_EXECUTOR_BINDING_INVALID"
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT binding_json FROM managed_session_executors WHERE session_id=?1",
                    params![original.session_id],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            value
        );
        assert_eq!(
            fixture.0.get_session_binding(&original.session_id).unwrap(),
            Some(original.clone())
        );
    }
}

#[test]
fn schema_eight_additive_upgrade_preserves_legacy_events_and_never_backfills_identity() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.0.path().parent().unwrap()).unwrap();
    let connection = Connection::open(fixture.0.path()).unwrap();
    // Seed the actual pre-executor schema, including its original v8 marker.
    connection
        .execute_batch(
            "PRAGMA foreign_keys=ON;
         CREATE TABLE local_schema_migrations(version INTEGER PRIMARY KEY);
         INSERT INTO local_schema_migrations VALUES(8);
         CREATE TABLE managed_sessions(
            session_id TEXT PRIMARY KEY,runtime_provider TEXT NOT NULL,
            provider_session_id TEXT NOT NULL,history_session_id TEXT UNIQUE,
            workspace_ref TEXT NOT NULL DEFAULT '',project_id TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,updated_at TEXT NOT NULL,
            UNIQUE(runtime_provider,provider_session_id));
         CREATE TABLE managed_session_execution_access(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            execution_access TEXT NOT NULL);
         CREATE TABLE managed_session_events(
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            sequence INTEGER NOT NULL,provider_event_id TEXT NOT NULL,
            observed_at TEXT NOT NULL,payload_json TEXT NOT NULL,
            PRIMARY KEY(session_id,sequence),UNIQUE(session_id,provider_event_id));",
        )
        .unwrap();
    let legacy = reference("schema-eight");
    connection.execute("INSERT INTO managed_sessions VALUES(?1,?2,?3,NULL,?4,'','created-original','updated-original')",params![legacy.session_id,legacy.runtime_provider,legacy.provider_session_id,legacy.workspace_ref]).unwrap();
    connection
        .execute(
            "INSERT INTO managed_session_execution_access VALUES(?1,'read_only')",
            params![legacy.session_id],
        )
        .unwrap();
    let event = "{\"original\":\"retained-byte-for-byte\"}";
    connection
        .execute(
            "INSERT INTO managed_session_events VALUES(?1,17,'native-original','time-original',?2)",
            params![legacy.session_id, event],
        )
        .unwrap();
    for _ in 0..2 {
        initialize_schema(&connection).unwrap();
        let reopened = LocalRunLedger::new(fixture.0.path());
        assert_eq!(
            reopened.get_session_binding(&legacy.session_id).unwrap(),
            Some(legacy.clone())
        );
        assert_eq!(
            reopened
                .session_executor_binding(&legacy.session_id)
                .unwrap(),
            None
        );
        assert_eq!(
            reopened
                .session_execution_access(&legacy.session_id)
                .unwrap()
                .as_deref(),
            Some("read_only")
        );
        assert_eq!(connection.query_row("SELECT sequence,provider_event_id,observed_at,payload_json FROM managed_session_events WHERE session_id=?1",params![legacy.session_id],|row| Ok((row.get::<_,i64>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?))).unwrap(),(17,"native-original".into(),"time-original".into(),event.into()));
        assert_eq!(
            connection
                .query_row(
                    "SELECT updated_at FROM managed_sessions WHERE session_id=?1",
                    params![legacy.session_id],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "updated-original"
        );
    }
    let versions: Vec<i64> = connection
        .prepare("SELECT version FROM local_schema_migrations ORDER BY version")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(versions, vec![8, SCHEMA_VERSION]);
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM managed_session_executors",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[test]
fn concurrent_conflicting_creators_cannot_split_executor_from_native_session() {
    let fixture = Fixture::new();
    let first = fixture.binding();
    let mut second = first.clone();
    second.instance.instance_id = "competing-instance".into();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let handles: Vec<_> = [first.clone(), second.clone()]
        .into_iter()
        .map(|binding| {
            let barrier = barrier.clone();
            let path = fixture.0.path().to_path_buf();
            std::thread::spawn(move || {
                let ledger = LocalRunLedger::new(path);
                let reference = reference("raced-native");
                barrier.wait();
                ledger
                    .register_session_binding_with_executor(
                        &reference,
                        Some("full_access"),
                        Some(&binding),
                    )
                    .map(|reference| reference.session_id)
                    .map_err(|error| error.to_string())
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .next()
            .unwrap(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    let id = results.into_iter().find_map(Result::ok).unwrap();
    let stored = fixture.0.session_executor_binding(&id).unwrap().unwrap();
    assert!(stored == first || stored == second);
    assert_eq!(fixture.0.list_session_bindings(10, 0).unwrap().1, 1);
    assert_eq!(
        fixture.0.session_execution_access(&id).unwrap().as_deref(),
        Some("full_access")
    );
}

#[test]
fn executor_rows_follow_existing_managed_session_foreign_key_ownership() {
    let fixture = Fixture::new();
    let binding = fixture.binding();
    let original = reference("cascade");
    fixture
        .0
        .register_session_binding_with_executor(&original, Some("read_only"), Some(&binding))
        .unwrap();
    let connection = fixture.0.connection().unwrap();
    connection
        .execute(
            "DELETE FROM managed_sessions WHERE session_id=?1",
            params![original.session_id],
        )
        .unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM managed_session_executors",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        fixture
            .0
            .session_execution_access(&original.session_id)
            .unwrap(),
        None
    );
}
