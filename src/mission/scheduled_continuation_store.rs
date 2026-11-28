//! Narrow explicit continuation of a failed, unchanged human-scheduled candidate.
//! The request expresses a new approved decision, never proof of non-delivery.
use super::*;
use crate::agent_core_contracts::{LocalRun, LocalRunStatus};
use crate::mission::draft_workspace::{self, PreparedWorkspace};
use crate::mission::follow_up::MissionFollowUpAdd;
use fs4::fs_std::FileExt;

pub(super) struct Admission {
    pub(super) receipt: serde_json::Value,
    _dispatch_lock: fs::File,
    _workspace_lease: crate::workspace_lease::RuntimeLeaseGuard,
}

fn same_contract(child: &MissionTaskSpec, parent: &MissionTaskSpec) -> bool {
    child.id != parent.id
        && child.repair_of == parent.id
        && child.title == parent.title
        && child.objective == parent.objective
        && child.depends_on == parent.depends_on
        && child.read_paths == parent.read_paths
        && child.write_paths == parent.write_paths
        && child.acceptance_criteria == parent.acceptance_criteria
        && child.required_checks == parent.required_checks
        && child.execution == parent.execution
}

fn receipt(
    mission: &MissionView,
    prepared: &PreparedWorkspace,
    request: &MissionFollowUpAdd,
    task: &MissionTaskSpec,
) -> Result<serde_json::Value, Box<dyn Error>> {
    let continuation = request
        .scheduled_continuation
        .as_ref()
        .ok_or("scheduled continuation request missing")?;
    // These identities are host-loaded/recomputed, not a caller-supplied
    // receipt or claim that the prior native request was never delivered.
    Ok(serde_json::json!({
        "schema_version":"mission_scheduled_continuation_receipt.v1",
        "mission_id":mission.mission_id,"plan_sha256":mission.plan_sha256,
        "occurrence_id":prepared.target.occurrence_id,
        "prepared_workspace_sha256":draft_workspace::prepared_workspace_sha256(prepared)?,
        "source_root":prepared.candidate.source_root,"candidate_root":prepared.candidate.candidate_root,
        "pause_event_id":continuation.expected_pause_event_id,
        "parent_task_id":continuation.failed_task_id,"previous_failed_run_id":continuation.failed_run_id,
        "new_task_id":task.id,
        "task_spec_sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(task)?)),
        "request_sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(request)?)),
        "candidate_policy":"unchanged_prepared_snapshot",
        "previous_delivery":"retained_without_replay_or_reclassification",
    }))
}

fn manual_pause(
    connection: &Connection,
    mission: &MissionView,
) -> Result<Option<MissionEvent>, Box<dyn Error>> {
    Ok(decision_event(connection,
        "event.mission_id=?1 AND event.event_type IN ('mission_pause','mission_resume','budget_exhausted')
         AND event.sequence > (SELECT MAX(sequence) FROM mission_events WHERE mission_id=?1
             AND event_type='plan_confirmed' AND json_extract(payload_json,'$.plan_sha256')=?2)",
        params![mission.mission_id, mission.plan_sha256], true)?
        .filter(|event| event.event_type == "mission_pause" && event.payload["action"] == "pause"
            && event.payload.get("verification_run_id").is_none()))
}

fn may_finish_admitted_attempt(mission: &MissionView) -> bool {
    mission.status == MissionStatus::Active
        || (mission.status == MissionStatus::Waiting
            && mission
                .effective_wait
                .as_ref()
                .is_some_and(|wait| wait.reason == "manual_pause"))
}

/// Validate every host receipt from this task back to the selected delivery.
/// No selected-task mutation or caller boolean can authorize a repair task.
fn task_authority_on(
    connection: &Connection,
    mission: &MissionView,
    prepared: &PreparedWorkspace,
    task_id: &str,
) -> Result<bool, Box<dyn Error>> {
    let confirmation = mission
        .confirmation
        .as_ref()
        .ok_or("scheduled confirmation missing")?;
    if confirmation.plan_sha256 != mission.plan_sha256 {
        return Err("scheduled continuation confirmation changed".into());
    }
    let prepared_sha256 = draft_workspace::prepared_workspace_sha256(prepared)?;
    let mut current = task_id;
    let mut seen = BTreeSet::new();
    let mut continuation_seen = false;
    loop {
        if !seen.insert(current.to_string()) || seen.len() > mission.tasks.len() {
            return Err("scheduled continuation ancestry is cyclic".into());
        }
        let child = mission
            .tasks
            .iter()
            .find(|task| task.spec.id == current)
            .ok_or("scheduled continuation task missing")?;
        if child.spec.repair_of.is_empty() {
            if !confirmation
                .selected_task_ids
                .iter()
                .any(|id| id == current)
            {
                return Err("scheduled task is not part of the current confirmation".into());
            }
            return Ok(continuation_seen);
        }
        continuation_seen = true;
        let parent = mission
            .tasks
            .iter()
            .find(|task| task.spec.id == child.spec.repair_of)
            .ok_or("scheduled continuation parent missing")?;
        if parent.status != TaskStatus::Failed
            || !parent.verification_run_id.is_empty()
            || parent.attempt_run_id.is_empty()
            || !same_contract(&child.spec, &parent.spec)
        {
            return Err(
                "scheduled continuation differs from its failed implementation parent".into(),
            );
        }
        let event = decision_event(
            connection,
            "event.mission_id=?1 AND event.event_type='follow_up_tasks_added'
             AND json_extract(event.payload_json,'$.follow_up_request.tasks[0].id')=?2",
            params![mission.mission_id, current],
            true,
        )?
        .ok_or("scheduled continuation has no host receipt")?;
        let original: MissionFollowUpAdd =
            serde_json::from_value(event.payload["follow_up_request"].clone())?;
        original.validate()?;
        let continuation = original
            .scheduled_continuation
            .as_ref()
            .ok_or("scheduled continuation request receipt missing")?;
        if original.mission_id != mission.mission_id
            || original.expected_plan_sha256 != mission.plan_sha256
            || original.tasks[0].id != current
            || continuation.expected_occurrence_id != prepared.target.occurrence_id
            || continuation.expected_prepared_workspace_sha256 != prepared_sha256
            || continuation.failed_task_id != parent.spec.id
            || continuation.failed_run_id != parent.attempt_run_id
            || original.tasks[0].bind(parent.spec.execution.clone()) != child.spec
            || event.payload["scheduled_continuation_receipt"]
                != receipt(mission, prepared, &original, &child.spec)?
        {
            return Err(
                "scheduled continuation host receipt does not bind the complete task".into(),
            );
        }
        let pause = decision_event(
            connection,
            "event.mission_id=?1 AND event.event_id=?2 AND event.event_type='mission_pause'",
            params![mission.mission_id, continuation.expected_pause_event_id],
            true,
        )?
        .ok_or("scheduled continuation pause receipt missing")?;
        if pause.sequence >= event.sequence
            || pause.payload["action"] != "pause"
            || pause.payload.get("verification_run_id").is_some()
        {
            return Err("scheduled continuation is not bound to an explicit prior pause".into());
        }
        current = &parent.spec.id;
    }
}

/// Called only for a fresh request, after exact task-ID replay reconciliation.
/// Locks survive until the insertion transaction commits or rolls back.
pub(super) fn admit(
    connection: &Connection,
    mission: &MissionView,
    request: &MissionFollowUpAdd,
    tasks: &[MissionTaskSpec],
) -> Result<Option<Admission>, Box<dyn Error>> {
    let Some(continuation) = &request.scheduled_continuation else {
        return Ok(None);
    };
    if !is_human_scheduled(mission) || mission.status != MissionStatus::Waiting {
        return Err("scheduled continuation requires a paused human-scheduled Mission".into());
    }
    let pause = manual_pause(connection, mission)?
        .filter(|event| event.event_id == continuation.expected_pause_event_id)
        .ok_or("scheduled continuation requires the current explicit manual pause receipt")?;
    let prepared = confirmed_draft_workspace_on(connection, mission)?
        .ok_or("scheduled continuation prepared workspace missing")?;
    if continuation.expected_occurrence_id != prepared.target.occurrence_id
        || continuation.expected_prepared_workspace_sha256
            != draft_workspace::prepared_workspace_sha256(&prepared)?
        || mission.tasks.iter().any(|task| {
            matches!(
                task.status,
                TaskStatus::Running | TaskStatus::AwaitingVerification
            )
        })
    {
        return Err("scheduled continuation frozen identity changed or work is in flight".into());
    }
    let task = tasks
        .first()
        .filter(|_| tasks.len() == 1)
        .ok_or("scheduled continuation requires exactly one new child")?;
    let parent = mission
        .tasks
        .iter()
        .find(|parent| parent.spec.id == continuation.failed_task_id)
        .ok_or("scheduled continuation failed parent missing")?;
    if parent.status != TaskStatus::Failed
        || parent.attempt_run_id != continuation.failed_run_id
        || !parent.verification_run_id.is_empty()
        || parent.attempt_run_id.is_empty()
        || !same_contract(task, &parent.spec)
        || mission.tasks.iter().any(|other| {
            other.spec.repair_of == parent.spec.id && other.status != TaskStatus::Canceled
        })
    {
        return Err(
            "scheduled continuation must exactly retain one failed implementation leaf contract"
                .into(),
        );
    }
    task_authority_on(connection, mission, &prepared, &parent.spec.id)?;

    // Use the same nonblocking OS lock as dispatch_next/retry_verification.
    // It cannot deadlock a dispatcher waiting for this transaction: contention
    // rejects this request immediately instead of waiting with the DB lock.
    let lock_root = crate::store::paths::agent_home().join("mission-dispatch-locks");
    fs::create_dir_all(&lock_root)?;
    let dispatch_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_root.join(format!("{}.lock", mission.mission_id)))?;
    if !dispatch_lock.try_lock_exclusive()? {
        return Err("scheduled continuation requires drained Mission dispatch".into());
    }
    let candidate_key = workspace_claim_key(&mission.workspace.root);
    let source_key = workspace_claim_key(&prepared.candidate.source_root);
    let claimed: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM mission_workspace_claims WHERE mission_id=?1
         OR workspace_key IN (?2,?3) OR source_key IN (?2,?3))",
        params![mission.mission_id, candidate_key, source_key],
        |row| row.get(0),
    )?;
    if claimed {
        return Err("scheduled continuation requires drained workspace claims".into());
    }

    // Read the existing ledger without creating, migrating or rewriting it.
    // A terminal Failed row is not evidence that delivery never happened.
    let ledger = Connection::open_with_flags(
        crate::store::paths::agent_home().join(crate::store::local_runs::LOCAL_RUN_DB_FILE),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let now = Utc::now().timestamp();
    let mut old_failed_run = None;
    let expected_workflow = format!("com.himind.mission.{}", mission.mission_id);
    for previous in &mission.tasks {
        for run_id in [&previous.attempt_run_id, &previous.verification_run_id]
            .into_iter()
            .filter(|id| !id.is_empty())
        {
            let (status, raw): (String, String) = ledger.query_row(
                "SELECT status,payload_json FROM local_runs WHERE run_id=?1",
                params![run_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let run: LocalRun = serde_json::from_str(&raw)?;
            let leased: bool = ledger.query_row(
                "SELECT EXISTS(SELECT 1 FROM local_run_leases WHERE run_id=?1 AND expires_at>?2)",
                params![run_id, now],
                |row| row.get(0),
            )?;
            if !run.status.is_terminal()
                || leased
                || run.run_id != *run_id
                || serde_json::to_value(&run.status)?.as_str() != Some(status.as_str())
            {
                return Err(
                    "scheduled continuation requires terminal unleased prior LocalRuns".into(),
                );
            }
            if run_id == &continuation.failed_run_id {
                if run.status != LocalRunStatus::Failed
                    || run.runtime_provider != crate::runtime::PROVIDER_CODEX
                    || !crate::workspace_registry::paths_equal(
                        &run.workspace_ref,
                        &mission.workspace.root,
                    )
                    || run
                        .execution_plan
                        .as_ref()
                        .is_none_or(|plan| plan.workflow_id != expected_workflow)
                    || !run.steps.iter().any(|step| {
                        step.step_id == parent.spec.id
                            && step.status == crate::agent_core_contracts::LocalStepStatus::Failed
                    })
                {
                    return Err("scheduled continuation failed LocalRun identity does not match the implementation".into());
                }
                old_failed_run = Some(run.run_id);
            }
        }
    }
    if old_failed_run.is_none() {
        return Err("scheduled continuation prior failed LocalRun missing".into());
    }
    let inflight: bool = ledger.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_runs WHERE status IN ('queued','running','waiting')
         AND json_extract(payload_json,'$.execution_plan.workflow_id') IN (?1,?2))",
        params![
            expected_workflow,
            format!("com.himind.mission.verify.{}", mission.mission_id)
        ],
        |row| row.get(0),
    )?;
    if inflight {
        return Err("scheduled continuation has an in-flight LocalRun".into());
    }
    let leases = crate::workspace_lease::list(
        &serde_json::json!({"workspace_root":mission.workspace.root}),
    )?;
    if leases["leases"]
        .as_array()
        .is_none_or(|leases| !leases.is_empty())
    {
        return Err("scheduled continuation requires an unleased candidate".into());
    }
    let workspace_lease = crate::workspace_lease::RuntimeLeaseGuard::acquire(
        std::path::Path::new(&mission.workspace.root),
        &format!("continuation:{}:{}", mission.mission_id, task.id),
        120,
    )?;
    draft_workspace::validate_initial_prepared_workspace(&prepared)?;
    let value = receipt(mission, &prepared, request, task)?;
    debug_assert_eq!(value["pause_event_id"], pause.event_id);
    Ok(Some(Admission {
        receipt: value,
        _dispatch_lock: dispatch_lock,
        _workspace_lease: workspace_lease,
    }))
}

impl MissionStore {
    /// Native preauthorization has no human prepared-workspace receipt. Keep
    /// its original Mission/task and durable workspace claim in one snapshot;
    /// the caller separately rechecks the exact schedule authorization and OS
    /// lifetime lease. This grants no replacement run or workspace ownership.
    pub(crate) fn require_native_candidate_claim_authority(
        &self,
        expected: &MissionView,
        task: &MissionTaskView,
        candidate: &str,
        occurrence: &str,
    ) -> Result<(), Box<dyn Error>> {
        let mut connection = self.authority_connection()?;
        let snapshot = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let mission = load_mission(&snapshot, &expected.mission_id)?.ok_or("Mission missing")?;
        let candidate_root = fs::canonicalize(candidate)?;
        if !may_finish_admitted_attempt(&mission)
            || mission.plan_revision != expected.plan_revision
            || mission.plan_sha256 != expected.plan_sha256
            || mission.confirmation != expected.confirmation
            || mission.confirmation.is_none()
            || mission.workspace != expected.workspace
            || mission.handoff != expected.handoff
            || mission.budget != expected.budget
            || mission.assignment != expected.assignment
            || mission.workflow != expected.workflow
            || mission.objective != expected.objective
            || mission.acceptance_criteria != expected.acceptance_criteria
            || mission.required_acceptance != expected.required_acceptance
            || mission.workspace.execution_mode != "native_tools"
            || !mission.handoff.as_ref().is_some_and(|handoff| {
                handoff.source_client == "scheduler-candidate"
                    && handoff.source_reference == occurrence
            })
            || !matches!(
                task.status,
                TaskStatus::Running | TaskStatus::AwaitingVerification
            )
            || task.attempt_run_id.is_empty()
            || !mission.tasks.iter().any(|current| current == task)
            || fs::canonicalize(&mission.workspace.root)? != candidate_root
        {
            return Err(
                "native scheduled Mission authority or current task attempt changed".into(),
            );
        }
        let execution_root: Option<String> = snapshot
            .query_row(
                "SELECT execution_root FROM mission_workspace_claims
             WHERE mission_id=?1 AND task_id=?2 AND run_id=?3 AND source_key=?4",
                params![
                    mission.mission_id,
                    task.spec.id,
                    task.attempt_run_id,
                    workspace_claim_key(&mission.workspace.root)
                ],
                |row| row.get(0),
            )
            .optional()?;
        if !execution_root
            .filter(|root| !root.is_empty())
            .is_some_and(|root| fs::canonicalize(root).is_ok_and(|root| root == candidate_root))
        {
            return Err(
                "native scheduled Mission does not own its exact candidate workspace claim".into(),
            );
        }
        Ok(())
    }

    /// Re-read the confirmed occurrence and its exact implementation claim
    /// in one snapshot. A run ID by itself is only a workspace lookup key.
    /// The caller must still hold the dispatch lock and live workspace lease.
    pub(crate) fn require_scheduled_claim_authority(
        &self,
        expected: &MissionView,
        prepared: &PreparedWorkspace,
        task: &MissionTaskView,
    ) -> Result<bool, Box<dyn Error>> {
        let mut connection = self.authority_connection()?;
        let snapshot = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let mission = load_mission(&snapshot, &expected.mission_id)?.ok_or("Mission missing")?;
        // An unrelated native plan change may retain this exact live attempt.
        // Reuse the host's input-signature receipts rather than refreshing the
        // original authority snapshot or accepting every older plan revision.
        let same_confirmation = mission.plan_revision == expected.plan_revision
            && mission.plan_sha256 == expected.plan_sha256
            && mission.confirmation == expected.confirmation;
        let retained_native_attempt = !same_confirmation
            && mission.workspace.execution_mode == "native_tools"
            && mission.workspace == expected.workspace
            && mission.handoff == expected.handoff
            && mission.plan_revision > expected.plan_revision
            && mission.plan_sha256 != expected.plan_sha256
            && expected.tasks.iter().any(|original| original == task)
            && confirmed_draft_workspace_on(&snapshot, expected)?.as_ref() == Some(prepared)
            && evidence_plan_compatible_on(
                &snapshot,
                &mission,
                &task.spec.id,
                &task.attempt_run_id,
                &expected.plan_sha256,
            )?
            && crate::mission::attempt_signature::input_signature(expected, task)
                == crate::mission::attempt_signature::input_signature(&mission, task);
        if !may_finish_admitted_attempt(&mission)
            || !(same_confirmation || retained_native_attempt)
            || !matches!(
                task.status,
                TaskStatus::Running | TaskStatus::AwaitingVerification
            )
            || task.attempt_run_id.is_empty()
            || !mission.tasks.iter().any(|current| current == task)
        {
            return Err("scheduled Mission confirmation or current task attempt changed".into());
        }
        let proof = confirmed_draft_workspace_on(&snapshot, &mission)?
            .ok_or("scheduled Mission has no confirmed prepared workspace")?;
        if &proof != prepared {
            return Err("scheduled Mission occurrence or prepared workspace changed".into());
        }
        let source_key = workspace_claim_key(&mission.workspace.root);
        let candidate_root = fs::canonicalize(&proof.candidate.candidate_root)?;
        let execution_root: Option<String> = snapshot
            .query_row(
                "SELECT execution_root FROM mission_workspace_claims
                 WHERE mission_id=?1 AND task_id=?2 AND run_id=?3 AND source_key=?4",
                params![
                    mission.mission_id,
                    task.spec.id,
                    task.attempt_run_id,
                    source_key
                ],
                |row| row.get(0),
            )
            .optional()?;
        if !execution_root
            .filter(|root| !root.is_empty())
            .is_some_and(|root| fs::canonicalize(root).is_ok_and(|root| root == candidate_root))
        {
            return Err(
                "scheduled Mission does not own its exact candidate workspace claim".into(),
            );
        }
        task_authority_on(&snapshot, &mission, &proof, &task.spec.id)
    }

    /// Returns true only for a host-receipted continuation, false for the
    /// original selected delivery. Both are checked against current binding.
    #[cfg(test)]
    pub(crate) fn require_scheduled_task_authority(
        &self,
        mission: &MissionView,
        prepared: &PreparedWorkspace,
        task_id: &str,
    ) -> Result<bool, Box<dyn Error>> {
        task_authority_on(&self.connection()?, mission, prepared, task_id)
    }
}
