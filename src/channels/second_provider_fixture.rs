//! W03/A14 contract fixture. The loopback adapter executes no model and has no network.
#![cfg(test)]

use super::contracts::{
    inbound_request_id, AdmittedRequest, ChannelAction, ChannelCapabilities, ChannelInstance,
    ChannelRealm, ContentKind, ConversationKind, EndpointBinding, InboundEvent, PrincipalBinding,
    ProactiveSend, ProviderDefinition, ReceiptCapability, CHANNEL_PROTOCOL_VERSION,
};
use super::presentation::{render_reply, ReplyAction, ReplyBody, ReplyTextLimit, TextUnits};
use super::registry::ProviderRegistry;
use crate::session_service::runtime::control::SessionRuntimeReference;
use crate::store::local_runs::channel_bindings::TrustedChannelSessionOwnership;
use crate::store::local_runs::channel_records::{
    ChannelDeliveryIntent, ChannelDeliveryOutcome, ChannelDeliveryState, ChannelReceiverLease,
};
use crate::store::local_runs::channel_work_queue::ChannelInboxOutcome;
use crate::store::local_runs::LocalRunLedger;
use std::path::PathBuf;

const SECOND: &str = "fixture.loopback";
const SECOND_TEXT_LIMIT: u32 = 12;
const ACCOUNT: &str = "same-provider-local-account-id";
const SENDER: &str = "same-provider-local-sender-id";
const CONVERSATION: &str = "same-provider-local-chat-id";
const EVENT: &str = "same-provider-local-event-id";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "himind-second-channel-{}-{:032x}",
            std::process::id(),
            rand::random::<u128>(),
        ));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn ledger(&self) -> LocalRunLedger {
        LocalRunLedger::new(self.0.join("ledger.sqlite3"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for file in ["ledger.sqlite3", "ledger.sqlite3-wal", "ledger.sqlite3-shm"] {
            let _ = std::fs::remove_file(self.0.join(file));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

struct Scope {
    instance: ChannelInstance,
    principal: PrincipalBinding,
    endpoint: EndpointBinding,
    lease: ChannelReceiverLease,
}

fn configure(
    ledger: &LocalRunLedger,
    instance_id: &str,
    provider_id: &str,
    realm: ChannelRealm,
    delegated_user_id: Option<&str>,
) -> Scope {
    let instance = ChannelInstance {
        instance_id: instance_id.into(),
        installation_id: format!("{instance_id}-installation"),
        provider_id: provider_id.into(),
        external_account_id: ACCOUNT.into(),
        realm: realm.clone(),
        generation: 1,
        enabled: true,
        credential_handle: None,
    };
    assert!(ledger.register_channel_instance(&instance).unwrap());
    let principal = PrincipalBinding {
        binding_id: "bound-principal".into(),
        instance_id: instance_id.into(),
        external_sender_id: SENDER.into(),
        local_principal_id: format!("{instance_id}-owner"),
        delegated_user_id: delegated_user_id.map(str::to_owned),
        realm: realm.clone(),
        permitted_workspaces: Vec::new(),
        allowed_actions: vec![ChannelAction::Chat],
        revision: 1,
        expires_at: None,
        revoked: false,
    };
    ledger
        .put_channel_principal_binding(&principal, None)
        .unwrap();
    let reference =
        SessionRuntimeReference::new_managed("fixture.runtime", instance_id, None, None).unwrap();
    ledger.register_session_binding(&reference).unwrap();
    let endpoint = EndpointBinding {
        instance_id: instance_id.into(),
        external_conversation_id: CONVERSATION.into(),
        external_thread_id: None,
        external_sender_id: SENDER.into(),
        principal_binding_id: principal.binding_id.clone(),
        principal_binding_revision: principal.revision,
        revision: 1,
        realm,
        managed_session_id: reference.session_id,
        workspace_ref: None,
    };
    bind(ledger, &instance, &principal, &endpoint).unwrap();
    let lease = ledger
        .acquire_channel_receiver(instance_id, instance.generation, "fixture-worker", 100, 50)
        .unwrap();
    Scope {
        instance,
        principal,
        endpoint,
        lease,
    }
}

fn bind(
    ledger: &LocalRunLedger,
    instance: &ChannelInstance,
    principal: &PrincipalBinding,
    endpoint: &EndpointBinding,
) -> Result<(), Box<dyn std::error::Error>> {
    let proof = TrustedChannelSessionOwnership::from_verified_host_operation(
        instance,
        principal,
        endpoint,
        "fixture:owner-confirmed",
    )?;
    ledger.put_channel_endpoint_binding(endpoint, None, &proof)
}

fn provider(
    provider_id: &str,
    max_text_chars: u32,
    proactive_send: ProactiveSend,
) -> ProviderDefinition {
    ProviderDefinition {
        provider_id: provider_id.into(),
        adapter_version: "1.0.0".into(),
        protocol_version: CHANNEL_PROTOCOL_VERSION,
        capabilities: ChannelCapabilities {
            direct_messages: true,
            groups: false,
            topics: false,
            content_kinds: vec![ContentKind::Text],
            native_actions: false,
            editing: false,
            streaming: false,
            proactive_send,
            receipts: ReceiptCapability::Accepted,
            max_text_chars,
            max_attachment_bytes: 0,
        },
    }
}

fn registry() -> ProviderRegistry {
    let mut registry = ProviderRegistry::new();
    registry
        .register(provider("weixin", 32_000, ProactiveSend::RequiresContext))
        .unwrap();
    registry
        .register(provider(
            SECOND,
            SECOND_TEXT_LIMIT,
            ProactiveSend::Unsupported,
        ))
        .unwrap();
    registry
}

/// The adapter maps a test frame to the same inbound envelope all providers use.
struct LoopbackFrame<'a> {
    id: &'a str,
    text: &'a str,
}

impl LoopbackFrame<'_> {
    fn normalize(self, instance: &ChannelInstance) -> InboundEvent {
        InboundEvent {
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            instance_id: instance.instance_id.clone(),
            generation: instance.generation,
            external_event_id: self.id.into(),
            external_conversation_id: CONVERSATION.into(),
            external_thread_id: None,
            external_sender_id: SENDER.into(),
            conversation_kind: ConversationKind::Direct,
            text: self.text.into(),
            attachment_handles: Vec::new(),
        }
    }
}

#[derive(Default)]
struct LoopbackSink(Vec<ChannelDeliveryIntent>);

impl LoopbackSink {
    fn submit(&mut self, intent: &ChannelDeliveryIntent) -> ChannelDeliveryOutcome {
        assert!(intent.attachment_handles.is_empty());
        assert!(intent.sealed_context_handle.is_none());
        self.0.push(intent.clone());
        ChannelDeliveryOutcome::Accepted {
            receipt_id: Some("loopback-receipt".into()),
        }
    }
}

fn reply(registry: &ProviderRegistry, admission: &AdmittedRequest) -> ChannelDeliveryIntent {
    let provider = registry.get(&admission.provider_id).unwrap();
    let rendered = render_reply(
        provider,
        ReplyTextLimit {
            max_units: SECOND_TEXT_LIMIT as usize,
            units: TextUnits::Scalars,
        },
        ReplyBody::WithAction {
            text: "Completed",
            action: ReplyAction {
                id: "task-status",
                label: "View status",
            },
            text_fallback: "Reply status",
        },
    )
    .unwrap();
    assert_eq!(rendered.len(), 1);
    assert!(rendered[0].action.is_none());
    ChannelDeliveryIntent {
        delivery_id: format!("loopback-delivery-{}", admission.request_id),
        client_message_id: format!("loopback-client-{}", admission.request_id),
        source_event_id: admission.external_event_id.clone(),
        part_index: 0,
        instance_generation: admission.instance_generation,
        target: admission.reply_target.clone(),
        text: rendered[0].text.into(),
        attachment_handles: Vec::new(),
        sealed_context_handle: None,
    }
}

#[test]
fn second_provider_routes_through_durable_inbox_admission_and_outbox() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    let registry = registry();
    let personal = configure(
        &ledger,
        "personal-first",
        "weixin",
        ChannelRealm::Personal,
        None,
    );
    let realm = ChannelRealm::Organization {
        connection_id: "fixture-connection".into(),
    };
    let second = configure(
        &ledger,
        "work-second",
        SECOND,
        realm.clone(),
        Some("employee"),
    );

    // Both native namespaces deliberately reuse the same account, event, chat
    // and sender IDs. The host must still give each its own facts and endpoint.
    let first = LoopbackFrame {
        id: EVENT,
        text: "Test question",
    }
    .normalize(&personal.instance);
    let incoming = LoopbackFrame {
        id: EVENT,
        text: "Test input",
    }
    .normalize(&second.instance);
    let cursor = ledger
        .commit_channel_batch(
            &second.lease,
            None,
            "loopback-cursor-1",
            std::slice::from_ref(&incoming),
            101,
        )
        .unwrap()
        .cursor;
    let other_batch = ledger
        .commit_channel_batch(&personal.lease, None, "first-cursor-1", &[first], 101)
        .unwrap();
    let rerun = ledger
        .commit_channel_batch(
            &second.lease,
            Some(&cursor),
            "loopback-cursor-2",
            std::slice::from_ref(&incoming),
            102,
        )
        .unwrap();
    assert_eq!((rerun.inserted, rerun.replayed), (0, 1));
    assert_eq!(other_batch.inserted, 1);
    let mut conflict = incoming.clone();
    conflict.text = "Other body".into();
    assert!(ledger
        .commit_channel_batch(
            &second.lease,
            Some(&rerun.cursor),
            "loopback-cursor-3",
            &[conflict],
            103
        )
        .is_err());
    assert_eq!(
        ledger.channel_cursor(&second.instance.instance_id).unwrap(),
        Some(rerun.cursor)
    );

    drop(ledger);
    let ledger = fixture.ledger();
    let inbox = ledger
        .pending_channel_inbox(&second.lease, 104, None, 2)
        .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].record.event, incoming);
    let (new, admitted) = ledger
        .admit_channel_event(
            &registry,
            &second.instance.instance_id,
            EVENT,
            ChannelAction::Chat,
            105,
        )
        .unwrap();
    assert!(new);
    assert_eq!(admitted.request_id, inbox[0].record.request_id);
    assert_eq!(
        admitted.request_id,
        inbound_request_id(&second.instance.instance_id, EVENT).unwrap()
    );
    assert_eq!(admitted.realm, realm);
    assert_eq!(admitted.provider_id, SECOND);
    assert_eq!(
        admitted.managed_session_id,
        second.endpoint.managed_session_id
    );
    assert_eq!(admitted.delegated_user_id.as_deref(), Some("employee"));
    assert_eq!(
        ledger
            .admit_channel_event(
                &registry,
                &second.instance.instance_id,
                EVENT,
                ChannelAction::Chat,
                106
            )
            .unwrap(),
        (false, admitted.clone())
    );

    let (_, other) = ledger
        .admit_channel_event(
            &registry,
            &personal.instance.instance_id,
            EVENT,
            ChannelAction::Chat,
            106,
        )
        .unwrap();
    assert_ne!(other.request_id, admitted.request_id);
    assert_ne!(other.managed_session_id, admitted.managed_session_id);
    assert_eq!(other.realm, ChannelRealm::Personal);
    assert_eq!(other.delegated_user_id, None);

    // The neutral database outbox holds the reply until the source is completed.
    assert_eq!(
        ledger
            .revalidate_channel_admission(&admitted.request_id, 107)
            .unwrap(),
        admitted
    );
    let intent = reply(&registry, &admitted);
    assert_eq!(intent.text, "Reply status");
    assert!(ledger.reserve_channel_delivery(&intent).unwrap().0);
    assert!(!ledger.reserve_channel_delivery(&intent).unwrap().0);
    assert!(ledger
        .pending_channel_outbox(&second.lease, 107, 2)
        .unwrap()
        .is_empty());
    assert!(ledger
        .finish_channel_inbox(&second.lease, 108, EVENT, ChannelInboxOutcome::Completed)
        .unwrap());
    assert!(!ledger
        .finish_channel_inbox(&second.lease, 108, EVENT, ChannelInboxOutcome::Completed)
        .unwrap());
    assert!(ledger
        .pending_channel_inbox(&second.lease, 109, None, 2)
        .unwrap()
        .is_empty());
    assert_eq!(
        ledger
            .pending_channel_inbox(&personal.lease, 109, None, 2)
            .unwrap()
            .len(),
        1
    );
    assert!(ledger
        .pending_channel_outbox(&personal.lease, 109, 2)
        .unwrap()
        .is_empty());
    let outbox = ledger
        .pending_channel_outbox(&second.lease, 109, 2)
        .unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].intent, intent);
    assert!(ledger
        .begin_channel_delivery(&personal.lease, 110, &intent.delivery_id, 0)
        .is_err());
    let sending = ledger
        .begin_channel_delivery(&second.lease, 110, &intent.delivery_id, 0)
        .unwrap();
    let mut sink = LoopbackSink::default();
    let outcome = sink.submit(&sending.intent);
    let accepted = ledger
        .finish_channel_delivery(&intent.delivery_id, sending.attempts, &outcome, 105)
        .unwrap();
    assert_eq!(accepted.state, ChannelDeliveryState::Accepted);
    assert_eq!(sink.0, vec![intent.clone()]);
    assert!(ledger
        .pending_channel_outbox(&second.lease, 111, 2)
        .unwrap()
        .is_empty());

    drop(ledger);
    let ledger = fixture.ledger();
    let cursor = ledger.channel_cursor(&second.instance.instance_id).unwrap();
    let replay = ledger
        .commit_channel_batch(
            &second.lease,
            cursor.as_ref(),
            "loopback-cursor-4",
            &[incoming],
            112,
        )
        .unwrap();
    assert_eq!((replay.inserted, replay.replayed), (0, 1));
    assert!(ledger
        .pending_channel_inbox(&second.lease, 113, None, 2)
        .unwrap()
        .is_empty());
    assert!(ledger
        .pending_channel_outbox(&second.lease, 113, 2)
        .unwrap()
        .is_empty());
    assert_eq!(
        ledger.reserve_channel_delivery(&intent).unwrap(),
        (false, accepted)
    );
}

#[test]
fn second_provider_and_account_capabilities_fail_closed_before_admission() {
    let fixture = Fixture::new();
    let ledger = fixture.ledger();
    let registry = registry();
    let personal = configure(
        &ledger,
        "personal-first",
        "weixin",
        ChannelRealm::Personal,
        None,
    );
    let second = configure(
        &ledger,
        "work-second",
        SECOND,
        ChannelRealm::Organization {
            connection_id: "fixture-connection".into(),
        },
        Some("employee"),
    );
    let mut wrong_realm = personal.principal;
    wrong_realm.instance_id = second.instance.instance_id.clone();
    assert_eq!(
        ledger
            .put_channel_principal_binding(&wrong_realm, None)
            .unwrap_err()
            .to_string(),
        "CHANNEL_BINDING_REALM_MISMATCH"
    );
    let mut wrong_session = second.endpoint.clone();
    wrong_session.external_conversation_id = "another-work-chat".into();
    wrong_session.managed_session_id = personal.endpoint.managed_session_id;
    assert_eq!(
        bind(&ledger, &second.instance, &second.principal, &wrong_session)
            .unwrap_err()
            .to_string(),
        "CHANNEL_SESSION_ALREADY_BOUND_TO_OTHER_PRINCIPAL"
    );

    let mut group = LoopbackFrame {
        id: "group",
        text: "short",
    }
    .normalize(&second.instance);
    group.conversation_kind = ConversationKind::Group;
    let overlong = LoopbackFrame {
        id: "overlong",
        text: "0123456789012",
    }
    .normalize(&second.instance);
    let mut attachment = LoopbackFrame {
        id: "attachment",
        text: "short",
    }
    .normalize(&second.instance);
    attachment.attachment_handles = vec!["test-opaque-attachment".into()];
    let unauthorised_action = LoopbackFrame {
        id: "tools",
        text: "short",
    }
    .normalize(&second.instance);
    let mut unrelated_sender = LoopbackFrame {
        id: "unbound",
        text: "short",
    }
    .normalize(&second.instance);
    unrelated_sender.external_sender_id = "unbound-sender".into();
    ledger
        .commit_channel_batch(
            &second.lease,
            None,
            "loopback-cursor-1",
            &[
                group,
                overlong,
                attachment,
                unauthorised_action,
                unrelated_sender,
            ],
            101,
        )
        .unwrap();
    for (event_id, action, denial) in [
        ("group", ChannelAction::Chat, "CHANNEL_GROUP_UNSUPPORTED"),
        (
            "overlong",
            ChannelAction::Chat,
            "CHANNEL_TEXT_UNSUPPORTED_OR_TOO_LARGE",
        ),
        (
            "attachment",
            ChannelAction::Chat,
            "CHANNEL_ATTACHMENT_GRANT_REQUIRED",
        ),
        ("tools", ChannelAction::UseTools, "CHANNEL_ACTION_DENIED"),
        (
            "unbound",
            ChannelAction::Chat,
            "CHANNEL_ENDPOINT_BINDING_NOT_FOUND",
        ),
    ] {
        let error = ledger
            .admit_channel_event(
                &registry,
                &second.instance.instance_id,
                event_id,
                action,
                102,
            )
            .unwrap_err();
        assert_eq!(error.to_string(), denial);
        let request_id = inbound_request_id(&second.instance.instance_id, event_id).unwrap();
        assert!(ledger.channel_admission(&request_id).unwrap().is_none());
        assert!(ledger
            .finish_channel_inbox(&second.lease, 103, event_id, ChannelInboxOutcome::Ignored)
            .unwrap());
    }
    assert!(ledger
        .pending_channel_inbox(&second.lease, 104, None, 10)
        .unwrap()
        .is_empty());
    assert!(ledger
        .pending_channel_outbox(&second.lease, 104, 10)
        .unwrap()
        .is_empty());
}
