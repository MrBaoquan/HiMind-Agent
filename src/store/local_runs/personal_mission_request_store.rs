//! Personal inbound requests and their frozen Mission creation receipts.
use std::error::Error;

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};

use super::channel_records::{require_live_lease, ChannelReceiverLease};
use super::channel_session_profiles::PersonalChatExecutionScope;
use super::channel_workspace_grants::{
    native_candidate_grant_identity, resolve_channel_workspace_grant_on, WorkspaceGrantRef,
    WorkspaceOperationClass,
};
use super::{channel_bindings, LocalRunLedger};
use crate::channels::contracts::{
    inbound_request_id, require_identifier, AdmittedRequest, ChannelAction, ChannelRealm,
    EndpointBinding,
};
use crate::channels::local_identity::LocalChannelIdentity;
use crate::channels::registry::ProviderRegistry;
use crate::mission::{
    entry::{self, MissionIntentInput},
    MissionView,
};
use crate::workspace_registry::Registry;

type StoreResult<T> = Result<T, Box<dyn Error>>;
pub(super) const SOURCE_CLIENT: &str = "personal-im";
pub(crate) const NATIVE_SOURCE_CLIENT: &str = "personal-im-native";
const REFERENCE_PREFIX: &str = "personal-mission:";

pub(super) fn migrate(connection: &Connection) -> StoreResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_inbox_purpose (
            request_id TEXT PRIMARY KEY REFERENCES channel_inbox(request_id),
            purpose TEXT NOT NULL CHECK(purpose IN ('chat','personal_mission','mission_query'))
         );
         CREATE TABLE IF NOT EXISTS channel_personal_mission_requests (
            request_id TEXT PRIMARY KEY REFERENCES channel_admissions(request_id),
            managed_ref TEXT NOT NULL UNIQUE,
            grant_id TEXT NOT NULL REFERENCES channel_personal_workspace_grants(grant_id),
            grant_revision INTEGER NOT NULL CHECK(grant_revision>0),
            operation TEXT NOT NULL CHECK(operation IN ('read_only','candidate_only')),
            source_fingerprint TEXT NOT NULL,
            intent_json TEXT,
            intent_sha256 TEXT,
            mission_id TEXT UNIQUE,
            CHECK((intent_sha256 IS NULL)=(intent_json IS NULL)),
            CHECK(mission_id IS NULL OR intent_json IS NOT NULL)
         );
         CREATE TABLE IF NOT EXISTS channel_personal_mission_executors (
            request_id TEXT PRIMARY KEY REFERENCES channel_personal_mission_requests(request_id),
            executor TEXT NOT NULL,
            source_session_id TEXT REFERENCES managed_sessions(session_id)
         );",
    )?;
    Ok(())
}

pub(super) fn ensure_executor_source_session(connection: &Connection) -> StoreResult<()> {
    fn has_source_session(connection: &Connection) -> rusqlite::Result<bool> {
        connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('channel_personal_mission_executors')
              WHERE name='source_session_id')",
            [],
            |row| row.get(0),
        )
    }
    if has_source_session(connection)? {
        return Ok(());
    }
    let tx = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    if !has_source_session(&tx)? {
        tx.execute(
            "ALTER TABLE channel_personal_mission_executors
             ADD COLUMN source_session_id TEXT REFERENCES managed_sessions(session_id)",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PersonalInboxPurpose {
    Chat,
    PersonalMission,
    MissionQuery,
}

impl PersonalInboxPurpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::PersonalMission => "personal_mission",
            Self::MissionQuery => "mission_query",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PersonalMissionRequest {
    pub(crate) request_id: String,
    pub(crate) managed_ref: String,
    pub(crate) grant: WorkspaceGrantRef,
    pub(crate) operation: WorkspaceOperationClass,
    pub(crate) mission_id: Option<String>,
    source_fingerprint: String,
    frozen: Option<FrozenMissionIntent>,
}

#[derive(Clone, Debug)]
pub(crate) struct FrozenMissionIntent {
    json: String,
    sha256: String,
}

impl PersonalMissionRequest {
    pub(crate) fn frozen_intent(&self) -> StoreResult<Option<MissionIntentInput>> {
        self.frozen
            .as_ref()
            .map(|intent| intent.decode(self))
            .transpose()
    }
}

impl FrozenMissionIntent {
    fn decode(&self, request: &PersonalMissionRequest) -> StoreResult<MissionIntentInput> {
        let input: MissionIntentInput = serde_json::from_str(&self.json)?;
        validate_intent_identity(request, &input)?;
        if self.sha256 != entry::fingerprint(&input)? {
            return Err("PERSONAL_MISSION_INTENT_INVALID".into());
        }
        Ok(input)
    }
}

impl LocalRunLedger {
    pub(crate) fn create_native_weixin_mission(
        &self,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        request_id: &str,
        now: i64,
    ) -> StoreResult<MissionView> {
        let workspace = {
            let mut connection = self.connection()?;
            let tx = connection.transaction()?;
            let request = required_request_on(&tx, request_id)?;
            let (source, root) = revalidate_source_on(self, &tx, owner, registry, &request, now)?;
            if source.provider_id != "weixin"
                || request.operation != WorkspaceOperationClass::CandidateOnly
            {
                return Err("PERSONAL_MISSION_SOURCE_INVALID".into());
            }
            let event = super::personal_turn_control::persisted_event(
                &tx,
                &source.instance_id,
                &source.external_event_id,
            )?;
            let (grant_id, objective) =
                crate::channels::personal_text_dispatch::parse_develop_command(&event.text)
                    .ok_or("PERSONAL_MISSION_SOURCE_INVALID")?;
            if grant_id != request.grant.grant_id {
                return Err("PERSONAL_MISSION_SOURCE_INVALID".into());
            }
            MissionIntentInput {
                idempotency_key: request.managed_ref,
                source_client: NATIVE_SOURCE_CLIENT.into(),
                source_reference: request_id.to_owned(),
                source_message_refs: vec![source.external_event_id],
                context_summary: String::new(),
                title: objective.chars().take(80).collect(),
                objective: objective.into(),
                workspace: crate::mission::MissionWorkspace {
                    root,
                    permission_mode: "workspace_write".into(),
                    execution_mode: "native_tools".into(),
                    adjustment_mode: crate::mission::MissionAdjustmentMode::ConfirmChanges,
                    read_scope: vec![".".into()],
                    write_scope: vec![".".into()],
                },
                acceptance_criteria: Vec::new(),
            }
        };
        self.freeze_personal_mission_intent(request_id, owner, registry, &workspace, now)?;
        let mission = entry::create(&workspace)?;
        self.link_personal_mission_receipt(request_id, &mission)?;
        Ok(mission)
    }

    /// Read before classifying a recovered event. History does not authorize a send or execution.
    pub(crate) fn personal_inbox_purpose(
        &self,
        request_id: &str,
    ) -> StoreResult<Option<PersonalInboxPurpose>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction()?;
        let result = read_purpose_on(&tx, request_id)?;
        tx.commit()?;
        Ok(result)
    }

    /// Personal chat enters through this path so chat and task share the same inbox fence.
    pub(crate) fn admit_personal_chat_event(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> StoreResult<AdmittedRequest> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&tx, lease, now)?;
        let request_id = inbound_request_id(&lease.instance_id, event_id)?;
        freeze_purpose_on(&tx, &request_id, PersonalInboxPurpose::Chat)?;
        let (created, mut admitted) = channel_bindings::admit_channel_event_on(
            &tx,
            providers,
            &lease.instance_id,
            event_id,
            ChannelAction::Chat,
            now,
        )?;
        require_personal_source(&admitted, lease)?;
        if created {
            if let Some(profile) =
                super::personal_chat_selection::selected_profile_before(self, &tx, &admitted)?
            {
                admitted.managed_session_id = profile.binding.session_id;
                tx.execute(
                    "UPDATE channel_admissions SET managed_session_id=?2,record_json=?3
                     WHERE request_id=?1",
                    params![
                        admitted.request_id,
                        admitted.managed_session_id,
                        serde_json::to_string(&admitted)?
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(admitted)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn queue_personal_mission_event(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        grant: &WorkspaceGrantRef,
        operation: WorkspaceOperationClass,
        now: i64,
    ) -> StoreResult<PersonalMissionRequest> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&tx, lease, now)?;
        let request_id = inbound_request_id(&lease.instance_id, event_id)?;
        freeze_purpose_on(&tx, &request_id, PersonalInboxPurpose::PersonalMission)?;
        let (_, admitted) = channel_bindings::admit_channel_event_on(
            &tx,
            providers,
            &lease.instance_id,
            event_id,
            ChannelAction::Chat,
            now,
        )?;
        require_personal_source(&admitted, lease)?;
        let mut request = PersonalMissionRequest {
            managed_ref: managed_reference(&request_id),
            source_fingerprint: source_fingerprint(&tx, &request_id)?,
            request_id,
            grant: grant.clone(),
            operation,
            mission_id: None,
            frozen: None,
        };
        if let Some(prior) = read_personal_mission_request_on(&tx, &request.request_id)? {
            if prior.grant != request.grant || prior.operation != request.operation {
                return Err("PERSONAL_MISSION_REQUEST_CONFLICT".into());
            }
            // Receipt recovery. A separately authorized consumer may revalidate it before use.
            if admitted.installation_id != owner.installation_id
                || admitted.local_principal_id != owner.local_principal_id
            {
                return Err("PERSONAL_MISSION_OWNER_MISMATCH".into());
            }
            request = prior;
        } else {
            let (_, root) = revalidate_source_on(self, &tx, owner, registry, &request, now)?;
            if let Some(profile) =
                super::personal_chat_selection::selected_profile_before(self, &tx, &admitted)?
            {
                if let PersonalChatExecutionScope::Workspace {
                    grant: pinned_grant,
                    canonical_root,
                    access,
                } = &profile.create_binding.scope
                {
                    if pinned_grant != grant || canonical_root != &root || *access != operation {
                        return Err("CHANNEL_WORKSPACE_GRANT_STALE".into());
                    }
                }
            }
            tx.execute(
                "INSERT INTO channel_personal_mission_requests
                 (request_id,managed_ref,grant_id,grant_revision,operation,source_fingerprint)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    request.request_id,
                    request.managed_ref,
                    grant.grant_id,
                    grant.revision,
                    operation_value(operation),
                    request.source_fingerprint
                ],
            )?;
            if admitted.provider_id == "weixin"
                && operation == WorkspaceOperationClass::CandidateOnly
            {
                let event = super::personal_turn_control::persisted_event(
                    &tx,
                    &admitted.instance_id,
                    &admitted.external_event_id,
                )?;
                if crate::channels::personal_text_dispatch::parse_develop_command(&event.text)
                    .is_some_and(|(id, _)| id == grant.grant_id)
                {
                    insert_native_weixin_target(self, &tx, &admitted)?;
                }
            }
        }
        tx.commit()?;
        Ok(request)
    }

    /// The host constructs the intent from the admitted source and validates its scoped
    /// inputs or candidate receipt before calling this method. Retry reads the stored intent.
    pub(crate) fn freeze_personal_mission_intent(
        &self,
        request_id: &str,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        input: &MissionIntentInput,
        now: i64,
    ) -> StoreResult<PersonalMissionRequest> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut request = required_request_on(&tx, request_id)?;
        let (source, source_root) =
            revalidate_source_on(self, &tx, owner, registry, &request, now)?;
        validate_intent_identity(&request, input)?;
        let same_root = crate::workspace_registry::paths_equal(&input.workspace.root, &source_root);
        if input.workspace.permission_mode != "workspace_write"
            || match (request.operation, input.source_client.as_str()) {
                (WorkspaceOperationClass::ReadOnly, _) => {
                    !same_root || !input.workspace.write_scope.is_empty()
                }
                (WorkspaceOperationClass::CandidateOnly, NATIVE_SOURCE_CLIENT) => {
                    !same_root
                        || input.workspace.execution_mode != "native_tools"
                        || input.workspace.adjustment_mode
                            != crate::mission::MissionAdjustmentMode::ConfirmChanges
                        || input.workspace.read_scope != ["."]
                        || input.workspace.write_scope != ["."]
                }
                (WorkspaceOperationClass::CandidateOnly, _) => same_root,
            }
        {
            return Err("PERSONAL_MISSION_INTENT_SCOPE_MISMATCH".into());
        }
        let json = serde_json::to_string(input)?;
        if let Some(previous) = &request.frozen {
            if previous.json != json {
                return Err("PERSONAL_MISSION_INTENT_CONFLICT".into());
            }
        } else {
            entry::validate(input)?;
            let sha256 = entry::fingerprint(input)?;
            if input.source_client == NATIVE_SOURCE_CLIENT {
                let already_pinned: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM channel_personal_mission_executors WHERE request_id=?1)",
                    [request_id],
                    |row| row.get(0),
                )?;
                // A request queued by an older version may still need its first pin.
                if !already_pinned {
                    insert_native_weixin_target(self, &tx, &source)?;
                }
            }
            tx.execute(
                "UPDATE channel_personal_mission_requests SET intent_json=?2,intent_sha256=?3
                 WHERE request_id=?1 AND intent_json IS NULL",
                params![request_id, json, sha256],
            )?;
            request.frozen = Some(FrozenMissionIntent { json, sha256 });
        }
        tx.commit()?;
        Ok(request)
    }

    /// Match a `mission::entry::{create,replay}` receipt to the frozen intent. This
    /// records history after a cross-database handoff, including after revocation.
    pub(crate) fn link_personal_mission_receipt(
        &self,
        request_id: &str,
        receipt: &MissionView,
    ) -> StoreResult<PersonalMissionRequest> {
        require_identifier("MISSION_ID", &receipt.mission_id)?;
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut request = required_request_on(&tx, request_id)?;
        let digest = &request
            .frozen
            .as_ref()
            .ok_or("PERSONAL_MISSION_INTENT_NOT_FROZEN")?
            .sha256;
        let handoff = receipt
            .handoff
            .as_ref()
            .ok_or("PERSONAL_MISSION_RECEIPT_MISMATCH")?;
        let intent = request
            .frozen_intent()?
            .ok_or("PERSONAL_MISSION_INTENT_NOT_FROZEN")?;
        if handoff.source_client != intent.source_client
            || handoff.idempotency_key != request.managed_ref
            || handoff.source_reference != request.request_id
            || handoff.request_sha256 != *digest
        {
            return Err("PERSONAL_MISSION_RECEIPT_MISMATCH".into());
        }
        if request.mission_id.as_deref() != Some(&receipt.mission_id) {
            if request.mission_id.is_some()
                || read_personal_mission_by_id_on(&tx, &receipt.mission_id)?.is_some()
            {
                return Err("PERSONAL_MISSION_LINK_CONFLICT".into());
            }
            tx.execute(
                "UPDATE channel_personal_mission_requests SET mission_id=?2
                 WHERE request_id=?1 AND mission_id IS NULL AND intent_sha256=?3",
                params![request_id, receipt.mission_id, digest],
            )?;
            request.mission_id = Some(receipt.mission_id.clone());
        }
        tx.commit()?;
        Ok(request)
    }
}

pub(crate) fn weixin_native_draft_target(
    mission: &MissionView,
    live: bool,
) -> StoreResult<crate::scheduler::scheduled_mission::ScheduledDraftTarget> {
    use crate::{channels::local_identity, store::paths::agent_home};

    let handoff = mission
        .handoff
        .as_ref()
        .ok_or("PERSONAL_MISSION_SOURCE_INVALID")?;
    let owner = local_identity::load(&agent_home())?.ok_or("PERSONAL_MISSION_SOURCE_INVALID")?;
    let ledger = LocalRunLedger::open_default()?;
    let mut connection = ledger.connection()?;
    let tx = connection.transaction()?;
    let request = required_request_on(&tx, &handoff.source_reference)?;
    let frozen = request
        .frozen
        .as_ref()
        .ok_or("PERSONAL_MISSION_INTENT_NOT_FROZEN")?;
    let intent = frozen.decode(&request)?;
    if request.mission_id.as_deref() != Some(&mission.mission_id)
        || handoff.idempotency_key != intent.idempotency_key
        || handoff.request_sha256 != frozen.sha256
        || handoff.source_client != NATIVE_SOURCE_CLIENT
        || intent.source_client != NATIVE_SOURCE_CLIENT
    {
        return Err("PERSONAL_MISSION_SOURCE_INVALID".into());
    }
    let source = if live {
        let registry = Registry::load()?;
        let now = chrono::Utc::now().timestamp();
        revalidate_source_on(&ledger, &tx, &owner, &registry, &request, now)?.0
    } else {
        channel_bindings::read_admission(&tx, &request.request_id)?
            .ok_or("PERSONAL_MISSION_SOURCE_INVALID")?
    };
    let endpoint = personal_endpoint_for_admission(&source);
    let (project_id, workspace_id, root) = native_candidate_grant_identity(
        &tx,
        &owner,
        &request.grant,
        &endpoint,
        source.instance_generation,
    )?;
    if source.provider_id != "weixin"
        || !crate::workspace_registry::paths_equal(&intent.workspace.root, &root)
    {
        return Err("PERSONAL_MISSION_SOURCE_INVALID".into());
    }
    let executor: String = tx.query_row(
        "SELECT executor FROM channel_personal_mission_executors WHERE request_id=?1",
        [&request.request_id],
        |row| row.get(0),
    )?;
    Ok(crate::scheduler::scheduled_mission::ScheduledDraftTarget {
        occurrence_id: request.request_id,
        mission_id: mission.mission_id.clone(),
        schedule_id: String::new(),
        project_id,
        workspace_id,
        workspace: intent.workspace,
        title: intent.title,
        objective: intent.objective,
        acceptance_criteria: intent.acceptance_criteria,
        frozen_target_sha256: frozen.sha256.clone(),
        personal_executor: Some(executor),
    })
}

fn insert_native_weixin_target(
    ledger: &LocalRunLedger,
    connection: &Connection,
    source: &AdmittedRequest,
) -> StoreResult<()> {
    let profile = match super::personal_chat_selection::selected_profile_before(
        ledger, connection, source,
    )? {
        Some(profile) => profile,
        None => super::channel_session_profiles::read_owned_profile(
            ledger,
            connection,
            &source.managed_session_id,
            &source.installation_id,
            &source.local_principal_id,
        )?
        .ok_or("PERSONAL_MISSION_SOURCE_INVALID")?,
    };
    let executor = match profile.binding.runtime_provider.as_str() {
        crate::runtime::PROVIDER_CODEX => crate::runtime::PROVIDER_CODEX,
        crate::session_service::runtime::claude::PROVIDER => "acp.claude",
        crate::session_service::runtime::deepseek_harness::PROVIDER => "acp.deepseek-harness",
        _ => return Err("PERSONAL_MISSION_SOURCE_INVALID".into()),
    };
    connection.execute(
        "INSERT INTO channel_personal_mission_executors(request_id,executor,source_session_id)
         VALUES(?1,?2,?3)",
        params![source.request_id, executor, profile.binding.session_id],
    )?;
    Ok(())
}

/// All `_on` reads are historical unless the caller explicitly uses revalidation.
pub(super) fn read_personal_mission_request_on(
    connection: &Connection,
    request_id: &str,
) -> StoreResult<Option<PersonalMissionRequest>> {
    require_identifier("REQUEST_ID", request_id)?;
    read_request_by(connection, "request_id", request_id)
}

pub(super) fn read_personal_mission_by_id_on(
    connection: &Connection,
    mission_id: &str,
) -> StoreResult<Option<PersonalMissionRequest>> {
    require_identifier("MISSION_ID", mission_id)?;
    read_request_by(connection, "mission_id", mission_id)
}

pub(super) fn read_personal_mission_by_ref_on(
    connection: &Connection,
    managed_ref: &str,
) -> StoreResult<Option<PersonalMissionRequest>> {
    if !managed_ref
        .strip_prefix(REFERENCE_PREFIX)
        .is_some_and(|value| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
    {
        return Err("PERSONAL_MISSION_REFERENCE_INVALID".into());
    }
    read_request_by(connection, "managed_ref", managed_ref)
}

/// A fresh registry and the caller's existing transaction are required. A query's own
/// admitted endpoint must be checked separately against the returned source admission.
pub(super) fn revalidate_personal_mission_request_on(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    owner: &LocalChannelIdentity,
    registry: &Registry,
    request_id: &str,
    now: i64,
) -> StoreResult<(PersonalMissionRequest, AdmittedRequest)> {
    let request = required_request_on(tx, request_id)?;
    let (admitted, _) = revalidate_source_on(ledger, tx, owner, registry, &request, now)?;
    Ok((request, admitted))
}

pub(super) fn read_purpose_on(
    connection: &Connection,
    request_id: &str,
) -> StoreResult<Option<PersonalInboxPurpose>> {
    require_identifier("REQUEST_ID", request_id)?;
    let purpose: Option<String> = connection
        .query_row(
            "SELECT purpose FROM channel_inbox_purpose WHERE request_id=?1",
            [request_id],
            |row| row.get(0),
        )
        .optional()?;
    match purpose.as_deref() {
        Some("chat") => Ok(Some(PersonalInboxPurpose::Chat)),
        Some("personal_mission") => Ok(Some(PersonalInboxPurpose::PersonalMission)),
        Some("mission_query") => Ok(Some(PersonalInboxPurpose::MissionQuery)),
        Some(_) => Err("PERSONAL_MISSION_PURPOSE_INVALID".into()),
        None if channel_bindings::read_admission(connection, request_id)?.is_some() => {
            Ok(Some(PersonalInboxPurpose::Chat))
        }
        None => Ok(None),
    }
}

pub(super) fn freeze_purpose_on(
    tx: &Connection,
    request_id: &str,
    expected: PersonalInboxPurpose,
) -> StoreResult<()> {
    match read_purpose_on(tx, request_id)? {
        Some(prior) if prior == expected => Ok(()),
        Some(_) => Err("PERSONAL_MISSION_PURPOSE_CONFLICT".into()),
        None => {
            tx.execute(
                "INSERT INTO channel_inbox_purpose(request_id,purpose) VALUES (?1,?2)",
                params![request_id, expected.as_str()],
            )?;
            Ok(())
        }
    }
}

fn require_personal_source(
    admission: &AdmittedRequest,
    lease: &ChannelReceiverLease,
) -> StoreResult<()> {
    if admission.instance_id != lease.instance_id
        || admission.instance_generation != lease.generation
        || admission.provider_id != lease.provider_id
        || admission.realm != ChannelRealm::Personal
        || admission.action != ChannelAction::Chat
    {
        return Err("PERSONAL_MISSION_SOURCE_INVALID".into());
    }
    Ok(())
}

fn revalidate_source_on(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    owner: &LocalChannelIdentity,
    registry: &Registry,
    request: &PersonalMissionRequest,
    now: i64,
) -> StoreResult<(AdmittedRequest, String)> {
    let admitted = channel_bindings::revalidate_channel_admission_on(tx, &request.request_id, now)?;
    if read_purpose_on(tx, &request.request_id)? != Some(PersonalInboxPurpose::PersonalMission)
        || admitted.action != ChannelAction::Chat
        || admitted.realm != ChannelRealm::Personal
        || admitted.installation_id != owner.installation_id
        || admitted.local_principal_id != owner.local_principal_id
        || admitted.delegated_user_id.is_some()
        || admitted.workspace_ref.is_some()
        || admitted.reply_target.instance_id != admitted.instance_id
        || admitted.reply_target.external_thread_id.is_some()
        || source_fingerprint(tx, &request.request_id)? != request.source_fingerprint
    {
        return Err("PERSONAL_MISSION_SOURCE_INVALID".into());
    }
    let endpoint = personal_endpoint_for_admission(&admitted);
    let root = resolve_channel_workspace_grant_on(
        ledger,
        tx,
        owner,
        &request.grant,
        &endpoint,
        admitted.instance_generation,
        registry,
        request.operation,
        now,
    )?;
    Ok((admitted, root))
}

pub(super) fn personal_endpoint_for_admission(admitted: &AdmittedRequest) -> EndpointBinding {
    EndpointBinding {
        instance_id: admitted.instance_id.clone(),
        external_conversation_id: admitted.reply_target.external_conversation_id.clone(),
        external_thread_id: None,
        external_sender_id: admitted.reply_target.external_recipient_id.clone(),
        principal_binding_id: admitted.principal_binding_id.clone(),
        principal_binding_revision: admitted.principal_binding_revision,
        revision: admitted.endpoint_revision,
        realm: ChannelRealm::Personal,
        managed_session_id: admitted.managed_session_id.clone(),
        workspace_ref: None,
    }
}

fn required_request_on(
    connection: &Connection,
    request_id: &str,
) -> StoreResult<PersonalMissionRequest> {
    read_personal_mission_request_on(connection, request_id)?
        .ok_or_else(|| "PERSONAL_MISSION_REQUEST_NOT_FOUND".into())
}

fn read_request_by(
    connection: &Connection,
    column: &'static str,
    value: &str,
) -> StoreResult<Option<PersonalMissionRequest>> {
    // Column is chosen only by the three typed lookup methods above.
    let sql = format!(
        "SELECT request_id,managed_ref,grant_id,grant_revision,operation,source_fingerprint,intent_json,intent_sha256,mission_id
         FROM channel_personal_mission_requests WHERE {column}=?1"
    );
    let row = connection
        .query_row(&sql, [value], |row| {
            Ok((
                row.get(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
            ))
        })
        .optional()?;
    row.map(
        |(
            request_id,
            managed_ref,
            grant_id,
            revision,
            operation,
            source_fingerprint,
            json,
            sha256,
            mission_id,
        )| {
            let request_id: String = request_id;
            if managed_ref != managed_reference(&request_id) || source_fingerprint.is_empty() {
                return Err("PERSONAL_MISSION_RECORD_INVALID".into());
            }
            let frozen = match (json, sha256) {
                (None, None) if mission_id.is_none() => None,
                (Some(json), Some(sha256)) => Some(FrozenMissionIntent { json, sha256 }),
                _ => return Err("PERSONAL_MISSION_RECORD_INVALID".into()),
            };
            let operation = match operation.as_str() {
                "read_only" => WorkspaceOperationClass::ReadOnly,
                "candidate_only" => WorkspaceOperationClass::CandidateOnly,
                _ => return Err("PERSONAL_MISSION_RECORD_INVALID".into()),
            };
            let request = PersonalMissionRequest {
                request_id,
                managed_ref,
                grant: WorkspaceGrantRef { grant_id, revision },
                operation,
                mission_id,
                source_fingerprint,
                frozen,
            };
            request.frozen_intent()?;
            Ok(request)
        },
    )
    .transpose()
}

fn operation_value(operation: WorkspaceOperationClass) -> &'static str {
    match operation {
        WorkspaceOperationClass::ReadOnly => "read_only",
        WorkspaceOperationClass::CandidateOnly => "candidate_only",
    }
}

fn source_fingerprint(connection: &Connection, request_id: &str) -> StoreResult<String> {
    Ok(connection.query_row(
        "SELECT fingerprint FROM channel_inbox WHERE request_id=?1",
        [request_id],
        |row| row.get(0),
    )?)
}

fn managed_reference(request_id: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"personal-mission-request.v1\0");
    digest.update(request_id.as_bytes());
    format!("{REFERENCE_PREFIX}{:x}", digest.finalize())
}

fn validate_intent_identity(
    request: &PersonalMissionRequest,
    input: &MissionIntentInput,
) -> StoreResult<()> {
    let source_allowed = input.source_client == SOURCE_CLIENT
        || (request.operation == WorkspaceOperationClass::CandidateOnly
            && input.source_client == NATIVE_SOURCE_CLIENT);
    if !source_allowed
        || input.source_reference != request.request_id
        || input.idempotency_key != request.managed_ref
    {
        return Err("PERSONAL_MISSION_INTENT_IDENTITY_MISMATCH".into());
    }
    Ok(())
}

/// The generic workflow and model planner have no personal IM invocation
/// authority. A dedicated host executor is required to advance this source.
pub(crate) fn require_generic_mission_runtime(mission: &MissionView) -> StoreResult<()> {
    if mission
        .handoff
        .as_ref()
        .is_some_and(|handoff| handoff.source_client == SOURCE_CLIENT)
    {
        return Err("PERSONAL_IM_FIXED_RUNTIME_REQUIRED".into());
    }
    Ok(())
}
