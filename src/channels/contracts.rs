use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) const CHANNEL_PROTOCOL_VERSION: u16 = 1;
pub(crate) const LOCAL_PLUGIN_STREAM_INSTALLATION: &str = "local-plugin-stream";
pub(crate) const CHANNEL_REQUEST_ID_PREFIX: &str = "im:";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ChannelRealm {
    Personal,
    Organization { connection_id: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ContentKind {
    Text,
    Image,
    File,
    Audio,
    Video,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProactiveSend {
    Unsupported,
    RequiresContext,
    Unrestricted,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReceiptCapability {
    None,
    Accepted,
    Delivered,
}

/// Unknown features are never inferred from a provider name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelCapabilities {
    pub direct_messages: bool,
    pub groups: bool,
    pub topics: bool,
    pub content_kinds: Vec<ContentKind>,
    pub native_actions: bool,
    pub editing: bool,
    pub streaming: bool,
    pub proactive_send: ProactiveSend,
    pub receipts: ReceiptCapability,
    pub max_text_chars: u32,
    pub max_attachment_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderDefinition {
    pub provider_id: String,
    pub adapter_version: String,
    pub protocol_version: u16,
    pub capabilities: ChannelCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelInstance {
    pub instance_id: String,
    pub installation_id: String,
    pub provider_id: String,
    pub external_account_id: String,
    pub realm: ChannelRealm,
    pub generation: u64,
    pub enabled: bool,
    /// An opaque host credential-broker reference, never a platform token.
    pub credential_handle: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChannelAction {
    Chat,
    Query,
    CreateMission,
    Respond,
    Interrupt,
    Schedule,
    UseTools,
}

/// Host-created after verifying the external sender; QR login alone is not a grant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrincipalBinding {
    pub binding_id: String,
    pub instance_id: String,
    pub external_sender_id: String,
    pub local_principal_id: String,
    pub delegated_user_id: Option<String>,
    pub realm: ChannelRealm,
    pub permitted_workspaces: Vec<String>,
    pub allowed_actions: Vec<ChannelAction>,
    pub revision: u64,
    pub expires_at: Option<i64>,
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct EndpointBinding {
    pub instance_id: String,
    pub external_conversation_id: String,
    pub external_thread_id: Option<String>,
    pub external_sender_id: String,
    pub principal_binding_id: String,
    pub principal_binding_revision: u64,
    pub revision: u64,
    pub realm: ChannelRealm,
    pub managed_session_id: String,
    /// A host-resolved canonical workspace reference, not an adapter path.
    pub workspace_ref: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConversationKind {
    Direct,
    Group,
}

/// Adapter data deliberately has no local principal, organization or executable action.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct InboundEvent {
    pub protocol_version: u16,
    pub instance_id: String,
    pub generation: u64,
    pub external_event_id: String,
    pub external_conversation_id: String,
    pub external_thread_id: Option<String>,
    pub external_sender_id: String,
    pub conversation_kind: ConversationKind,
    pub text: String,
    pub attachment_handles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplyTarget {
    pub instance_id: String,
    pub external_conversation_id: String,
    pub external_thread_id: Option<String>,
    pub external_recipient_id: String,
}

/// Durable snapshot after host admission. Permission must be rechecked at use/delivery.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdmittedRequest {
    pub protocol_version: u16,
    pub request_id: String,
    pub installation_id: String,
    pub provider_id: String,
    pub instance_id: String,
    pub instance_generation: u64,
    pub external_event_id: String,
    pub principal_binding_id: String,
    pub principal_binding_revision: u64,
    pub endpoint_revision: u64,
    pub local_principal_id: String,
    pub delegated_user_id: Option<String>,
    pub realm: ChannelRealm,
    pub workspace_ref: Option<String>,
    pub managed_session_id: String,
    pub action: ChannelAction,
    pub reply_target: ReplyTarget,
}

pub(crate) fn require_identifier(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 512
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(format!("CHANNEL_INVALID_{field}"));
    }
    Ok(())
}

pub(crate) fn validate_realm(realm: &ChannelRealm) -> Result<(), String> {
    if let ChannelRealm::Organization { connection_id } = realm {
        require_identifier("CONNECTION_ID", connection_id)?;
    }
    Ok(())
}

/// Matches managed-session request ID constraints and separates tuple members.
/// Payload conflicts for the same platform event must be rejected by the inbox.
pub(crate) fn inbound_request_id(instance_id: &str, event_id: &str) -> Result<String, String> {
    require_identifier("INSTANCE_ID", instance_id)?;
    require_identifier("EVENT_ID", event_id)?;
    let identity = serde_json::to_vec(&(instance_id, event_id))
        .map_err(|_| "CHANNEL_EVENT_ID_INVALID".to_string())?;
    Ok(format!(
        "{CHANNEL_REQUEST_ID_PREFIX}{:x}",
        Sha256::digest(identity)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_identity_separates_instances_and_tuple_boundaries() {
        let id = inbound_request_id("account:a", "b").unwrap();
        assert_eq!(id.len(), 67);
        assert_eq!(id, inbound_request_id("account:a", "b").unwrap());
        assert_ne!(id, inbound_request_id("account", "a:b").unwrap());
        assert_ne!(id, inbound_request_id("account:other", "b").unwrap());
        assert_ne!(
            id,
            inbound_request_id("account:a", "another-event").unwrap()
        );
    }

    #[test]
    fn invalid_event_identity_cannot_produce_a_request() {
        assert!(inbound_request_id("instance", "").is_err());
        assert!(inbound_request_id("instance", "event\n").is_err());
    }
}
