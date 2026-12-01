//! Admit and claim a response to one waiting personal Mission attempt.

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    channel_bindings::{
        admit_channel_event_on, admit_weixin_mission_answer_on, read_endpoint, read_principal,
        required_instance, revalidate_channel_admission_on, revalidate_weixin_mission_answer_on,
    },
    channel_records::{
        require_live_lease, weixin_question_notice::ANSWER_FEEDBACK_PREFIX, ChannelDeliveryIntent,
        ChannelReceiverLease,
    },
    channel_work_queue::{finish_channel_inbox_on, read_inbox_outcome, ChannelInboxOutcome},
    personal_mission_query::live_query_on,
    personal_mission_request_store::{
        freeze_purpose_on, personal_endpoint_for_admission, read_purpose_on,
        revalidate_personal_mission_request_on, PersonalInboxPurpose,
    },
    weixin_respond_grants::current_grant_revision,
    LocalRunLedger,
};
use crate::{
    agent_core_contracts::{
        LocalRun, LocalRunStatus, LocalStepStatus, RunPauseKind, RuntimeEvent, RuntimeEventType,
    },
    channels::{
        contracts::{
            inbound_request_id, AdmittedRequest, ChannelAction, ChannelRealm, ConversationKind,
            InboundEvent,
        },
        local_identity::LocalChannelIdentity,
        registry::ProviderRegistry,
    },
    mission::{entry, MissionStatus, MissionStore, TaskStatus},
    workspace_registry::Registry,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub(crate) const RESPONSE_UNAVAILABLE: &str = "CHANNEL_PERSONAL_MISSION_RESPONSE_UNAVAILABLE";
const PENDING_LIFETIME_SECONDS: i64 = 900;

pub(super) fn migrate(db: &rusqlite::Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_personal_mission_prompts (
            pending_id TEXT PRIMARY KEY,
            source_request_id TEXT NOT NULL REFERENCES channel_personal_mission_requests(request_id),
            mission_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            question_event_id TEXT NOT NULL,
            snapshot TEXT NOT NULL,
            expires_at INTEGER NOT NULL,
            response_request_id TEXT UNIQUE REFERENCES channel_admissions(request_id),
            claimed_at INTEGER,
            UNIQUE(run_id, question_event_id),
            CHECK(claimed_at IS NULL OR response_request_id IS NOT NULL)
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingMissionQuestion {
    pub(crate) mission_id: String,
    pub(crate) task_id: String,
    pub(crate) plan_revision: u64,
    pub(crate) plan_sha256: String,
    pub(crate) run_id: String,
    pub(crate) step_id: String,
    pub(crate) step_attempt: u32,
    pub(crate) question_event_id: String,
    pub(crate) iteration: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AdmittedMissionAnswer {
    pub(crate) mission_id: String,
    pub(crate) pending_id: String,
    request_id: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RegisteredMissionQuestion {
    #[serde(flatten)]
    runtime: PendingMissionQuestion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    weixin_respond_revision: Option<u32>,
}

pub(crate) fn is_answer_command_word(text: &str) -> bool {
    text.split_ascii_whitespace().next() == Some("/answer")
}

pub(crate) fn denied_answer(code: &str) -> bool {
    super::personal_turn_control::denied_control(code)
        || matches!(
            code,
            RESPONSE_UNAVAILABLE
                | "PERSONAL_MISSION_SOURCE_INVALID"
                | "CHANNEL_WORKSPACE_GRANT_DENIED"
                | "CHANNEL_WORKSPACE_GRANT_STALE"
                | "CHANNEL_ATTACHMENT_GRANT_REQUIRED"
                | "CHANNEL_TEXT_UNSUPPORTED_OR_TOO_LARGE"
                | "CHANNEL_GROUP_UNSUPPORTED"
                | "CHANNEL_TOPIC_UNSUPPORTED"
        )
}

struct Pending {
    source_request_id: String,
    question: RegisteredMissionQuestion,
    expires_at: i64,
    response_request_id: Option<String>,
    claimed_at: Option<i64>,
}

pub(crate) struct PersonalMissionResponses<'a> {
    pub(crate) ledger: &'a LocalRunLedger,
    pub(crate) missions: &'a MissionStore,
    pub(crate) owner: &'a LocalChannelIdentity,
    pub(crate) workspaces: &'a Registry,
}

impl PersonalMissionResponses<'_> {
    /// Called by the trusted Mission scheduler after a real question event.
    pub(crate) fn register(
        &self,
        source_request_id: &str,
        task_id: &str,
        now: i64,
    ) -> Result<String> {
        let mut db = self.ledger.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (question, origin) = self.live_question(&tx, source_request_id, task_id, now)?;
        let runtime = &question.runtime;
        if let Some((id, snapshot, source, expires_at)) = tx
            .query_row(
                "SELECT pending_id,snapshot,source_request_id,expires_at
             FROM channel_personal_mission_prompts WHERE run_id=?1 AND question_event_id=?2",
                params![runtime.run_id, runtime.question_event_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?
        {
            if source != source_request_id
                || expires_at <= now
                || serde_json::from_str::<RegisteredMissionQuestion>(&snapshot)? != question
            {
                return Err(RESPONSE_UNAVAILABLE.into());
            }
            tx.commit()?;
            return Ok(id);
        }
        let id = format!("pending-{:032x}", rand::random::<u128>());
        let expires_at = now
            .checked_add(PENDING_LIFETIME_SECONDS)
            .ok_or(RESPONSE_UNAVAILABLE)?;
        tx.execute(
            "INSERT INTO channel_personal_mission_prompts
              (pending_id,source_request_id,mission_id,task_id,run_id,question_event_id,snapshot,expires_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![id,origin.request_id,runtime.mission_id,runtime.task_id,
                runtime.run_id,runtime.question_event_id,serde_json::to_string(&question)?,expires_at],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Recheck the original direct-message route and permission before delivering a question.
    pub(crate) fn validate_question_delivery(
        &self,
        lease: &ChannelReceiverLease,
        pending_id: &str,
        now: i64,
    ) -> Result<AdmittedRequest> {
        let mut connection = self.ledger.connection()?;
        let tx = connection.transaction()?;
        require_live_lease(&tx, lease, now)?;
        let pending = read_pending(&tx, pending_id)?;
        if pending.expires_at <= now
            || pending.response_request_id.is_some()
            || pending.claimed_at.is_some()
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let (current, origin) = self.live_question(
            &tx,
            &pending.source_request_id,
            &pending.question.runtime.task_id,
            now,
        )?;
        if current != pending.question
            || origin.instance_id != lease.instance_id
            || origin.instance_generation != lease.generation
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        tx.commit()?;
        Ok(origin)
    }

    /// A valid response consumes the pending ID and records its exact channel
    /// admission in one transaction. Replays recover the frozen answer target.
    pub(crate) fn admit(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<AdmittedMissionAnswer> {
        let mut db = self.ledger.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&tx, lease, now)?;
        let request_id = inbound_request_id(&lease.instance_id, event_id)?;
        let event = read_event(&tx, &request_id)?;
        if event.generation != lease.generation || event.instance_id != lease.instance_id {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let (id, answer) = parse_answer(&event.text).ok_or(RESPONSE_UNAVAILABLE)?;
        let pending = read_pending(&tx, id)?;
        let admitted = AdmittedMissionAnswer {
            pending_id: id.to_owned(),
            mission_id: pending.question.runtime.mission_id.clone(),
            request_id: request_id.clone(),
        };
        if pending.response_request_id.as_deref() == Some(&request_id) {
            // Already consumed. Never resolve the latest question in place of
            // this exact request, including after the original task advanced.
            let previous = revalidate_response_on(&tx, lease, &request_id, now)?;
            if previous.action != ChannelAction::Respond
                || previous.installation_id != self.owner.installation_id
                || previous.local_principal_id != self.owner.local_principal_id
            {
                return Err(RESPONSE_UNAVAILABLE.into());
            }
            require_response_grant(&tx, &pending.question, &previous)?;
            tx.commit()?;
            return Ok(admitted);
        }
        if pending.response_request_id.is_some()
            || pending.expires_at <= now
            || read_purpose_on(&tx, &request_id)?.is_some()
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let (current, origin) = self.live_question(
            &tx,
            &pending.source_request_id,
            &pending.question.runtime.task_id,
            now,
        )?;
        if current != pending.question {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        self.validate_answer(&current.runtime, answer)?;
        let (_, response) = if origin.provider_id == "weixin" {
            admit_weixin_mission_answer_on(&tx, providers, &lease.instance_id, event_id, now)?
        } else {
            admit_channel_event_on(
                &tx,
                providers,
                &lease.instance_id,
                event_id,
                ChannelAction::Respond,
                now,
            )?
        };
        require_scoped_response(&origin, &response)?;
        if tx.execute(
            "UPDATE channel_personal_mission_prompts SET response_request_id=?2
             WHERE pending_id=?1 AND response_request_id IS NULL",
            params![id, request_id],
        )? != 1
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        tx.commit()?;
        Ok(admitted)
    }

    /// Called under the normal Mission dispatch lock. The claim, resolution
    /// event, requeue and inbox receipt are committed together in LocalRunLedger.
    pub(crate) fn apply(
        &self,
        admitted: &AdmittedMissionAnswer,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<bool> {
        let mut db = self.ledger.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&tx, lease, now)?;
        let pending_id = admitted.pending_id.as_str();
        let pending = read_pending(&tx, pending_id)?;
        let request_id = pending
            .response_request_id
            .as_deref()
            .ok_or(RESPONSE_UNAVAILABLE)?;
        if pending.question.runtime.mission_id != admitted.mission_id
            || request_id != admitted.request_id
            || request_id != inbound_request_id(&lease.instance_id, event_id)?
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let response = revalidate_response_on(&tx, lease, request_id, now)?;
        let endpoint = &response.reply_target;
        if response.action != ChannelAction::Respond
            || response.installation_id != self.owner.installation_id
            || response.local_principal_id != self.owner.local_principal_id
            || response.instance_generation != lease.generation
            || read_endpoint(
                &tx,
                &lease.instance_id,
                &endpoint.external_conversation_id,
                endpoint.external_thread_id.as_deref(),
                &endpoint.external_recipient_id,
            )? != Some(personal_endpoint_for_admission(&response))
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        require_response_grant(&tx, &pending.question, &response)?;
        if pending.claimed_at.is_some() {
            // A prior claim by the staged, non-atomic implementation cannot
            // be replayed. Confirm that this exact response reached the runner.
            let marker_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_events
                 WHERE run_id=?1 AND step_id=?2 AND event_id=?3)",
                params![
                    pending.question.runtime.run_id,
                    pending.question.runtime.step_id,
                    format!("mission-response:{pending_id}"),
                ],
                |row| row.get(0),
            )?;
            if !marker_exists {
                return Err(RESPONSE_UNAVAILABLE.into());
            }
            finish_channel_inbox_on(&tx, lease, now, event_id, ChannelInboxOutcome::Completed)?;
            tx.commit()?;
            return Ok(false);
        }
        if pending.expires_at <= now {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let (current, origin) = self.live_question(
            &tx,
            &pending.source_request_id,
            &pending.question.runtime.task_id,
            now,
        )?;
        require_scoped_response(&origin, &response)?;
        let event = read_event(&tx, request_id)?;
        let (id, answer) = parse_answer(&event.text).ok_or(RESPONSE_UNAVAILABLE)?;
        if current != pending.question || id != pending_id {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        self.validate_answer(&current.runtime, answer)?;
        if tx.execute(
            "UPDATE channel_personal_mission_prompts SET claimed_at=?2
             WHERE pending_id=?1 AND claimed_at IS NULL",
            params![pending_id, now],
        )? != 1
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        crate::workflow::WorkflowRunner::resolve_mission_feedback_on(
            &tx,
            &current.runtime,
            pending_id,
            answer,
        )?;
        finish_channel_inbox_on(&tx, lease, now, event_id, ChannelInboxOutcome::Completed)?;
        reserve_weixin_feedback_on(&tx, lease, self.owner, event_id, now)?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn ignore_with_feedback(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<()> {
        let mut db = self.ledger.connection()?;
        let mut tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&tx, lease, now)?;
        let request_id = inbound_request_id(&lease.instance_id, event_id)?;
        if lease.provider_id == "weixin"
            && read_inbox_outcome(&tx, lease, event_id)?.is_none()
            && read_purpose_on(&tx, &request_id)?.is_none()
            && feedback_context_on(&tx, &request_id)?.is_some()
        {
            let admission = tx.savepoint()?;
            freeze_purpose_on(&admission, &request_id, PersonalInboxPurpose::MissionQuery)?;
            match admit_channel_event_on(
                &admission,
                providers,
                &lease.instance_id,
                event_id,
                ChannelAction::Query,
                now,
            ) {
                Ok(_) => admission.commit()?,
                Err(error) if denied_answer(&error.to_string()) => {}
                Err(error) => return Err(error),
            }
        }
        if finish_channel_inbox_on(&tx, lease, now, event_id, ChannelInboxOutcome::Ignored)? {
            reserve_weixin_feedback_on(&tx, lease, self.owner, event_id, now)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn validate_answer(&self, question: &PendingMissionQuestion, answer: &str) -> Result<()> {
        #[cfg(windows)]
        {
            let mission = self.missions.get(&question.mission_id)?;
            if let Some(version) = fixed_workspace_check_version(&mission, &question.task_id) {
                if !super::personal_workspace_check::accepts_workspace_check_reply(version, answer)
                {
                    return Err(RESPONSE_UNAVAILABLE.into());
                }
            }
        }
        #[cfg(not(windows))]
        let _ = (question, answer);
        Ok(())
    }

    fn live_question(
        &self,
        tx: &Transaction<'_>,
        source_request_id: &str,
        task_id: &str,
        now: i64,
    ) -> Result<(RegisteredMissionQuestion, AdmittedRequest)> {
        let (request, origin) = revalidate_personal_mission_request_on(
            self.ledger,
            tx,
            self.owner,
            self.workspaces,
            source_request_id,
            now,
        )?;
        let intent = request.frozen_intent()?.ok_or(RESPONSE_UNAVAILABLE)?;
        let mission_id = request.mission_id.ok_or(RESPONSE_UNAVAILABLE)?;
        let mission = self.missions.get(&mission_id)?;
        let handoff = mission.handoff.as_ref().ok_or(RESPONSE_UNAVAILABLE)?;
        let endpoint = &origin.reply_target;
        if handoff.idempotency_key != intent.idempotency_key
            || handoff.source_client != intent.source_client
            || handoff.source_reference != intent.source_reference
            || handoff.request_sha256 != entry::fingerprint(&intent)?
            || mission.workspace != intent.workspace
            || mission.status != MissionStatus::Active
            || mission.plan_revision == 0
            || mission.plan_sha256.is_empty()
            || !mission
                .confirmation
                .as_ref()
                .is_some_and(|c| c.plan_sha256 == mission.plan_sha256)
            || read_endpoint(
                tx,
                &origin.instance_id,
                &endpoint.external_conversation_id,
                endpoint.external_thread_id.as_deref(),
                &endpoint.external_recipient_id,
            )? != Some(personal_endpoint_for_admission(&origin))
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let weixin_respond_revision = if origin.provider_id == "weixin" {
            Some(current_grant_revision(tx, &origin)?.ok_or(RESPONSE_UNAVAILABLE)?)
        } else {
            if !read_principal(tx, &origin.instance_id, &origin.principal_binding_id)?.is_some_and(
                |principal| principal.allowed_actions.contains(&ChannelAction::Respond),
            ) {
                return Err(RESPONSE_UNAVAILABLE.into());
            }
            None
        };
        let task = mission
            .tasks
            .iter()
            .find(|task| {
                task.spec.id == task_id
                    && task.status == TaskStatus::Running
                    && !task.attempt_run_id.is_empty()
                    && task.verification_run_id.is_empty()
            })
            .ok_or(RESPONSE_UNAVAILABLE)?;
        let Some(run) = tx
            .query_row(
                "SELECT payload_json FROM local_runs WHERE run_id=?1",
                [&task.attempt_run_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Err(RESPONSE_UNAVAILABLE.into());
        };
        let run: LocalRun = serde_json::from_str(&run)?;
        let step = run
            .steps
            .iter()
            .find(|step| {
                step.step_id == run.current_step_id && step.status == LocalStepStatus::Waiting
            })
            .ok_or(RESPONSE_UNAVAILABLE)?;
        if run.run_id != task.attempt_run_id
            || run.status != LocalRunStatus::Waiting
            || run.pause_kind != RunPauseKind::Feedback
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let (question_event_id, iteration) =
            read_question(tx, &run.run_id, &step.step_id)?.ok_or(RESPONSE_UNAVAILABLE)?;
        Ok((
            RegisteredMissionQuestion {
                runtime: PendingMissionQuestion {
                    mission_id,
                    task_id: task_id.into(),
                    plan_revision: mission.plan_revision,
                    plan_sha256: mission.plan_sha256,
                    run_id: run.run_id,
                    step_id: step.step_id.clone(),
                    step_attempt: step.attempt,
                    question_event_id,
                    iteration,
                },
                weixin_respond_revision,
            },
            origin,
        ))
    }
}

pub(in crate::store::local_runs) fn authorize_weixin_answer_feedback(
    ledger: &LocalRunLedger,
    lease: &ChannelReceiverLease,
    owner: &LocalChannelIdentity,
    delivery_id: &str,
    now: i64,
) -> Result<Option<ChannelDeliveryIntent>> {
    let Some(delivery) = ledger.channel_delivery(delivery_id)? else {
        return Ok(None);
    };
    let mut db = ledger.connection()?;
    let tx = db.transaction()?;
    require_live_lease(&tx, lease, now)?;
    let feedback = answer_feedback_on(&tx, lease, owner, &delivery.intent.source_event_id, now)?;
    tx.commit()?;
    Ok(feedback.filter(|intent| intent.delivery_id == delivery_id))
}

fn reserve_weixin_feedback_on(
    tx: &Transaction<'_>,
    lease: &ChannelReceiverLease,
    owner: &LocalChannelIdentity,
    event_id: &str,
    now: i64,
) -> Result<()> {
    if let Some(intent) = answer_feedback_on(tx, lease, owner, event_id, now)? {
        LocalRunLedger::reserve_weixin_answer_feedback_on(tx, &intent)?;
    }
    Ok(())
}

fn feedback_context_on(tx: &Transaction<'_>, request_id: &str) -> Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT c.context_handle FROM channel_inbox i
         JOIN channel_inbox_reply_contexts c USING(instance_id,external_event_id)
         WHERE i.request_id=?1",
            [request_id],
            |row| row.get(0),
        )
        .optional()?)
}

fn answer_feedback_on(
    tx: &Transaction<'_>,
    lease: &ChannelReceiverLease,
    owner: &LocalChannelIdentity,
    event_id: &str,
    now: i64,
) -> Result<Option<ChannelDeliveryIntent>> {
    if lease.provider_id != "weixin" {
        return Ok(None);
    }
    let request_id = inbound_request_id(&lease.instance_id, event_id)?;
    let Some(context) = feedback_context_on(tx, &request_id)? else {
        return Ok(None);
    };
    let event = read_event(tx, &request_id)?;
    if !is_answer_command_word(&event.text)
        || event.conversation_kind != ConversationKind::Direct
        || event.external_thread_id.is_some()
        || !event.attachment_handles.is_empty()
    {
        return Ok(None);
    }
    let (admission, text) = match read_inbox_outcome(tx, lease, event_id)? {
        Some(ChannelInboxOutcome::Completed) => (
            revalidate_weixin_mission_answer_on(tx, &request_id, now),
            "答复已受理。可用原任务的 /status 命令查看进度。",
        ),
        Some(ChannelInboxOutcome::Ignored) => (
            live_query_on(tx, &request_id, now),
            "这条答复未受理。请核对命令，或查看任务是否已处理或过期。",
        ),
        None => return Ok(None),
    };
    let admission = match admission {
        Ok(admission) => admission,
        Err(error)
            if denied_answer(&error.to_string())
                || error.to_string() == super::personal_mission_query::QUERY_UNAVAILABLE =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    if admission.provider_id != "weixin"
        || admission.realm != ChannelRealm::Personal
        || admission.installation_id != owner.installation_id
        || admission.local_principal_id != owner.local_principal_id
        || admission.instance_id != lease.instance_id
        || admission.instance_generation != lease.generation
        || admission.external_event_id != event_id
        || admission.reply_target.external_thread_id.is_some()
        || admission.reply_target.external_recipient_id != event.external_sender_id
        || admission.reply_target.external_conversation_id != event.external_conversation_id
    {
        return Ok(None);
    }
    let id = format!(
        "{ANSWER_FEEDBACK_PREFIX}{:x}",
        Sha256::digest(request_id.as_bytes())
    );
    Ok(Some(ChannelDeliveryIntent {
        delivery_id: id.clone(),
        client_message_id: id,
        source_event_id: event_id.to_owned(),
        part_index: 0,
        instance_generation: lease.generation,
        target: admission.reply_target,
        text: text.into(),
        attachment_handles: Vec::new(),
        sealed_context_handle: Some(context),
    }))
}

fn revalidate_response_on(
    tx: &Connection,
    lease: &ChannelReceiverLease,
    request_id: &str,
    now: i64,
) -> Result<AdmittedRequest> {
    if required_instance(tx, &lease.instance_id)?.provider_id == "weixin" {
        revalidate_weixin_mission_answer_on(tx, request_id, now)
    } else {
        revalidate_channel_admission_on(tx, request_id, now)
    }
}

fn require_response_grant(
    tx: &Connection,
    question: &RegisteredMissionQuestion,
    response: &AdmittedRequest,
) -> Result<()> {
    if response.provider_id == "weixin" {
        let frozen = question
            .weixin_respond_revision
            .ok_or(RESPONSE_UNAVAILABLE)?;
        if current_grant_revision(tx, response)? != Some(frozen) {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
    }
    Ok(())
}

fn read_pending(tx: &Transaction<'_>, pending_id: &str) -> Result<Pending> {
    let (source_request_id, snapshot, expires_at, response_request_id, claimed_at) = tx
        .query_row(
            "SELECT source_request_id,snapshot,expires_at,response_request_id,claimed_at
         FROM channel_personal_mission_prompts WHERE pending_id=?1",
            [pending_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, String>(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?
        .ok_or(RESPONSE_UNAVAILABLE)?;
    Ok(Pending {
        source_request_id,
        question: serde_json::from_str(&snapshot)?,
        expires_at,
        response_request_id,
        claimed_at,
    })
}

fn read_event(tx: &Transaction<'_>, request_id: &str) -> Result<InboundEvent> {
    let event = tx
        .query_row(
            "SELECT event_json FROM channel_inbox WHERE request_id=?1",
            [request_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(RESPONSE_UNAVAILABLE)?;
    Ok(serde_json::from_str(&event)?)
}

pub(crate) fn read_question(
    tx: &Transaction<'_>,
    run: &str,
    step: &str,
) -> Result<Option<(String, u64)>> {
    let mut query = tx.prepare(
        "SELECT payload_json FROM runtime_events WHERE run_id=?1 AND step_id=?2 ORDER BY sequence",
    )?;
    let rows = query.query_map([run, step], |r| r.get::<_, String>(0))?;
    let mut pending: Option<(String, u64)> = None;
    for row in rows {
        let event: RuntimeEvent = serde_json::from_str(&row?)?;
        if event.run_id != run
            || event.step_id != step
            || event.payload["loop_id"].as_str() != Some(step)
        {
            continue;
        }
        match event.event_type {
            RuntimeEventType::QuestionRequested => {
                let iteration = event.payload["iteration"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or(RESPONSE_UNAVAILABLE)?;
                pending = Some((event.event_id, iteration));
            }
            RuntimeEventType::QuestionResolved
                if pending.as_ref().is_some_and(|(id, _)| {
                    event.payload["question_event_id"]
                        .as_str()
                        .is_none_or(|resolved| resolved == id)
                }) =>
            {
                pending = None
            }
            RuntimeEventType::Progress
                if event.payload["waiting_for_feedback"].as_bool() == Some(true) =>
            {
                pending = None
            }
            _ => {}
        }
    }
    Ok(pending)
}

fn require_scoped_response(origin: &AdmittedRequest, response: &AdmittedRequest) -> Result<()> {
    super::personal_mission_query::require_same_mission_scope_for_action(
        origin,
        response,
        ChannelAction::Respond,
    )
    .map_err(|_| RESPONSE_UNAVAILABLE.into())
}

#[cfg(windows)]
pub(crate) fn fixed_workspace_check_version<'a>(
    mission: &'a crate::mission::MissionView,
    task_id: &str,
) -> Option<&'a str> {
    use super::personal_workspace_check::{TASK_ID, WORKFLOW_ID};

    // The Mission handoff pin is immutable. Use it for both delivery and
    // admission so an upgrade cannot reinterpret a pending reply.
    mission
        .workflow
        .as_ref()
        .filter(|pin| task_id == TASK_ID && pin.workflow_id == WORKFLOW_ID)
        .map(|pin| pin.workflow_version.as_str())
}

pub(crate) fn parse_answer(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_ascii();
    let (command, rest) = text.split_once(|ch: char| ch.is_ascii_whitespace())?;
    let (id, answer) = rest
        .trim_ascii_start()
        .split_once(|ch: char| ch.is_ascii_whitespace())?;
    let id_suffix = id.strip_prefix("pending-")?;
    let answer = answer.trim();
    (command == "/answer"
        && id_suffix.len() == 32
        && id_suffix
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && !answer.is_empty()
        && answer.len() <= 8000
        && !answer.contains('\0'))
    .then_some((id, answer))
}
