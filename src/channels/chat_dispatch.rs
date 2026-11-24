//! Reconstitute a channel chat dispatch from durable host records.

use serde_json::{json, Value};

use super::contracts::{ChannelAction, ChannelRealm, ConversationKind};
use crate::agent_core_contracts::ChannelOriginReference;
use crate::capability::types::{InvocationContext, InvocationSource, InvocationTransport};
use crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProfile;
use crate::store::local_runs::personal_mission_request_store::PersonalInboxPurpose;
use crate::store::local_runs::LocalRunLedger;

pub(crate) struct AuthorizedChannelChat {
    pub(crate) profile: PersonalChatExecutionProfile,
    pub(crate) content: String,
    pub(crate) received_at: i64,
}

/// The raw adapter cannot supply a scope or subject. Gateway metadata is
/// corroborated by the persisted admission, original inbox and owner profile.
pub(crate) fn authorize(
    ledger: &LocalRunLedger,
    context: &InvocationContext,
    input: &Value,
    now: i64,
) -> Result<AuthorizedChannelChat, &'static str> {
    if context.source != InvocationSource::Channel
        || context.transport != InvocationTransport::Internal
        || !context.record_agent_core_run
    {
        return Err("CHANNEL_CAPABILITY_NOT_ALLOWED");
    }
    let admission = ledger
        .revalidate_channel_admission(&context.request_id, now)
        .map_err(|_| "CHANNEL_ADMISSION_DENIED")?;
    if ledger
        .personal_inbox_purpose(&context.request_id)
        .map_err(|_| "CHANNEL_ADMISSION_DENIED")?
        != Some(PersonalInboxPurpose::Chat)
    {
        return Err("CHANNEL_ADMISSION_DENIED");
    }
    let origin = ChannelOriginReference::from(&admission);
    if admission.action != ChannelAction::Chat
        || admission.realm != ChannelRealm::Personal
        || admission.workspace_ref.is_some()
        || admission.delegated_user_id.is_some()
        || context.channel_origin.as_ref() != Some(&origin)
        || context.principal != admission.local_principal_id
        || context.managed_session_id != admission.managed_session_id
        || context.managed_workspace_ref.is_some()
        || !context.workspace_ref.is_empty()
        || !context.delegated_user_id.is_empty()
    {
        return Err("CHANNEL_ADMISSION_SCOPE_MISMATCH");
    }
    let receipt = ledger
        .channel_inbox_record(&admission.instance_id, &admission.external_event_id)
        .map_err(|_| "CHANNEL_INBOX_UNAVAILABLE")?
        .ok_or("CHANNEL_INBOX_UNAVAILABLE")?;
    let event = receipt.event;
    let target = &admission.reply_target;
    if receipt.request_id != admission.request_id
        || event.generation != admission.instance_generation
        || event.conversation_kind != ConversationKind::Direct
        || event.external_conversation_id != target.external_conversation_id
        || event.external_thread_id != target.external_thread_id
        || event.external_sender_id != target.external_recipient_id
        || event.external_thread_id.is_some()
        || !event.attachment_handles.is_empty()
        || event.text.trim().is_empty()
        || event.text.encode_utf16().count() > 32_000
    {
        return Err("CHANNEL_INBOX_SCOPE_MISMATCH");
    }
    // Require equality, including field presence. This excludes grants and
    // prevents an internal caller from substituting the original message.
    if *input
        != json!({
            "session_id":admission.managed_session_id,
            "content":event.text,
            "request_id":admission.request_id,
        })
    {
        return Err("CHANNEL_REQUEST_PAYLOAD_MISMATCH");
    }
    let profile = ledger
        .personal_chat_session_profile(
            &admission.managed_session_id,
            &admission.installation_id,
            &admission.local_principal_id,
        )
        .map_err(|_| "CHANNEL_CHAT_PROFILE_UNAVAILABLE")?
        .ok_or("CHANNEL_CHAT_PROFILE_UNAVAILABLE")?;
    Ok(AuthorizedChannelChat {
        profile,
        content: event.text,
        received_at: receipt.received_at,
    })
}
