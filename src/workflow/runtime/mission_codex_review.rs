//! Read-only VERIFY authority borrowed from the original Runner attempt.
//! The receipt purpose is separate from sparse file application authority.
use super::mission_codex_authority::{check_confirmed_candidate, require_original_localrun};
use super::{resolve_role, strip_cli_model_prefix};
use crate::agent_core_contracts::{LocalRunStatus, LocalStepStatus};
use crate::mission::draft_workspace::PreparedWorkspace;
use crate::mission::{MissionStore, MissionTaskSpec, MissionView, TaskStatus};
use crate::store::local_runs::mission_proposals::{
    MissionProposalBinding, MissionProposalPurpose, MissionProposalReadback,
    MissionProposalTokenTotals,
};
use crate::workflow::PrivateMissionAttempt;
use crate::workspace_lease::RuntimeLeaseGuard;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::path::Path;
use std::time::{Duration, Instant};

const INVALID: &str = "WORKFLOW_CONFIRMED_CODEX_REVIEW_AUTHORITY_CHANGED";

pub(crate) struct ConfirmedCodexReview {
    mission_id: String,
    task_id: String,
    run_id: String,
    step_id: String,
    attempt: u32,
    model: String,
    workspace: String,
    task: MissionTaskSpec,
    prepared: PreparedWorkspace,
    facts_sha256: String,
    input_evidence: Value,
    instructions: Value,
    deadline: Instant,
    original_binding: Option<MissionProposalBinding>,
}

impl ConfirmedCodexReview {
    pub(crate) fn first(
        context: &PrivateMissionAttempt<'_, '_>,
        lease: &RuntimeLeaseGuard,
    ) -> Result<Self, Box<dyn Error>> {
        context.require_first()?;
        Self::from_context(context, lease, false)
    }

    pub(crate) fn recover(
        context: &PrivateMissionAttempt<'_, '_>,
        lease: &RuntimeLeaseGuard,
    ) -> Result<Self, Box<dyn Error>> {
        if context.readback().is_none() {
            return Err(INVALID.into());
        }
        Self::from_context(context, lease, true)
    }

    fn from_context(
        context: &PrivateMissionAttempt<'_, '_>,
        lease: &RuntimeLeaseGuard,
        recovery: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let package = context.package();
        let step = context.step();
        let input = context.input();
        let runtime = step.runtime.as_ref().ok_or(INVALID)?;
        let role = resolve_role(package, step);
        let provider = role
            .map(|row| row.runtime_provider.trim())
            .filter(|value| !value.is_empty())
            .unwrap_or(runtime.provider.trim());
        let tools = role
            .map(|row| row.tool_policy.trim())
            .filter(|value| !value.is_empty())
            .unwrap_or(runtime.tool_policy.trim());
        let model = role
            .map(|row| row.model.trim())
            .filter(|value| !value.is_empty())
            .or_else(|| (!runtime.model.trim().is_empty()).then_some(runtime.model.trim()));
        let (mission_id, task_id) = context.mission_task();
        let (run_id, step_id, attempt) = context.identity();
        let store = MissionStore::open_default()?;
        let mission = store.get(mission_id)?;
        let prepared = store
            .require_confirmed_draft_workspace(&mission)?
            .ok_or(INVALID)?;
        let checked = check_confirmed_candidate(
            package,
            step,
            input,
            &store,
            &mission,
            &prepared,
            provider,
            model,
            tools,
            Some(lease.lease_id()),
        )?;
        if checked.runtime.provider != crate::mission::native_runtime::Provider::Codex
            || checked.runtime.native_tools
            || !checked.review
            || !checked.runtime.read_only
            || step.kind != "runtime"
            || package.steps.len() != 1
            || step_id != "VERIFY"
            || attempt == 0
            || context.model()? != strip_cli_model_prefix(model).ok_or(INVALID)?
        {
            return Err(INVALID.into());
        }
        require_original_localrun(
            context.ledger(),
            context.run(),
            package,
            step,
            mission_id,
            task_id,
            &checked.runtime.workspace,
        )?;
        let interaction = context
            .ledger()
            .get_interaction(&context.run().interaction_id)?
            .ok_or(INVALID)?;
        require_saved_input(&interaction.business_context["input"], input)?;
        context.resources().require_identity(
            Path::new(&context.run().workspace_ref),
            mission_id,
            task_id,
        )?;
        let checks: Vec<crate::mission::HostCheck> =
            serde_json::from_value(input["host_checks"].clone())?;
        if checks.is_empty() || !input["candidate_before"].is_object() {
            return Err(INVALID.into());
        }
        let input_evidence = json!({"candidate":input["candidate_before"],"host_checks":input["host_checks"],
            "host_check_boundary":input["host_check_boundary"],"implementation_run_id":input["implementation_run_id"],
            "plan_sha256":input["expected_plan_sha256"],"workflow_plan_digest":context.run().execution_plan.as_ref().ok_or(INVALID)?.plan_digest});
        let instructions = json!({"mission_objective":mission.objective,
            "acceptance_criteria":mission.acceptance_criteria,"required_acceptance":mission.required_acceptance,
            "task":checked.task.spec,"reviewer_prompt":role.map(|row| row.prompt.as_str()).unwrap_or(&runtime.prompt),
            "evidence":input_evidence});
        let timeout = if runtime.timeout_seconds == 0 {
            super::DEFAULT_RUNTIME_TIMEOUT_SECONDS
        } else {
            runtime.timeout_seconds
        };
        let authority = Self {
            mission_id: mission_id.into(),
            task_id: task_id.into(),
            run_id: run_id.into(),
            step_id: step_id.into(),
            attempt,
            model: context.model()?.into(),
            workspace: context.run().workspace_ref.clone(),
            task: checked.task.spec,
            prepared: prepared.clone(),
            facts_sha256: facts_digest(&mission, &prepared, task_id, &input_evidence)?,
            input_evidence,
            instructions,
            deadline: Instant::now()
                .checked_add(Duration::from_secs(
                    checked.runtime.remaining_seconds.min(timeout),
                ))
                .ok_or(INVALID)?,
            original_binding: context.readback().map(|row| row.binding.clone()),
        };
        if !recovery {
            authority.require_candidate()?;
            context.require_first()?;
        }
        authority.recheck(lease)?;
        Ok(authority)
    }

    /// No LocalRun query: safe inside the existing original-attempt commit fence.
    pub(crate) fn recheck(&self, lease: &RuntimeLeaseGuard) -> Result<(), Box<dyn Error>> {
        if self.remaining().is_zero() {
            return Err(INVALID.into());
        }
        let store = MissionStore::open_default()?;
        let mission = store.get(&self.mission_id)?;
        let prepared = store
            .require_confirmed_draft_workspace(&mission)?
            .ok_or(INVALID)?;
        let task = mission
            .tasks
            .iter()
            .find(|row| row.spec.id == self.task_id)
            .ok_or(INVALID)?;
        if mission.status != crate::mission::MissionStatus::Active
            || mission.workspace.permission_mode != "workspace_write"
            || task.status != TaskStatus::AwaitingVerification
            || task.verification_run_id != self.run_id
            || task.spec != self.task
            || facts_digest(&mission, &prepared, &self.task_id, &self.input_evidence)?
                != self.facts_sha256
        {
            return Err(INVALID.into());
        }
        store.assert_verification_ownership(
            &self.mission_id,
            &self.task_id,
            &task.attempt_run_id,
        )?;
        store.require_scheduled_claim_authority(&mission, &prepared, task)?;
        let active = crate::workspace_lease::validate_active(
            lease.lease_id(),
            Path::new(&self.workspace),
            "write",
        )?;
        if !active.runtime_managed
            || active.owner_client != "himind-runtime"
            || active.owner_session
                != format!(
                    "{}:{}:{}",
                    self.prepared.target.occurrence_id, self.mission_id, self.task_id
                )
        {
            return Err(INVALID.into());
        }
        let now = chrono::Utc::now();
        let confirmation = mission.confirmation.as_ref().ok_or(INVALID)?;
        let confirmed = chrono::DateTime::parse_from_rfc3339(&confirmation.confirmed_at)?;
        let elapsed = now.signed_duration_since(confirmed).num_seconds().max(0) as u64;
        if u64::from(mission.budget.as_ref().ok_or(INVALID)?.max_minutes).saturating_mul(60)
            <= elapsed
            || active.expires_at_unix <= now.timestamp().max(0) as u64
        {
            return Err(INVALID.into());
        }
        Ok(())
    }

    pub(crate) fn recheck_binding(
        &self,
        lease: &RuntimeLeaseGuard,
        binding: &MissionProposalBinding,
    ) -> Result<(), Box<dyn Error>> {
        if binding.run_id != self.run_id
            || binding.step_id != self.step_id
            || binding.attempt != self.attempt
            || binding.mission_id != self.mission_id
            || binding.occurrence_id != self.occurrence_id()
            || binding.mission_plan_sha256 != self.plan_sha256()
            || binding.workflow_plan_digest != self.workflow_plan_digest()
            || binding.workspace_ref != self.workspace
            || binding.workspace_claim_sha256 != self.facts_sha256
            || binding.provider != "personal.codex"
            || binding.model != self.model
            || !matches!(
                binding.purpose.as_ref(),
                Some(MissionProposalPurpose::ReadonlyVerifyV1)
            )
            || binding
                .readonly_review_packet_sha256
                .as_ref()
                .is_none_or(|sha| !valid_sha(sha))
            || !binding.relative_file.is_empty()
            || !binding.base_sha256.is_empty()
            || binding.scope_sha256.is_some()
            || binding.pinned_scope_sha256.is_some()
            || self
                .original_binding
                .as_ref()
                .is_some_and(|original| original != binding)
        {
            return Err(INVALID.into());
        }
        self.recheck(lease)
    }

    pub(crate) fn recheck_usage_budget(
        &self,
        lease: &RuntimeLeaseGuard,
        binding: &MissionProposalBinding,
        totals: MissionProposalTokenTotals,
    ) -> Result<(), Box<dyn Error>> {
        self.recheck_binding(lease, binding)?;
        MissionStore::open_default()?.require_recovered_run_usage_budget(
            self.mission_id(),
            self.run_id(),
            totals,
        )
    }

    pub(crate) fn require_candidate(&self) -> Result<(), Box<dyn Error>> {
        let snapshot = crate::mission::scoped_candidate_identity(
            Path::new(&self.workspace),
            self.task.read_paths.iter().chain(&self.task.write_paths),
        )?;
        if snapshot.get("candidate") != self.input_evidence.get("candidate") {
            return Err("WORKFLOW_CODEX_REVIEW_CANDIDATE_CHANGED".into());
        }
        Ok(())
    }

    pub(crate) fn original_implementation(
        &self,
        context: &PrivateMissionAttempt<'_, '_>,
    ) -> Result<MissionProposalReadback, Box<dyn Error>> {
        let run_id = self.input_evidence["implementation_run_id"]
            .as_str()
            .ok_or(INVALID)?;
        let original = context.ledger().get_run(run_id)?.ok_or(INVALID)?;
        let step = original
            .steps
            .iter()
            .find(|row| row.step_id == self.task_id && row.status == LocalStepStatus::Succeeded)
            .ok_or(INVALID)?;
        if original.status != LocalRunStatus::Succeeded {
            return Err(INVALID.into());
        }
        let receipt = context
            .ledger()
            .mission_proposal_readback(run_id, &self.task_id, step.attempt)?
            .ok_or(INVALID)?;
        if receipt.binding.mission_id != self.mission_id
            || receipt.binding.step_id != self.task_id
            || receipt.binding.workspace_ref != self.workspace
            || receipt.binding.mission_plan_sha256 != self.plan_sha256()
            || receipt.binding.purpose.is_some()
            || receipt.usage.is_none()
            || receipt.frozen_sparse.is_none()
        {
            return Err(INVALID.into());
        }
        if !matches!(
            context.ledger().sparse_application_state(
                &receipt.binding,
                receipt.frozen_sparse.as_ref().ok_or(INVALID)?
            )?,
            crate::store::local_runs::mission_proposals::SparseApplicationState::Completed(_)
        ) {
            return Err(INVALID.into());
        }
        Ok(receipt)
    }

    pub(crate) fn mission_id(&self) -> &str {
        &self.mission_id
    }
    pub(crate) fn task_id(&self) -> &str {
        &self.task_id
    }
    pub(crate) fn run_id(&self) -> &str {
        &self.run_id
    }
    pub(crate) fn step_id(&self) -> &str {
        &self.step_id
    }
    pub(crate) fn attempt(&self) -> u32 {
        self.attempt
    }
    pub(crate) fn model(&self) -> &str {
        &self.model
    }
    pub(crate) fn candidate_root(&self) -> &str {
        &self.workspace
    }
    pub(crate) fn source_root(&self) -> &str {
        &self.prepared.candidate.source_root
    }
    pub(crate) fn baseline_head(&self) -> &str {
        &self.prepared.candidate.baseline_head
    }
    pub(crate) fn occurrence_id(&self) -> &str {
        &self.prepared.target.occurrence_id
    }
    pub(crate) fn workflow_plan_digest(&self) -> &str {
        self.input_evidence["workflow_plan_digest"]
            .as_str()
            .unwrap_or_default()
    }
    pub(crate) fn workspace_claim_sha256(&self) -> &str {
        &self.facts_sha256
    }
    pub(crate) fn paths(&self) -> &[String] {
        &self.task.write_paths
    }
    pub(crate) fn instructions(&self) -> &Value {
        &self.instructions
    }
    pub(crate) fn host_checks(&self) -> &Value {
        &self.input_evidence["host_checks"]
    }
    pub(crate) fn candidate(&self) -> &Value {
        &self.input_evidence["candidate"]
    }
    pub(crate) fn plan_sha256(&self) -> &str {
        self.input_evidence["plan_sha256"]
            .as_str()
            .unwrap_or_default()
    }
    pub(crate) fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

fn facts_digest(
    mission: &MissionView,
    prepared: &PreparedWorkspace,
    task_id: &str,
    evidence: &Value,
) -> Result<String, Box<dyn Error>> {
    let task = mission
        .tasks
        .iter()
        .find(|row| row.spec.id == task_id)
        .ok_or(INVALID)?;
    let facts = json!({"plan_sha256":mission.plan_sha256,"plan_revision":mission.plan_revision,
        "confirmation":mission.confirmation,"objective":mission.objective,"acceptance":mission.acceptance_criteria,
        "required_acceptance":mission.required_acceptance,"assignment":mission.assignment,
        "workspace_permission_mode":mission.workspace.permission_mode,"prepared":prepared,"task":task.spec,
        "implementation_run_id":task.attempt_run_id,"verification_run_id":task.verification_run_id,"review_input":evidence});
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&facts)?)))
}

fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn require_saved_input(saved: &Value, current: &Value) -> Result<(), Box<dyn Error>> {
    for key in [
        "mission_id",
        "task_id",
        "workspace_root",
        "implementation_run_id",
        "expected_plan_sha256",
        "candidate_before",
        "host_checks",
        "host_check_boundary",
    ] {
        if saved.get(key) != current.get(key) {
            return Err(INVALID.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn readonly_review_rejects_changed_candidate_host_checks_plan_and_original_run() {
        let saved = json!({"mission_id":"m","task_id":"t","workspace_root":"C:/candidate",
            "implementation_run_id":"implementation","expected_plan_sha256":"plan",
            "candidate_before":{"candidate_id":"candidate"},
            "host_checks":[{"command":"check","exit_code":0,"detail":"real"}]});
        assert!(require_saved_input(&saved, &saved).is_ok());
        for key in [
            "mission_id",
            "task_id",
            "workspace_root",
            "implementation_run_id",
            "expected_plan_sha256",
            "candidate_before",
            "host_checks",
        ] {
            let mut changed = saved.clone();
            changed[key] = json!("foreign");
            assert!(require_saved_input(&saved, &changed).is_err(), "{key}");
        }
    }
}
