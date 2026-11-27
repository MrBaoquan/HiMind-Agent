//! A durable host write boundary for exactly one frozen native attempt.
//! Intent and completion use the existing LocalRun event transaction. Recovery
//! uses an independent fresh observer grant; stored JSON is never that grant.
#![allow(dead_code)] // The scheduled route is admitted separately after host validation.

use super::*;

const MODE: &str = "mission_sparse_apply_v1";
const CORRUPT: &str = "MISSION_SPARSE_APPLICATION_EVIDENCE_CONFLICT";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SparseApplicationState {
    Frozen,
    Intent(String),
    Completed(String),
}

/// Construction requires the one-use live sender and its sealed native reply.
#[must_use]
pub(crate) struct FrozenSparseApplyPermit<'a> {
    permit: MissionProposalSendPermit<'a>,
    receipt: MissionProposalObservation,
}

impl<'a> FrozenSparseApplyPermit<'a> {
    pub(super) fn from_live(
        sender: MissionProposalSentPermit<'a>,
        receipt: MissionProposalObservation,
    ) -> Self {
        Self {
            permit: sender.0,
            receipt,
        }
    }

    pub(crate) fn binding(&self) -> &MissionProposalBinding {
        &self.permit.binding
    }

    /// Commit and flush the intent before handing control to the pinned host
    /// writer. Keep subsequent LocalRun lease/stop mutations behind a write
    /// transaction during the bounded file operation. The writer must also
    /// check the independent Mission/workspace lease and verify byte readback.
    pub(crate) fn write_once(
        self,
        pinned_scope_sha256: &str,
        target_scope_sha256: &str,
        batch: &FrozenBatch,
        write_and_verify: impl FnOnce(
            &dyn Fn() -> Result<(), Box<dyn Error>>,
        ) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        self.write_inner(
            pinned_scope_sha256,
            target_scope_sha256,
            batch,
            None,
            write_and_verify,
        )
    }

    pub(crate) fn write_once_journaled(
        self,
        pinned_scope_sha256: &str,
        target_scope_sha256: &str,
        batch: &FrozenBatch,
        journal: &str,
        write_and_verify: impl FnOnce(
            &dyn Fn() -> Result<(), Box<dyn Error>>,
        ) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        validate_journal(journal)?;
        self.write_inner(
            pinned_scope_sha256,
            target_scope_sha256,
            batch,
            Some(journal),
            write_and_verify,
        )
    }

    fn write_inner(
        self,
        pinned_scope_sha256: &str,
        target_scope_sha256: &str,
        batch: &FrozenBatch,
        journal: Option<&str>,
        write_and_verify: impl FnOnce(
            &dyn Fn() -> Result<(), Box<dyn Error>>,
        ) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        let binding = &self.permit.binding;
        binding.require_implementation()?;
        let owner = &self.permit.owner;
        let recipe = batch.encode_receipt().ok_or(CORRUPT)?;
        if self.receipt.target_sha256.as_deref() != Some(&sha256(recipe.as_bytes())) {
            return Err(CORRUPT.into());
        }
        let identity = application_commitment(
            binding,
            &self.receipt,
            pinned_scope_sha256,
            target_scope_sha256,
            journal,
        )?;
        let encoded = binding.encoded()?;
        let mut db = self.permit.ledger.connection()?;
        // Do not let an inherited connection setting weaken write-ahead proof.
        db.pragma_update(None, "synchronous", "FULL")?;
        {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            require_active_attempt(&tx, binding, owner)?;
            if observe_in(&tx, binding, &encoded, &self.receipt.binding_sha256)?.as_ref()
                != Some(&self.receipt)
                || read_state(&tx, binding, &self.receipt)? != SparseApplicationState::Frozen
            {
                return Err(CORRUPT.into());
            }
            let capability = active_attempt_capability(&tx, binding, owner)?;
            append_record(
                &tx,
                binding,
                &capability,
                &identity,
                target_scope_sha256,
                "intent",
                journal,
            )?;
            tx.commit()?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = || require_active_attempt(&tx, binding, owner);
        active()?;
        if observe_in(&tx, binding, &encoded, &self.receipt.binding_sha256)?.as_ref()
            != Some(&self.receipt)
            || read_state(&tx, binding, &self.receipt)?
                != SparseApplicationState::Intent(target_scope_sha256.into())
            || read_record(&tx, binding, &self.receipt)?.journal.as_deref() != journal
        {
            return Err(CORRUPT.into());
        }
        write_and_verify(&active)?;
        active()?;
        let capability = active_attempt_capability(&tx, binding, owner)?;
        append_record(
            &tx,
            binding,
            &capability,
            &identity,
            target_scope_sha256,
            "completed",
            journal,
        )?;
        tx.commit()?;
        Ok(())
    }
}

impl LocalRunLedger {
    pub(crate) fn finalize_sparse_implementation(
        &self,
        completion: &mut crate::runtime::codex_candidate::VerifiedSparseApplication,
        verify_mission_claim: impl FnOnce(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
    ) -> Result<LocalRun, Box<dyn Error>> {
        let run_id = completion.binding().run_id.clone();
        let owner = super::super::new_run_lease_owner();
        if !self.claim_private_implementation_readback(&run_id, &owner)? {
            return Err("MISSION_SPARSE_COMPLETION_RECOVERY_LEASE_BUSY".into());
        }
        let _lease = super::super::RunRecoveryLease {
            ledger: self,
            run_id: &run_id,
            owner: owner.clone(),
        };
        self.commit_sparse_implementation(completion, &owner, verify_mission_claim)
    }

    pub(crate) fn sparse_application_state(
        &self,
        binding: &MissionProposalBinding,
        batch: &FrozenBatch,
    ) -> Result<SparseApplicationState, Box<dyn Error>> {
        let encoded = binding.encoded()?;
        let fingerprint = sha256(encoded.as_bytes());
        let mut connection = self.mission_proposal_read_connection()?;
        let snapshot = connection.transaction()?;
        let receipt = observe_in(&snapshot, binding, &encoded, &fingerprint)?.ok_or(CORRUPT)?;
        let recipe = batch.encode_receipt().ok_or(CORRUPT)?;
        if receipt.target_sha256.as_deref() != Some(&sha256(recipe.as_bytes())) {
            return Err(CORRUPT.into());
        }
        read_state(&snapshot, binding, &receipt)
    }

    /// Read-only evidence projection, never an execution grant.
    pub(crate) fn sparse_application_journal(
        &self,
        binding: &MissionProposalBinding,
        batch: &FrozenBatch,
    ) -> Result<Option<String>, Box<dyn Error>> {
        let encoded = binding.encoded()?;
        let fingerprint = sha256(encoded.as_bytes());
        let mut db = self.mission_proposal_read_connection()?;
        let tx = db.transaction()?;
        let receipt = observe_in(&tx, binding, &encoded, &fingerprint)?.ok_or(CORRUPT)?;
        let recipe = batch.encode_receipt().ok_or(CORRUPT)?;
        if receipt.target_sha256.as_deref() != Some(sha256(recipe.as_bytes()).as_str()) {
            return Err(CORRUPT.into());
        }
        Ok(read_record(&tx, binding, &receipt)?.journal)
    }
}

pub(super) fn validate_journal(journal: &str) -> Result<(), Box<dyn Error>> {
    // Runtime owns the strict physical-plan schema. Store preserves the exact
    // bounded bytes and binds them to intent; these bytes confer no authority.
    if journal.is_empty()
        || journal.len() > 65_536
        || !serde_json::from_str::<serde_json::Value>(journal)?.is_object()
    {
        return Err(CORRUPT.into());
    }
    Ok(())
}

pub(super) fn application_commitment(
    binding: &MissionProposalBinding,
    receipt: &MissionProposalObservation,
    pinned_scope_sha256: &str,
    target_scope_sha256: &str,
    journal: Option<&str>,
) -> Result<String, Box<dyn Error>> {
    binding.require_implementation()?;
    if binding.pinned_scope_sha256.as_deref() != Some(pinned_scope_sha256) {
        return Err("MISSION_SPARSE_PHYSICAL_SCOPE_MISMATCH".into());
    }
    if !is_hash(target_scope_sha256) || pinned_scope_sha256 == target_scope_sha256 {
        return Err(CORRUPT.into());
    }
    let legacy = (
        MODE,
        &receipt.binding_sha256,
        receipt.accepted_turn_id.as_deref().ok_or(CORRUPT)?,
        receipt.terminal_sha256.as_deref().ok_or(CORRUPT)?,
        receipt.target_sha256.as_deref().ok_or(CORRUPT)?,
        pinned_scope_sha256,
        target_scope_sha256,
    );
    let value = if let Some(journal) = journal {
        validate_journal(journal)?;
        serde_json::to_vec(&(legacy, "application_journal_v1", sha256(journal.as_bytes())))?
    } else {
        // Preserve exact commitment bytes for pre-journal installed receipts.
        serde_json::to_vec(&legacy)?
    };
    Ok(sha256(&value))
}

fn payload(
    attempt: u32,
    identity: &str,
    target_scope_sha256: &str,
    phase: &str,
    journal: Option<&str>,
) -> serde_json::Value {
    let mut value = serde_json::json!({
        "runtime_attempt": attempt,
        "delivery_mode": MODE,
        "application_sha256": identity,
        "target_scope_sha256": target_scope_sha256,
        "phase": phase,
    });
    if let Some(journal) = journal {
        value["application_journal_sha256"] = sha256(journal.as_bytes()).into();
        if phase == "intent" {
            value["application_journal"] = journal.into();
        }
    }
    value
}

pub(super) fn append_record(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    capability_id: &str,
    identity: &str,
    target_scope_sha256: &str,
    phase: &str,
    journal: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let sequence = LocalRunLedger::next_runtime_sequence_in(tx, &binding.run_id)?;
    if !LocalRunLedger::append_event_in(
        tx,
        &RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.into(),
            event_id: format!("{}:{}:{sequence}", binding.run_id, binding.step_id),
            run_id: binding.run_id.clone(),
            step_id: binding.step_id.clone(),
            capability_id: capability_id.into(),
            sequence,
            occurred_at: unix_now_string(),
            provider: binding.provider.clone(),
            event_type: RuntimeEventType::Progress,
            payload: payload(
                binding.attempt,
                identity,
                target_scope_sha256,
                phase,
                journal,
            ),
        },
    )? {
        return Err(CORRUPT.into());
    }
    Ok(())
}

fn read_state(
    db: &Connection,
    binding: &MissionProposalBinding,
    receipt: &MissionProposalObservation,
) -> Result<SparseApplicationState, Box<dyn Error>> {
    Ok(read_record(db, binding, receipt)?.state)
}

pub(super) struct SparseApplicationRecord {
    pub state: SparseApplicationState,
    pub journal: Option<String>,
}

pub(super) fn read_record(
    db: &Connection,
    binding: &MissionProposalBinding,
    receipt: &MissionProposalObservation,
) -> Result<SparseApplicationRecord, Box<dyn Error>> {
    let mut statement = db.prepare(
        "SELECT sequence,provider,event_type,payload_json FROM runtime_events
         WHERE run_id=?1 AND step_id=?2
           AND json_extract(payload_json,'$.payload.delivery_mode')=?4
           AND (json_type(payload_json,'$.payload.runtime_attempt') IS NOT 'integer'
                OR json_extract(payload_json,'$.payload.runtime_attempt')=?3)
         ORDER BY sequence LIMIT 3",
    )?;
    let mut cursor = statement.query(params![
        binding.run_id,
        binding.step_id,
        binding.attempt,
        MODE
    ])?;
    let mut state = SparseApplicationState::Frozen;
    let mut journal: Option<String> = None;
    while let Some(row) = cursor.next()? {
        let sequence: u64 = row.get(0)?;
        let provider: String = row.get(1)?;
        let kind: String = row.get(2)?;
        let encoded: String = row.get(3)?;
        let event: RuntimeEvent = serde_json::from_str(&encoded)?;
        let target = event.payload["target_scope_sha256"]
            .as_str()
            .ok_or(CORRUPT)?;
        let pinned = binding.pinned_scope_sha256.as_deref().ok_or(CORRUPT)?;
        if state == SparseApplicationState::Frozen {
            journal = event
                .payload
                .get("application_journal")
                .map(|value| value.as_str().ok_or(CORRUPT).map(str::to_owned))
                .transpose()?;
        }
        let identity =
            application_commitment(binding, receipt, pinned, target, journal.as_deref())?;
        let (phase, next) = match &state {
            SparseApplicationState::Frozen => {
                ("intent", SparseApplicationState::Intent(target.into()))
            }
            SparseApplicationState::Intent(first) if first == target => (
                "completed",
                SparseApplicationState::Completed(target.into()),
            ),
            _ => return Err(CORRUPT.into()),
        };
        if sequence == 0
            || provider != binding.provider
            || kind != "progress"
            || event.validate().is_err()
            || event.run_id != binding.run_id
            || event.step_id != binding.step_id
            || event.provider != binding.provider
            || event.sequence != sequence
            || event.event_type != RuntimeEventType::Progress
            || event.payload
                != payload(
                    binding.attempt,
                    &identity,
                    target,
                    phase,
                    journal.as_deref(),
                )
        {
            return Err(CORRUPT.into());
        }
        state = next;
    }
    Ok(SparseApplicationRecord { state, journal })
}

#[cfg(windows)]
impl LocalRunLedger {
    /// Commit the one-step implementation and its event in the same LocalRun
    /// transaction. Recovery may project this result under a new live lease;
    /// it cannot reuse the original native send or candidate write permit.
    pub(crate) fn commit_sparse_implementation(
        &self,
        completion: &mut crate::runtime::codex_candidate::VerifiedSparseApplication,
        owner: &str,
        verify_mission_claim: impl FnOnce(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
    ) -> Result<LocalRun, Box<dyn Error>> {
        use crate::agent_core_contracts::LocalRunUsage;
        use crate::runtime::codex_usage_delivery::{project_in_transaction, rebuild_projection};

        let binding = completion.binding().clone();
        let expected = completion.observation().clone();
        let encoded = binding.encoded()?;
        let mut connection = self.connection()?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (status, run_json): (String, String) = tx
            .query_row(
                "SELECT r.status,r.payload_json FROM local_runs r
                 JOIN local_run_leases l ON l.run_id=r.run_id
                 WHERE r.run_id=?1 AND l.owner=?2 AND l.expires_at>?3",
                params![binding.run_id, owner, unix_now_i64()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or("MISSION_SPARSE_COMPLETION_ACTIVE_LEASE_REQUIRED")?;
        let mut run: LocalRun = serde_json::from_str(&run_json)?;
        let waiting = run.awaits_delivery_reconciliation();
        let step_state = if waiting {
            LocalStepStatus::Waiting
        } else {
            LocalStepStatus::Running
        };
        if run.run_id != binding.run_id
            || run.source != InteractionSource::Workflow
            || run.transport != InteractionTransport::Local
            || run.completion_mode != "full"
            || !(waiting && status == "waiting"
                || (status == "running"
                    && run.status == LocalRunStatus::Running
                    && run.pause_kind == RunPauseKind::None))
            || run.current_step_id != binding.step_id
            || run.workspace_ref != binding.workspace_ref
            || run.runtime_provider != "personal.codex"
            || binding.provider != run.runtime_provider
            || !run.execution_plan.as_ref().is_some_and(|plan| {
                plan.workflow_id == format!("com.himind.mission.{}", binding.mission_id)
                    && plan.plan_digest == binding.workflow_plan_digest
                    && plan.active_step_ids.len() == 1
                    && plan.active_step_ids[0] == binding.step_id
                    && plan.entry_step_id == binding.step_id
                    && plan.exit_step_id == binding.step_id
            })
            || run.steps.len() != 1
            || !run.steps.first().is_some_and(|step| {
                step.step_id == binding.step_id
                    && step.runtime_provider == binding.provider
                    && step.attempt == binding.attempt
                    && step.status == step_state
            })
        {
            return Err("MISSION_SPARSE_COMPLETION_ATTEMPT_CHANGED".into());
        }
        let fingerprint = sha256(encoded.as_bytes());
        let receipt = observe_in(&tx, &binding, &encoded, &fingerprint)?.ok_or(CORRUPT)?;
        if receipt != expected {
            return Err(CORRUPT.into());
        }
        let SparseApplicationState::Completed(target) = read_state(&tx, &binding, &receipt)? else {
            return Err(CORRUPT.into());
        };
        let usage_receipt = read_usage(&tx, &binding)?.ok_or(CORRUPT)?;
        if receipt.accepted_turn_id.as_ref() != Some(&usage_receipt.native_turn_id)
            || usage_receipt.proposal_sha256.as_deref() != Some(completion.batch().answer_sha256())
        {
            return Err(CORRUPT.into());
        }
        require_completion_boundary(&tx, &binding, waiting)?;
        // Read only from the independent Mission/lease stores. Reopening this
        // LocalRun write transaction from the callback would deadlock.
        verify_mission_claim(&binding)?;
        completion.verify_pinned_target(&target)?;

        let usage = LocalRunUsage {
            input_tokens: usage_receipt.totals.input_tokens,
            output_tokens: usage_receipt.totals.output_tokens,
            estimated_cost: 0.0,
            currency: String::new(),
            billing_owner: "user".into(),
        };
        let files: Vec<_> = completion.batch().changed_paths().collect();
        let now = unix_now_string();
        let sequence = LocalRunLedger::next_runtime_sequence_in(&tx, &run.run_id)?;
        let output = serde_json::json!({
            "schema_version":"workflow_runtime_result.v1",
            "provider": binding.provider, "model": binding.model, "workspace": binding.workspace_ref,
            "passed": true, "summary": "宿主已应用并核对候选文件，待独立验收",
            "changed_files": files,
            "codex": {
                "execution_profile": "codex_private_sparse_proposal.v1",
                "native_thread_id": binding.native_session_id, "native_turn_id": usage_receipt.native_turn_id,
                "binding_sha256": receipt.binding_sha256, "physical_scope_sha256": target,
            },
        });
        let event = RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.into(),
            event_id: format!("{}:{}:{sequence}", run.run_id, binding.step_id),
            run_id: run.run_id.clone(),
            step_id: binding.step_id.clone(),
            capability_id: run.steps[0].capability_id.clone(),
            sequence,
            occurred_at: now.clone(),
            provider: binding.provider.clone(),
            event_type: RuntimeEventType::ToolCompleted,
            payload: serde_json::json!({
                "output_recorded": true, "output": output, "runtime_attempt": binding.attempt,
                "runtime_usage": usage, "delivery_mode": MODE, "artifact_ids": [],
                "evidence": {
                    "role_id": run.steps[0].role_id, "capability_id": run.steps[0].capability_id,
                    "runtime_provider": binding.provider, "model": binding.model,
                    "artifact_ids": [],
                },
            }),
        };
        if !LocalRunLedger::append_event_in(&tx, &event)? {
            return Err(CORRUPT.into());
        }
        let step = &mut run.steps[0];
        step.status = LocalStepStatus::Succeeded;
        step.finished_at = now.clone();
        step.error.clear();
        step.model = binding.model;
        run.status = LocalRunStatus::Succeeded;
        run.pause_kind = RunPauseKind::None;
        run.current_step_id.clear();
        run.error.clear();
        run.updated_at = now;
        rebuild_projection(&tx, &mut run, None)?;
        run.validate().map_err(std::io::Error::other)?;
        if tx.execute(
            "UPDATE local_runs SET status='succeeded',current_step_id='',payload_json=?2,updated_at=?3 WHERE run_id=?1",
            params![run.run_id, serde_json::to_string(&run)?, run.updated_at],
        )? != 1 {
            return Err(CORRUPT.into());
        }
        project_in_transaction(&tx, &run)?;
        tx.commit()?;
        Ok(run)
    }
}

pub(super) fn require_completion_boundary(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    waiting: bool,
) -> Result<(), Box<dyn Error>> {
    let original_owner: String = tx.query_row(
        "SELECT owner FROM private_mission_proposals_v1 WHERE run_id=?1 AND step_id=?2 AND attempt=?3",
        params![binding.run_id, binding.step_id, binding.attempt],
        |row| row.get(0),
    )?;
    let commitment = mission_proposal_start_commitment(
        &original_owner,
        &binding.run_id,
        &binding.step_id,
        binding.attempt,
    );
    let hold_id = format!(
        "{}:{}:{}:delivery-uncertain",
        binding.run_id, binding.step_id, binding.attempt
    );
    let mut stmt = tx.prepare(
        "SELECT payload_json FROM runtime_events WHERE run_id=?1 AND step_id=?2
           AND (event_type='tool_started' OR event_type='tool_completed' OR event_type='error')
           AND (json_type(payload_json,'$.payload.runtime_attempt') IS NOT 'integer'
                OR json_extract(payload_json,'$.payload.runtime_attempt')=?3)
           ORDER BY sequence LIMIT 3",
    )?;
    let rows = stmt.query_map(
        params![binding.run_id, binding.step_id, binding.attempt],
        |row| row.get::<_, String>(0),
    )?;
    let events = rows
        .map(|row| -> Result<RuntimeEvent, Box<dyn Error>> { Ok(serde_json::from_str(&row?)?) })
        .collect::<Result<Vec<_>, _>>()?;
    match events.as_slice() {
        [start, rest @ ..]
            if start.validate().is_ok()
                && start.run_id == binding.run_id
                && start.step_id == binding.step_id
                && start.event_type == RuntimeEventType::ToolStarted
                && start.provider == binding.provider
                && start.payload["runtime_attempt"] == binding.attempt
                && start.payload["delivery_mode"] == "private_proposal_v1"
                && start.payload["dispatch_claim_sha256"] == commitment
                && match rest {
                    [] => !waiting,
                    [hold] => {
                        hold.validate().is_ok()
                            && hold.run_id == binding.run_id
                            && hold.step_id == binding.step_id
                            && hold.event_id == hold_id
                            && hold.event_type == RuntimeEventType::Error
                            && hold.provider == binding.provider
                            && hold.payload["runtime_attempt"] == binding.attempt
                            && hold.payload["delivery_state"] == "uncertain"
                            && hold.payload["last_evidence_event_id"] == start.event_id
                    }
                    _ => false,
                } =>
        {
            Ok(())
        }
        _ => Err(CORRUPT.into()),
    }
}
