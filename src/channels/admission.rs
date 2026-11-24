//! Host authorization checks before any gateway/model/tool call.
//!
//! Inputs other than `InboundEvent` must come from host-owned records. This
//! module grants no runtime permissions and must not be used as a gateway bypass.

use super::contracts::*;

pub(crate) fn admit(
    request_id: &str,
    event: &InboundEvent,
    provider: &ProviderDefinition,
    instance: &ChannelInstance,
    principal: &PrincipalBinding,
    endpoint: &EndpointBinding,
    action: ChannelAction,
    now: i64,
) -> Result<AdmittedRequest, String> {
    if !(8..=128).contains(&request_id.len())
        || !request_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
    {
        return Err("CHANNEL_INVALID_REQUEST_ID".into());
    }
    if event.protocol_version != CHANNEL_PROTOCOL_VERSION
        || provider.protocol_version != CHANNEL_PROTOCOL_VERSION
    {
        return Err("CHANNEL_PROTOCOL_UNSUPPORTED".into());
    }
    validate_instance(instance)?;
    if instance.provider_id != provider.provider_id {
        return Err("CHANNEL_PROVIDER_MISMATCH".into());
    }
    if event.instance_id != instance.instance_id || event.generation != instance.generation {
        return Err("CHANNEL_INSTANCE_STALE".into());
    }
    require_identifier("EVENT_ID", &event.external_event_id)?;
    require_identifier("CONVERSATION_ID", &event.external_conversation_id)?;
    require_identifier("SENDER_ID", &event.external_sender_id)?;
    validate_thread(event.external_thread_id.as_deref())?;
    match event.conversation_kind {
        ConversationKind::Direct if !provider.capabilities.direct_messages => {
            return Err("CHANNEL_DIRECT_UNSUPPORTED".into());
        }
        ConversationKind::Group if !provider.capabilities.groups => {
            return Err("CHANNEL_GROUP_UNSUPPORTED".into());
        }
        _ => {}
    }
    if event.external_thread_id.is_some() && !provider.capabilities.topics {
        return Err("CHANNEL_TOPIC_UNSUPPORTED".into());
    }
    if event.text.trim().is_empty() {
        return Err("CHANNEL_EMPTY_MESSAGE".into());
    }
    if !provider
        .capabilities
        .content_kinds
        .contains(&ContentKind::Text)
        || event.text.chars().count() > provider.capabilities.max_text_chars as usize
    {
        return Err("CHANNEL_TEXT_UNSUPPORTED_OR_TOO_LARGE".into());
    }
    // A raw handle is not a file grant. Bounded attachment resolution is a
    // separate host-broker integration; fail closed until that is available.
    if !event.attachment_handles.is_empty() {
        return Err("CHANNEL_ATTACHMENT_GRANT_REQUIRED".into());
    }
    validate_principal(
        instance,
        principal,
        action,
        endpoint.workspace_ref.as_deref(),
        now,
    )?;
    require_identifier("SESSION_ID", &endpoint.managed_session_id)?;
    if !endpoint.managed_session_id.starts_with("managed:") {
        return Err("CHANNEL_MANAGED_SESSION_REQUIRED".into());
    }
    if endpoint.revision == 0
        || endpoint.instance_id != instance.instance_id
        || endpoint.principal_binding_id != principal.binding_id
        || endpoint.principal_binding_revision != principal.revision
        || endpoint.external_sender_id != event.external_sender_id
        || principal.external_sender_id != event.external_sender_id
        || endpoint.external_conversation_id != event.external_conversation_id
        || endpoint.external_thread_id != event.external_thread_id
        || endpoint.realm != instance.realm
    {
        return Err("CHANNEL_ENDPOINT_BINDING_MISMATCH".into());
    }
    Ok(AdmittedRequest {
        protocol_version: CHANNEL_PROTOCOL_VERSION,
        request_id: request_id.to_string(),
        installation_id: instance.installation_id.clone(),
        provider_id: instance.provider_id.clone(),
        instance_id: instance.instance_id.clone(),
        instance_generation: instance.generation,
        external_event_id: event.external_event_id.clone(),
        principal_binding_id: principal.binding_id.clone(),
        principal_binding_revision: principal.revision,
        endpoint_revision: endpoint.revision,
        local_principal_id: principal.local_principal_id.clone(),
        delegated_user_id: principal.delegated_user_id.clone(),
        realm: instance.realm.clone(),
        workspace_ref: endpoint.workspace_ref.clone(),
        managed_session_id: endpoint.managed_session_id.clone(),
        action,
        reply_target: ReplyTarget {
            instance_id: instance.instance_id.clone(),
            external_conversation_id: event.external_conversation_id.clone(),
            external_thread_id: event.external_thread_id.clone(),
            external_recipient_id: event.external_sender_id.clone(),
        },
    })
}

/// Uses the frozen request, not the endpoint's newly selected workspace/session.
/// Later policy revocation must still prevent execution and outbound delivery.
pub(crate) fn revalidate(
    request: &AdmittedRequest,
    instance: &ChannelInstance,
    principal: &PrincipalBinding,
    now: i64,
) -> Result<(), String> {
    if request.protocol_version != CHANNEL_PROTOCOL_VERSION {
        return Err("CHANNEL_PROTOCOL_UNSUPPORTED".into());
    }
    validate_instance(instance)?;
    if request.instance_id != instance.instance_id
        || request.instance_generation != instance.generation
        || request.installation_id != instance.installation_id
        || request.provider_id != instance.provider_id
        || request.realm != instance.realm
        || request.principal_binding_id != principal.binding_id
        || request.principal_binding_revision != principal.revision
        || request.local_principal_id != principal.local_principal_id
        || request.delegated_user_id != principal.delegated_user_id
        || request.reply_target.instance_id != instance.instance_id
        || request.reply_target.external_recipient_id != principal.external_sender_id
    {
        return Err("CHANNEL_ADMISSION_STALE".into());
    }
    validate_principal(
        instance,
        principal,
        request.action,
        request.workspace_ref.as_deref(),
        now,
    )
}

fn validate_instance(instance: &ChannelInstance) -> Result<(), String> {
    for (field, value) in [
        ("INSTANCE_ID", instance.instance_id.as_str()),
        ("INSTALLATION_ID", instance.installation_id.as_str()),
        ("PROVIDER_ID", instance.provider_id.as_str()),
        ("ACCOUNT_ID", instance.external_account_id.as_str()),
    ] {
        require_identifier(field, value)?;
    }
    validate_realm(&instance.realm)?;
    if instance.generation == 0 || !instance.enabled {
        return Err("CHANNEL_INSTANCE_DISABLED_OR_STALE".into());
    }
    Ok(())
}

fn validate_principal(
    instance: &ChannelInstance,
    principal: &PrincipalBinding,
    action: ChannelAction,
    workspace: Option<&str>,
    now: i64,
) -> Result<(), String> {
    require_identifier("BINDING_ID", &principal.binding_id)?;
    require_identifier("LOCAL_PRINCIPAL_ID", &principal.local_principal_id)?;
    require_identifier("SENDER_ID", &principal.external_sender_id)?;
    if now < 0
        || principal.revoked
        || principal.revision == 0
        || principal.expires_at.is_some_and(|expiry| expiry <= now)
        || principal.instance_id != instance.instance_id
        || principal.realm != instance.realm
    {
        return Err("CHANNEL_PRINCIPAL_BINDING_DENIED".into());
    }
    match &principal.realm {
        ChannelRealm::Personal if principal.delegated_user_id.is_some() => {
            return Err("CHANNEL_PERSONAL_DELEGATION_DENIED".into());
        }
        ChannelRealm::Organization { .. } => {
            require_identifier(
                "DELEGATED_USER_ID",
                principal.delegated_user_id.as_deref().unwrap_or_default(),
            )?;
        }
        _ => {}
    }
    if !principal.allowed_actions.contains(&action) {
        return Err("CHANNEL_ACTION_DENIED".into());
    }
    if let Some(workspace) = workspace {
        require_identifier("WORKSPACE_REF", workspace)?;
        if !principal
            .permitted_workspaces
            .iter()
            .any(|allowed| allowed == workspace)
        {
            return Err("CHANNEL_WORKSPACE_DENIED".into());
        }
    } else if matches!(
        action,
        ChannelAction::UseTools | ChannelAction::CreateMission | ChannelAction::Schedule
    ) {
        return Err("CHANNEL_WORKSPACE_REQUIRED".into());
    }
    Ok(())
}

fn validate_thread(thread: Option<&str>) -> Result<(), String> {
    if let Some(thread) = thread {
        require_identifier("THREAD_ID", thread)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (
        InboundEvent,
        ProviderDefinition,
        ChannelInstance,
        PrincipalBinding,
        EndpointBinding,
    ) {
        let provider = ProviderDefinition {
            provider_id: "test.first".into(),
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
                proactive_send: ProactiveSend::RequiresContext,
                receipts: ReceiptCapability::Accepted,
                max_text_chars: 2048,
                max_attachment_bytes: 0,
            },
        };
        let instance = ChannelInstance {
            instance_id: "instance-a".into(),
            installation_id: "host-a".into(),
            provider_id: provider.provider_id.clone(),
            external_account_id: "account-a".into(),
            realm: ChannelRealm::Personal,
            generation: 1,
            enabled: true,
            credential_handle: None,
        };
        let principal = PrincipalBinding {
            binding_id: "binding-a".into(),
            instance_id: instance.instance_id.clone(),
            external_sender_id: "sender-a".into(),
            local_principal_id: "local-owner".into(),
            delegated_user_id: None,
            realm: ChannelRealm::Personal,
            permitted_workspaces: vec!["workspace-a".into(), "workspace-b".into()],
            allowed_actions: vec![ChannelAction::Chat, ChannelAction::UseTools],
            revision: 1,
            expires_at: Some(1000),
            revoked: false,
        };
        let endpoint = EndpointBinding {
            instance_id: instance.instance_id.clone(),
            external_conversation_id: "chat-a".into(),
            external_thread_id: None,
            external_sender_id: principal.external_sender_id.clone(),
            principal_binding_id: principal.binding_id.clone(),
            principal_binding_revision: principal.revision,
            revision: 1,
            realm: ChannelRealm::Personal,
            managed_session_id: "managed:session-a".into(),
            workspace_ref: Some("workspace-a".into()),
        };
        let event = InboundEvent {
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            instance_id: instance.instance_id.clone(),
            generation: 1,
            external_event_id: "event-1".into(),
            external_conversation_id: "chat-a".into(),
            external_thread_id: None,
            external_sender_id: principal.external_sender_id.clone(),
            conversation_kind: ConversationKind::Direct,
            text: "hello".into(),
            attachment_handles: vec![],
        };
        (event, provider, instance, principal, endpoint)
    }

    #[test]
    fn request_freezes_endpoint_and_workspace_but_rechecks_revocation() {
        let (event, provider, instance, mut principal, mut endpoint) = fixture();
        let request = admit(
            "request-a",
            &event,
            &provider,
            &instance,
            &principal,
            &endpoint,
            ChannelAction::Chat,
            100,
        )
        .unwrap();
        endpoint.workspace_ref = Some("workspace-b".into());
        endpoint.managed_session_id = "managed:session-b".into();
        endpoint.revision += 1;
        assert_eq!(request.workspace_ref.as_deref(), Some("workspace-a"));
        assert_eq!(request.managed_session_id, "managed:session-a");
        revalidate(&request, &instance, &principal, 101).unwrap();
        principal.revoked = true;
        assert_eq!(
            revalidate(&request, &instance, &principal, 102).unwrap_err(),
            "CHANNEL_PRINCIPAL_BINDING_DENIED"
        );
    }

    #[test]
    fn unbound_sender_and_stale_generation_are_rejected() {
        let (mut event, provider, instance, principal, endpoint) = fixture();
        event.external_sender_id = "someone-else".into();
        assert!(admit(
            "request-01",
            &event,
            &provider,
            &instance,
            &principal,
            &endpoint,
            ChannelAction::Chat,
            100
        )
        .is_err());
        event.external_sender_id = principal.external_sender_id.clone();
        event.generation = 2;
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                100
            )
            .unwrap_err(),
            "CHANNEL_INSTANCE_STALE"
        );
    }

    #[test]
    fn group_and_topic_capabilities_are_not_inferred() {
        let (mut event, provider, instance, principal, endpoint) = fixture();
        event.conversation_kind = ConversationKind::Group;
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                100
            )
            .unwrap_err(),
            "CHANNEL_GROUP_UNSUPPORTED"
        );
        event.conversation_kind = ConversationKind::Direct;
        event.external_thread_id = Some("topic".into());
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                100
            )
            .unwrap_err(),
            "CHANNEL_TOPIC_UNSUPPORTED"
        );
    }

    #[test]
    fn tool_actions_require_exact_authorized_workspace() {
        let (event, provider, instance, principal, mut endpoint) = fixture();
        endpoint.workspace_ref = None;
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::UseTools,
                100
            )
            .unwrap_err(),
            "CHANNEL_WORKSPACE_REQUIRED"
        );
        // Contract permits personal Q&A without an organization project. The
        // current runtime still needs workspace integration before live use.
        admit(
            "request-01",
            &event,
            &provider,
            &instance,
            &principal,
            &endpoint,
            ChannelAction::Chat,
            100,
        )
        .unwrap();
        endpoint.workspace_ref = Some("workspace-a/../private".into());
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                100
            )
            .unwrap_err(),
            "CHANNEL_WORKSPACE_DENIED"
        );
    }

    #[test]
    fn expiry_and_binding_revision_fail_closed() {
        let (event, provider, instance, mut principal, endpoint) = fixture();
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                1000
            )
            .unwrap_err(),
            "CHANNEL_PRINCIPAL_BINDING_DENIED"
        );
        principal.revision += 1;
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                100
            )
            .unwrap_err(),
            "CHANNEL_ENDPOINT_BINDING_MISMATCH"
        );
    }

    #[test]
    fn organization_context_cannot_be_borrowed_by_personal_instance() {
        let (event, provider, instance, mut principal, endpoint) = fixture();
        principal.realm = ChannelRealm::Organization {
            connection_id: "org-a".into(),
        };
        principal.delegated_user_id = Some("org-user".into());
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                100
            )
            .unwrap_err(),
            "CHANNEL_PRINCIPAL_BINDING_DENIED"
        );
        principal.realm = ChannelRealm::Personal;
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                100
            )
            .unwrap_err(),
            "CHANNEL_PERSONAL_DELEGATION_DENIED"
        );
    }

    #[test]
    fn org_connection_switch_does_not_retarget_admitted_request() {
        let (event, provider, mut instance, mut principal, mut endpoint) = fixture();
        let realm = ChannelRealm::Organization {
            connection_id: "org-a".into(),
        };
        instance.realm = realm.clone();
        principal.realm = realm.clone();
        endpoint.realm = realm;
        principal.delegated_user_id = Some("org-owner-a".into());
        let request = admit(
            "request-01",
            &event,
            &provider,
            &instance,
            &principal,
            &endpoint,
            ChannelAction::Chat,
            100,
        )
        .unwrap();
        instance.realm = ChannelRealm::Organization {
            connection_id: "org-b".into(),
        };
        assert_eq!(
            revalidate(&request, &instance, &principal, 101).unwrap_err(),
            "CHANNEL_ADMISSION_STALE"
        );
        assert_eq!(
            request.realm,
            ChannelRealm::Organization {
                connection_id: "org-a".into()
            }
        );
    }

    #[test]
    fn forged_identity_fields_cannot_enter_adapter_event() {
        let (event, _, _, _, _) = fixture();
        let mut value = serde_json::to_value(event).unwrap();
        value["local_principal_id"] = serde_json::json!("admin");
        assert!(serde_json::from_value::<InboundEvent>(value).is_err());
    }

    #[test]
    fn text_limit_counts_unicode_characters_and_raw_attachments_are_rejected() {
        let (mut event, mut provider, instance, principal, endpoint) = fixture();
        provider.capabilities.max_text_chars = 2;
        event.text = "微信".into();
        admit(
            "request-01",
            &event,
            &provider,
            &instance,
            &principal,
            &endpoint,
            ChannelAction::Chat,
            100,
        )
        .unwrap();
        event.text.push('好');
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                100
            )
            .unwrap_err(),
            "CHANNEL_TEXT_UNSUPPORTED_OR_TOO_LARGE"
        );
        event.text = "a".into();
        event.attachment_handles.push("C:/private/secret".into());
        assert_eq!(
            admit(
                "request-01",
                &event,
                &provider,
                &instance,
                &principal,
                &endpoint,
                ChannelAction::Chat,
                100
            )
            .unwrap_err(),
            "CHANNEL_ATTACHMENT_GRANT_REQUIRED"
        );
    }
}
