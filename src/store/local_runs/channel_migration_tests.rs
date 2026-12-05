use super::*;
use crate::agent_core_contracts::INTERACTION_ENVELOPE_SCHEMA_VERSION;
use crate::channels::contracts::{ChannelInstance, ChannelRealm};
use serde_json::json;

#[test]
fn schema_eight_upgrades_through_formal_entry_without_rewriting_v1_interactions() {
    let root = std::env::temp_dir().join(format!(
        "himind-channel-migration-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("ledger.sqlite3");
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE local_schema_migrations(version INTEGER PRIMARY KEY);
         INSERT INTO local_schema_migrations(version) VALUES(8);
         CREATE TABLE local_interactions(
            interaction_id TEXT PRIMARY KEY,correlation_id TEXT NOT NULL,
            idempotency_key TEXT NOT NULL UNIQUE,source TEXT NOT NULL,
            payload_json TEXT NOT NULL,created_at TEXT NOT NULL
         );",
        )
        .unwrap();
    let payload = serde_json::to_string(&json!({
        "schema_version": INTERACTION_ENVELOPE_SCHEMA_VERSION,
        "interaction_id":"legacy-channel-upgrade",
        "correlation_id":"legacy-correlation",
        "idempotency_key":"legacy-key",
        "source":"tauri", "transport":"local",
        "principal":{"local_principal_id":"local-user"},
        "agent_id":"legacy-agent", "created_at":"2026-11-20T12:00:00Z"
    }))
    .unwrap();
    connection
        .execute(
            "INSERT INTO local_interactions VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                "legacy-channel-upgrade",
                "legacy-correlation",
                "legacy-key",
                "tauri",
                payload,
                "2026-11-20T12:00:00Z"
            ],
        )
        .unwrap();
    drop(connection);

    // This is the same connection/initialization path used by all ledger APIs.
    let ledger = LocalRunLedger::new(&path);
    let existing = ledger
        .get_interaction("legacy-channel-upgrade")
        .unwrap()
        .unwrap();
    existing.validate().unwrap();
    assert_eq!(
        existing.source,
        crate::agent_core_contracts::InteractionSource::Tauri
    );
    let connection = ledger.connection().unwrap();
    let actual: String = connection
        .query_row(
            "SELECT payload_json FROM local_interactions WHERE interaction_id=?1",
            params!["legacy-channel-upgrade"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(actual, payload);
    let versions: Vec<i64> = connection
        .prepare("SELECT version FROM local_schema_migrations ORDER BY version")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(versions, vec![8, SCHEMA_VERSION]);
    assert_eq!(SCHEMA_VERSION, 22);
    let count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN
         ('channel_instances','channel_inbox','channel_cursors','channel_receiver_leases','channel_deliveries',
          'channel_principal_bindings','channel_endpoint_bindings','channel_admissions',
          'channel_skipped_events','channel_inbox_reply_contexts','channel_personal_workspace_grants',
          'channel_inbox_purpose','channel_personal_mission_requests','channel_personal_mission_query_receipts',
          'channel_personal_turn_refs','channel_personal_turn_stop_attempts','channel_personal_turn_replies',
          'channel_weixin_send_slots')",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 18);
    drop(connection);
    drop(ledger);
    let reopened = LocalRunLedger::new(path);
    assert_eq!(
        reopened
            .get_interaction("legacy-channel-upgrade")
            .unwrap()
            .unwrap(),
        existing
    );
}

#[test]
fn schema_nine_gets_skipped_events_and_preserves_installed_channel_facts() {
    let root = std::env::temp_dir().join(format!(
        "himind-channel-migration-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("ledger.sqlite3");
    let instance = ChannelInstance {
        instance_id: "migration-instance".into(),
        installation_id: "fixture-installation".into(),
        provider_id: "test.im".into(),
        external_account_id: "fixture-account".into(),
        realm: ChannelRealm::Personal,
        generation: 1,
        enabled: false,
        credential_handle: None,
    };
    let connection = Connection::open(&path).unwrap();
    initialize_schema(&connection).unwrap();
    connection
        .execute_batch(
            "DROP TABLE channel_skipped_events;
             DELETE FROM local_schema_migrations;
             INSERT INTO local_schema_migrations VALUES(9);",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO channel_instances(instance_id,provider_id,external_account_id,generation,record_json)
             VALUES(?1,?2,?3,1,?4)",
            params![instance.instance_id, instance.provider_id, instance.external_account_id,
                serde_json::to_string(&instance).unwrap()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO channel_cursors VALUES(?1,1,1,?2)",
            params![instance.instance_id, "chsec_fixture"],
        )
        .unwrap();
    drop(connection);

    let reopened = LocalRunLedger::new(path);
    assert_eq!(
        reopened.channel_instance(&instance.instance_id).unwrap(),
        Some(instance.clone())
    );
    let connection = reopened.connection().unwrap();
    let cursor: String = connection
        .query_row(
            "SELECT cursor_handle FROM channel_cursors WHERE instance_id=?1",
            params![instance.instance_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursor, "chsec_fixture");
    let facts: (i64, i64, i64, i64) = connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM channel_skipped_events),
                    (SELECT MIN(version) FROM local_schema_migrations),
                    (SELECT MAX(version) FROM local_schema_migrations),
                    (SELECT COUNT(*) FROM channel_weixin_provisioning)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(facts, (0, 9, SCHEMA_VERSION, 0));
}
