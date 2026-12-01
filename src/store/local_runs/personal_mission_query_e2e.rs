//! A14 fixture to register beside the personal Mission query unit tests.
#![cfg(all(test, windows))]

use crate::{
    channels::{
        contracts::{
            AdmittedRequest, ChannelAction, ChannelCapabilities, ChannelInstance, ChannelRealm,
            ContentKind, ConversationKind, EndpointBinding, InboundEvent, PrincipalBinding,
            ProactiveSend, ProviderDefinition, ReceiptCapability, CHANNEL_PROTOCOL_VERSION,
        },
        credentials::{ChannelSecretStore, SecretPurpose},
        local_identity::LocalChannelIdentity,
        personal_text_dispatch::{self, PersonalText},
        presentation::{ReplyTextLimit, TextUnits},
        registry::ProviderRegistry,
    },
    mission::{
        entry::{self, MissionIntentInput},
        MissionAdjustmentMode, MissionHandoffInput, MissionPlanMode, MissionStatus, MissionStore,
        MissionWorkflowPin, MissionWorkspace,
    },
    store::local_runs::{
        channel_bindings::TrustedChannelSessionOwnership,
        channel_records::{ChannelDeliveryOutcome, ChannelDeliveryState, ChannelInboxRecord},
        channel_session_profiles::PersonalChatCreateIntent,
        channel_work_queue::ChannelInboxOutcome,
        channel_workspace_grants::WorkspaceOperationClass,
        LocalRunLedger,
    },
    workflow::WorkflowStore,
    workspace_registry::{Registry, RegistryProject, RegistryWorkspace},
};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

const PROVIDER: &str = "fixture.loopback";
const SESSION: &str = "managed:11bdf9aa-bd86-4e01-a962-18ef0e49f1d1";
type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "himind-a14-query-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn query_side_effect_counts(
    ledger: &LocalRunLedger,
    missions: &MissionStore,
) -> TestResult<([u64; 5], usize)> {
    let rows = ledger.connection()?.query_row(
        "SELECT (SELECT COUNT(*) FROM managed_session_requests),
                (SELECT COUNT(*) FROM local_runs),
                (SELECT COUNT(*) FROM channel_personal_mission_requests),
                (SELECT COUNT(*) FROM channel_personal_mission_query_receipts),
                (SELECT COUNT(*) FROM channel_deliveries)",
        [],
        |row| {
            Ok([
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ])
        },
    )?;
    Ok((rows, missions.list(10)?.len()))
}

#[test]
fn second_provider_queries_owned_mission_and_replays_frozen_status() -> TestResult<()> {
    let dir = TestDirectory::new()?;
    let workspace = dir.0.join("workspace");
    let other_workspace = dir.0.join("workspace-b");
    fs::create_dir(&workspace)?;
    fs::create_dir(&other_workspace)?;
    fs::write(workspace.join("sample.txt"), "A14 fixture only")?;
    let ledger_path = dir.0.join("local.sqlite3");
    let missions_path = dir.0.join("missions.sqlite3");
    let ledger = LocalRunLedger::new(&ledger_path);
    let missions = MissionStore::new(&missions_path);
    let workflows = WorkflowStore::new(dir.0.join("workflows"));
    let registry = Registry {
        projects: vec![RegistryProject {
            id: "query-project".into(),
            ..Default::default()
        }],
        workspaces: vec![
            RegistryWorkspace {
                id: "query-workspace".into(),
                project_id: "query-project".into(),
                path: workspace
                    .to_str()
                    .ok_or("fixture workspace is not UTF-8")?
                    .into(),
                ..Default::default()
            },
            RegistryWorkspace {
                id: "query-workspace-b".into(),
                project_id: "query-project".into(),
                path: other_workspace
                    .to_str()
                    .ok_or("fixture workspace B is not UTF-8")?
                    .into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let owner = LocalChannelIdentity {
        installation_id: "query-install".into(),
        local_principal_id: "query-owner".into(),
    };
    let instance = ChannelInstance {
        instance_id: "query-loopback".into(),
        installation_id: owner.installation_id.clone(),
        provider_id: PROVIDER.into(),
        external_account_id: "query-account".into(),
        realm: ChannelRealm::Personal,
        generation: 1,
        enabled: true,
        credential_handle: None,
    };
    let principal = PrincipalBinding {
        binding_id: "query-grant".into(),
        instance_id: instance.instance_id.clone(),
        external_sender_id: "query-user".into(),
        local_principal_id: owner.local_principal_id.clone(),
        delegated_user_id: None,
        realm: ChannelRealm::Personal,
        permitted_workspaces: Vec::new(),
        allowed_actions: vec![ChannelAction::Chat, ChannelAction::Query],
        revision: 1,
        expires_at: None,
        revoked: false,
    };
    let endpoint = EndpointBinding {
        instance_id: instance.instance_id.clone(),
        external_conversation_id: "query-conversation".into(),
        external_thread_id: None,
        external_sender_id: principal.external_sender_id.clone(),
        principal_binding_id: principal.binding_id.clone(),
        principal_binding_revision: principal.revision,
        revision: 1,
        realm: ChannelRealm::Personal,
        managed_session_id: SESSION.into(),
        workspace_ref: None,
    };
    assert!(ledger.register_channel_instance(&instance)?);
    ledger.put_channel_principal_binding(&principal, None)?;
    let create = PersonalChatCreateIntent {
        managed_session_id: SESSION.into(),
        installation_id: owner.installation_id.clone(),
        local_principal_id: owner.local_principal_id.clone(),
        policy_version: 1,
        policy_sha256: "a".repeat(64),
        create_binding:
            crate::store::local_runs::channel_session_profiles::test_personal_chat_binding(),
    };
    ledger.reserve_personal_chat_session_create("query-session-create", &create)?;
    ledger.mark_personal_chat_native_created(
        "query-session-create",
        &owner.installation_id,
        &owner.local_principal_id,
        "query-fixture-native-session",
    )?;
    ledger.finish_personal_chat_session_create(
        "query-session-create",
        &owner.installation_id,
        &owner.local_principal_id,
    )?;
    let ownership = TrustedChannelSessionOwnership::from_verified_host_operation(
        &instance,
        &principal,
        &endpoint,
        "host-operation:a14-query",
    )?;
    ledger.put_channel_endpoint_binding(&endpoint, None, &ownership)?;
    let lease = ledger.acquire_channel_receiver(
        &instance.instance_id,
        instance.generation,
        "query-loopback-worker",
        100,
        60,
    )?;
    let mut providers = ProviderRegistry::new();
    providers.register(ProviderDefinition {
        provider_id: PROVIDER.into(),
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
            proactive_send: ProactiveSend::Unsupported,
            receipts: ReceiptCapability::Accepted,
            max_text_chars: 2000,
            max_attachment_bytes: 0,
        },
    })?;
    let draft = ledger.prepare_channel_workspace_grant(
        &owner,
        &endpoint,
        instance.generation,
        &registry,
        "query-project",
        "query-workspace",
        WorkspaceOperationClass::ReadOnly,
        101,
        150,
    )?;
    let grant = ledger.issue_confirmed_channel_workspace_grant(&owner, &registry, &draft, 102)?;
    let other_draft = ledger.prepare_channel_workspace_grant(
        &owner,
        &endpoint,
        instance.generation,
        &registry,
        "query-project",
        "query-workspace-b",
        WorkspaceOperationClass::ReadOnly,
        102,
        150,
    )?;
    let other_grant =
        ledger.issue_confirmed_channel_workspace_grant(&owner, &registry, &other_draft, 103)?;
    let event = |id: &str, text: String| InboundEvent {
        protocol_version: CHANNEL_PROTOCOL_VERSION,
        instance_id: instance.instance_id.clone(),
        generation: instance.generation,
        external_event_id: id.into(),
        external_conversation_id: endpoint.external_conversation_id.clone(),
        external_thread_id: None,
        external_sender_id: endpoint.external_sender_id.clone(),
        conversation_kind: ConversationKind::Direct,
        text,
        attachment_handles: Vec::new(),
    };
    let event_from = |id: &str, text: String, sender: &str| {
        let mut event = event(id, text);
        event.external_sender_id = sender.into();
        event
    };
    let original = event("task", "Read the approved sample file".into());
    let cursor = ledger
        .commit_channel_batch(&lease, None, "query-cursor-1", &[original], 103)?
        .cursor;
    let request = ledger.queue_personal_mission_event(
        &providers,
        &lease,
        "task",
        &owner,
        &registry,
        &grant,
        WorkspaceOperationClass::ReadOnly,
        104,
    )?;
    let intent = MissionIntentInput {
        idempotency_key: request.managed_ref.clone(),
        source_client: "personal-im".into(),
        source_reference: request.request_id.clone(),
        source_message_refs: Vec::new(),
        context_summary: String::new(),
        title: "A14 fixture title outside the query projection".into(),
        objective: "Read the approved sample file".into(),
        workspace: MissionWorkspace {
            execution_mode: String::new(),
            root: draft.canonical_root().into(),
            permission_mode: "workspace_write".into(),
            adjustment_mode: MissionAdjustmentMode::ConfirmChanges,
            read_scope: vec!["sample.txt".into()],
            write_scope: Vec::new(),
        },
        acceptance_criteria: Vec::new(),
    };
    let frozen = ledger.freeze_personal_mission_intent(
        &request.request_id,
        &owner,
        &registry,
        &intent,
        105,
    )?;
    let intent = frozen.frozen_intent()?.ok_or("fixture intent not frozen")?;
    let source =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflows/ui-craft-team");
    let installed = workflows.install_from_directory(&source)?;
    let handoff = MissionHandoffInput {
        idempotency_key: intent.idempotency_key.clone(),
        source_client: intent.source_client.clone(),
        source_reference: intent.source_reference.clone(),
        source_message_refs: intent.source_message_refs.clone(),
        context_summary: intent.context_summary.clone(),
        title: intent.title.clone(),
        objective: intent.objective.clone(),
        workspace: intent.workspace.clone(),
        acceptance_criteria: intent.acceptance_criteria.clone(),
        workflow: MissionWorkflowPin {
            workflow_id: installed.package.id,
            workflow_version: installed.package.version,
            workflow_sha256: installed.package_digest,
            entrypoint: String::new(),
        },
        plan_mode: MissionPlanMode::Generated,
        imported_plan: None,
    };
    let mission = missions.create_handoff_with_fingerprint(
        &handoff,
        &workflows,
        Some(&entry::fingerprint(&intent)?),
    )?;
    assert_eq!(mission.status, MissionStatus::AwaitingAssignment);
    let linked = ledger.link_personal_mission_receipt(&request.request_id, &mission)?;
    assert_eq!(
        linked.mission_id.as_deref(),
        Some(mission.mission_id.as_str())
    );

    let query_text = format!("/status {}", linked.managed_ref);
    ledger.commit_channel_batch(
        &lease,
        Some(&cursor),
        "query-cursor-2",
        &[
            event("query-first", query_text.clone()),
            event("query-new", query_text.clone()),
            event("query-revoked", query_text),
            event_from(
                "query-unbound",
                format!("/status {}", linked.managed_ref),
                "unbound-user",
            ),
            event("plain-chat", "ordinary question".into()),
            event("legacy-chat", format!("/status {}", linked.managed_ref)),
            event("malformed-status", "/status".into()),
            event("malformed-index", "/index ../six-files".into()),
            event("well-formed-index", format!("/index {}", grant.grant_id)),
        ],
        106,
    )?;
    let dispatch = |ledger: &LocalRunLedger, id: &str, now: i64| -> TestResult<PersonalText> {
        let row = ledger
            .channel_inbox_record(&instance.instance_id, id)?
            .ok_or("source not found in inbox")?;
        personal_text_dispatch::admit(ledger, &providers, &lease, &row, now)
    };
    let before_rejections = query_side_effect_counts(&ledger, &missions)?;
    assert!(matches!(
        dispatch(&ledger, "query-unbound", 107),
        Err(error) if error.to_string() == "CHANNEL_ENDPOINT_BINDING_NOT_FOUND"
    ));
    let unbound_request =
        crate::channels::contracts::inbound_request_id(&instance.instance_id, "query-unbound")?;
    assert!(ledger.channel_admission(&unbound_request)?.is_none());
    let mut forged = serde_json::to_value(event(
        "query-forged",
        format!("/status {}", linked.managed_ref),
    ))?;
    forged["local_principal_id"] = json!("different-local-owner");
    assert!(serde_json::from_value::<InboundEvent>(forged).is_err());
    assert_eq!(
        query_side_effect_counts(&ledger, &missions)?,
        before_rejections
    );
    assert!(matches!(
        dispatch(&ledger, "plain-chat", 107)?,
        PersonalText::Chat(admission) if admission.action == ChannelAction::Chat
    ));
    assert!(matches!(
        dispatch(&ledger, "malformed-status", 107)?,
        PersonalText::Ignore
    ));
    assert!(matches!(
        dispatch(&ledger, "malformed-index", 107)?,
        PersonalText::Ignore
    ));
    assert!(matches!(
        dispatch(&ledger, "well-formed-index", 107)?,
        PersonalText::Index { grant_id } if grant_id == grant.grant_id
    ));
    assert!(matches!(
        dispatch(&ledger, "task", 107)?,
        PersonalText::Mission
    ));
    let (_, legacy) = ledger.admit_channel_event(
        &providers,
        &instance.instance_id,
        "legacy-chat",
        ChannelAction::Chat,
        107,
    )?;
    assert!(matches!(
        dispatch(&ledger, "legacy-chat", 107)?,
        PersonalText::Chat(admission) if admission == legacy
    ));
    let mut changed = ledger
        .channel_inbox_record(&instance.instance_id, "query-first")?
        .ok_or("source not found in inbox")?;
    changed.event.text = "substituted body".into();
    assert!(personal_text_dispatch::admit(&ledger, &providers, &lease, &changed, 107).is_err());
    let query = |ledger: &LocalRunLedger, id: &str, now: i64| -> TestResult<AdmittedRequest> {
        match dispatch(ledger, id, now)? {
            PersonalText::Status {
                admission,
                mission_ref,
            } if mission_ref == linked.managed_ref => Ok(admission),
            _ => Err("source not admitted as status".into()),
        }
    };
    let status = |ledger: &LocalRunLedger,
                  missions: &MissionStore,
                  actor: &LocalChannelIdentity,
                  request: &AdmittedRequest,
                  now: i64|
     -> TestResult<Value> {
        let projection = ledger.query_personal_mission_status(
            missions,
            actor,
            &registry,
            &request.request_id,
            &linked.managed_ref,
            || now,
        )?;
        Ok(serde_json::to_value(projection)?)
    };
    let first = query(&ledger, "query-first", 107)?;
    assert_eq!(first.action, ChannelAction::Query);
    assert_eq!(first.provider_id, PROVIDER);
    assert_eq!(first.managed_session_id, endpoint.managed_session_id);
    let wrong_owner = LocalChannelIdentity {
        local_principal_id: "unverified-owner".into(),
        ..owner.clone()
    };
    let before_wrong_owner = query_side_effect_counts(&ledger, &missions)?;
    assert!(status(&ledger, &missions, &wrong_owner, &first, 108).is_err());
    assert_eq!(
        query_side_effect_counts(&ledger, &missions)?,
        before_wrong_owner
    );
    let expected_first =
        json!({"mission_ref": linked.managed_ref, "status": "awaiting_assignment"});
    assert_eq!(
        status(&ledger, &missions, &owner, &first, 109)?,
        expected_first
    );
    assert_eq!(
        missions.control(&mission.mission_id, "cancel")?.status,
        MissionStatus::Canceled,
    );
    drop(ledger);
    drop(missions);

    // Reopening both SQLite stores proves replay is durable across host restart.
    let ledger = LocalRunLedger::new(&ledger_path);
    let missions = MissionStore::new(&missions_path);
    assert_eq!(
        missions.get(&mission.mission_id)?.status,
        MissionStatus::Canceled
    );
    let replay = query(&ledger, "query-first", 110)?;
    assert_eq!(replay, first);
    assert_eq!(
        status(&ledger, &missions, &owner, &replay, 111)?,
        expected_first
    );
    let new = query(&ledger, "query-new", 112)?;
    assert_ne!(new.request_id, first.request_id);
    assert_eq!(
        status(&ledger, &missions, &owner, &new, 113)?,
        json!({"mission_ref": linked.managed_ref, "status": "canceled"}),
    );
    let lookup_inbox = |id| -> TestResult<ChannelInboxRecord> {
        ledger
            .channel_inbox_record(&instance.instance_id, id)?
            .ok_or_else(|| "query not found in inbox".into())
    };
    let text_limit = ReplyTextLimit {
        max_units: 8,
        units: TextUnits::Scalars,
    };
    let first_row = lookup_inbox("query-first")?;
    let sent = ledger.reserve_personal_mission_reply(
        &lease, &first_row, &owner, &registry, &providers, text_limit, 114,
    )?;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].intent.text, "任务状态：待指派");
    assert_eq!(sent[0].intent.target, first.reply_target);
    assert!(ledger
        .begin_channel_delivery(&lease, 114, &sent[0].intent.delivery_id, 0)
        .is_err());
    let submitted = ledger.begin_personal_mission_delivery(
        &lease,
        &sent[0].intent.delivery_id,
        0,
        &owner,
        &registry,
        &providers,
        text_limit,
        114,
    )?;
    assert_eq!(submitted.state, ChannelDeliveryState::Sending);
    ledger.finish_channel_delivery(
        &submitted.intent.delivery_id,
        submitted.attempts,
        &ChannelDeliveryOutcome::Accepted {
            receipt_id: Some("loopback-accepted".into()),
        },
        114,
    )?;
    let replayed = ledger.reserve_personal_mission_reply(
        &lease, &first_row, &owner, &registry, &providers, text_limit, 114,
    )?;
    assert_eq!(replayed[0].intent.delivery_id, sent[0].intent.delivery_id);
    assert_eq!(replayed[0].state, ChannelDeliveryState::Accepted);

    let before_revoke = query(&ledger, "query-revoked", 114)?;
    status(&ledger, &missions, &owner, &before_revoke, 114)?;
    let pending = ledger.reserve_personal_mission_reply(
        &lease,
        &lookup_inbox("query-revoked")?,
        &owner,
        &registry,
        &providers,
        text_limit,
        114,
    )?;
    ledger.finish_channel_inbox(&lease, 114, "query-revoked", ChannelInboxOutcome::Completed)?;
    let (other_id, other_client_id) = ("fixture-chat-part", "fixture-chat-client");
    let mut other = pending[0].intent.clone();
    other.delivery_id = other_id.into();
    other.client_message_id = other_client_id.into();
    other.source_event_id = "plain-chat".into();
    other.text = "unrelated reply".into();
    other.sealed_context_handle = None;
    ledger.reserve_channel_delivery(&other)?;
    ledger.finish_channel_inbox(&lease, 114, "plain-chat", ChannelInboxOutcome::Completed)?;
    let next = |time| -> TestResult<Vec<String>> {
        Ok(ledger
            .pending_channel_outbox(&lease, time, 2)?
            .into_iter()
            .map(|row| row.intent.delivery_id)
            .collect())
    };
    assert_eq!(
        next(114)?,
        [pending[0].intent.delivery_id.as_str(), other_id]
    );

    let before_scope_denial = query_side_effect_counts(&ledger, &missions)?;
    ledger.revoke_channel_workspace_grant(&owner, &grant, 115)?;
    assert!(ledger
        .resolve_channel_workspace_grant(
            &owner,
            &other_grant,
            &endpoint,
            instance.generation,
            &registry,
            WorkspaceOperationClass::ReadOnly,
            115,
        )
        .is_ok());
    assert!(status(&ledger, &missions, &owner, &before_revoke, 116).is_err());
    assert!(status(&ledger, &missions, &owner, &replay, 116).is_err());
    assert_eq!(
        query_side_effect_counts(&ledger, &missions)?,
        before_scope_denial
    );
    let blocked = ledger.begin_personal_mission_delivery(
        &lease,
        &pending[0].intent.delivery_id,
        0,
        &owner,
        &registry,
        &providers,
        text_limit,
        116,
    )?;
    assert_eq!(blocked.state, ChannelDeliveryState::Rejected);
    assert_eq!(blocked.attempts, 0);
    assert_eq!(
        blocked.failure_code.as_deref(),
        Some(crate::store::local_runs::channel_records::DELIVERY_POLICY_DENIAL)
    );
    assert_eq!(next(116)?, [other_id]);
    assert_eq!(missions.list(10)?.len(), 1);
    Ok(())
}

fn prepare_fixture_chat_session(
    ledger: &LocalRunLedger,
    owner: &LocalChannelIdentity,
) -> TestResult<()> {
    let create = PersonalChatCreateIntent {
        managed_session_id: SESSION.into(),
        installation_id: owner.installation_id.clone(),
        local_principal_id: owner.local_principal_id.clone(),
        policy_version: 1,
        policy_sha256: "a".repeat(64),
        create_binding:
            crate::store::local_runs::channel_session_profiles::test_personal_chat_binding(),
    };
    ledger.reserve_personal_chat_session_create("query-session-create", &create)?;
    ledger.mark_personal_chat_native_created(
        "query-session-create",
        &owner.installation_id,
        &owner.local_principal_id,
        "query-fixture-native-session",
    )?;
    ledger.finish_personal_chat_session_create(
        "query-session-create",
        &owner.installation_id,
        &owner.local_principal_id,
    )?;
    Ok(())
}

pub(crate) fn activate_weixin_for_notification_fixture(
    ledger: &LocalRunLedger,
    owner: &LocalChannelIdentity,
    secrets: &ChannelSecretStore,
) -> TestResult<ChannelInstance> {
    prepare_fixture_chat_session(ledger, owner)?;
    activate_answer_weixin(ledger, owner, secrets).map(|(instance, _)| instance)
}

fn activate_answer_weixin(
    ledger: &LocalRunLedger,
    owner: &LocalChannelIdentity,
    secrets: &ChannelSecretStore,
) -> TestResult<(ChannelInstance, EndpointBinding)> {
    use crate::channels::providers::weixin::{UpdateBatch, WeixinItem, WeixinMessage};
    use crate::channels::weixin_self_proof::WeixinSelfProof;

    const SENDER: &str = "answer-owner@fixture";
    let mut candidate = ChannelInstance {
        instance_id: "answer-weixin".into(),
        installation_id: owner.installation_id.clone(),
        provider_id: "weixin".into(),
        external_account_id: "answer-bot@fixture".into(),
        realm: ChannelRealm::Personal,
        generation: 1,
        enabled: false,
        credential_handle: None,
    };
    candidate.credential_handle = Some(
        secrets
            .put(
                &candidate,
                &SecretPurpose::AccountToken,
                None,
                "fixture-answer-token",
            )?
            .handle,
    );
    let staged =
        ledger.stage_weixin_provisioning(&candidate, &owner.local_principal_id, SENDER, secrets)?;
    let mut proof = WeixinSelfProof::begin(&candidate, SENDER)?;
    let challenge = proof
        .display_text()
        .ok_or("no fixture challenge")?
        .to_owned();
    let verified = proof
        .verify_authenticated_batch(&UpdateBatch {
            next_cursor: None,
            long_poll_timeout_ms: 35_000,
            messages: vec![WeixinMessage {
                message_id: "answer-self-proof".into(),
                sequence: None,
                from_user_id: SENDER.into(),
                to_user_id: Some(candidate.external_account_id.clone()),
                session_id: None,
                create_time_ms: None,
                message_type: 1,
                items: vec![WeixinItem {
                    item_type: 1,
                    text: Some(challenge),
                }],
                context_token: None,
            }],
        })
        .ok_or("fixture sender proof failed")?;
    let verified = ledger.verify_weixin_provisioning(
        &candidate.instance_id,
        &owner.installation_id,
        &owner.local_principal_id,
        staged.revision,
        &verified,
    )?;
    let activation = ledger.activate_weixin_provisioning(
        &candidate.instance_id,
        &owner.installation_id,
        &owner.local_principal_id,
        verified.revision,
        SESSION,
        99,
        secrets,
    )?;
    let route = ledger
        .weixin_active_route(
            &candidate.instance_id,
            &owner.installation_id,
            &owner.local_principal_id,
            activation.generation,
            secrets,
        )?
        .ok_or("verified account did not become active")?;
    let instance = ledger
        .channel_instance(&candidate.instance_id)?
        .ok_or("verified account missing")?;
    assert_eq!(instance.generation, route.activation.generation);
    assert_eq!(route.endpoint.external_sender_id, SENDER);
    assert_eq!(route.endpoint.external_conversation_id, SENDER);
    Ok((instance, route.endpoint))
}
