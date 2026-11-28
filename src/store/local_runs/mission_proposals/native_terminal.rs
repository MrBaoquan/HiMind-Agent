//! Finalize only a strictly attested unsuccessful original native turn before
//! any proposal freeze/application. Reservation and unknown usage stay intact.
use super::*;
use crate::runtime::codex_candidate::VerifiedNativeTerminal;

const MODE: &str = "mission_native_terminal_v1";
const CONFLICT: &str = "MISSION_NATIVE_TERMINAL_EVIDENCE_CONFLICT";
const FENCE: &str = "MISSION_NATIVE_TERMINAL_ACTIVE_ATTEMPT_REQUIRED";

impl LocalRunLedger {
    pub(crate) fn finalize_native_terminal(
        &self,
        terminal: &mut VerifiedNativeTerminal,
        verify_mission_claim: impl FnOnce(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
    ) -> Result<LocalRun, Box<dyn Error>> {
        // A replay is a read of one exact committed fact, not a reason to make
        // terminal runs lease-claimable or to overwrite another failed outcome.
        let mut db = self.mission_proposal_read_connection()?;
        let snapshot = db.transaction()?;
        if let Some(run) = committed_in(&snapshot, terminal)? {
            terminal.verify_unchanged()?;
            return Ok(run);
        }
        drop(snapshot);
        drop(db);
        let run_id = terminal.binding().run_id.clone();
        let owner = super::super::new_run_lease_owner();
        if !self.claim_private_implementation_readback(&run_id, &owner)? {
            return Err("MISSION_NATIVE_TERMINAL_RECOVERY_LEASE_BUSY".into());
        }
        let _lease = super::super::RunRecoveryLease {
            ledger: self,
            run_id: &run_id,
            owner: owner.clone(),
        };
        self.commit_native_terminal(terminal, &owner, verify_mission_claim)
    }

    fn commit_native_terminal(
        &self,
        terminal: &mut VerifiedNativeTerminal,
        owner: &str,
        verify_mission_claim: impl FnOnce(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
    ) -> Result<LocalRun, Box<dyn Error>> {
        let binding = terminal.binding().clone();
        let mut db = self.connection()?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (status, encoded): (String, String) = tx.query_row(
            "SELECT r.status,r.payload_json FROM local_runs r JOIN local_run_leases l ON l.run_id=r.run_id
             WHERE r.run_id=?1 AND l.owner=?2 AND l.expires_at>?3",
            params![binding.run_id, owner, unix_now_i64()], |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional()?.ok_or(FENCE)?;
        let mut run: LocalRun = serde_json::from_str(&encoded)?;
        require_run_shape(&run, terminal, false)?;
        let waiting = run.awaits_delivery_reconciliation();
        if status != if waiting { "waiting" } else { "running" } {
            return Err(FENCE.into());
        }
        let original_owner: String = tx.query_row(
            "SELECT owner FROM private_mission_proposals_v1 WHERE run_id=?1 AND step_id=?2 AND attempt=?3",
            params![binding.run_id,binding.step_id,binding.attempt], |row| row.get(0),
        )?;
        if owner == original_owner
            || owner
                .strip_prefix("workflow-pid-")
                .and_then(|rest| rest.split_once('-'))
                .and_then(|(pid, nonce)| {
                    (!nonce.is_empty())
                        .then(|| pid.parse::<u32>().ok())
                        .flatten()
                })
                != Some(std::process::id())
        {
            return Err(FENCE.into());
        }
        require_unused(&tx, terminal)?;
        completion_boundary::require_completion_boundary(&tx, &binding, waiting)?;
        // Independent stores only. The callback must not reopen LocalRun while
        // this write transaction holds the original attempt and stop fence.
        verify_mission_claim(&binding)?;
        terminal.verify_unchanged()?;
        if !tx.query_row("SELECT EXISTS(SELECT 1 FROM local_run_leases WHERE run_id=?1 AND owner=?2 AND expires_at>?3)",
            params![binding.run_id,owner,unix_now_i64()],|row|row.get::<_,bool>(0))? { return Err(FENCE.into()); }
        let now = unix_now_string();
        let sequence = LocalRunLedger::next_runtime_sequence_in(&tx, &binding.run_id)?;
        let event = RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.into(),
            event_id: event_id(&binding),
            run_id: binding.run_id.clone(),
            step_id: binding.step_id.clone(),
            capability_id: run.steps[0].capability_id.clone(),
            sequence,
            occurred_at: now.clone(),
            provider: binding.provider.clone(),
            event_type: RuntimeEventType::Error,
            payload: payload(terminal),
        };
        if !LocalRunLedger::append_event_in(&tx, &event)? {
            return Err(CONFLICT.into());
        }
        let error = error_code(terminal)?.to_owned();
        let step = &mut run.steps[0];
        step.status = LocalStepStatus::Failed;
        step.finished_at = now.clone();
        step.error = error.clone();
        step.model = binding.model;
        run.status = LocalRunStatus::Failed;
        run.pause_kind = RunPauseKind::None;
        run.current_step_id.clear();
        run.error = error;
        run.updated_at = now;
        // No fabricated zero usage and no deletion/sealing of partial usage.
        run.validate().map_err(std::io::Error::other)?;
        if tx.execute("UPDATE local_runs SET status='failed',current_step_id='',payload_json=?2,updated_at=?3 WHERE run_id=?1",
            params![run.run_id,serde_json::to_string(&run)?,run.updated_at])? != 1 { return Err(CONFLICT.into()); }
        crate::runtime::codex_usage_delivery::project_in_transaction(&tx, &run)?;
        tx.commit()?;
        Ok(run)
    }
}

fn event_id(binding: &MissionProposalBinding) -> String {
    format!(
        "{}:{}:{}:native-terminal",
        binding.run_id, binding.step_id, binding.attempt
    )
}

fn error_code(terminal: &VerifiedNativeTerminal) -> Result<&'static str, Box<dyn Error>> {
    match terminal.state() {
        "failed" => Ok("CODEX_MISSION_NATIVE_FAILED"),
        "interrupted" => Ok("CODEX_MISSION_NATIVE_INTERRUPTED"),
        _ => Err(CONFLICT.into()),
    }
}

fn payload(terminal: &VerifiedNativeTerminal) -> serde_json::Value {
    let binding = terminal.binding();
    serde_json::json!({
        "runtime_attempt": binding.attempt, "delivery_mode": MODE,
        "delivery_state":"terminal", "native_state":terminal.state(),
        "native_thread_id":binding.native_session_id,"native_turn_id":terminal.turn_id(),
        "binding_sha256":terminal.observation().binding_sha256,
        "native_terminal_sha256":terminal.evidence_sha256(),
        "file_application":"not_started","usage_status":"unknown",
        "automatic_retry_allowed":false,
        "error":if terminal.state()=="failed" { "CODEX_MISSION_NATIVE_FAILED" } else { "CODEX_MISSION_NATIVE_INTERRUPTED" },
    })
}

fn require_run_shape(
    run: &LocalRun,
    terminal: &VerifiedNativeTerminal,
    committed: bool,
) -> Result<(), Box<dyn Error>> {
    let binding = terminal.binding();
    binding.require_implementation()?;
    let waiting = run.awaits_delivery_reconciliation();
    if run.run_id != binding.run_id
        || !run.is_mission_workflow()
        || run.source != InteractionSource::Workflow
        || run.transport != InteractionTransport::Local
        || run.completion_mode != "full"
        || run.workspace_ref != binding.workspace_ref
        || run.runtime_provider != "personal.codex"
        || binding.provider != run.runtime_provider
        || binding.scope_sha256.is_none()
        || binding.pinned_scope_sha256.is_none()
        || binding.host_descriptor_sha256.is_none()
        || run.execution_plan.as_ref() != Some(terminal.plan())
        || !run.execution_plan.as_ref().is_some_and(|plan| {
            plan.workflow_id == binding.expected_workflow_id()
                && plan.plan_digest == binding.workflow_plan_digest
                && plan.active_step_ids == [binding.step_id.clone()]
                && plan.entry_step_id == binding.step_id
                && plan.exit_step_id == binding.step_id
        })
        || run.steps.len() != 1
        || !run.steps.first().is_some_and(|step| {
            step.step_id == binding.step_id
                && step.attempt == binding.attempt
                && step.runtime_provider == binding.provider
        })
    {
        return Err(FENCE.into());
    }
    let step = &run.steps[0];
    if committed {
        if run.status != LocalRunStatus::Failed
            || run.pause_kind != RunPauseKind::None
            || !run.current_step_id.is_empty()
            || step.status != LocalStepStatus::Failed
            || step.error != error_code(terminal)?
            || run.error != step.error
            || step.finished_at != run.updated_at
            || step.model != binding.model
        {
            return Err(CONFLICT.into());
        }
    } else if run.current_step_id != binding.step_id
        || !(waiting
            || (run.status == LocalRunStatus::Running && run.pause_kind == RunPauseKind::None))
        || step.status
            != if waiting {
                LocalStepStatus::Waiting
            } else {
                LocalStepStatus::Running
            }
    {
        return Err(FENCE.into());
    }
    Ok(())
}

fn require_unused(
    db: &Connection,
    terminal: &VerifiedNativeTerminal,
) -> Result<(), Box<dyn Error>> {
    let binding = terminal.binding();
    let encoded = binding.encoded()?;
    let expected = terminal.observation();
    if expected.accepted_turn_id.as_deref() != Some(terminal.turn_id())
        || expected.terminal_sha256.is_some()
        || expected.target_sha256.is_some()
        || observe_in(db, binding, &encoded, &sha256(encoded.as_bytes()))?.as_ref()
            != Some(expected)
    {
        return Err(CONFLICT.into());
    }
    let unfrozen: bool=db.query_row("SELECT terminal_sha256 IS NULL AND target_sha256 IS NULL AND replacement IS NULL AND frozen_at IS NULL
        FROM private_mission_proposals_v1 WHERE run_id=?1 AND step_id=?2 AND attempt=?3",
        params![binding.run_id,binding.step_id,binding.attempt],|row| row.get(0))?;
    let frozen: bool=db.query_row("SELECT EXISTS(SELECT 1 FROM private_mission_sparse_batches_v1 WHERE run_id=?1 AND step_id=?2 AND attempt=?3)",
        params![binding.run_id,binding.step_id,binding.attempt],|row| row.get(0))?;
    let applied: bool=db.query_row("SELECT EXISTS(SELECT 1 FROM runtime_events WHERE run_id=?1 AND step_id=?2
        AND (json_type(payload_json,'$.payload.runtime_attempt') IS NOT 'integer' OR json_extract(payload_json,'$.payload.runtime_attempt')=?3)
        AND json_extract(payload_json,'$.payload.delivery_mode')='mission_sparse_apply_v1')",
        params![binding.run_id,binding.step_id,binding.attempt],|row| row.get(0))?;
    let usage = read_usage(db, binding)?;
    if !unfrozen
        || frozen
        || applied
        || usage.as_ref().is_some_and(|usage| {
            usage.native_turn_id != terminal.turn_id() || usage.proposal_sha256.is_some()
        })
    {
        return Err(CONFLICT.into());
    }
    Ok(())
}

fn committed_in(
    db: &Connection,
    terminal: &VerifiedNativeTerminal,
) -> Result<Option<LocalRun>, Box<dyn Error>> {
    let binding = terminal.binding();
    let (status, encoded): (String, String) = db
        .query_row(
            "SELECT status,payload_json FROM local_runs WHERE run_id=?1",
            [&binding.run_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(FENCE)?;
    if status != "failed" {
        return if matches!(status.as_str(), "running" | "waiting") {
            Ok(None)
        } else {
            Err(FENCE.into())
        };
    }
    let run: LocalRun = serde_json::from_str(&encoded)?;
    require_run_shape(&run, terminal, true)?;
    require_unused(db, terminal)?;
    let mut stmt=db.prepare("SELECT payload_json FROM runtime_events WHERE run_id=?1 AND step_id=?2
        AND event_type IN ('tool_started','tool_completed','error')
        AND (json_type(payload_json,'$.payload.runtime_attempt') IS NOT 'integer' OR json_extract(payload_json,'$.payload.runtime_attempt')=?3)
        ORDER BY sequence LIMIT 4")?;
    let events = stmt
        .query_map(
            params![binding.run_id, binding.step_id, binding.attempt],
            |row| row.get::<_, String>(0),
        )?
        .map(|row| -> Result<RuntimeEvent, Box<dyn Error>> { Ok(serde_json::from_str(&row?)?) })
        .collect::<Result<Vec<_>, _>>()?;
    let Some((terminal_event, prefix)) = events.split_last() else {
        return Err(CONFLICT.into());
    };
    if terminal_event.validate().is_err()
        || terminal_event.event_id != event_id(binding)
        || terminal_event.run_id != binding.run_id
        || terminal_event.step_id != binding.step_id
        || terminal_event.capability_id != run.steps[0].capability_id
        || terminal_event.provider != binding.provider
        || terminal_event.event_type != RuntimeEventType::Error
        || terminal_event.payload != payload(terminal)
        || terminal_event.occurred_at != run.updated_at
    {
        return Err(CONFLICT.into());
    }
    require_original_prefix(db, binding, prefix)?;
    Ok(Some(run))
}

fn require_original_prefix(
    db: &Connection,
    binding: &MissionProposalBinding,
    events: &[RuntimeEvent],
) -> Result<(), Box<dyn Error>> {
    let original_owner:String=db.query_row("SELECT owner FROM private_mission_proposals_v1 WHERE run_id=?1 AND step_id=?2 AND attempt=?3",
        params![binding.run_id,binding.step_id,binding.attempt],|row|row.get(0))?;
    let Some((start, rest)) = events.split_first() else {
        return Err(CONFLICT.into());
    };
    if start.validate().is_err()
        || start.run_id != binding.run_id
        || start.step_id != binding.step_id
        || start.event_type != RuntimeEventType::ToolStarted
        || start.provider != binding.provider
        || start.payload["runtime_attempt"] != binding.attempt
        || start.payload["delivery_mode"] != "private_proposal_v1"
        || start.payload["dispatch_claim_sha256"]
            != mission_proposal_start_commitment(
                &original_owner,
                &binding.run_id,
                &binding.step_id,
                binding.attempt,
            )
    {
        return Err(CONFLICT.into());
    }
    match rest {
        [] => Ok(()),
        [hold]
            if hold.validate().is_ok()
                && hold.run_id == binding.run_id
                && hold.step_id == binding.step_id
                && hold.event_id
                    == format!(
                        "{}:{}:{}:delivery-uncertain",
                        binding.run_id, binding.step_id, binding.attempt
                    )
                && hold.event_type == RuntimeEventType::Error
                && hold.provider == binding.provider
                && hold.payload["runtime_attempt"] == binding.attempt
                && hold.payload["delivery_state"] == "uncertain"
                && hold.payload["last_evidence_event_id"] == start.event_id =>
        {
            Ok(())
        }
        _ => Err(CONFLICT.into()),
    }
}

#[cfg(test)]
mod tests;
