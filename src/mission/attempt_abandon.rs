//! Native unknown-attempt dispositions share exact authority and evidence checks.
//! This never cancels a LocalRun, settles usage, releases a claim or retries.
use super::*;
use crate::agent_core_contracts::{InteractionSource, LocalRun};
use crate::capability::types::InvocationContext;
use fs4::fs_std::FileExt;

pub(super) const EVENT: &str = "mission_attempt_abandoned";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionAttemptAbandon {
    pub schema_version: String,
    pub mission_id: String,
    pub request_id: String,
    pub expected_plan_revision: u64,
    pub expected_plan_sha256: String,
    pub task_id: String,
    pub run_id: String,
    pub step_id: String,
    pub attempt: u32,
    pub expected_native_thread_id: String,
    pub expected_observed_through_sequence: u64,
    pub acknowledge_delivery_unknown: bool,
    pub acknowledge_native_stop_unproven: bool,
    pub acknowledge_no_automatic_retry: bool,
    pub acknowledge_workspace_claim_retained: bool,
    pub reason: String,
}

impl MissionAttemptAbandon {
    pub(crate) fn validate(&self) -> Result<(), Box<dyn Error>> {
        self.validate_for(false)
    }

    pub(super) fn validate_for(&self, takeover: bool) -> Result<(), Box<dyn Error>> {
        let version = if takeover {
            "mission.attempt.takeover.v2"
        } else {
            "mission.attempt.abandon.v1"
        };
        if self.schema_version != version
            || self.expected_plan_revision == 0
            || self.attempt == 0
            || self.expected_observed_through_sequence == 0
            || self.expected_observed_through_sequence > 20_000
            || !self.acknowledge_delivery_unknown
            || !self.acknowledge_native_stop_unproven
            || !self.acknowledge_no_automatic_retry
            || !self.acknowledge_workspace_claim_retained
        {
            return Err("invalid native abandonment identity or risk acknowledgement".into());
        }
        for (name, value) in [
            ("mission_id", &self.mission_id),
            ("request_id", &self.request_id),
            ("task_id", &self.task_id),
            ("run_id", &self.run_id),
            ("step_id", &self.step_id),
        ] {
            require_id(name, value)?;
        }
        require_sha256(&self.expected_plan_sha256)?;
        if crate::runtime::codex_native_events::native_identifier(Some(
            &self.expected_native_thread_id,
        ))
        .is_none()
        {
            return Err("invalid reviewed native thread identity".into());
        }
        require_text("abandonment reason", &self.reason, 2_000)
    }

    pub(crate) fn input_schema() -> serde_json::Value {
        let id = serde_json::json!({"type":"string","minLength":1,"maxLength":160});
        let yes = serde_json::json!({"type":"boolean","const":true});
        serde_json::json!({"type":"object","additionalProperties":false,
            "required":["schema_version","mission_id","request_id","expected_plan_revision",
                "expected_plan_sha256","task_id","run_id","step_id","attempt",
                "expected_native_thread_id","expected_observed_through_sequence",
                "acknowledge_delivery_unknown","acknowledge_native_stop_unproven",
                "acknowledge_no_automatic_retry","acknowledge_workspace_claim_retained","reason"],
            "properties":{
                "schema_version":{"type":"string","enum":["mission.attempt.abandon.v1"]},
                "mission_id":id,"request_id":id,"task_id":id,"run_id":id,"step_id":id,
                "expected_plan_revision":{"type":"integer","minimum":1},
                "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                "attempt":{"type":"integer","minimum":1,"maximum":4294967295u64},
                "expected_native_thread_id":{"type":"string","minLength":1,"maxLength":512},
                "expected_observed_through_sequence":{"type":"integer","minimum":1,"maximum":20000},
                "acknowledge_delivery_unknown":yes,"acknowledge_native_stop_unproven":yes,
                "acknowledge_no_automatic_retry":yes,"acknowledge_workspace_claim_retained":yes,
                "reason":{"type":"string","minLength":1,"maxLength":2000}}})
    }
}

pub(super) fn recorded(connection: &Connection, mission_id: &str) -> Result<bool, Box<dyn Error>> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM mission_events WHERE mission_id=?1 AND event_type=?2)",
        params![mission_id, EVENT],
        |row| row.get(0),
    )?)
}

impl MissionStore {
    /// Pure read-back of the original decision. No journal reopen on replay.
    pub(crate) fn native_abandonment_receipt(
        &self,
        mission_id: &str,
    ) -> Result<Option<MissionEvent>, Box<dyn Error>> {
        require_id("mission_id", mission_id)?;
        let connection = self.authority_connection()?;
        decision_event(
            &connection,
            "mission_id=?1 AND event_type='mission_attempt_abandoned'",
            params![mission_id],
            false,
        )
    }

    /// Read only native dispositions; legacy sparse takeover receipts remain
    /// available through their existing Mission projection.
    pub(crate) fn native_attempt_disposition_receipt(
        &self,
        mission_id: &str,
    ) -> Result<Option<MissionEvent>, Box<dyn Error>> {
        require_id("mission_id", mission_id)?;
        let connection = self.authority_connection()?;
        decision_event(
            &connection,
            "mission_id=?1 AND (event_type='mission_attempt_abandoned'
             OR (event_type='mission_attempt_takeover_recorded'
                 AND json_extract(payload_json,'$.request.schema_version')='mission.attempt.takeover.v2'))",
            params![mission_id],
            false,
        )
    }

    pub(crate) fn abandon_native_attempt(
        &self,
        request: &MissionAttemptAbandon,
        actor: &InvocationContext,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        self.record_native_attempt_decision(request, actor, false)
    }

    pub(super) fn record_native_takeover(
        &self,
        request: &MissionAttemptAbandon,
        actor: &InvocationContext,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        self.record_native_attempt_decision(request, actor, true)
    }

    fn record_native_attempt_decision(
        &self,
        request: &MissionAttemptAbandon,
        actor: &InvocationContext,
        takeover: bool,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        request.validate_for(takeover)?;
        let event_type = if takeover {
            "mission_attempt_takeover_recorded"
        } else {
            EVENT
        };
        require_text("native disposition caller", &actor.principal, 512)?;
        let lock_root = crate::store::paths::agent_home().join("mission-dispatch-locks");
        fs::create_dir_all(&lock_root)?;
        let dispatch_lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_root.join(format!("{}.lock", request.mission_id)))?;
        if !dispatch_lock.try_lock_exclusive()? {
            return Err("Mission dispatch is still draining; abandonment was not recorded".into());
        }
        // Never initialize/migrate the ledger or sweep an expired owner lease.
        let mut connection = Connection::open_with_flags(
            &self.path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mission = load_mission(&tx, &request.mission_id)?.ok_or("mission not found")?;
        if let Some(receipt) = decision_event(
            &tx,
            "mission_id=?1 AND event_type=?2",
            params![request.mission_id, event_type],
            false,
        )? {
            let previous: MissionAttemptAbandon =
                serde_json::from_value(receipt.payload["request"].clone())?;
            if previous != *request {
                return Err(
                    "an abandonment decision already exists; replay its exact original request"
                        .into(),
                );
            }
            tx.commit()?;
            return Ok(
                serde_json::json!({"mission":mission,"disposition":receipt,"replayed":true}),
            );
        }
        if !matches!(
            mission.status,
            MissionStatus::Active | MissionStatus::Waiting
        ) || mission.workspace.execution_mode != "native_tools"
            || mission.plan_revision != request.expected_plan_revision
            || mission.plan_sha256 != request.expected_plan_sha256
            || mission.confirmation.as_ref().map(|c| &c.plan_sha256)
                != Some(&request.expected_plan_sha256)
        {
            return Err("abandonment requires the exact current confirmed native plan".into());
        }
        attempt_takeover::require_no_unresolved_takeover(&tx, &request.mission_id)?;
        let task = mission
            .tasks
            .iter()
            .find(|task| task.spec.id == request.task_id)
            .ok_or("abandonment task not found")?;
        if task.status != TaskStatus::Running
            || task.attempt_run_id != request.run_id
            || task.spec.id != request.step_id
            || !task.verification_run_id.is_empty()
            || task.verification_passed.is_some()
            || task.spec.execution.executor != crate::runtime::PROVIDER_CODEX
            || mission.tasks.iter().any(|other| {
                other.spec.id != request.task_id
                    && matches!(
                        other.status,
                        TaskStatus::Running | TaskStatus::AwaitingVerification
                    )
            })
        {
            return Err(
                "abandonment requires the sole unresolved native implementation attempt".into(),
            );
        }
        let ledger_path = self
            .path
            .parent()
            .ok_or("Mission storage parent missing")?
            .join(crate::store::local_runs::LOCAL_RUN_DB_FILE);
        let mut ledger =
            Connection::open_with_flags(&ledger_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        ledger.busy_timeout(std::time::Duration::from_secs(5))?;
        let snapshot = ledger.transaction()?;
        let (status, raw): (String, String) = snapshot.query_row(
            "SELECT status,payload_json FROM local_runs WHERE run_id=?1",
            params![request.run_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let run: LocalRun = serde_json::from_str(&raw)?;
        let steps = run
            .steps
            .iter()
            .filter(|step| step.step_id == request.step_id)
            .collect::<Vec<_>>();
        if status != "waiting"
            || run.run_id != request.run_id
            || !run.awaits_delivery_reconciliation()
            || run.source == InteractionSource::Channel
            || run.runtime_provider != crate::runtime::PROVIDER_CODEX
            || run.current_step_id != request.step_id
            || !crate::workspace_registry::paths_equal(&run.workspace_ref, &mission.workspace.root)
            || run.execution_plan.as_ref().is_none_or(|plan| {
                plan.workflow_id != format!("com.himind.mission.{}", mission.mission_id)
            })
            || steps.len() != 1
            || steps[0].attempt != request.attempt
            || steps[0].runtime_provider != run.runtime_provider
        {
            return Err(
                "abandonment requires the exact delivery-uncertain LocalRun and attempt".into(),
            );
        }
        let leased: bool = snapshot.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_run_leases WHERE run_id=?1)",
            params![request.run_id],
            |row| row.get(0),
        )?;
        if leased {
            return Err(
                "the original run retains an owner reservation; abandonment was not recorded"
                    .into(),
            );
        }
        let source_key = workspace_claim_key(&mission.workspace.root);
        let claim_key = if mission.scheduling.is_some() {
            format!("attempt:{}", request.run_id)
        } else {
            source_key.clone()
        };
        let claims: Vec<(String, String, String, String, String, String)> = {
            let mut statement = tx.prepare("SELECT mission_id,task_id,run_id,workspace_key,execution_root,source_key
                FROM mission_workspace_claims WHERE mission_id=?1 OR run_id=?2 OR source_key=?3 OR workspace_key=?3")?;
            let rows = statement.query_map(
                params![request.mission_id, request.run_id, source_key],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if claims.len() != 1
            || claims.iter().any(|(m, t, r, k, root, source)| {
                m != &request.mission_id
                    || t != &request.task_id
                    || r != &request.run_id
                    || k != &claim_key
                    || source != &source_key
                    || !crate::workspace_registry::paths_equal(root, &run.workspace_ref)
            })
        {
            return Err(
                "the exact workspace claim is absent or conflicts with the native attempt".into(),
            );
        }
        let identity = format!("{}:{}:{}", request.run_id, request.step_id, request.attempt);
        let page = crate::runtime::codex_native_events::read_after(
            &crate::runtime::codex_usage::default_root(),
            &identity,
            0,
            1,
        )?;
        let evidence = page.evidence.ok_or("native evidence is absent")?;
        if evidence.observed_through_sequence != request.expected_observed_through_sequence
            || evidence.native_thread_id.as_deref() != Some(&request.expected_native_thread_id)
            || evidence.terminal_observation != "not_observed"
            || evidence.terminal_event_count != 0
        {
            return Err("native evidence changed; review the exact original attempt again".into());
        }
        // Takeover records the existing orchestration hold; abandonment uses
        // the cancellation state machine. Native/usage journals stay untouched.
        let now = now_stamp();
        append_event_tx(
            &tx,
            &request.mission_id,
            event_type,
            &request.task_id,
            if takeover {
                "已记录原生尝试人工接管；暂停后续编排，送达未知，工作区占用保留"
            } else {
                "已人工放弃未知执行；停止后续编排，原生停止未证实，工作区占用保留"
            },
            serde_json::json!({"request":request,"delivery_state":"unknown",
                "automatic_retry_allowed":false,"native_stop_proven":false,"business_completion_proven":false,
                "local_run_retained":true,"workspace_claim_retained":true,"native_evidence":evidence,
                "actor":{"source":actor.source.as_str(),"principal":actor.principal,"invocation_request_id":actor.request_id},
                "actor_evidence":"gateway_invocation_context_not_a_new_human_click"}),
            &now,
        )?;
        if !takeover {
            apply_control_status_tx(&tx, &request.mission_id, MissionStatus::Canceled, &now)?;
            append_event_tx(
                &tx,
                &request.mission_id,
                "mission_cancel",
                "",
                "用户人工放弃未知执行；原尝试不重发，停止与业务完成均未证实",
                serde_json::json!({"action":"cancel","plan_sha256":mission.plan_sha256,
                "disposition":"abandoned_unknown","request_id":request.request_id,
                "native_stop_proven":false,"business_completion_proven":false,"automatic_retry_allowed":false}),
                &now,
            )?;
        }
        let current = load_mission(&tx, &request.mission_id)?.ok_or("mission disappeared")?;
        let receipt = decision_event(
            &tx,
            "mission_id=?1 AND event_type=?2",
            params![request.mission_id, event_type],
            false,
        )?
        .ok_or("abandonment receipt missing")?;
        tx.commit()?;
        Ok(serde_json::json!({"mission":current,"disposition":receipt,"replayed":false}))
    }
}
