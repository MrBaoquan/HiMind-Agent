//! Exercise actual DPAPI broker handles through the durable ledger boundary.
use super::contracts::*;
use super::credentials::{ChannelSecretStore, SecretError, SecretPurpose};
use crate::store::local_runs::channel_records::{ChannelDeliveryIntent, ChannelDeliveryState};
use crate::store::local_runs::LocalRunLedger;
use std::path::PathBuf;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "himind-channel-broker-ledger-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn ledger(&self) -> LocalRunLedger {
        LocalRunLedger::new(self.0.join("ledger.sqlite3"))
    }

    fn secrets(&self) -> ChannelSecretStore {
        ChannelSecretStore::at(self.0.join("secrets.json"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn instance() -> ChannelInstance {
    ChannelInstance {
        instance_id: "personal-instance".into(),
        installation_id: "personal-install".into(),
        provider_id: "org.example.im".into(),
        external_account_id: "own-account".into(),
        realm: ChannelRealm::Personal,
        generation: 1,
        enabled: true,
        credential_handle: None,
    }
}

fn event() -> InboundEvent {
    InboundEvent {
        protocol_version: CHANNEL_PROTOCOL_VERSION,
        instance_id: "personal-instance".into(),
        generation: 1,
        external_event_id: "platform-event-1".into(),
        external_conversation_id: "own-chat".into(),
        external_thread_id: None,
        external_sender_id: "own-sender".into(),
        conversation_kind: ConversationKind::Direct,
        text: "hello".into(),
        attachment_handles: vec![],
    }
}

#[test]
fn broker_handles_survive_ledger_registration_cursor_delivery_and_reopen() {
    let fixture = Fixture::new();
    let secrets = fixture.secrets();
    let mut instance = instance();
    let account = secrets
        .put(
            &instance,
            &SecretPurpose::AccountToken,
            None,
            "private-account-token",
        )
        .unwrap();
    instance.credential_handle = Some(account.handle.clone());
    let ledger = fixture.ledger();
    assert!(ledger.register_channel_instance(&instance).unwrap());
    let lease = ledger
        .acquire_channel_receiver(&instance.instance_id, 1, "host-a", 100, 30)
        .unwrap();
    let cursor = secrets
        .put(
            &instance,
            &SecretPurpose::ReceiveCursor,
            None,
            "private-cursor",
        )
        .unwrap();
    let batch = ledger
        .commit_channel_batch(&lease, None, &cursor.handle, &[event()], 101)
        .unwrap();
    let purpose = SecretPurpose::SendContext {
        external_sender_id: "own-sender".into(),
    };
    let context = secrets
        .put(&instance, &purpose, None, "private-send-context")
        .unwrap();
    let intent = ChannelDeliveryIntent {
        delivery_id: "delivery-1".into(),
        client_message_id: "client-1".into(),
        source_event_id: "platform-event-1".into(),
        part_index: 0,
        instance_generation: 1,
        target: ReplyTarget {
            instance_id: instance.instance_id.clone(),
            external_conversation_id: "own-chat".into(),
            external_thread_id: None,
            external_recipient_id: "own-sender".into(),
        },
        text: "safe reply".into(),
        attachment_handles: vec![],
        sealed_context_handle: Some(context.handle.clone()),
    };
    assert!(ledger.reserve_channel_delivery(&intent).unwrap().0);
    drop(ledger);
    drop(secrets);

    let ledger = fixture.ledger();
    let secrets = fixture.secrets();
    let stored = ledger
        .channel_instance(&instance.instance_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored, instance);
    assert_eq!(
        ledger.channel_cursor(&instance.instance_id).unwrap(),
        Some(batch.cursor)
    );
    let delivery = ledger.channel_delivery("delivery-1").unwrap().unwrap();
    assert_eq!(delivery.state, ChannelDeliveryState::Pending);
    assert_eq!(delivery.intent, intent);
    for (purpose, handle, value) in [
        (
            SecretPurpose::AccountToken,
            account.handle,
            "private-account-token",
        ),
        (
            SecretPurpose::ReceiveCursor,
            cursor.handle,
            "private-cursor",
        ),
        (purpose, context.handle, "private-send-context"),
    ] {
        assert_eq!(
            secrets
                .resolve(&stored, &purpose, &handle)
                .unwrap()
                .expose_secret(),
            value
        );
    }
    let cursor_json =
        serde_json::to_string(&ledger.channel_cursor(&instance.instance_id).unwrap()).unwrap();
    let delivery_json = serde_json::to_string(&delivery).unwrap();
    assert!(!cursor_json.contains("private-cursor"));
    assert!(!delivery_json.contains("private-send-context"));
}

#[test]
fn failed_cursor_cas_keeps_committed_handle_resolvable_after_broker_head_advances() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    let secrets = fixture.secrets();
    let instance = instance();
    ledger.register_channel_instance(&instance).unwrap();
    let lease = ledger
        .acquire_channel_receiver(&instance.instance_id, 1, "host-a", 100, 30)
        .unwrap();
    let first = secrets
        .put(&instance, &SecretPurpose::ReceiveCursor, None, "cursor-1")
        .unwrap();
    let committed = ledger
        .commit_channel_batch(&lease, None, &first.handle, &[event()], 101)
        .unwrap();
    let second = secrets
        .put(
            &instance,
            &SecretPurpose::ReceiveCursor,
            Some(first.revision),
            "cursor-2",
        )
        .unwrap();
    // The second write is an unreferenced immutable value if the ledger CAS fails.
    assert!(ledger
        .commit_channel_batch(&lease, None, &second.handle, &[], 102)
        .is_err());
    let actual = ledger
        .channel_cursor(&instance.instance_id)
        .unwrap()
        .unwrap();
    assert_eq!(actual, committed.cursor);
    assert_eq!(
        secrets
            .resolve(
                &instance,
                &SecretPurpose::ReceiveCursor,
                &actual.cursor_handle
            )
            .unwrap()
            .expose_secret(),
        "cursor-1"
    );
    let mut other = instance.clone();
    other.instance_id = "other-instance".into();
    assert!(matches!(
        secrets.resolve(&other, &SecretPurpose::ReceiveCursor, &actual.cursor_handle),
        Err(SecretError::HandleUnavailable)
    ));
    assert_eq!(secrets.revoke_instance(&other).unwrap(), 0);
    assert_eq!(secrets.revoke_instance(&instance).unwrap(), 2);
    assert!(matches!(
        secrets.resolve(
            &instance,
            &SecretPurpose::ReceiveCursor,
            &actual.cursor_handle
        ),
        Err(SecretError::HandleRevoked)
    ));
}
