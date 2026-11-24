//! Construct the frozen outbox parts for a personal Weixin chat reply.

use sha2::{Digest, Sha256};

use super::contracts::{
    inbound_request_id, require_identifier, AdmittedRequest, ChannelAction, ChannelRealm,
    ConversationKind, ProviderDefinition, ReplyTarget, CHANNEL_PROTOCOL_VERSION,
};
use super::presentation::{render_reply, ReplyBody, ReplyTextLimit, TextUnits};
use super::providers::weixin::WEIXIN_TEXT_LIMIT;
use crate::store::local_runs::channel_records::{ChannelDeliveryIntent, ChannelInboxRecord};

const SCOPE_MISMATCH: &str = "WEIXIN_REPLY_SCOPE_MISMATCH";
const CONTEXT_UNAVAILABLE: &str = "WEIXIN_REPLY_CONTEXT_UNAVAILABLE";
const PAYLOAD_UNSUPPORTED: &str = "WEIXIN_REPLY_PAYLOAD_UNSUPPORTED";

/// The host supplies a revalidated admission, its original inbox record, the
/// broker handle persisted for that event, and the durable assistant reply.
/// Delivery resolves the handle again in the exact instance and sender scope.
pub(crate) fn freeze_direct_reply(
    provider: &ProviderDefinition,
    admission: &AdmittedRequest,
    inbox: &ChannelInboxRecord,
    sealed_context_handle: &str,
    text: &str,
) -> Result<Vec<ChannelDeliveryIntent>, &'static str> {
    let event = &inbox.event;
    let target = &admission.reply_target;
    let request_id = inbound_request_id(&event.instance_id, &event.external_event_id)
        .map_err(|_| SCOPE_MISMATCH)?;
    if admission.protocol_version != CHANNEL_PROTOCOL_VERSION
        || event.protocol_version != CHANNEL_PROTOCOL_VERSION
        || admission.provider_id != "weixin"
        || provider.provider_id != admission.provider_id
        || admission.realm != ChannelRealm::Personal
        || admission.action != ChannelAction::Chat
        || admission.workspace_ref.is_some()
        || admission.delegated_user_id.is_some()
        || inbox.request_id != request_id
        || admission.request_id != request_id
        || admission.instance_id != event.instance_id
        || target.instance_id != event.instance_id
        || admission.instance_generation == 0
        || admission.instance_generation != event.generation
        || admission.external_event_id != event.external_event_id
        || event.conversation_kind != ConversationKind::Direct
        || target.external_conversation_id != event.external_conversation_id
        || target.external_recipient_id != event.external_sender_id
        || target.external_thread_id.is_some()
        || event.external_thread_id.is_some()
        || require_identifier("CONVERSATION_ID", &target.external_conversation_id).is_err()
        || require_identifier("RECIPIENT_ID", &target.external_recipient_id).is_err()
        || !event.attachment_handles.is_empty()
        || event.text.trim().is_empty()
        || event.text.encode_utf16().count() > 32_000
    {
        return Err(SCOPE_MISMATCH);
    }
    // Match the broker's opaque handle format. The send path checks its owner,
    // purpose and availability against the broker immediately before use.
    if inbox.reply_context_handle.as_deref() != Some(sealed_context_handle)
        || !sealed_context_handle
            .strip_prefix("imsec-")
            .is_some_and(|suffix| {
                suffix.len() == 64
                    && suffix
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            })
    {
        return Err(CONTEXT_UNAVAILABLE);
    }
    let rendered = render_reply(
        provider,
        ReplyTextLimit {
            max_units: WEIXIN_TEXT_LIMIT,
            units: TextUnits::Utf16,
        },
        ReplyBody::Text(text),
    )
    .map_err(|_| PAYLOAD_UNSUPPORTED)?;
    let mut parts = Vec::with_capacity(rendered.len());
    for part in rendered {
        push_part(&mut parts, admission, sealed_context_handle, part.text)?;
    }
    Ok(parts)
}

fn push_part(
    parts: &mut Vec<ChannelDeliveryIntent>,
    admission: &AdmittedRequest,
    sealed_context_handle: &str,
    text: &str,
) -> Result<(), &'static str> {
    let part_index = u32::try_from(parts.len()).map_err(|_| PAYLOAD_UNSUPPORTED)?;
    let target = &admission.reply_target;
    let digest = channel_delivery_id(&admission.external_event_id, part_index, target)?;
    parts.push(ChannelDeliveryIntent {
        delivery_id: format!("imreply-{digest}"),
        client_message_id: format!("himind-{digest}"),
        source_event_id: admission.external_event_id.clone(),
        part_index,
        instance_generation: admission.instance_generation,
        target: target.clone(),
        text: text.into(),
        attachment_handles: Vec::new(),
        sealed_context_handle: Some(sealed_context_handle.into()),
    });
    Ok(())
}

fn channel_delivery_id(
    source_event_id: &str,
    part_index: u32,
    target: &ReplyTarget,
) -> Result<String, &'static str> {
    // Use the same tuple as the ledger's logical key. The body, credential and
    // generation are frozen in the intent and checked for conflicts on reserve.
    let identity = serde_json::to_vec(&(source_event_id, part_index, target))
        .map_err(|_| "WEIXIN_REPLY_ID_INVALID")?;
    Ok(format!("{:x}", Sha256::digest(identity)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::InboundEvent;
    use crate::channels::weixin_work::personal_provider_registry;

    fn freeze(
        admission: &AdmittedRequest,
        inbox: &ChannelInboxRecord,
        context: &str,
        text: &str,
    ) -> Result<Vec<ChannelDeliveryIntent>, &'static str> {
        let registry = personal_provider_registry().unwrap();
        freeze_direct_reply(
            registry.get("weixin").unwrap(),
            admission,
            inbox,
            context,
            text,
        )
    }

    fn fixture() -> (AdmittedRequest, ChannelInboxRecord) {
        let request_id = inbound_request_id("local-weixin", "native-42").unwrap();
        (
            AdmittedRequest {
                protocol_version: CHANNEL_PROTOCOL_VERSION,
                request_id: request_id.clone(),
                installation_id: "local-installation".into(),
                provider_id: "weixin".into(),
                instance_id: "local-weixin".into(),
                instance_generation: 4,
                external_event_id: "native-42".into(),
                principal_binding_id: "verified-binding".into(),
                principal_binding_revision: 1,
                endpoint_revision: 1,
                local_principal_id: "local-owner".into(),
                delegated_user_id: None,
                realm: ChannelRealm::Personal,
                workspace_ref: None,
                managed_session_id: "managed:fixture".into(),
                action: ChannelAction::Chat,
                reply_target: ReplyTarget {
                    instance_id: "local-weixin".into(),
                    external_conversation_id: "private-thread".into(),
                    external_thread_id: None,
                    external_recipient_id: "verified-sender".into(),
                },
            },
            ChannelInboxRecord {
                event: InboundEvent {
                    protocol_version: CHANNEL_PROTOCOL_VERSION,
                    instance_id: "local-weixin".into(),
                    generation: 4,
                    external_event_id: "native-42".into(),
                    external_conversation_id: "private-thread".into(),
                    external_thread_id: None,
                    external_sender_id: "verified-sender".into(),
                    conversation_kind: ConversationKind::Direct,
                    text: "fixture question".into(),
                    attachment_handles: Vec::new(),
                },
                request_id,
                received_at: 120,
                reply_context_handle: Some(context_handle()),
            },
        )
    }

    fn context_handle() -> String {
        format!("imsec-{}", "a".repeat(64))
    }

    #[test]
    fn splits_unicode_before_a_scalar_would_exceed_the_utf16_limit() {
        let (admission, inbox) = fixture();
        let text = format!(
            "{}🙂{}",
            "界".repeat(WEIXIN_TEXT_LIMIT - 1),
            "🙂".repeat(1000)
        );
        let parts = freeze(&admission, &inbox, &context_handle(), &text).unwrap();
        assert_eq!(
            parts
                .iter()
                .map(|part| part.text.encode_utf16().count())
                .collect::<Vec<_>>(),
            vec![WEIXIN_TEXT_LIMIT - 1, WEIXIN_TEXT_LIMIT, 2]
        );
        assert_eq!(
            parts
                .iter()
                .map(|part| part.text.as_str())
                .collect::<String>(),
            text
        );
        assert!(parts[1].text.starts_with('🙂'));
    }

    #[test]
    fn replay_keeps_delivery_and_wire_ids_bound_to_the_original_route_and_part() {
        let (admission, inbox) = fixture();
        let handle = context_handle();
        let text = "x".repeat(WEIXIN_TEXT_LIMIT + 1);
        let first = freeze(&admission, &inbox, &handle, &text).unwrap();
        assert_eq!(first, freeze(&admission, &inbox, &handle, &text).unwrap());
        assert_ne!(first[0].delivery_id, first[1].delivery_id);
        assert_ne!(first[0].client_message_id, first[1].client_message_id);
        for (index, part) in first.iter().enumerate() {
            assert_eq!(part.part_index, index as u32);
            assert_eq!(part.target, admission.reply_target);
            assert_eq!(part.source_event_id, inbox.event.external_event_id);
            assert_eq!(part.instance_generation, inbox.event.generation);
            assert!(part.attachment_handles.is_empty());
            assert_eq!(part.sealed_context_handle.as_deref(), Some(handle.as_str()));
        }

        // A different body conflicts with the frozen part instead of acquiring
        // another transport ID for the same original event and route.
        let altered = freeze(&admission, &inbox, &handle, "changed").unwrap();
        assert_eq!(first[0].delivery_id, altered[0].delivery_id);
        assert_eq!(first[0].client_message_id, altered[0].client_message_id);
        assert_ne!(first[0].text, altered[0].text);
    }

    #[test]
    fn rejects_a_different_route_or_non_chat_scope() {
        let (admission, inbox) = fixture();
        let handle = context_handle();
        let reject = |admission: &AdmittedRequest, inbox: &ChannelInboxRecord| {
            assert_eq!(
                freeze(admission, inbox, &handle, "completed"),
                Err(SCOPE_MISMATCH)
            );
        };
        let mut different_target = admission.clone();
        different_target.reply_target.external_recipient_id = "another-sender".into();
        reject(&different_target, &inbox);
        different_target = admission.clone();
        different_target.reply_target.external_conversation_id = "another-conversation".into();
        reject(&different_target, &inbox);
        different_target = admission.clone();
        different_target.reply_target.instance_id = "another-instance".into();
        reject(&different_target, &inbox);
        different_target = admission.clone();
        different_target.action = ChannelAction::CreateMission;
        reject(&different_target, &inbox);

        let mut changed_inbox = inbox.clone();
        changed_inbox.event.generation += 1;
        reject(&admission, &changed_inbox);
        changed_inbox = inbox.clone();
        changed_inbox.event.conversation_kind = ConversationKind::Group;
        reject(&admission, &changed_inbox);
        changed_inbox = inbox.clone();
        changed_inbox.event.external_thread_id = Some("topic".into());
        reject(&admission, &changed_inbox);
        changed_inbox = inbox.clone();
        changed_inbox.request_id = "unexpected-request".into();
        reject(&admission, &changed_inbox);
    }

    #[test]
    fn excludes_blank_chunks_and_rejects_null_bytes_and_invalid_context() {
        let (admission, inbox) = fixture();
        let handle = context_handle();
        let text = format!("{}有结果", " ".repeat(WEIXIN_TEXT_LIMIT));
        let parts = freeze(&admission, &inbox, &handle, &text).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].text, "有结果");
        for invalid in [" \t", "a\0b"] {
            assert_eq!(
                freeze(&admission, &inbox, &handle, invalid),
                Err(PAYLOAD_UNSUPPORTED)
            );
        }
        assert_eq!(
            freeze(&admission, &inbox, "unsealed-provider-context", "valid"),
            Err(CONTEXT_UNAVAILABLE)
        );
        let different_handle = format!("imsec-{}", "b".repeat(64));
        assert_eq!(
            freeze(&admission, &inbox, &different_handle, "valid"),
            Err(CONTEXT_UNAVAILABLE)
        );
    }
}
