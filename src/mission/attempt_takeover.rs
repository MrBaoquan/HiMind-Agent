//! Exact-attempt takeover acknowledgement, never an execution/retry permit.
//!
//! This is a child of MissionStore so the decision and its event share the
//! existing Immediate transaction. LocalRun/proposal receipts stay read-only.

use super::*;
use crate::agent_core_contracts::{LocalRun, LocalRunStatus};
use crate::capability::types::InvocationContext;
use fs4::fs_std::FileExt;

const EVENT: &str = "mission_attempt_takeover_recorded";
const HOLD: &str = "MISSION_ATTEMPT_MANUAL_TAKEOVER_REQUIRED";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionAttemptTakeover {
    pub schema_version: String,
    pub mission_id: String,
    pub request_id: String,
    pub expected_plan_revision: u64,
    pub expected_plan_sha256: String,
    pub task_id: String,
    pub run_id: String,
    pub step_id: String,
    pub attempt: u32,
    pub expected_proposal_binding_sha256: String,
    pub reason: String,
}

impl MissionAttemptTakeover {
    pub(crate) fn validate(&self) -> Result<(), Box<dyn Error>> {
        if self.schema_version != "mission.attempt.takeover.v1"
            || self.expected_plan_revision == 0
            || self.attempt == 0
        {
            return Err("invalid attempt takeover version or attempt identity".into());
        }
        for (name, value) in [
            ("mission_id", &self.mission_id),
            ("task_id", &self.task_id),
            ("run_id", &self.run_id),
            ("step_id", &self.step_id),
            ("request_id", &self.request_id),
        ] {
            require_id(name, value)?;
        }
        require_sha256(&self.expected_plan_sha256)?;
        require_sha256(&self.expected_proposal_binding_sha256)?;
        require_text("takeover reason", &self.reason, 2_000)
    }
}

/// Both contracts use the same formal capability. Native v2 reuses the native
/// disposition identity and validator; legacy v1 remains immutable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum MissionAttemptTakeoverInput {
    Legacy(MissionAttemptTakeover),
    Native(MissionAttemptAbandon),
}

impl MissionAttemptTakeoverInput {
    pub(crate) fn validate(&self) -> Result<(), Box<dyn Error>> {
        match self {
            Self::Legacy(request) => request.validate(),
            Self::Native(request) => request.validate_for(true),
        }
    }

    pub(crate) fn input_schema(legacy: serde_json::Value) -> serde_json::Value {
        let mut native = MissionAttemptAbandon::input_schema();
        native["properties"]["schema_version"] =
            serde_json::json!({"type":"string","enum":["mission.attempt.takeover.v2"]});
        let mut schema = legacy.clone();
        schema["required"]
            .as_array_mut()
            .unwrap()
            .retain(|value| value != "expected_proposal_binding_sha256");
        for (key, value) in native["properties"].as_object().unwrap() {
            schema["properties"]
                .as_object_mut()
                .unwrap()
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
        schema["properties"]["schema_version"] = serde_json::json!({"type":"string","enum":["mission.attempt.takeover.v1","mission.attempt.takeover.v2"]});
        schema["oneOf"] = serde_json::json!([legacy, native]);
        // The typed validator is authoritative for variant-specific required
        // properties because the generic Gateway schema subset omits oneOf.
        schema
    }

    pub(crate) fn record(
        &self,
        store: &MissionStore,
        actor: &InvocationContext,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        self.validate()?;
        match self {
            Self::Legacy(request) => Ok(serde_json::to_value(
                store.record_attempt_takeover(request, actor)?,
            )?),
            Self::Native(request) => {
                Ok(store.record_native_takeover(request, actor)?["mission"].clone())
            }
        }
    }
}

/// A durable hold is an observation/decision. It never claims native liveness,
/// stopped delivery, a failed implementation, or eligibility for a fresh send.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionAttemptResolution {
    pub contract_version: String,
    pub state: String,
    pub delivery_state: String,
    pub automatic_retry_allowed: bool,
    pub request_id: String,
    pub event_id: String,
    pub run_id: String,
    pub step_id: String,
    pub attempt: u32,
    pub proposal_binding_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_through_sequence: Option<u64>,
    pub recorded_at: String,
}

/// Fail closed even if a stale writer incorrectly changes the Task projection
/// to Failed/Canceled: a failed ancestor must not create a replacement sibling.
pub(super) fn require_no_unresolved_takeover(
    connection: &Connection,
    mission_id: &str,
) -> Result<(), Box<dyn Error>> {
    if super::attempt_abandon::recorded(connection, mission_id)? {
        return Err("MISSION_ATTEMPT_ABANDONED_UNKNOWN".into());
    }
    if has_unresolved_takeover(connection, mission_id)? {
        return Err(HOLD.into());
    }
    Ok(())
}

pub(super) fn has_unresolved_takeover(
    connection: &Connection,
    mission_id: &str,
) -> Result<bool, Box<dyn Error>> {
    // There is deliberately no clear/retry action in this acknowledgement API.
    // Future resolution requires separately verified, exact native evidence.
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM mission_events WHERE mission_id=?1 AND event_type=?2)",
        params![mission_id, EVENT],
        |row| row.get(0),
    )?)
}

pub(super) fn project(
    connection: &Connection,
    mission_id: &str,
    task_id: &str,
    run_id: &str,
) -> Result<Option<MissionAttemptResolution>, Box<dyn Error>> {
    let Some(event) = decision_event(
        connection,
        "mission_id=?1 AND task_id=?2 AND event_type='mission_attempt_takeover_recorded'
         AND json_extract(payload_json,'$.request.run_id')=?3",
        params![mission_id, task_id, run_id],
        true,
    )?
    else {
        return Ok(None);
    };
    let request: MissionAttemptTakeoverInput =
        serde_json::from_value(event.payload["request"].clone())?;
    request.validate()?;
    let (request_mission, request_task, mut resolution) = match request {
        MissionAttemptTakeoverInput::Legacy(request) => (
            request.mission_id,
            request.task_id,
            MissionAttemptResolution {
                contract_version: "mission.attempt_resolution.v1".into(),
                state: "manual_takeover_required".into(),
                delivery_state: "unknown".into(),
                automatic_retry_allowed: false,
                request_id: request.request_id,
                event_id: event.event_id.clone(),
                run_id: request.run_id,
                step_id: request.step_id,
                attempt: request.attempt,
                proposal_binding_sha256: request.expected_proposal_binding_sha256,
                native_thread_id: None,
                observed_through_sequence: None,
                recorded_at: event.occurred_at.clone(),
            },
        ),
        MissionAttemptTakeoverInput::Native(request) => (
            request.mission_id,
            request.task_id,
            MissionAttemptResolution {
                contract_version: "mission.attempt_resolution.v1".into(),
                state: "manual_takeover_required".into(),
                delivery_state: "unknown".into(),
                automatic_retry_allowed: false,
                request_id: request.request_id,
                event_id: event.event_id.clone(),
                run_id: request.run_id,
                step_id: request.step_id,
                attempt: request.attempt,
                proposal_binding_sha256: String::new(),
                native_thread_id: Some(request.expected_native_thread_id),
                observed_through_sequence: Some(request.expected_observed_through_sequence),
                recorded_at: event.occurred_at.clone(),
            },
        ),
    };
    if request_mission != mission_id
        || request_task != task_id
        || resolution.run_id != run_id
        || event.payload["delivery_state"] != "unknown"
        || event.payload["automatic_retry_allowed"] != false
        || event.payload["native_stop_proven"] != false
    {
        return Err("attempt takeover receipt is inconsistent".into());
    }
    resolution.event_id = event.event_id;
    Ok(Some(resolution))
}

impl MissionStore {
    pub(crate) fn record_attempt_takeover(
        &self,
        request: &MissionAttemptTakeover,
        actor: &InvocationContext,
    ) -> Result<MissionView, Box<dyn Error>> {
        request.validate()?;
        require_text("takeover caller", &actor.principal, 512)?;
        // Acquire only after Gateway approval. This is the dispatcher's exact
        // nonblocking OS lock, not a new recovery engine or a queued dispatch.
        let lock_root = crate::store::paths::agent_home().join("mission-dispatch-locks");
        fs::create_dir_all(&lock_root)?;
        let dispatch_lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_root.join(format!("{}.lock", request.mission_id)))?;
        if !dispatch_lock.try_lock_exclusive()? {
            return Err("Mission dispatch is still draining; takeover was not recorded".into());
        }
        // Do not create/migrate storage or restore legacy claims on rejection
        // or replay. Keep the original run and every existing claim unchanged.
        let mut connection = Connection::open_with_flags(
            &self.path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mission = load_mission(&tx, &request.mission_id)?.ok_or("mission not found")?;
        if let Some(event) = decision_event(
            &tx,
            "mission_id=?1 AND event_type='mission_attempt_takeover_recorded'
             AND json_extract(payload_json,'$.request.request_id')=?2",
            params![request.mission_id, request.request_id],
            false,
        )? {
            let previous: MissionAttemptTakeover =
                serde_json::from_value(event.payload["request"].clone())?;
            if previous != *request {
                return Err("takeover request_id was already used with different values".into());
            }
            // An exact replay reads the same durable decision, even after a
            // later operator stop. It does not re-observe, send, or append.
            tx.commit()?;
            return Ok(mission);
        }
        if !matches!(
            mission.status,
            MissionStatus::Active | MissionStatus::Waiting
        ) || mission.plan_revision != request.expected_plan_revision
            || mission.plan_sha256 != request.expected_plan_sha256
            || mission.confirmation.as_ref().map(|c| &c.plan_sha256)
                != Some(&request.expected_plan_sha256)
        {
            return Err("takeover requires the exact current confirmed plan".into());
        }
        let task = mission
            .tasks
            .iter()
            .find(|task| task.spec.id == request.task_id)
            .ok_or("takeover task not found")?;
        if task.status != TaskStatus::Running
            || task.attempt_run_id != request.run_id
            || !task.verification_run_id.is_empty()
            || task.verification_passed.is_some()
            || task.spec.id != request.step_id
            || task.spec.execution.executor != crate::runtime::PROVIDER_CODEX
        {
            return Err("takeover requires the exact unresolved implementation attempt".into());
        }
        if has_unresolved_takeover(&tx, &request.mission_id)? {
            return Err("a takeover decision already exists; replay its original request".into());
        }
        let ledger_path = self
            .path
            .parent()
            .ok_or("Mission storage parent missing")?
            .join(crate::store::local_runs::LOCAL_RUN_DB_FILE);
        let mut ledger_connection = Connection::open_with_flags(
            &ledger_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        ledger_connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let ledger_snapshot = ledger_connection.transaction()?;
        let (status, raw): (String, String) = ledger_snapshot.query_row(
            "SELECT status,payload_json FROM local_runs WHERE run_id=?1",
            params![request.run_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let run: LocalRun = serde_json::from_str(&raw)?;
        if status != "canceled"
            || run.status != LocalRunStatus::Canceled
            || run.run_id != request.run_id
            || run.runtime_provider != task.spec.execution.executor
            || !run.current_step_id.is_empty()
            || run.execution_plan.as_ref().is_none_or(|plan| {
                plan.workflow_id != format!("com.himind.mission.{}", mission.mission_id)
            })
            || run
                .steps
                .iter()
                .filter(|step| step.step_id == request.step_id)
                .map(|step| step.attempt)
                .max()
                != Some(request.attempt)
            || run
                .steps
                .iter()
                .filter(|step| {
                    step.step_id == request.step_id
                        && step.attempt == request.attempt
                        && step.runtime_provider == run.runtime_provider
                })
                .count()
                != 1
        {
            return Err("takeover requires the exact Canceled LocalRun and attempt".into());
        }
        // Retain even an expired lease row: expiry alone is not native-stop
        // proof, and this operation must never evict or release an owner.
        let leased: bool = ledger_snapshot.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_run_leases WHERE run_id=?1)",
            params![request.run_id],
            |row| row.get(0),
        )?;
        if leased {
            return Err(
                "the original run still has an owner reservation; takeover was not recorded".into(),
            );
        }
        let ledger = crate::store::local_runs::LocalRunLedger::new(&ledger_path);
        let receipt = ledger
            .mission_proposal_readback(&request.run_id, &request.step_id, request.attempt)?
            .ok_or("the exact retained private proposal is missing")?;
        receipt.binding.require_implementation()?;
        if receipt.observation.binding_sha256 != request.expected_proposal_binding_sha256
            || receipt.binding.mission_id != mission.mission_id
            || receipt.binding.mission_plan_sha256 != request.expected_plan_sha256
            || receipt.binding.provider != run.runtime_provider
            || receipt.binding.workflow_plan_digest
                != run
                    .execution_plan
                    .as_ref()
                    .ok_or("run execution plan missing")?
                    .plan_digest
            || !crate::workspace_registry::paths_equal(
                &receipt.binding.workspace_ref,
                &run.workspace_ref,
            )
        {
            return Err("retained private proposal differs from the reviewed attempt".into());
        }
        let workspace_key = workspace_claim_key(&mission.workspace.root);
        let claim_key = if mission.scheduling.is_some() {
            format!("attempt:{}", request.run_id)
        } else {
            workspace_key.clone()
        };
        let claims = {
            let mut statement = tx.prepare(
                "SELECT mission_id,task_id,run_id,workspace_key,source_key,execution_root
                 FROM mission_workspace_claims
                 WHERE mission_id=?1 OR run_id=?3 OR workspace_key=?2 OR source_key=?2",
            )?;
            let rows = statement.query_map(
                params![mission.mission_id, workspace_key, request.run_id],
                |row| {
                    Ok(serde_json::json!({"mission_id":row.get::<_,String>(0)?,
                    "task_id":row.get::<_,String>(1)?,"run_id":row.get::<_,String>(2)?,
                    "workspace_key":row.get::<_,String>(3)?,"source_key":row.get::<_,String>(4)?,
                    "execution_root":row.get::<_,String>(5)?}))
                },
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if claims.len() != 1
            || claims.iter().any(|claim| {
                claim["mission_id"] != request.mission_id
                    || claim["task_id"] != request.task_id
                    || claim["run_id"] != request.run_id
                    || claim["source_key"] != workspace_key
                    || claim["workspace_key"] != claim_key
                    || !claim["execution_root"].as_str().is_some_and(|root| {
                        crate::workspace_registry::paths_equal(root, &run.workspace_ref)
                    })
            })
        {
            return Err(
                "the exact workspace claim is absent or conflicts with the retained attempt".into(),
            );
        }
        let now = now_stamp();
        append_event_tx(
            &tx,
            &request.mission_id,
            EVENT,
            &request.task_id,
            "已记录原尝试接管；送达回执待核对，不会自动重试",
            serde_json::json!({"request":request,
                "actor":{"source":actor.source.as_str(),"principal":actor.principal,
                    "invocation_request_id":actor.request_id},
                "actor_evidence":"gateway_invocation_context_not_a_new_human_click",
                "delivery_state":"unknown","automatic_retry_allowed":false,"native_stop_proven":false,
                "host_observation":{"local_run_status":"canceled","local_run_updated_at":run.updated_at,
                    "binding_sha256":receipt.observation.binding_sha256,
                    "accepted_turn_recorded":receipt.observation.accepted_turn_id.is_some(),
                    "terminal_recorded":receipt.observation.terminal_sha256.is_some(),
                    "owner_reservation_absent":true,"claims_retained":claims}}),
            &now,
        )?;
        let current = load_mission(&tx, &request.mission_id)?.ok_or("mission disappeared")?;
        tx.commit()?;
        Ok(current)
    }
}
