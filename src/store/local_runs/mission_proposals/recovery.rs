//! A fresh observer may finish the original host application, never send again.
//! Sealed native evidence and the current execution grant are separate values.
use super::*;
use application::{append_record, application_commitment, read_record, validate_journal};

const FENCE: &str = "MISSION_SPARSE_RECOVERY_ACTIVE_ATTEMPT_REQUIRED";
const EVIDENCE: &str = "MISSION_SPARSE_RECOVERY_EVIDENCE_CONFLICT";

/// Only an exact borrowed Runner observer can construct this authority. The
/// closure keeps that borrow alive, so this grant cannot escape its fresh lease.
/// There is deliberately no send permit, Clone, Deserialize or raw-owner getter.
#[must_use]
pub(crate) struct MissionProposalRecoveryAuthority<'a> {
    ledger: &'a LocalRunLedger,
    binding: MissionProposalBinding,
    receipt: MissionProposalObservation,
    current_owner: String,
    workflow_plan: crate::agent_core_contracts::LocalRunExecutionPlan,
    observer_identity: Box<dyn Fn() -> Result<(), Box<dyn Error>> + 'a>,
    verify_mission_claim: Box<dyn Fn(&MissionProposalBinding) -> Result<(), Box<dyn Error>> + 'a>,
    verify_usage_budget: Option<
        Box<
            dyn Fn(
                    &MissionProposalBinding,
                    MissionProposalTokenTotals,
                ) -> Result<(), Box<dyn Error>>
                + 'a,
        >,
    >,
}

/// An application grant for a sealed reply of the original reservation. It is
/// independent of MissionProposalSendPermit and cannot recreate one.
#[must_use]
pub(crate) struct RecoverySparseApplyPermit<'a> {
    authority: MissionProposalRecoveryAuthority<'a>,
    recipe_sha256: String,
}

impl LocalRunLedger {
    pub(crate) fn authorize_mission_proposal_recovery<'a>(
        &'a self,
        context: &'a crate::workflow::PrivateMissionAttempt<'_, '_>,
        current_owner: &str,
        verify_mission_claim: impl Fn(&MissionProposalBinding) -> Result<(), Box<dyn Error>> + 'a,
    ) -> Result<MissionProposalRecoveryAuthority<'a>, Box<dyn Error>> {
        // This full Runner check is outside a write transaction. The bounded
        // operations below recheck the same facts atomically using their tx.
        context.require_recovery_owner(self, current_owner)?;
        let saved = context.readback().ok_or(EVIDENCE)?;
        let binding = saved.binding.clone();
        let (run_id, step_id, attempt) = context.identity();
        if binding.run_id != run_id
            || binding.step_id != step_id
            || binding.attempt != attempt
            || binding.mission_id != context.mission_task().0
            || binding.workspace_ref != context.run().workspace_ref
            || binding.provider != context.run().runtime_provider
            || binding.model != context.model()?
        {
            return Err(EVIDENCE.into());
        }
        let observer_owner = current_owner.to_owned();
        let identity = move || context.require_recovery_identity(self, &observer_owner);
        let authority = MissionProposalRecoveryAuthority {
            ledger: self,
            binding,
            receipt: saved.observation.clone(),
            current_owner: current_owner.into(),
            workflow_plan: context.run().execution_plan.clone().ok_or(EVIDENCE)?,
            observer_identity: Box::new(identity),
            verify_mission_claim: Box::new(verify_mission_claim),
            verify_usage_budget: None,
        };
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        authority.require_in(&tx)?;
        tx.commit()?;
        Ok(authority)
    }
}

impl<'a> MissionProposalRecoveryAuthority<'a> {
    pub(crate) fn binding(&self) -> &MissionProposalBinding {
        &self.binding
    }

    /// Record an already completed original native turn, never execute it.
    /// The opaque evidence is built only by attested HostLaunch readback;
    /// no raw answer, counter, result JSON or replacement owner can seal here.
    /// Usage is a past fact: commit it even when the later budget check refuses
    /// file application. The budget callback is retained for every later guard.
    pub(crate) fn seal_recovered_completion(
        mut self,
        evidence: &crate::runtime::codex_candidate::RecoveredReadback<'_>,
        verify_usage_budget: impl Fn(&MissionProposalBinding, MissionProposalTokenTotals) -> Result<(), Box<dyn Error>>
            + 'a,
    ) -> Result<Self, Box<dyn Error>> {
        if evidence.binding() != &self.binding {
            return Err(EVIDENCE.into());
        }
        let (turn, answer) = evidence
            .completed_identity()
            .map_err(|error| -> Box<dyn Error> { error.into() })?
            .ok_or(EVIDENCE)?;
        let totals = evidence
            .qualified_usage()
            .map_err(|error| -> Box<dyn Error> { error.into() })?
            .ok_or(EVIDENCE)?;
        if !bounded_text(turn, MAX_ID)
            || !is_hash(answer)
            || !totals.is_valid()
            || self
                .receipt
                .accepted_turn_id
                .as_deref()
                .is_some_and(|saved| saved != turn)
            || self
                .receipt
                .terminal_sha256
                .as_deref()
                .is_some_and(|saved| saved != answer)
        {
            return Err(EVIDENCE.into());
        }
        let mut db = self.ledger.connection()?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.require_in(&tx)?;
        if read_usage(&tx, &self.binding)?.is_some_and(|previous| {
            previous.native_turn_id != turn
                || !totals.contains(previous.totals)
                || previous
                    .proposal_sha256
                    .as_deref()
                    .is_some_and(|sealed| sealed != answer || previous.totals != totals)
        }) {
            return Err(EVIDENCE.into());
        }
        let binding = &self.binding;
        if tx.execute(
            "UPDATE private_mission_proposals_v1 SET accepted_turn_id=?5
             WHERE run_id=?1 AND step_id=?2 AND attempt=?3 AND binding_sha256=?4
                AND (accepted_turn_id IS NULL OR accepted_turn_id=?5)",
            params![
                binding.run_id,
                binding.step_id,
                binding.attempt,
                self.receipt.binding_sha256,
                turn
            ],
        )? != 1
        {
            return Err(EVIDENCE.into());
        }
        tx.execute(
            "INSERT INTO private_mission_proposal_usage_v1
             (run_id,step_id,attempt,native_turn_id,input_tokens,output_tokens,cached_input_tokens,
              reasoning_output_tokens,total_tokens,proposal_sha256)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(run_id,step_id,attempt) DO UPDATE SET
                input_tokens=excluded.input_tokens,output_tokens=excluded.output_tokens,
                cached_input_tokens=excluded.cached_input_tokens,
                reasoning_output_tokens=excluded.reasoning_output_tokens,
                total_tokens=excluded.total_tokens,proposal_sha256=excluded.proposal_sha256",
            params![
                binding.run_id,
                binding.step_id,
                binding.attempt,
                turn,
                totals.input_tokens,
                totals.output_tokens,
                totals.cached_input_tokens,
                totals.reasoning_output_tokens,
                totals.total_tokens,
                answer
            ],
        )?;
        let mut receipt = self.receipt.clone();
        receipt.accepted_turn_id = Some(turn.into());
        // No terminal recipe or application intent is created by usage recovery.
        tx.commit()?;
        self.receipt = receipt;
        self.verify_usage_budget = Some(Box::new(verify_usage_budget));
        // Keep the new sealed fact if the user budget now disallows application.
        self.check_usage_budget(totals)?;
        Ok(self)
    }

    /// A recovered completed turn can freeze its original, not-yet-frozen
    /// recipe. Repeating the exact freeze observes it without a second insert.
    pub(crate) fn freeze_sparse_for_application(
        mut self,
        native_turn_id: &str,
        batch: &FrozenBatch,
        pinned_scope_sha256: &str,
    ) -> Result<RecoverySparseApplyPermit<'a>, Box<dyn Error>> {
        self.binding.require_implementation()?;
        if self.binding.pinned_scope_sha256.as_deref() != Some(pinned_scope_sha256) {
            return Err("MISSION_SPARSE_PHYSICAL_SCOPE_MISMATCH".into());
        }
        let recipe = batch.encode_receipt().ok_or(EVIDENCE)?;
        let mut db = self.ledger.connection()?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.require_in(&tx)?;
        if self.verify_usage_budget.is_none() {
            return Err("MISSION_SPARSE_RECOVERY_COMPLETION_AUTHORITY_REQUIRED".into());
        }
        require_sealed_turn(&tx, &self.binding, &self.receipt)?;
        let receipt =
            sparse::freeze_recovered_in(&tx, &self.binding, &self.receipt, native_turn_id, batch)?;
        tx.commit()?;
        self.receipt = receipt;
        Ok(RecoverySparseApplyPermit {
            authority: self,
            recipe_sha256: sha256(recipe.as_bytes()),
        })
    }

    /// The typed report preserves pinned target handles until the Runner commits
    /// its result. Recovery stores a past report, never sends or grants writes.
    pub(crate) fn persist_readonly_review(
        self,
        report: &crate::runtime::codex_candidate::ReadonlyReviewReport,
    ) -> Result<super::ReadonlyReviewReadback, Box<dyn Error>> {
        self.binding.require_readonly_review()?;
        if self.verify_usage_budget.is_none() {
            return Err("MISSION_READONLY_REVIEW_COMPLETION_AUTHORITY_REQUIRED".into());
        }
        let mut db = self.ledger.connection()?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let capability = self.require_in(&tx)?;
        require_sealed_turn(&tx, &self.binding, &self.receipt)?;
        let saved = super::readonly_review::persist_in(
            &tx,
            &self.binding,
            &self.receipt,
            &capability,
            report,
        )?;
        self.require_in(&tx)?;
        tx.commit()?;
        Ok(saved)
    }

    fn require_in(&self, tx: &Transaction<'_>) -> Result<String, Box<dyn Error>> {
        (self.observer_identity)()?;
        let capability =
            recovery_capability(tx, &self.binding, &self.current_owner, &self.workflow_plan)?;
        let encoded = self.binding.encoded()?;
        if observe_in(tx, &self.binding, &encoded, &sha256(encoded.as_bytes()))?.as_ref()
            != Some(&self.receipt)
        {
            return Err(EVIDENCE.into());
        }
        if self.verify_usage_budget.is_some() {
            require_sealed_turn(tx, &self.binding, &self.receipt)?;
            self.check_usage_budget(read_usage(tx, &self.binding)?.ok_or(EVIDENCE)?.totals)?;
        }
        // Independent stores only: never reopen LocalRun for a write here.
        (self.verify_mission_claim)(&self.binding)?;
        Ok(capability)
    }

    fn check_usage_budget(&self, totals: MissionProposalTokenTotals) -> Result<(), Box<dyn Error>> {
        if let Some(check) = &self.verify_usage_budget {
            check(&self.binding, totals)?;
        }
        Ok(())
    }
}

impl RecoverySparseApplyPermit<'_> {
    pub(crate) fn binding(&self) -> &MissionProposalBinding {
        &self.authority.binding
    }

    pub(crate) fn journal(&self) -> Result<Option<String>, Box<dyn Error>> {
        let authority = &self.authority;
        let mut db = authority.ledger.mission_proposal_read_connection()?;
        let tx = db.transaction()?;
        authority.require_in(&tx)?;
        let encoded = authority.binding.encoded()?;
        if observe_in(
            &tx,
            &authority.binding,
            &encoded,
            &sha256(encoded.as_bytes()),
        )?
        .as_ref()
            != Some(&authority.receipt)
        {
            return Err(EVIDENCE.into());
        }
        Ok(read_record(&tx, &authority.binding, &authority.receipt)?.journal)
    }

    pub(crate) fn write_once(
        self,
        pinned: &str,
        target: &str,
        batch: &FrozenBatch,
        write_and_verify: impl FnOnce(
            &dyn Fn() -> Result<(), Box<dyn Error>>,
        ) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        self.apply(pinned, target, batch, None, false, false, write_and_verify)
    }

    pub(crate) fn write_once_journaled(
        self,
        pinned: &str,
        target: &str,
        batch: &FrozenBatch,
        journal: &str,
        write_and_verify: impl FnOnce(
            &dyn Fn() -> Result<(), Box<dyn Error>>,
        ) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        validate_journal(journal)?;
        self.apply(
            pinned,
            target,
            batch,
            Some(journal),
            false,
            false,
            write_and_verify,
        )
    }

    /// Continue only the exact physical plan already committed by this attempt.
    /// The runtime must reopen its original stage/backup identities and reject
    /// every external change. Neither a new intent nor a new journal is allowed.
    pub(crate) fn resume_journaled(
        self,
        pinned: &str,
        target: &str,
        batch: &FrozenBatch,
        expected_journal: &str,
        verify_and_continue: impl FnOnce(
            &dyn Fn() -> Result<(), Box<dyn Error>>,
        ) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        validate_journal(expected_journal)?;
        self.apply(
            pinned,
            target,
            batch,
            Some(expected_journal),
            true,
            false,
            verify_and_continue,
        )
    }

    /// All-target reconciliation is readback only. Completed is idempotently
    /// verified and never re-enters a write callback or appends another event.
    pub(crate) fn reconcile_complete(
        self,
        pinned: &str,
        target: &str,
        batch: &FrozenBatch,
        expected_journal: &str,
        verify_only: impl FnOnce(&dyn Fn() -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        validate_journal(expected_journal)?;
        self.apply(
            pinned,
            target,
            batch,
            Some(expected_journal),
            true,
            true,
            verify_only,
        )
    }

    fn apply(
        self,
        pinned: &str,
        target: &str,
        batch: &FrozenBatch,
        journal: Option<&str>,
        continuation: bool,
        verify_only: bool,
        action: impl FnOnce(&dyn Fn() -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        let authority = &self.authority;
        let binding = &authority.binding;
        binding.require_implementation()?;
        let recipe = batch.encode_receipt().ok_or(EVIDENCE)?;
        if sha256(recipe.as_bytes()) != self.recipe_sha256
            || authority.receipt.target_sha256.as_deref() != Some(self.recipe_sha256.as_str())
        {
            return Err(EVIDENCE.into());
        }
        let identity =
            application_commitment(binding, &authority.receipt, pinned, target, journal)?;
        let mut db = authority.ledger.connection()?;
        db.pragma_update(None, "synchronous", "FULL")?;
        if !continuation {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let capability = authority.require_in(&tx)?;
            let record = read_record(&tx, binding, &authority.receipt)?;
            if record.state != SparseApplicationState::Frozen || record.journal.is_some() {
                return Err(EVIDENCE.into());
            }
            append_record(
                &tx,
                binding,
                &capability,
                &identity,
                target,
                "intent",
                journal,
            )?;
            tx.commit()?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = || authority.require_in(&tx).map(|_| ());
        active()?;
        let record = read_record(&tx, binding, &authority.receipt)?;
        if record.journal.as_deref() != journal {
            return Err(EVIDENCE.into());
        }
        let already_completed = record.state == SparseApplicationState::Completed(target.into());
        if record.state != SparseApplicationState::Intent(target.into())
            && !(continuation && verify_only && already_completed)
        {
            return Err(EVIDENCE.into());
        }
        action(&active)?;
        let capability = authority.require_in(&tx)?;
        if !already_completed {
            append_record(
                &tx,
                binding,
                &capability,
                &identity,
                target,
                "completed",
                journal,
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn require_sealed_turn(
    db: &Connection,
    binding: &MissionProposalBinding,
    receipt: &MissionProposalObservation,
) -> Result<(), Box<dyn Error>> {
    let usage = read_usage(db, binding)?.ok_or(EVIDENCE)?;
    let answer = usage.proposal_sha256.as_deref().ok_or(EVIDENCE)?;
    if receipt.accepted_turn_id.as_deref() != Some(usage.native_turn_id.as_str())
        || receipt
            .terminal_sha256
            .as_deref()
            .is_some_and(|terminal| terminal != answer)
    {
        return Err(EVIDENCE.into());
    }
    Ok(())
}

/// Current execution permission is checked independently of the original
/// owner's immutable start commitment and sealed native completion evidence.
fn recovery_capability(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    current_owner: &str,
    expected_plan: &crate::agent_core_contracts::LocalRunExecutionPlan,
) -> Result<String, Box<dyn Error>> {
    if current_owner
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
    let original_owner: String = tx.query_row(
        "SELECT owner FROM private_mission_proposals_v1
         WHERE run_id=?1 AND step_id=?2 AND attempt=?3",
        params![binding.run_id, binding.step_id, binding.attempt],
        |row| row.get(0),
    )?;
    if current_owner == original_owner {
        return Err(FENCE.into());
    }
    let (status, encoded): (String, String) = tx
        .query_row(
            "SELECT r.status,r.payload_json FROM local_runs r
         JOIN local_run_leases l ON l.run_id=r.run_id
         WHERE r.run_id=?1 AND l.owner=?2 AND l.expires_at>?3",
            params![binding.run_id, current_owner, unix_now_i64()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(FENCE)?;
    let run: LocalRun = serde_json::from_str(&encoded)?;
    let waiting = status == "waiting"
        && run.status == LocalRunStatus::Waiting
        && run.pause_kind == RunPauseKind::External
        && run.awaits_delivery_reconciliation();
    let running = status == "running"
        && run.status == LocalRunStatus::Running
        && run.pause_kind == RunPauseKind::None;
    binding.require_review_run_shape(&run)?;
    if binding.provider != "personal.codex"
        || (!binding.is_readonly_review()
            && (binding.scope_sha256.is_none() || binding.pinned_scope_sha256.is_none()))
        || binding.host_descriptor_sha256.is_none()
        || !run.is_mission_workflow()
        || run.run_id != binding.run_id
        || run.source != InteractionSource::Workflow
        || run.transport != InteractionTransport::Local
        || run.completion_mode != "full"
        || !(running || waiting)
        || run.current_step_id != binding.step_id
        || run.workspace_ref != binding.workspace_ref
        || run.runtime_provider != binding.provider
        || run.execution_plan.as_ref() != Some(expected_plan)
        || !run.execution_plan.as_ref().is_some_and(|plan| {
            plan.workflow_id == binding.expected_workflow_id()
                && plan.plan_digest == binding.workflow_plan_digest
                && plan.active_step_ids == [binding.step_id.clone()]
                && plan.entry_step_id == binding.step_id
                && plan.exit_step_id == binding.step_id
        })
        || run.steps.len() != 1
    {
        return Err(FENCE.into());
    }
    let step = &run.steps[0];
    if step.step_id != binding.step_id
        || step.attempt != binding.attempt
        || step.runtime_provider != binding.provider
        || step.status
            != if waiting {
                LocalStepStatus::Waiting
            } else {
                LocalStepStatus::Running
            }
    {
        return Err(FENCE.into());
    }
    application::require_completion_boundary(tx, binding, waiting)?;
    Ok(step.capability_id.clone())
}

#[cfg(test)]
pub(crate) fn test_recovery_sparse_permit<'a>(
    ledger: &'a LocalRunLedger,
    binding: &MissionProposalBinding,
    previous_lease_owner: &str,
    batch: &FrozenBatch,
) -> (String, RecoverySparseApplyPermit<'a>) {
    assert!(ledger
        .release_run_lease(&binding.run_id, previous_lease_owner)
        .unwrap());
    let current_owner = super::super::new_run_lease_owner();
    assert!(ledger
        .acquire_run_lease(&binding.run_id, &current_owner, 300)
        .unwrap());
    let receipt = ledger
        .mission_proposal_readback(&binding.run_id, &binding.step_id, binding.attempt)
        .unwrap()
        .unwrap()
        .observation;
    let authority = MissionProposalRecoveryAuthority {
        ledger,
        binding: binding.clone(),
        receipt,
        current_owner: current_owner.clone(),
        workflow_plan: ledger
            .get_run(&binding.run_id)
            .unwrap()
            .unwrap()
            .execution_plan
            .unwrap(),
        observer_identity: Box::new(|| Ok(())),
        verify_mission_claim: Box::new(|_| Ok(())),
        // Test-only SQL/application fixture. Production must pass typed
        // seal_recovered_completion and its retained real Mission budget check.
        verify_usage_budget: Some(Box::new(|_, _| Ok(()))),
    };
    let permit = authority
        .freeze_sparse_for_application(
            "turn-1",
            batch,
            binding.pinned_scope_sha256.as_deref().unwrap(),
        )
        .unwrap();
    (current_owner, permit)
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
