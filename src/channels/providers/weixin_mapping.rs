//! Pure iLink ingress mapping. No credentials, cursors or execution are committed here.
//! Protocol reference: octop-gateway f7b419dc61e62b1387ed8196e94d572097662f75,
//! channels/weixin/channel.py and types.py (MIT; attribution in third-party notices).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::weixin::{WeixinContextToken, WeixinMessage};
use crate::channels::contracts::{
    require_identifier, validate_realm, ChannelInstance, ConversationKind, InboundEvent,
    CHANNEL_PROTOCOL_VERSION,
};

/// A host admission bound, not a claim about the platform's maximum message size.
pub(crate) const MAX_INBOUND_TEXT_CHARS: usize = 32_000;
const MAX_INBOUND_ITEMS: usize = 256;
const MAX_RAW_CURSOR_BYTES: usize = 16 * 1024;
// The encoded envelope itself must fit the credential broker's secret-value limit.
const MAX_SEALED_CURSOR_BYTES: usize = 16 * 1024;
const CURSOR_SCHEMA: &str = "himind.weixin-receive-cursor.v1";

/// Stable host/platform identity for both executable and non-executable facts.
/// Does not assert sender authorization or contain a send-context token.
pub(crate) struct WeixinEventIdentity {
    pub instance_id: String,
    pub generation: u64,
    pub external_event_id: String,
    pub external_sender_id: String,
    pub external_conversation_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WeixinUnsupportedReason {
    NonTextContent,
    EmptyText,
    InvalidTextItem,
    TextTooLong,
    TooManyItems,
}

impl WeixinUnsupportedReason {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::NonTextContent => "WEIXIN_CONTENT_UNSUPPORTED",
            Self::EmptyText => "WEIXIN_TEXT_EMPTY",
            Self::InvalidTextItem => "WEIXIN_TEXT_ITEM_INVALID",
            Self::TextTooLong => "WEIXIN_TEXT_TOO_LONG",
            Self::TooManyItems => "WEIXIN_ITEM_LIMIT_EXCEEDED",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WeixinIgnoredReason {
    NonUserMessage,
}

impl WeixinIgnoredReason {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::NonUserMessage => "WEIXIN_NON_USER_MESSAGE",
        }
    }
}

pub(crate) enum WeixinDisposition {
    Event(InboundEvent),
    Unsupported(WeixinUnsupportedReason),
    Ignored(WeixinIgnoredReason),
}

/// Intentionally neither Debug nor Serialize: context is a broker-only sidecar.
/// The host must persist the disposition before advancing the receive cursor.
pub(crate) struct MappedWeixinMessage {
    pub identity: WeixinEventIdentity,
    pub disposition: WeixinDisposition,
    pub context: Option<WeixinContextToken>,
    /// Hashes stable raw content, excluding context, timestamps, sequence and generation.
    /// Permits a durable non-executable disposition to detect conflicting ID replay.
    pub payload_fingerprint: String,
}

/// This is normalization only. Host admission still verifies principals and permissions.
/// Every error is static and omits platform bodies, identifiers and credential values.
pub(crate) fn map_message(
    instance: &ChannelInstance,
    message: WeixinMessage,
) -> Result<MappedWeixinMessage, &'static str> {
    validate_instance(instance)?;
    require_identifier("EVENT_ID", &message.message_id)
        .map_err(|_| "WEIXIN_MAPPING_EVENT_ID_INVALID")?;
    require_identifier("SENDER_ID", &message.from_user_id)
        .map_err(|_| "WEIXIN_MAPPING_SENDER_INVALID")?;
    if let Some(session) = &message.session_id {
        require_identifier("CONVERSATION_ID", session)
            .map_err(|_| "WEIXIN_MAPPING_SESSION_INVALID")?;
    }
    if let Some(recipient) = &message.to_user_id {
        require_identifier("RECIPIENT_ID", recipient)
            .map_err(|_| "WEIXIN_MAPPING_RECIPIENT_INVALID")?;
    }
    let identity = WeixinEventIdentity {
        instance_id: instance.instance_id.clone(),
        generation: instance.generation,
        external_event_id: message.message_id.clone(),
        external_sender_id: message.from_user_id.clone(),
        external_conversation_id: message
            .session_id
            .clone()
            .unwrap_or_else(|| message.from_user_id.clone()),
    };
    let payload_fingerprint = fingerprint(&message)?;

    // iLink user-message kind is 1; bot/system messages never create a request or
    // refresh sender context. A bot echo can legitimately target a user, not the bot.
    if message.message_type != 1 {
        return Ok(MappedWeixinMessage {
            identity,
            disposition: WeixinDisposition::Ignored(WeixinIgnoredReason::NonUserMessage),
            context: None,
            payload_fingerprint,
        });
    }

    // The instance stores raw ilink_bot_id, unlike Octop's local normalized account
    // label. Do not compare against ilink_user_id or replace '@' / '.' with '-'.
    if message
        .to_user_id
        .as_ref()
        .is_some_and(|recipient| recipient != &instance.external_account_id)
    {
        return Err("WEIXIN_MAPPING_RECIPIENT_MISMATCH");
    }

    let disposition = match map_text(&message) {
        Ok(text) => WeixinDisposition::Event(InboundEvent {
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            instance_id: identity.instance_id.clone(),
            generation: identity.generation,
            external_event_id: identity.external_event_id.clone(),
            external_conversation_id: identity.external_conversation_id.clone(),
            external_thread_id: None,
            external_sender_id: identity.external_sender_id.clone(),
            conversation_kind: ConversationKind::Direct,
            text,
            attachment_handles: Vec::new(),
        }),
        Err(reason) => WeixinDisposition::Unsupported(reason),
    };
    Ok(MappedWeixinMessage {
        identity,
        disposition,
        context: message.context_token,
        payload_fingerprint,
    })
}

fn validate_instance(instance: &ChannelInstance) -> Result<(), &'static str> {
    for value in [
        &instance.instance_id,
        &instance.installation_id,
        &instance.provider_id,
        &instance.external_account_id,
    ] {
        require_identifier("INSTANCE", value).map_err(|_| "WEIXIN_MAPPING_INSTANCE_INVALID")?;
    }
    validate_realm(&instance.realm).map_err(|_| "WEIXIN_MAPPING_INSTANCE_INVALID")?;
    if instance.generation == 0 || !instance.enabled {
        return Err("WEIXIN_MAPPING_INSTANCE_INACTIVE");
    }
    Ok(())
}

fn map_text(message: &WeixinMessage) -> Result<String, WeixinUnsupportedReason> {
    if message.items.len() > MAX_INBOUND_ITEMS {
        return Err(WeixinUnsupportedReason::TooManyItems);
    }
    if message.items.iter().any(|item| item.item_type != 1) {
        return Err(WeixinUnsupportedReason::NonTextContent);
    }
    if message.items.is_empty() {
        return Err(WeixinUnsupportedReason::EmptyText);
    }
    let mut characters = 0usize;
    for (index, item) in message.items.iter().enumerate() {
        let text = item
            .text
            .as_deref()
            .ok_or(WeixinUnsupportedReason::InvalidTextItem)?;
        if text.contains('\0') {
            return Err(WeixinUnsupportedReason::InvalidTextItem);
        }
        if text.trim().is_empty() {
            return Err(WeixinUnsupportedReason::EmptyText);
        }
        characters = characters
            .checked_add(text.chars().count())
            .and_then(|count| count.checked_add(usize::from(index > 0)))
            .ok_or(WeixinUnsupportedReason::TextTooLong)?;
        if characters > MAX_INBOUND_TEXT_CHARS {
            return Err(WeixinUnsupportedReason::TextTooLong);
        }
    }
    // All items were validated before any executable text was constructed.
    Ok(message
        .items
        .iter()
        .map(|item| item.text.as_deref().expect("validated text item"))
        .collect::<Vec<_>>()
        .join("\n"))
}

fn fingerprint(message: &WeixinMessage) -> Result<String, &'static str> {
    let items: Vec<_> = message
        .items
        .iter()
        .map(|item| (item.item_type, item.text.as_deref()))
        .collect();
    let stable_content = serde_json::to_vec(&(
        &message.message_id,
        &message.from_user_id,
        &message.to_user_id,
        &message.session_id,
        message.message_type,
        items,
    ))
    .map_err(|_| "WEIXIN_MAPPING_FINGERPRINT_FAILED")?;
    Ok(format!("{:x}", Sha256::digest(stable_content)))
}

/// Broker payload for a cursor, including the legitimate initial empty value.
/// Intentionally neither Debug nor Serialize; encoding is explicit and for sealing only.
pub(crate) struct CursorEnvelope {
    value: String,
}

#[derive(Serialize)]
struct EncodedCursor<'a> {
    schema: &'static str,
    value: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecodedCursor {
    schema: String,
    value: String,
}

impl CursorEnvelope {
    pub(crate) fn initial() -> Self {
        Self {
            value: String::new(),
        }
    }

    pub(crate) fn from_value(value: String) -> Result<Self, &'static str> {
        validate_cursor(&value)?;
        let envelope = Self { value };
        // JSON expansion and its schema must fit the broker, never truncate a cursor.
        envelope.encode_for_sealing()?;
        Ok(envelope)
    }

    /// None preserves the committed value. The caller supplies a value resolved
    /// through the ledger's handle, never a potentially uncommitted broker head.
    pub(crate) fn with_candidate(&self, candidate: Option<&str>) -> Result<Self, &'static str> {
        Self::from_value(candidate.unwrap_or(&self.value).to_owned())
    }

    /// Only this inner value is supplied to WeixinClient::get_updates.
    pub(crate) fn transport_value(&self) -> &str {
        &self.value
    }

    pub(crate) fn encode_for_sealing(&self) -> Result<String, &'static str> {
        validate_cursor(&self.value)?;
        let encoded = serde_json::to_string(&EncodedCursor {
            schema: CURSOR_SCHEMA,
            value: &self.value,
        })
        .map_err(|_| "WEIXIN_CURSOR_ENCODE_FAILED")?;
        if encoded.len() > MAX_SEALED_CURSOR_BYTES {
            return Err("WEIXIN_CURSOR_ENVELOPE_TOO_LARGE");
        }
        Ok(encoded)
    }

    /// The host first resolves the exact ledger-referenced credential handle.
    pub(crate) fn decode_after_resolve(encoded: &str) -> Result<Self, &'static str> {
        if encoded.len() > MAX_SEALED_CURSOR_BYTES {
            return Err("WEIXIN_CURSOR_ENVELOPE_TOO_LARGE");
        }
        let decoded: DecodedCursor =
            serde_json::from_str(encoded).map_err(|_| "WEIXIN_CURSOR_ENVELOPE_INVALID")?;
        if decoded.schema != CURSOR_SCHEMA {
            return Err("WEIXIN_CURSOR_SCHEMA_UNSUPPORTED");
        }
        Self::from_value(decoded.value)
    }
}

fn validate_cursor(value: &str) -> Result<(), &'static str> {
    if value.len() > MAX_RAW_CURSOR_BYTES || value.contains('\0') {
        return Err("WEIXIN_CURSOR_VALUE_INVALID");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{inbound_request_id, ChannelRealm};
    use crate::channels::providers::weixin::WeixinItem;

    fn instance() -> ChannelInstance {
        ChannelInstance {
            instance_id: "weixin-personal".into(),
            installation_id: "private-install".into(),
            provider_id: "weixin".into(),
            external_account_id: "bot@im.weixin".into(),
            realm: ChannelRealm::Personal,
            generation: 7,
            enabled: true,
            credential_handle: None,
        }
    }

    fn message() -> WeixinMessage {
        WeixinMessage {
            message_id: "00042".into(),
            sequence: Some(3),
            from_user_id: "sender@im.weixin".into(),
            to_user_id: Some("bot@im.weixin".into()),
            session_id: Some("platform-session".into()),
            create_time_ms: Some(10),
            message_type: 1,
            items: vec![WeixinItem {
                item_type: 1,
                text: Some(" hello 资料 ".into()),
            }],
            context_token: Some(WeixinContextToken::new("private-context".into()).unwrap()),
        }
    }

    fn event(mapped: &MappedWeixinMessage) -> &InboundEvent {
        match &mapped.disposition {
            WeixinDisposition::Event(event) => event,
            _ => panic!("expected executable text"),
        }
    }

    fn unsupported(mapped: &MappedWeixinMessage) -> WeixinUnsupportedReason {
        match &mapped.disposition {
            WeixinDisposition::Unsupported(reason) => *reason,
            _ => panic!("expected non-executable unsupported content"),
        }
    }

    #[test]
    fn text_mapping_keeps_native_identity_and_only_host_instance_metadata() {
        let instance = instance();
        let mapped = map_message(&instance, message()).unwrap();
        let event = event(&mapped);
        assert_eq!(event.protocol_version, CHANNEL_PROTOCOL_VERSION);
        assert_eq!(event.instance_id, instance.instance_id);
        assert_eq!(event.generation, 7);
        assert_eq!(event.external_event_id, "00042");
        assert_eq!(event.external_sender_id, "sender@im.weixin");
        assert_eq!(event.external_conversation_id, "platform-session");
        assert!(event.external_thread_id.is_none());
        assert_eq!(event.conversation_kind, ConversationKind::Direct);
        assert!(event.attachment_handles.is_empty());
        assert_eq!(event.text, " hello 资料 ");
        assert_eq!(mapped.identity.external_event_id, "00042");
    }

    #[test]
    fn missing_session_uses_sender_and_does_not_invent_a_thread() {
        let mut raw = message();
        raw.session_id = None;
        raw.to_user_id = None;
        let mapped = map_message(&instance(), raw).unwrap();
        assert_eq!(event(&mapped).external_conversation_id, "sender@im.weixin");
        assert!(event(&mapped).external_thread_id.is_none());
    }

    #[test]
    fn ordered_text_items_preserve_whitespace_and_add_one_separator() {
        let mut raw = message();
        raw.items.push(WeixinItem {
            item_type: 1,
            text: Some("第二段\n原有换行 ".into()),
        });
        let mapped = map_message(&instance(), raw).unwrap();
        assert_eq!(event(&mapped).text, " hello 资料 \n第二段\n原有换行 ");
    }

    #[test]
    fn context_is_a_sidecar_and_never_serialized_in_the_event() {
        let mapped = map_message(&instance(), message()).unwrap();
        assert_eq!(
            mapped.context.as_ref().unwrap().expose_secret(),
            "private-context"
        );
        let json = serde_json::to_string(event(&mapped)).unwrap();
        assert!(!json.contains("private-context"));
        assert!(!json.contains("context"));
    }

    #[test]
    fn mixed_media_does_not_execute_its_text_and_retains_native_disposition_identity() {
        let mut raw = message();
        raw.items.push(WeixinItem {
            item_type: 2,
            text: None,
        });
        let mapped = map_message(&instance(), raw).unwrap();
        assert_eq!(
            unsupported(&mapped),
            WeixinUnsupportedReason::NonTextContent
        );
        assert_eq!(mapped.identity.external_event_id, "00042");
        assert_eq!(mapped.identity.external_sender_id, "sender@im.weixin");
        assert!(mapped.context.is_some());
        assert_eq!(mapped.payload_fingerprint.len(), 64);
    }

    #[test]
    fn unknown_item_is_unsupported_even_if_it_contains_text() {
        let mut raw = message();
        raw.items[0].item_type = 999;
        let mapped = map_message(&instance(), raw).unwrap();
        assert_eq!(
            unsupported(&mapped),
            WeixinUnsupportedReason::NonTextContent
        );
    }

    #[test]
    fn bot_or_system_messages_are_ignored_and_cannot_refresh_context() {
        let mut raw = message();
        raw.message_type = 2;
        raw.to_user_id = Some("sender@im.weixin".into());
        let mapped = map_message(&instance(), raw).unwrap();
        assert!(matches!(
            mapped.disposition,
            WeixinDisposition::Ignored(WeixinIgnoredReason::NonUserMessage)
        ));
        assert_eq!(mapped.identity.external_event_id, "00042");
        assert!(mapped.context.is_none());
    }

    #[test]
    fn empty_and_whitespace_text_produce_a_durable_unsupported_disposition() {
        for text in ["", " \n\t"] {
            let mut raw = message();
            raw.items[0].text = Some(text.into());
            let mapped = map_message(&instance(), raw).unwrap();
            assert_eq!(unsupported(&mapped), WeixinUnsupportedReason::EmptyText);
        }
        let mut raw = message();
        raw.items.clear();
        assert_eq!(
            unsupported(&map_message(&instance(), raw).unwrap()),
            WeixinUnsupportedReason::EmptyText
        );
    }

    #[test]
    fn invalid_text_item_never_salvages_other_text() {
        for invalid in [None, Some("opaque\0invalid".into())] {
            let mut raw = message();
            raw.items.push(WeixinItem {
                item_type: 1,
                text: invalid,
            });
            assert_eq!(
                unsupported(&map_message(&instance(), raw).unwrap()),
                WeixinUnsupportedReason::InvalidTextItem
            );
        }
    }

    #[test]
    fn text_bound_counts_unicode_scalars_and_inserted_separators() {
        let mut raw = message();
        raw.items[0].text = Some("资".repeat(MAX_INBOUND_TEXT_CHARS));
        let mapped = map_message(&instance(), raw).unwrap();
        assert_eq!(event(&mapped).text.chars().count(), MAX_INBOUND_TEXT_CHARS);
        let mut raw = message();
        raw.items[0].text = Some("资".repeat(MAX_INBOUND_TEXT_CHARS));
        raw.items.push(WeixinItem {
            item_type: 1,
            text: Some("x".into()),
        });
        assert_eq!(
            unsupported(&map_message(&instance(), raw).unwrap()),
            WeixinUnsupportedReason::TextTooLong
        );
    }

    #[test]
    fn excessive_items_return_an_explicit_non_executable_reason() {
        let mut raw = message();
        raw.items = (0..=MAX_INBOUND_ITEMS)
            .map(|_| WeixinItem {
                item_type: 1,
                text: Some("x".into()),
            })
            .collect();
        assert_eq!(
            unsupported(&map_message(&instance(), raw).unwrap()),
            WeixinUnsupportedReason::TooManyItems
        );
    }

    #[test]
    fn invalid_native_ids_and_senders_are_static_protocol_errors_without_fallback() {
        for invalid in ["", " id", "id ", "id\n", "id\0"] {
            let mut raw = message();
            raw.message_id = invalid.into();
            assert_eq!(
                map_message(&instance(), raw).err(),
                Some("WEIXIN_MAPPING_EVENT_ID_INVALID")
            );
            let mut raw = message();
            raw.from_user_id = invalid.into();
            assert_eq!(
                map_message(&instance(), raw).err(),
                Some("WEIXIN_MAPPING_SENDER_INVALID")
            );
        }
        let mut raw = message();
        raw.message_id = "x".repeat(513);
        assert_eq!(
            map_message(&instance(), raw).err(),
            Some("WEIXIN_MAPPING_EVENT_ID_INVALID")
        );
    }

    #[test]
    fn malformed_session_and_raw_recipient_mismatch_stop_mapping() {
        let mut raw = message();
        raw.session_id = Some("".into());
        assert_eq!(
            map_message(&instance(), raw).err(),
            Some("WEIXIN_MAPPING_SESSION_INVALID")
        );
        let mut raw = message();
        raw.to_user_id = Some("bot-im-weixin".into());
        assert_eq!(
            map_message(&instance(), raw).err(),
            Some("WEIXIN_MAPPING_RECIPIENT_MISMATCH")
        );
        let mut raw = message();
        raw.to_user_id = Some("invalid recipient\n".into());
        assert_eq!(
            map_message(&instance(), raw).err(),
            Some("WEIXIN_MAPPING_RECIPIENT_INVALID")
        );
    }

    #[test]
    fn disabled_or_invalid_host_instances_cannot_supply_mapping_metadata() {
        let mut host = instance();
        host.enabled = false;
        assert_eq!(
            map_message(&host, message()).err(),
            Some("WEIXIN_MAPPING_INSTANCE_INACTIVE")
        );
        host.enabled = true;
        host.generation = 0;
        assert_eq!(
            map_message(&host, message()).err(),
            Some("WEIXIN_MAPPING_INSTANCE_INACTIVE")
        );
        host.generation = 1;
        host.installation_id = "".into();
        assert_eq!(
            map_message(&host, message()).err(),
            Some("WEIXIN_MAPPING_INSTANCE_INVALID")
        );
    }

    #[test]
    fn equal_text_with_distinct_native_ids_or_instances_never_collapses_requests() {
        let first = map_message(&instance(), message()).unwrap();
        let mut raw = message();
        raw.message_id = "43".into();
        let second = map_message(&instance(), raw).unwrap();
        assert_ne!(first.payload_fingerprint, second.payload_fingerprint);
        assert_ne!(
            inbound_request_id(
                &first.identity.instance_id,
                &first.identity.external_event_id
            )
            .unwrap(),
            inbound_request_id(
                &second.identity.instance_id,
                &second.identity.external_event_id
            )
            .unwrap()
        );
        let mut host = instance();
        host.instance_id = "another-instance".into();
        let other = map_message(&host, message()).unwrap();
        assert_ne!(
            inbound_request_id(
                &first.identity.instance_id,
                &first.identity.external_event_id
            )
            .unwrap(),
            inbound_request_id(
                &other.identity.instance_id,
                &other.identity.external_event_id
            )
            .unwrap()
        );
    }

    #[test]
    fn fingerprint_tracks_content_but_ignores_context_and_receiver_metadata() {
        let first = map_message(&instance(), message()).unwrap();
        let mut host = instance();
        host.generation += 1;
        let mut raw = message();
        raw.sequence = Some(999);
        raw.create_time_ms = Some(999);
        raw.context_token = Some(WeixinContextToken::new("rotated-context".into()).unwrap());
        let replay = map_message(&host, raw).unwrap();
        assert_eq!(first.payload_fingerprint, replay.payload_fingerprint);
        let mut raw = message();
        raw.items[0].text = Some("different text".into());
        assert_ne!(
            first.payload_fingerprint,
            map_message(&instance(), raw).unwrap().payload_fingerprint
        );
    }

    #[test]
    fn initial_empty_cursor_has_a_nonempty_versioned_broker_payload() {
        let initial = CursorEnvelope::initial();
        assert_eq!(initial.transport_value(), "");
        let sealed_input = initial.encode_for_sealing().unwrap();
        assert!(!sealed_input.is_empty());
        assert!(sealed_input.contains(CURSOR_SCHEMA));
        assert_eq!(
            CursorEnvelope::decode_after_resolve(&sealed_input)
                .unwrap()
                .transport_value(),
            ""
        );
    }

    #[test]
    fn absent_candidate_preserves_the_exact_committed_cursor() {
        let committed = CursorEnvelope::from_value("  opaque\n+/=资料 ".into()).unwrap();
        let unchanged = committed.with_candidate(None).unwrap();
        assert_eq!(unchanged.transport_value(), "  opaque\n+/=资料 ");
        assert_eq!(
            unchanged.encode_for_sealing().unwrap(),
            committed.encode_for_sealing().unwrap()
        );
        let next = committed.with_candidate(Some("next-value")).unwrap();
        assert_eq!(next.transport_value(), "next-value");
        assert_eq!(committed.transport_value(), "  opaque\n+/=资料 ");
    }

    #[test]
    fn cursor_decode_rejects_wrong_schema_unknown_fields_and_raw_payloads() {
        assert_eq!(
            CursorEnvelope::decode_after_resolve("raw-private-cursor").err(),
            Some("WEIXIN_CURSOR_ENVELOPE_INVALID")
        );
        assert_eq!(
            CursorEnvelope::decode_after_resolve(r#"{"schema":"future.v2","value":"x"}"#).err(),
            Some("WEIXIN_CURSOR_SCHEMA_UNSUPPORTED")
        );
        let unknown =
            format!(r#"{{"schema":"{CURSOR_SCHEMA}","value":"x","unexpected":"private"}}"#);
        assert_eq!(
            CursorEnvelope::decode_after_resolve(&unknown).err(),
            Some("WEIXIN_CURSOR_ENVELOPE_INVALID")
        );
    }

    #[test]
    fn cursor_limits_reject_oversize_or_expanded_values_without_truncation() {
        assert_eq!(
            CursorEnvelope::from_value("x".repeat(MAX_RAW_CURSOR_BYTES + 1)).err(),
            Some("WEIXIN_CURSOR_VALUE_INVALID")
        );
        assert_eq!(
            CursorEnvelope::from_value("opaque\0cursor".into()).err(),
            Some("WEIXIN_CURSOR_VALUE_INVALID")
        );
        assert_eq!(
            CursorEnvelope::from_value("\u{0001}".repeat(MAX_RAW_CURSOR_BYTES)).err(),
            Some("WEIXIN_CURSOR_ENVELOPE_TOO_LARGE")
        );
        assert_eq!(
            CursorEnvelope::decode_after_resolve(&"x".repeat(MAX_SEALED_CURSOR_BYTES + 1)).err(),
            Some("WEIXIN_CURSOR_ENVELOPE_TOO_LARGE")
        );
    }
}
