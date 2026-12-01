//! Read only the state of a Mission owned by the same active channel binding.

use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    channel_bindings::{admit_channel_event_on, read_endpoint, revalidate_channel_admission_on},
    channel_records::{
        read_delivery, require_live_lease, ChannelDeliveryAuthorization, ChannelDeliveryIntent,
        ChannelDeliveryRecord, ChannelInboxRecord, ChannelReceiverLease,
    },
    channel_workspace_grants::WorkspaceOperationClass,
    personal_mission_request_store::{
        freeze_purpose_on, read_personal_mission_by_ref_on, read_purpose_on,
        revalidate_personal_mission_request_on, PersonalInboxPurpose, PersonalMissionRequest,
    },
    LocalRunLedger,
};
use crate::channels::{
    contracts::{
        inbound_request_id, AdmittedRequest, ChannelAction, ChannelRealm, InboundEvent, ReplyTarget,
    },
    local_identity::LocalChannelIdentity,
    personal_text_dispatch::develop_needs_objective,
    presentation::{render_reply, ReplyBody, ReplyTextLimit},
    registry::ProviderRegistry,
};
use crate::mission::{entry::MissionIntentInput, MissionStatus, MissionStore};
use crate::workspace_registry::Registry;

pub(crate) const QUERY_UNAVAILABLE: &str = "CHANNEL_PERSONAL_MISSION_QUERY_UNAVAILABLE";
const DENIED: &str = QUERY_UNAVAILABLE;

const WORKSPACE_SELECTION: &str =
    "请在 HiMind 桌面的个人消息设置中选择已授权目录，复制对应命令后重新发送。";
const DEVELOP_OBJECTIVE_REQUIRED: &str =
    "开发命令缺少任务描述。请在原命令后加一个空格和任务描述，然后整条重新发送。";

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct PersonalMissionStatus {
    pub(crate) mission_ref: String,
    pub(crate) status: MissionStatus,
}

struct QuerySnapshot {
    query: AdmittedRequest,
    mission_id: String,
    intent: MissionIntentInput,
}

type QueryResult<T> = Result<T, Box<dyn std::error::Error>>;

pub(super) fn migrate(connection: &Connection) -> QueryResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_personal_mission_query_receipts(
            request_id TEXT PRIMARY KEY REFERENCES channel_admissions(request_id),
            mission_ref TEXT NOT NULL,
            mission_id TEXT NOT NULL REFERENCES channel_personal_mission_requests(mission_id),
            mission_status TEXT NOT NULL
        );",
    )?;
    Ok(())
}

impl LocalRunLedger {
    /// Reserve the query use of an inbound event in the same transaction as
    /// its admission. Replays cannot turn an earlier chat into a query.
    pub(crate) fn admit_personal_mission_query_event(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> QueryResult<AdmittedRequest> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&tx, lease, now)?;
        let request_id = inbound_request_id(&lease.instance_id, event_id)?;
        freeze_purpose_on(&tx, &request_id, PersonalInboxPurpose::MissionQuery)?;
        let (_, admitted) = admit_channel_event_on(
            &tx,
            providers,
            &lease.instance_id,
            event_id,
            ChannelAction::Query,
            now,
        )?;
        if admitted.instance_generation != lease.generation
            || admitted.provider_id != lease.provider_id
            || admitted.realm != ChannelRealm::Personal
            || admitted.delegated_user_id.is_some()
            || admitted.workspace_ref.is_some()
        {
            return Err(DENIED.into());
        }
        let current = live_query_on(&tx, &request_id, now)?;
        if current != admitted {
            return Err(DENIED.into());
        }
        tx.commit()?;
        Ok(admitted)
    }

    /// A file request must come from the exact paired endpoint of the linked task.
    /// Both the request and its originating grant are rechecked on every attempt.
    pub(super) fn resolve_personal_mission_files_request_on(
        &self,
        tx: &Transaction<'_>,
        owner: &LocalChannelIdentity,
        workspaces: &Registry,
        request_id: &str,
        now: i64,
    ) -> QueryResult<(AdmittedRequest, PersonalMissionRequest)> {
        let admission = live_query_on(tx, request_id, now)?;
        let source_json: String = tx.query_row(
            "SELECT event_json FROM channel_inbox WHERE request_id=?1",
            [request_id],
            |r| r.get(0),
        )?;
        let source: InboundEvent = serde_json::from_str(&source_json)?;
        let reference = parse_files_command(&source.text).ok_or(DENIED)?;
        let linked = read_personal_mission_by_ref_on(tx, reference)?.ok_or(DENIED)?;
        let (current, origin) = revalidate_personal_mission_request_on(
            self,
            tx,
            owner,
            workspaces,
            &linked.request_id,
            now,
        )?;
        require_same_mission_scope(&origin, &admission)?;
        if current.managed_ref != reference || current.mission_id.is_none() {
            return Err(DENIED.into());
        }
        Ok((admission, current))
    }

    /// Read the canonical Mission record after resolving the host-owned link.
    /// Recheck the channel scope after the read, before returning an allowlisted
    /// projection. A delayed outbox delivery must revalidate again before send.
    pub(crate) fn query_personal_mission_status(
        &self,
        missions: &MissionStore,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        query_request_id: &str,
        mission_ref: &str,
        mut now: impl FnMut() -> i64,
    ) -> QueryResult<PersonalMissionStatus> {
        let mut snapshot = |tx: &Transaction<'_>| {
            self.personal_mission_query_snapshot(
                tx,
                owner,
                registry,
                query_request_id,
                mission_ref,
                now(),
            )
        };

        let mut connection = self.connection()?;
        let first_read = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let initial = snapshot(&first_read).map_err(|_| DENIED)?;
        first_read.commit()?;
        let mission = missions.get(&initial.mission_id).map_err(|_| DENIED)?;
        let handoff = mission.handoff.as_ref().ok_or(DENIED)?;
        if mission.mission_id != initial.mission_id
            || handoff.idempotency_key != initial.intent.idempotency_key
            || handoff.source_client != initial.intent.source_client
            || handoff.source_reference != initial.intent.source_reference
            || mission.workspace != initial.intent.workspace
        {
            return Err(DENIED.into());
        }
        let freeze = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = snapshot(&freeze).map_err(|_| DENIED)?;
        if current.query != initial.query
            || current.mission_id != initial.mission_id
            || serde_json::to_vec(&current.intent)? != serde_json::to_vec(&initial.intent)?
        {
            return Err(DENIED.into());
        }
        // Freeze the observation first so a retried event keeps the same text
        // and outbox identity even when the Mission has advanced.
        freeze.execute(
            "INSERT INTO channel_personal_mission_query_receipts(
                 request_id,mission_ref,mission_id,mission_status
             ) VALUES (?1,?2,?3,?4) ON CONFLICT(request_id) DO NOTHING",
            params![
                query_request_id,
                mission_ref,
                current.mission_id,
                mission.status.as_str()
            ],
        )?;
        let (previous_ref, previous_id, status): (String, String, String) = freeze.query_row(
            "SELECT mission_ref,mission_id,mission_status
             FROM channel_personal_mission_query_receipts WHERE request_id=?1",
            [query_request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if previous_ref != mission_ref || previous_id != current.mission_id {
            return Err(DENIED.into());
        }
        freeze.commit()?;
        Ok(PersonalMissionStatus {
            mission_ref: mission_ref.into(),
            status: MissionStatus::parse(&status)?,
        })
    }

    fn personal_mission_query_snapshot(
        &self,
        tx: &Transaction<'_>,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        request_id: &str,
        mission_ref: &str,
        now: i64,
    ) -> QueryResult<QuerySnapshot> {
        let query = live_query_on(tx, request_id, now)?;
        let event_json: String = tx.query_row(
            "SELECT event_json FROM channel_inbox WHERE request_id=?1",
            [request_id],
            |row| row.get(0),
        )?;
        let event: InboundEvent = serde_json::from_str(&event_json)?;
        if parse_status_command(&event.text) != Some(mission_ref) {
            return Err(DENIED.into());
        }
        let linked = read_personal_mission_by_ref_on(tx, mission_ref)?.ok_or(DENIED)?;
        let (current, origin) = revalidate_personal_mission_request_on(
            self,
            tx,
            owner,
            registry,
            &linked.request_id,
            now,
        )?;
        require_same_mission_scope(&origin, &query)?;
        let intent = current.frozen_intent()?.ok_or(DENIED)?;
        let mission_id = current.mission_id.ok_or(DENIED)?;
        Ok(QuerySnapshot {
            query,
            mission_id,
            intent,
        })
    }

    /// Persist reply parts for a result already frozen by the query service.
    /// A transport cannot change the body or clearance when it submits a part.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reserve_personal_mission_reply(
        &self,
        lease: &ChannelReceiverLease,
        inbox: &ChannelInboxRecord,
        owner: &LocalChannelIdentity,
        workspaces: &Registry,
        providers: &ProviderRegistry,
        text_limit: ReplyTextLimit,
        now: i64,
    ) -> QueryResult<Vec<ChannelDeliveryRecord>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction()?;
        require_live_lease(&tx, lease, now)?;
        let parts = self.personal_mission_reply_parts(
            &tx,
            owner,
            workspaces,
            providers,
            &inbox.request_id,
            text_limit,
            now,
        )?;
        if inbox.event.instance_id != lease.instance_id
            || inbox.event.generation != lease.generation
            || parts.iter().any(|part| {
                part.target.instance_id != lease.instance_id
                    || part.instance_generation != lease.generation
            })
        {
            return Err(DENIED.into());
        }
        tx.commit()?;
        parts
            .iter()
            .map(|p| self.reserve_channel_delivery(p).map(|(_, record)| record))
            .collect()
    }

    /// Once a query reply enters Sending, the transport must settle that exact
    /// attempt. A revocation committed before this boundary denies submission.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_personal_mission_delivery(
        &self,
        lease: &ChannelReceiverLease,
        delivery_id: &str,
        expected_attempt: u64,
        owner: &LocalChannelIdentity,
        workspaces: &Registry,
        providers: &ProviderRegistry,
        text_limit: ReplyTextLimit,
        now: i64,
    ) -> QueryResult<ChannelDeliveryRecord> {
        self.begin_channel_delivery_checked(lease, now, delivery_id, expected_attempt, |tx, row| {
            let request_id = inbound_request_id(&lease.instance_id, &row.intent.source_event_id)?;
            let parts = match self.personal_mission_reply_parts(
                tx,
                owner,
                workspaces,
                providers,
                &request_id,
                text_limit,
                now,
            ) {
                Ok(parts) => parts,
                Err(error) if error.to_string() == DENIED => {
                    return Ok(ChannelDeliveryAuthorization::NoLongerAuthorized);
                }
                Err(error) => return Err(error),
            };
            if !parts.contains(&row.intent) {
                return Ok(ChannelDeliveryAuthorization::NoLongerAuthorized);
            }
            Ok(ChannelDeliveryAuthorization::Submit)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn personal_mission_reply_parts(
        &self,
        tx: &Transaction<'_>,
        owner: &LocalChannelIdentity,
        workspaces: &Registry,
        providers: &ProviderRegistry,
        request_id: &str,
        text_limit: ReplyTextLimit,
        now: i64,
    ) -> QueryResult<Vec<ChannelDeliveryIntent>> {
        let (source, prefix, text) = match read_purpose_on(tx, request_id)? {
            Some(PersonalInboxPurpose::MissionQuery) => {
                let event_json: String = tx.query_row(
                    "SELECT event_json FROM channel_inbox WHERE request_id=?1",
                    [request_id],
                    |row| row.get(0),
                )?;
                let event: InboundEvent = serde_json::from_str(&event_json)?;
                if crate::channels::personal_text_dispatch::is_workspace_command(&event.text) {
                    let source = live_query_on(tx, request_id, now).map_err(|_| DENIED)?;
                    if source.provider_id != "weixin"
                        || source.installation_id != owner.installation_id
                        || source.local_principal_id != owner.local_principal_id
                        || event.conversation_kind
                            != crate::channels::contracts::ConversationKind::Direct
                        || event.instance_id != source.instance_id
                        || event.generation != source.instance_generation
                        || event.external_event_id != source.external_event_id
                        || event.external_sender_id != source.reply_target.external_recipient_id
                        || event.external_conversation_id
                            != source.reply_target.external_conversation_id
                        || source.reply_target.external_thread_id.is_some()
                        || event.external_thread_id.is_some()
                        || !event.attachment_handles.is_empty()
                    {
                        return Err(DENIED.into());
                    }
                    let text = if develop_needs_objective(&event.text) {
                        let provider = providers.get(&source.provider_id).ok_or(DENIED)?;
                        let legacy = render_reply(
                            provider,
                            text_limit,
                            ReplyBody::Text(WORKSPACE_SELECTION),
                        )?;
                        let first_id =
                            mission_reply_id("imworkspace", request_id, 0, &source.reply_target)?;
                        // A reply reserved before the wording change must retain its payload.
                        if read_delivery(tx, &first_id)?.is_some_and(|existing| {
                            legacy
                                .first()
                                .is_some_and(|part| existing.intent.text == part.text)
                        }) {
                            WORKSPACE_SELECTION
                        } else {
                            DEVELOP_OBJECTIVE_REQUIRED
                        }
                    } else {
                        WORKSPACE_SELECTION
                    };
                    (source, "imworkspace", text.into())
                } else {
                    let (source, status) =
                        self.frozen_mission_query_receipt(tx, owner, workspaces, request_id, now)?;
                    (
                        source,
                        "imstatus",
                        format!("任务状态：{}", status_label(status)),
                    )
                }
            }
            Some(PersonalInboxPurpose::PersonalMission) => {
                let (request, source) = revalidate_personal_mission_request_on(
                    self, tx, owner, workspaces, request_id, now,
                )
                .map_err(|_| DENIED)?;
                let event_json: String = tx.query_row(
                    "SELECT event_json FROM channel_inbox WHERE request_id=?1",
                    [request_id],
                    |row| row.get(0),
                )?;
                let event: InboundEvent = serde_json::from_str(&event_json)?;
                if request.mission_id.is_none() || request.frozen_intent()?.is_none() {
                    return Err(DENIED.into());
                }
                use crate::channels::personal_text_dispatch::{
                    parse_check_command, parse_develop_command, parse_index_command,
                };
                let grant = Some(request.grant.grant_id.as_str());
                if parse_index_command(&event.text) == grant {
                    (
                        source.clone(),
                        "imindex",
                        format!(
                            "资料索引任务已创建。请在桌面确认并检查验收。\n查询进度：/status {}{}",
                            request.managed_ref,
                            if providers
                                .get(&source.provider_id)
                                .is_some_and(|provider| provider
                                    .capabilities
                                    .content_kinds
                                    .contains(&crate::channels::contracts::ContentKind::File))
                            {
                                format!("\n验收通过后领取：/files {}", request.managed_ref)
                            } else {
                                String::new()
                            }
                        ),
                    )
                } else if parse_check_command(&event.text) == grant {
                    (
                        source,
                        "imcheck",
                        format!(
                            "目录检查任务已创建。请在桌面确认。\n查询进度：/status {}",
                            request.managed_ref
                        ),
                    )
                } else if parse_develop_command(&event.text).map(|(grant_id, _)| grant_id) == grant
                    && request.operation == WorkspaceOperationClass::CandidateOnly
                {
                    (
                        source,
                        "imdevelop",
                        format!(
                            "开发任务已创建。请在桌面准备候选工作区并确认计划。\n查询进度：/status {}",
                            request.managed_ref
                        ),
                    )
                } else {
                    return Err(DENIED.into());
                }
            }
            _ => return Err(DENIED.into()),
        };
        let provider = providers.get(&source.provider_id).ok_or(DENIED)?;
        let context_handle: Option<String> = tx.query_row(
            "SELECT c.context_handle FROM channel_inbox i
             LEFT JOIN channel_inbox_reply_contexts c USING(instance_id, external_event_id)
             WHERE i.request_id=?1",
            [request_id],
            |row| row.get(0),
        )?;
        let parts = render_reply(provider, text_limit, ReplyBody::Text(&text))?;
        parts
            .into_iter()
            .enumerate()
            .map(|(part, body)| {
                let part_index = u32::try_from(part)?;
                let id = mission_reply_id(prefix, request_id, part_index, &source.reply_target)?;
                Ok(ChannelDeliveryIntent {
                    delivery_id: id.clone(),
                    client_message_id: id,
                    source_event_id: source.external_event_id.clone(),
                    part_index,
                    instance_generation: source.instance_generation,
                    target: source.reply_target.clone(),
                    text: body.text.into(),
                    attachment_handles: Vec::new(),
                    sealed_context_handle: context_handle.clone(),
                })
            })
            .collect()
    }

    fn frozen_mission_query_receipt(
        &self,
        tx: &Transaction<'_>,
        owner: &LocalChannelIdentity,
        workspaces: &Registry,
        request_id: &str,
        now: i64,
    ) -> QueryResult<(AdmittedRequest, MissionStatus)> {
        let (mission_ref, mission_id, status): (String, String, String) = tx.query_row(
            "SELECT mission_ref, mission_id, mission_status
             FROM channel_personal_mission_query_receipts WHERE request_id=?1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let live = self
            .personal_mission_query_snapshot(tx, owner, workspaces, request_id, &mission_ref, now)
            .map_err(|_| DENIED)?;
        if mission_id != live.mission_id {
            return Err(DENIED.into());
        }
        Ok((live.query, MissionStatus::parse(&status)?))
    }
}

fn mission_reply_id(
    prefix: &str,
    request_id: &str,
    part_index: u32,
    target: &ReplyTarget,
) -> serde_json::Result<String> {
    let encoded = serde_json::to_vec(&(request_id, part_index, target))?;
    Ok(format!("{prefix}-{:x}", Sha256::digest(encoded)))
}

fn status_label(status: MissionStatus) -> &'static str {
    match status {
        MissionStatus::Draft => "草稿",
        MissionStatus::AwaitingAssignment => "待指派",
        MissionStatus::Planned => "已规划",
        MissionStatus::AwaitingConfirmation => "待确认",
        MissionStatus::Active => "执行中",
        MissionStatus::Waiting => "等待回应",
        MissionStatus::Completed => "已完成",
        MissionStatus::Failed => "执行失败",
        MissionStatus::Canceled => "已取消",
    }
}

pub(crate) fn parse_status_command(text: &str) -> Option<&str> {
    let mut parts = text.split_ascii_whitespace();
    let (Some("/status"), Some(mission_ref), None) = (parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    Some(mission_ref)
}

pub(crate) fn parse_files_command(text: &str) -> Option<&str> {
    let mut words = text.split_ascii_whitespace();
    let (Some("/files"), Some(reference), None) = (words.next(), words.next(), words.next()) else {
        return None;
    };
    let hex = reference.strip_prefix("personal-mission:")?;
    (hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then_some(reference)
}

pub(super) fn live_query_on(
    tx: &Transaction<'_>,
    request_id: &str,
    now: i64,
) -> QueryResult<AdmittedRequest> {
    if read_purpose_on(tx, request_id)? != Some(PersonalInboxPurpose::MissionQuery) {
        return Err(DENIED.into());
    }
    let query = revalidate_channel_admission_on(tx, request_id, now)?;
    if query.action != ChannelAction::Query
        || query.realm != ChannelRealm::Personal
        || query.delegated_user_id.is_some()
        || query.workspace_ref.is_some()
    {
        return Err(DENIED.into());
    }
    let target = &query.reply_target;
    let endpoint = read_endpoint(
        tx,
        &query.instance_id,
        &target.external_conversation_id,
        target.external_thread_id.as_deref(),
        &target.external_recipient_id,
    )?
    .ok_or(DENIED)?;
    if endpoint.revision != query.endpoint_revision
        || endpoint.managed_session_id != query.managed_session_id
        || endpoint.principal_binding_id != query.principal_binding_id
        || endpoint.principal_binding_revision != query.principal_binding_revision
        || endpoint.workspace_ref != query.workspace_ref
        || endpoint.realm != query.realm
    {
        return Err(DENIED.into());
    }
    Ok(query)
}

/// Both admissions must be revalidated from the ledger in the same operation.
/// The caller must also check the current endpoint and the frozen workspace
/// grant of the original Mission request before reading or publishing a status.
pub(super) fn require_same_mission_scope(
    origin: &AdmittedRequest,
    query: &AdmittedRequest,
) -> Result<(), &'static str> {
    require_same_mission_scope_for_action(origin, query, ChannelAction::Query)
}

pub(super) fn require_same_mission_scope_for_action(
    origin: &AdmittedRequest,
    query: &AdmittedRequest,
    action: ChannelAction,
) -> Result<(), &'static str> {
    if origin.request_id == query.request_id
        || query.action != action
        || !matches!(
            origin.action,
            ChannelAction::Chat | ChannelAction::CreateMission
        )
        || query.realm != ChannelRealm::Personal
        || origin.realm != query.realm
        || origin.delegated_user_id.is_some()
        || query.delegated_user_id.is_some()
        || origin.installation_id != query.installation_id
        || origin.provider_id != query.provider_id
        || origin.instance_id != query.instance_id
        || origin.instance_generation != query.instance_generation
        || origin.local_principal_id != query.local_principal_id
        || origin.principal_binding_id != query.principal_binding_id
        || origin.principal_binding_revision != query.principal_binding_revision
        || origin.endpoint_revision != query.endpoint_revision
        || origin.managed_session_id != query.managed_session_id
        || origin.workspace_ref != query.workspace_ref
        || origin.reply_target != query.reply_target
        || query.reply_target.external_thread_id.is_some()
    {
        return Err(DENIED);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::CHANNEL_PROTOCOL_VERSION;

    fn admitted(provider: &str, action: ChannelAction, request_id: &str) -> AdmittedRequest {
        AdmittedRequest {
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            request_id: request_id.into(),
            installation_id: "test-installation".into(),
            provider_id: provider.into(),
            instance_id: "test-instance".into(),
            instance_generation: 3,
            external_event_id: format!("{request_id}-event"),
            principal_binding_id: "test-principal".into(),
            principal_binding_revision: 4,
            endpoint_revision: 5,
            local_principal_id: "local-owner".into(),
            delegated_user_id: None,
            realm: ChannelRealm::Personal,
            workspace_ref: None,
            managed_session_id: "managed:test".into(),
            action,
            reply_target: ReplyTarget {
                instance_id: "test-instance".into(),
                external_conversation_id: "test-conversation".into(),
                external_thread_id: None,
                external_recipient_id: "test-recipient".into(),
            },
        }
    }

    #[test]
    fn provider_registration_name_does_not_change_owned_mission_query_rules() {
        for provider in ["weixin", "fixture.loopback"] {
            let origin = admitted(provider, ChannelAction::Chat, "test-origin");
            let query = admitted(provider, ChannelAction::Query, "test-query");
            assert_eq!(require_same_mission_scope(&origin, &query), Ok(()));
        }
    }

    #[test]
    fn querying_from_another_session_or_permission_revision_is_denied() {
        let origin = admitted("fixture.loopback", ChannelAction::Chat, "test-origin");
        let query = admitted("fixture.loopback", ChannelAction::Query, "test-query");
        for mutate in [
            (|value: &mut AdmittedRequest| value.instance_generation += 1)
                as fn(&mut AdmittedRequest),
            |value| value.endpoint_revision += 1,
            |value| value.principal_binding_revision += 1,
            |value| value.managed_session_id = "managed:other".into(),
            |value| value.reply_target.external_conversation_id = "other-conversation".into(),
            |value| value.workspace_ref = Some("other-workspace".into()),
            |value| value.action = ChannelAction::Chat,
            |value| value.local_principal_id = "other-owner".into(),
            |value| {
                value.realm = ChannelRealm::Organization {
                    connection_id: "org".into(),
                }
            },
        ] {
            let mut wrong = query.clone();
            mutate(&mut wrong);
            assert_eq!(require_same_mission_scope(&origin, &wrong), Err(DENIED));
        }
    }
}
