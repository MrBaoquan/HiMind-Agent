//! A persisted Workflow question may use only the original personal Mission's reply route.
use super::{
    ChannelDeliveryIntent, ChannelDeliveryRecord, ChannelReceiverLease, DeliveryLane, StoreResult,
};
use crate::{
    agent_core_contracts::{LocalRunStatus, RunPauseKind, RuntimeEvent, RuntimeEventType},
    channels::{
        contracts::{ChannelRealm, ConversationKind},
        local_identity::LocalChannelIdentity,
    },
    mission::{MissionStore, TaskStatus},
    store::local_runs::{
        personal_mission_response::{denied_answer, PersonalMissionResponses},
        LocalRunLedger,
    },
    workspace_registry::Registry,
};
use rusqlite::{params, OptionalExtension, Transaction};

pub(crate) const DELIVERY_PREFIX: &str = "imtaskquestion-v1-";
pub(in crate::store::local_runs) const ANSWER_FEEDBACK_PREFIX: &str = "imtaskquestion-v1-answer-";
const PAGE_SIZE: usize = 12;
const PROMPT_LIMIT: usize = 300;

pub(crate) fn enqueue_waiting_questions(
    ledger: &LocalRunLedger,
    lease: &ChannelReceiverLease,
    owner: &LocalChannelIdentity,
    cursor: &mut i64,
    now: i64,
) -> StoreResult<bool> {
    let missions = MissionStore::open_default()?;
    let workspaces = Registry::load()?;
    let responses = PersonalMissionResponses {
        ledger,
        missions: &missions,
        owner,
        workspaces: &workspaces,
    };
    enqueue_waiting_questions_for(&responses, lease, cursor, now)
}

pub(crate) fn enqueue_waiting_questions_for(
    responses: &PersonalMissionResponses<'_>,
    lease: &ChannelReceiverLease,
    cursor: &mut i64,
    now: i64,
) -> StoreResult<bool> {
    let PersonalMissionResponses {
        ledger,
        missions,
        owner,
        ..
    } = *responses;
    ledger.validate_channel_receiver(lease, now)?;
    let cx = ledger.connection()?;
    let mut scan = cx.prepare(
        "SELECT a.rowid,a.request_id,m.mission_id
         FROM channel_admissions a
         JOIN channel_personal_mission_requests m ON m.request_id=a.request_id
         JOIN channel_personal_workspace_grants g ON g.grant_id=m.grant_id
         JOIN channel_weixin_respond_grants r ON r.instance_id=a.instance_id
           AND r.generation=?3 AND r.enabled=1 AND r.installation_id=?4 AND r.local_principal_id=?5
         WHERE a.instance_id=?1 AND a.rowid>?2 AND m.mission_id IS NOT NULL
           AND g.instance_id=a.instance_id AND g.revision=m.grant_revision AND g.revoked_at IS NULL
           AND json_extract(a.record_json,'$.instance_generation')=?3
           AND json_extract(a.record_json,'$.installation_id')=?4
           AND json_extract(a.record_json,'$.local_principal_id')=?5
         ORDER BY a.rowid LIMIT ?6",
    )?;
    let candidates = scan
        .query_map(
            params![
                lease.instance_id,
                *cursor,
                lease.generation,
                owner.installation_id,
                owner.local_principal_id,
                PAGE_SIZE as i64
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut queued = false;
    let end = candidates.len() < PAGE_SIZE;
    for (row, request_id, mission_id) in candidates {
        // Move past a damaged record on this pass. A full scan revisits it later.
        *cursor = row;
        let Ok(mission) = missions.get(&mission_id) else {
            continue;
        };
        for task in mission.tasks.iter().filter(|task| {
            task.status == TaskStatus::Running
                && !task.attempt_run_id.is_empty()
                && task.verification_run_id.is_empty()
        }) {
            let Some(run) = ledger.get_run(&task.attempt_run_id)? else {
                continue;
            };
            if run.status != LocalRunStatus::Waiting || run.pause_kind != RunPauseKind::Feedback {
                continue;
            }
            let pending_id = match responses.register(&request_id, &task.spec.id, now) {
                Ok(id) => id,
                Err(error) if denied_answer(&error.to_string()) => continue,
                Err(error) => return Err(error),
            };
            let delivery_id = format!("{DELIVERY_PREFIX}{pending_id}");
            // Already accepted, denied, interrupted, or queued. Its identity never changes.
            if ledger.channel_delivery(&delivery_id)?.is_some() {
                continue;
            }
            let Some(intent) = authorize_for(responses, lease, &delivery_id, now)? else {
                continue;
            };
            ledger.validate_channel_receiver(lease, now)?;
            queued |= ledger.reserve_weixin_question_delivery(&intent)?.0;
        }
    }
    if end {
        *cursor = 0;
    }
    Ok(queued)
}

pub(crate) fn authorize(
    ledger: &LocalRunLedger,
    lease: &ChannelReceiverLease,
    owner: &LocalChannelIdentity,
    delivery_id: &str,
    now: i64,
) -> StoreResult<Option<ChannelDeliveryIntent>> {
    if delivery_id.starts_with(ANSWER_FEEDBACK_PREFIX) {
        return super::super::personal_mission_response::authorize_weixin_answer_feedback(
            ledger,
            lease,
            owner,
            delivery_id,
            now,
        );
    }
    let missions = MissionStore::open_default()?;
    let workspaces = Registry::load()?;
    let responses = PersonalMissionResponses {
        ledger,
        missions: &missions,
        owner,
        workspaces: &workspaces,
    };
    authorize_for(&responses, lease, delivery_id, now)
}

pub(crate) fn authorize_for(
    responses: &PersonalMissionResponses<'_>,
    lease: &ChannelReceiverLease,
    delivery_id: &str,
    now: i64,
) -> StoreResult<Option<ChannelDeliveryIntent>> {
    let ledger = responses.ledger;
    let Some(pending_id) = delivery_id
        .strip_prefix(DELIVERY_PREFIX)
        .filter(|id| !id.is_empty())
    else {
        return Ok(None);
    };
    let origin = match responses.validate_question_delivery(lease, pending_id, now) {
        Ok(admitted) => admitted,
        Err(error) if denied_answer(&error.to_string()) => return Ok(None),
        Err(error) => return Err(error),
    };
    if origin.provider_id != "weixin"
        || origin.realm != ChannelRealm::Personal
        || origin.reply_target.external_thread_id.is_some()
    {
        return Ok(None);
    }
    let Some(inbox) =
        ledger.channel_inbox_record(&origin.instance_id, &origin.external_event_id)?
    else {
        return Ok(None);
    };
    let event = &inbox.event;
    if inbox.request_id != origin.request_id
        || event.generation != origin.instance_generation
        || event.conversation_kind != ConversationKind::Direct
        || event.external_sender_id != origin.reply_target.external_recipient_id
        || event.external_conversation_id != origin.reply_target.external_conversation_id
        || event.external_thread_id.is_some()
    {
        return Ok(None);
    }
    let Some(handle) = inbox.reply_context_handle else {
        return Ok(None);
    };
    let cx = ledger.connection()?;
    let row: Option<(String, String, String, String, String)> = cx
        .query_row(
            "SELECT p.run_id,p.question_event_id,e.payload_json,p.mission_id,p.task_id
         FROM channel_personal_mission_prompts p
         JOIN runtime_events e ON e.run_id=p.run_id AND e.event_id=p.question_event_id
         WHERE p.pending_id=?1 AND p.source_request_id=?2 AND p.expires_at>?3
           AND p.response_request_id IS NULL AND p.claimed_at IS NULL",
            params![pending_id, origin.request_id, now],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((run_id, event_id, payload, mission_id, task_id)) = row else {
        return Ok(None);
    };
    let question: RuntimeEvent = serde_json::from_str(&payload)?;
    if question.event_type != RuntimeEventType::QuestionRequested
        || question.event_id != event_id
        || question.run_id != run_id
        || question.payload["waiting_for_feedback"].as_bool() != Some(true)
    {
        return Ok(None);
    }
    let Some(prompt) = question.payload["prompt"].as_str().and_then(question_text) else {
        return Ok(None);
    };
    #[cfg(windows)]
    let fixed_version = {
        use crate::store::local_runs::personal_mission_response::fixed_workspace_check_version;

        let mission = responses.missions.get(&mission_id)?;
        fixed_workspace_check_version(&mission, &task_id).map(str::to_owned)
    };
    #[cfg(not(windows))]
    let fixed_version: Option<String> = {
        let _ = (mission_id, task_id);
        None
    };
    let text = match fixed_version.as_deref() {
        #[cfg(windows)]
        Some(crate::store::local_runs::personal_workspace_check::LEGACY_VERSION) => format!(
            "是否检查已授权目录能否读取？不会发送目录内容。\n继续：/answer {pending_id} 确认\n取消：/answer {pending_id} 取消"
        ),
        #[cfg(windows)]
        Some(crate::store::local_runs::personal_workspace_check::SAMPLING_VERSION) => format!(
            "选择检查已授权目录能否打开的次数（1–3 次）。不会发送目录内容。\n回复 /answer {pending_id} 2 检查两次，可将 2 换成 1 或 3。\n检查一次：/answer {pending_id} 确认\n取消：/answer {pending_id} 取消"
        ),
        Some(_) => return Ok(None),
        None => format!("任务等待答复：{prompt}\n回复 /answer {pending_id} 你的答复"),
    };
    Ok(Some(ChannelDeliveryIntent {
        delivery_id: delivery_id.to_owned(),
        client_message_id: delivery_id.to_owned(),
        // Separate from the original Mission acknowledgement's logical key.
        source_event_id: delivery_id.to_owned(),
        part_index: 0,
        instance_generation: origin.instance_generation,
        target: origin.reply_target,
        text,
        attachment_handles: Vec::new(),
        sealed_context_handle: Some(handle),
    }))
}

fn question_text(text: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()
        && text.chars().count() <= PROMPT_LIMIT
        && !text.chars().any(char::is_control))
    .then_some(text)
}

impl LocalRunLedger {
    pub(in crate::store::local_runs) fn reserve_weixin_answer_feedback_on(
        transaction: &Transaction<'_>,
        intent: &ChannelDeliveryIntent,
    ) -> StoreResult<()> {
        Self::reserve_channel_delivery_on(transaction, intent, DeliveryLane::MissionQuestion)?;
        Ok(())
    }

    pub(crate) fn reserve_weixin_question_delivery(
        &self,
        intent: &ChannelDeliveryIntent,
    ) -> StoreResult<(bool, ChannelDeliveryRecord)> {
        self.reserve_channel_delivery_for(intent, DeliveryLane::MissionQuestion)
    }

    pub(crate) fn pending_weixin_question_delivery(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> StoreResult<Option<ChannelDeliveryRecord>> {
        self.pending_host_notice_delivery(lease, now, DELIVERY_PREFIX)
    }

    pub(crate) fn begin_weixin_question_delivery(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        pending: &ChannelDeliveryRecord,
        authorized: bool,
    ) -> StoreResult<ChannelDeliveryRecord> {
        self.begin_host_notice_delivery(
            lease,
            now,
            pending,
            authorized,
            DeliveryLane::MissionQuestion,
        )
    }
}
