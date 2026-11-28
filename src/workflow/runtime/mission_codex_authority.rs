//! Host-only checks shared by confirmed scheduled native runtime admission.
//! The private sparse implementation authority below remains Codex-only.
use super::{resolve_role, resolve_workspace, strip_cli_model_prefix, ScheduledCandidateRuntime};
use crate::agent_core_contracts::{LocalRun, LocalRunStatus, LocalStepStatus, RunPauseKind};
use crate::mission::draft_workspace::PreparedWorkspace;
use crate::mission::{
    MissionConfirmation, MissionStatus, MissionStore, MissionTaskSpec, MissionTaskView,
    MissionView, TaskStatus,
};
use crate::store::local_runs::mission_proposals::MissionProposalBinding;
use crate::store::local_runs::LocalRunLedger;
use crate::workflow::{PrivateMissionAttempt, WorkflowPackage, WorkflowStep};
use crate::workspace_lease::{RuntimeLeaseGuard, WorkspaceLease};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::error::Error;
use std::path::Path;
use std::time::{Duration, Instant};

const AUTHORITY: &str = "WORKFLOW_CONFIRMED_CODEX_AUTHORITY_CHANGED";
const BINDING: &str = "WORKFLOW_CONFIRMED_CODEX_BINDING_MISMATCH";
const RECOVERY: &str = "WORKFLOW_CONFIRMED_CODEX_ORIGINAL_RESERVATION_REQUIRED";

/// Native execution is selected by the persisted, plan-hashed workspace mode,
/// never by a prompt or an untrusted Workflow input. Verification is always a
/// distinct read-only turn, including when implementation has Full Access.
#[cfg(test)]
pub(super) fn native_access(
    execution_mode: &str,
    mission_permission: &str,
    runtime_permission: &str,
    review: bool,
    read_only: bool,
) -> Result<Option<crate::runtime::deepseek_harness::WorkflowAccess>, Box<dyn Error>> {
    crate::mission::native_runtime::Provider::Codex.permissions(
        execution_mode,
        mission_permission,
        runtime_permission,
        review,
        read_only,
    )
}

pub(super) struct CheckedCandidate {
    pub(super) runtime: ScheduledCandidateRuntime,
    pub(super) continuation: bool,
    pub(super) review: bool,
    pub(super) task: MissionTaskView,
}

pub(super) fn same_candidate(root: &str, candidate: &str) -> Result<bool, Box<dyn Error>> {
    Ok(!root.is_empty()
        && Path::new(root).canonicalize()? == Path::new(candidate).canonicalize()?)
}

pub(super) fn runtime_lease(
    candidate: &str,
    occurrence: &str,
    mission: &str,
    task: &str,
    lease_id: &str,
) -> Result<WorkspaceLease, Box<dyn Error>> {
    let lease = crate::workspace_lease::validate_active(lease_id, Path::new(candidate), "write")?;
    if !lease.runtime_managed
        || lease.owner_client != "himind-runtime"
        || lease.owner_session != format!("{occurrence}:{mission}:{task}")
    {
        return Err("scheduled Codex runtime lease is not held by this Mission task".into());
    }
    Ok(lease)
}

/// Recheck the already-admitted lease throughout one native invocation. This
/// does not acquire/renew a lease or grant a replacement owner authority.
pub(super) fn recheck_runtime_lease(original: &WorkspaceLease) -> Result<(), Box<dyn Error>> {
    let current = crate::workspace_lease::validate_active(
        &original.lease_id,
        Path::new(&original.workspace_root),
        "write",
    )?;
    if !current.runtime_managed
        || current.owner_client != "himind-runtime"
        || current.owner_client != original.owner_client
        || current.owner_session != original.owner_session
        || current.created_at_unix != original.created_at_unix
        || current.mode != original.mode
        || current.project_id != original.project_id
        || current.target_id != original.target_id
    {
        return Err("scheduled native Codex runtime lease authority changed".into());
    }
    Ok(())
}

pub(super) fn remaining_seconds(
    mission: &MissionView,
    lease: &WorkspaceLease,
) -> Result<u64, Box<dyn Error>> {
    let confirmation = mission
        .confirmation
        .as_ref()
        .ok_or("scheduled Codex confirmation is missing")?;
    let now = chrono::Utc::now();
    let confirmed_at = chrono::DateTime::parse_from_rfc3339(&confirmation.confirmed_at)?;
    let elapsed = now.signed_duration_since(confirmed_at).num_seconds().max(0) as u64;
    let minutes = mission
        .budget
        .as_ref()
        .ok_or("scheduled Codex budget is missing")?
        .max_minutes;
    let remaining = (u64::from(minutes) * 60).saturating_sub(elapsed).min(
        lease
            .expires_at_unix
            .saturating_sub(now.timestamp().max(0) as u64),
    );
    if remaining == 0 {
        return Err(
            "scheduled Codex Mission or runtime lease has exhausted its time budget".into(),
        );
    }
    Ok(remaining)
}

/// Shared with the existing Runtime/VERIFY path. No LocalRun or initial-byte
/// check occurs here, so a caller cannot accidentally use either in a commit
/// transaction or reject an already applied candidate during recovery.
#[allow(clippy::too_many_arguments)]
pub(super) fn check_confirmed_candidate(
    package: &WorkflowPackage,
    step: &WorkflowStep,
    input: &Value,
    store: &MissionStore,
    mission: &MissionView,
    receipt: &PreparedWorkspace,
    provider: &str,
    model: Option<&str>,
    tool_policy: &str,
    mission_lease_id: Option<&str>,
) -> Result<CheckedCandidate, Box<dyn Error>> {
    let runtime = step
        .runtime
        .as_ref()
        .ok_or("scheduled Codex step is missing its runtime")?;
    let native_tools = match mission.workspace.execution_mode.as_str() {
        "" => false,
        "native_tools" => true,
        _ => return Err("scheduled Codex execution mode is unsupported".into()),
    };
    if mission.status != MissionStatus::Active
        || !crate::mission::native_runtime::Provider::from_id(provider)
            .is_some_and(|provider| provider.scheduled_admitted())
        || runtime.provider != provider
        || (!native_tools
            && (provider != "personal.codex"
                || mission.workspace.permission_mode != "workspace_write"
                || !matches!(runtime.permission_mode.as_str(), "" | "workspace_write")
                || runtime.allow_network == Some(true)))
        || tool_policy != "default"
        || !runtime.input_artifacts.is_empty()
    {
        return Err(
            "human-confirmed scheduled Mission requires the restricted Codex profile".into(),
        );
    }
    let pinned_provider = crate::mission::native_runtime::Provider::from_id(provider)
        .ok_or("scheduled native provider is unsupported")?;
    if native_tools
        && mission
            .handoff
            .as_ref()
            .map(|handoff| handoff.source_client.as_str())
            != Some("scheduler")
    {
        return Err("native Codex execution requires its persisted scheduler Mission".into());
    }
    let id = &mission.mission_id;
    let candidate = receipt.candidate.candidate_root.as_str();
    let workspace = resolve_workspace(&runtime.workspace_path, input)?;
    if !same_candidate(&workspace, candidate)?
        || !same_candidate(
            input
                .get("workspace_root")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            candidate,
        )?
    {
        return Err("scheduled Codex workspace differs from the confirmed candidate".into());
    }
    let confirmation = mission
        .confirmation
        .as_ref()
        .ok_or("scheduled Codex confirmation is missing")?;
    let task_id = input
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or("scheduled Codex task identity is missing")?;
    let task = mission
        .tasks
        .iter()
        .find(|task| task.spec.id == task_id)
        .ok_or("scheduled Codex task is absent from the persisted Mission")?;
    if confirmation.plan_sha256 != mission.plan_sha256 {
        return Err("scheduled Codex task is not part of the current confirmation".into());
    }
    let lease = runtime_lease(
        candidate,
        &receipt.target.occurrence_id,
        id,
        task_id,
        mission_lease_id.ok_or("scheduled Codex requires the host-held runtime lease")?,
    )?;
    let run_id = input
        .pointer("/workflow_context/run/run_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or("scheduled Codex run identity is missing")?;
    let review = package.id == format!("com.himind.mission.verify.{id}");
    let read_only = review || task.spec.write_paths.is_empty();
    let access = pinned_provider.permissions(
        &mission.workspace.execution_mode,
        &mission.workspace.permission_mode,
        &runtime.permission_mode,
        review,
        read_only,
    )?;
    let expected_model = if review {
        if step.id != "VERIFY"
            || step.role_id != "verifier"
            || step.risk_level != "read_only"
            || task.status != TaskStatus::AwaitingVerification
            || task.verification_run_id != run_id
            || input.get("implementation_run_id").and_then(Value::as_str)
                != Some(task.attempt_run_id.as_str())
            || input.get("expected_plan_sha256").and_then(Value::as_str)
                != Some(mission.plan_sha256.as_str())
        {
            return Err(
                "scheduled Codex review does not match the persisted verification attempt".into(),
            );
        }
        store.assert_verification_ownership(id, task_id, &task.attempt_run_id)?;
        mission
            .assignment
            .as_ref()
            .and_then(|assignment| {
                assignment
                    .roles
                    .iter()
                    .find(|role| role.role_id == "reviewer")
            })
            .filter(|role| role.executor == pinned_provider.id())
            .map(|role| role.model.as_str())
            .ok_or("scheduled Codex requires a pinned verification model")?
    } else {
        let expected_risk = if task.spec.write_paths.is_empty() {
            "read_only"
        } else {
            "local_write"
        };
        if package.id != format!("com.himind.mission.{id}")
            || step.id != task_id
            || step.role_id != task.spec.execution.role_id
            || step.risk_level != expected_risk
            || task.status != TaskStatus::Running
            || task.attempt_run_id != run_id
            || task.spec.execution.executor != pinned_provider.id()
        {
            return Err(
                "scheduled Codex execution does not match the persisted implementation attempt"
                    .into(),
            );
        }
        task.spec.execution.model.as_str()
    };
    if native_tools {
        crate::workflow::validate_native_pinned_model(pinned_provider, expected_model, "")?;
    } else if !expected_model.starts_with("cli:codex:")
        || strip_cli_model_prefix(Some(expected_model)).is_none()
    {
        return Err("scheduled Codex model does not match the confirmed role".into());
    }
    if model != Some(expected_model) || runtime.model != expected_model {
        return Err("scheduled Codex model does not match the confirmed role".into());
    }
    let continuation = store.require_scheduled_claim_authority(mission, receipt, task)?;
    if native_tools {
        // A receipted continuation keeps the original selected task IDs.
        super::mission_native_authority::check_task(
            package,
            step,
            input,
            mission,
            task,
            provider,
            model,
            mission
                .assignment
                .as_ref()
                .map(|assignment| assignment.roles.as_slice())
                .unwrap_or_default(),
            continuation,
        )?;
    }
    Ok(CheckedCandidate {
        runtime: ScheduledCandidateRuntime {
            provider: pinned_provider,
            workspace,
            source_root: receipt.candidate.source_root.clone(),
            read_only,
            remaining_seconds: remaining_seconds(mission, &lease)?,
            admission: crate::runtime::codex_candidate::Admission::HumanConfirmed,
            native_tools,
            native_access: access.unwrap_or(crate::runtime::deepseek_harness::WorkflowAccess::Read),
            // Human-confirmed prepared workspaces have no scheduler policy.
            native_profile: None,
            native_lease: native_tools.then_some(lease),
            native_authority: native_tools.then(|| super::NativeAuthority {
                mission: mission.clone(),
                source: super::NativeAuthoritySource::Prepared(Box::new(receipt.clone())),
            }),
        },
        continuation,
        review,
        task: task.clone(),
    })
}

pub(super) fn require_original_localrun(
    ledger: &LocalRunLedger,
    run: &LocalRun,
    package: &WorkflowPackage,
    step: &WorkflowStep,
    mission_id: &str,
    task_id: &str,
    candidate: &str,
) -> Result<(), Box<dyn Error>> {
    super::mission_native_authority::require_original_localrun(
        crate::mission::native_runtime::Provider::Codex,
        ledger,
        run,
        package,
        step,
        mission_id,
        task_id,
        candidate,
    )
}

/// These are stable claim facts, not a replacement lease. No live lease ID,
/// owner token, heartbeat or expiry enters the digest across process restarts.
#[derive(Clone, PartialEq, Eq, Serialize)]
struct ClaimFacts {
    contract: String,
    mission_id: String,
    occurrence_id: String,
    mission_plan_sha256: String,
    plan_revision: u64,
    confirmation: MissionConfirmation,
    candidate_root: String,
    source_root: String,
    candidate_receipt_sha256: String,
    frozen_target_sha256: String,
    mission_objective: String,
    mission_acceptance_criteria: Vec<String>,
    required_acceptance: Vec<String>,
    task: MissionTaskSpec,
    run_id: String,
    step_id: String,
    attempt: u32,
    workflow_plan_digest: String,
    role_brief: String,
    role_prompt: String,
}

impl ClaimFacts {
    fn digest(&self) -> Result<String, Box<dyn Error>> {
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(self)?)))
    }
}

/// Constructed only from a real Runner context and a held runtime workspace
/// guard. It is owned so readback can release its LocalRun observation lease
/// before a separate completion transaction uses this authority again.
pub(crate) struct ConfirmedCodexImplementation {
    facts: ClaimFacts,
    prepared: PreparedWorkspace,
    model: String,
    workspace_claim_sha256: String,
    deadline: Instant,
    original_binding: Option<MissionProposalBinding>,
}

impl ConfirmedCodexImplementation {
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
            return Err(RECOVERY.into());
        }
        Self::from_context(context, lease, true)
    }

    fn from_context(
        context: &PrivateMissionAttempt<'_, '_>,
        lease: &RuntimeLeaseGuard,
        recovery: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let original_binding =
            reservation_for_mode(recovery, context.readback().map(|receipt| &receipt.binding))?;
        let package = context.package();
        let step = context.step();
        let input = context.input();
        let runtime = step.runtime.as_ref().ok_or(AUTHORITY)?;
        let role = resolve_role(package, step);
        let provider = role
            .map(|role| role.runtime_provider.trim())
            .filter(|value| !value.is_empty())
            .unwrap_or(runtime.provider.trim());
        let tool_policy = role
            .map(|role| role.tool_policy.trim())
            .filter(|value| !value.is_empty())
            .unwrap_or(runtime.tool_policy.trim());
        let model = role
            .map(|role| role.model.trim())
            .filter(|value| !value.is_empty())
            .or_else(|| (!runtime.model.trim().is_empty()).then_some(runtime.model.trim()));
        let (mission_id, task_id) = context.mission_task();
        let (run_id, step_id, attempt) = context.identity();
        let store = MissionStore::open_default()?;
        let mission = store.get(mission_id)?;
        let prepared = store
            .require_confirmed_draft_workspace(&mission)?
            .ok_or(AUTHORITY)?;
        let checked = check_confirmed_candidate(
            package,
            step,
            input,
            &store,
            &mission,
            &prepared,
            provider,
            model,
            tool_policy,
            Some(lease.lease_id()),
        )?;
        if checked.runtime.provider != crate::mission::native_runtime::Provider::Codex
            || checked.runtime.native_tools
            || checked.review
            || package.id != format!("com.himind.mission.{mission_id}")
            || package.steps.len() != 1
            || package.steps.first().is_none_or(|row| row.id != step.id)
            || step.kind != "runtime"
            || task_id != checked.task.spec.id
            || step_id != task_id
            || checked.task.attempt_run_id != run_id
            || attempt == 0
            || context.model()? != strip_cli_model_prefix(model).ok_or(AUTHORITY)?
        {
            return Err(AUTHORITY.into());
        }
        let run = context.run();
        require_original_localrun(
            context.ledger(),
            run,
            package,
            step,
            mission_id,
            task_id,
            &checked.runtime.workspace,
        )?;
        if run.run_id != run_id
            || run.current_step_id != step_id
            || !run.steps.iter().any(|row| {
                row.step_id == step_id
                    && row.attempt == attempt
                    && matches!(
                        row.status,
                        LocalStepStatus::Running | LocalStepStatus::Waiting
                    )
            })
            || (recovery
                && !(run.status == LocalRunStatus::Running && run.pause_kind == RunPauseKind::None
                    || run.awaits_delivery_reconciliation()))
        {
            return Err(AUTHORITY.into());
        }
        let plan = run
            .execution_plan
            .as_ref()
            .filter(|plan| {
                plan.workflow_id == package.id
                    && plan.active_step_ids.len() == 1
                    && plan.active_step_ids.first().is_some_and(|id| id == step_id)
            })
            .ok_or(AUTHORITY)?;
        if plan.plan_digest.is_empty() {
            return Err(AUTHORITY.into());
        }
        if !recovery {
            context.require_first()?;
            if checked.continuation {
                crate::mission::draft_workspace::validate_initial_prepared_workspace(&prepared)?;
            }
        }
        let timeout = if runtime.timeout_seconds == 0 {
            super::DEFAULT_RUNTIME_TIMEOUT_SECONDS
        } else {
            runtime.timeout_seconds
        };
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(
                checked.runtime.remaining_seconds.min(timeout),
            ))
            .ok_or(AUTHORITY)?;
        let facts = ClaimFacts {
            contract: "confirmed_scheduled_codex_claim.v1".into(),
            mission_id: mission_id.into(),
            occurrence_id: prepared.target.occurrence_id.clone(),
            mission_plan_sha256: mission.plan_sha256.clone(),
            plan_revision: mission.plan_revision,
            confirmation: mission.confirmation.clone().ok_or(AUTHORITY)?,
            // Native thread and reservation use the original persisted path
            // spelling, already proved canonically equal above.
            candidate_root: run.workspace_ref.clone(),
            source_root: checked.runtime.source_root,
            candidate_receipt_sha256: prepared.candidate_receipt_sha256.clone(),
            frozen_target_sha256: prepared.target.frozen_target_sha256.clone(),
            mission_objective: mission.objective.clone(),
            mission_acceptance_criteria: mission.acceptance_criteria.clone(),
            required_acceptance: mission.required_acceptance.clone(),
            task: checked.task.spec,
            run_id: run_id.into(),
            step_id: step_id.into(),
            attempt,
            workflow_plan_digest: plan.plan_digest.clone(),
            role_brief: role.map(|role| role.brief.clone()).unwrap_or_default(),
            role_prompt: role.map(|role| role.prompt.clone()).unwrap_or_default(),
        };
        let authority = Self {
            workspace_claim_sha256: facts.digest()?,
            model: context.model()?.into(),
            facts,
            prepared,
            deadline,
            original_binding,
        };
        if let Some(binding) = &authority.original_binding {
            authority.require_binding(binding)?;
        }
        authority.recheck(lease)?;
        Ok(authority)
    }

    /// Safe for a LocalRun apply/commit callback: only Mission/claim reads and
    /// the actual workspace guard are checked. Never reopen LocalRun here, and
    /// never demand initial candidate bytes after a legitimate application.
    pub(crate) fn recheck(&self, lease: &RuntimeLeaseGuard) -> Result<(), Box<dyn Error>> {
        if self.remaining_seconds() == 0 {
            return Err(AUTHORITY.into());
        }
        let store = MissionStore::open_default()?;
        let mission = store.get_existing_snapshot(self.mission_id())?;
        let prepared = store
            .require_confirmed_draft_workspace(&mission)?
            .ok_or(AUTHORITY)?;
        let task = mission
            .tasks
            .iter()
            .find(|task| task.spec.id == self.task_id())
            .ok_or(AUTHORITY)?;
        if mission.status != MissionStatus::Active
            || mission.workspace.permission_mode != "workspace_write"
            || mission.plan_sha256 != self.facts.mission_plan_sha256
            || mission.plan_revision != self.facts.plan_revision
            || mission.confirmation.as_ref() != Some(&self.facts.confirmation)
            || mission.objective != self.facts.mission_objective
            || mission.acceptance_criteria != self.facts.mission_acceptance_criteria
            || mission.required_acceptance != self.facts.required_acceptance
            || prepared != self.prepared
            || task.status != TaskStatus::Running
            || task.attempt_run_id != self.run_id()
            || task.spec != self.facts.task
        {
            return Err(AUTHORITY.into());
        }
        store.require_scheduled_claim_authority(&mission, &prepared, task)?;
        let active = runtime_lease(
            self.candidate_root(),
            self.occurrence_id(),
            self.mission_id(),
            self.task_id(),
            lease.lease_id(),
        )?;
        remaining_seconds(&mission, &active)?;
        Ok(())
    }

    pub(crate) fn require_binding(
        &self,
        binding: &MissionProposalBinding,
    ) -> Result<(), Box<dyn Error>> {
        require_stable_binding(
            &self.facts,
            &self.workspace_claim_sha256,
            &self.model,
            binding,
        )?;
        require_original_binding(self.original_binding.as_ref(), binding)?;
        Ok(())
    }

    pub(crate) fn recheck_binding(
        &self,
        lease: &RuntimeLeaseGuard,
        binding: &MissionProposalBinding,
    ) -> Result<(), Box<dyn Error>> {
        self.require_binding(binding)?;
        self.recheck(lease)
    }

    /// Past native usage is sealed before this rejection gate. Only a current
    /// Mission budget and the held workspace claim allow remaining file work.
    /// The Mission store is independent of the LocalRun application transaction.
    pub(crate) fn recheck_usage_budget(
        &self,
        lease: &RuntimeLeaseGuard,
        binding: &MissionProposalBinding,
        totals: crate::store::local_runs::mission_proposals::MissionProposalTokenTotals,
    ) -> Result<(), Box<dyn Error>> {
        self.recheck_binding(lease, binding)?;
        MissionStore::open_default()?.require_recovered_run_usage_budget(
            self.mission_id(),
            self.run_id(),
            totals,
        )
    }

    pub(crate) fn candidate_root(&self) -> &str {
        &self.facts.candidate_root
    }
    pub(crate) fn source_root(&self) -> &str {
        &self.facts.source_root
    }
    pub(crate) fn mission_id(&self) -> &str {
        &self.facts.mission_id
    }
    pub(crate) fn occurrence_id(&self) -> &str {
        &self.facts.occurrence_id
    }
    pub(crate) fn plan_sha256(&self) -> &str {
        &self.facts.mission_plan_sha256
    }
    pub(crate) fn task_id(&self) -> &str {
        &self.facts.task.id
    }
    pub(crate) fn run_id(&self) -> &str {
        &self.facts.run_id
    }
    pub(crate) fn step_id(&self) -> &str {
        &self.facts.step_id
    }
    pub(crate) fn attempt(&self) -> u32 {
        self.facts.attempt
    }
    pub(crate) fn workflow_plan_digest(&self) -> &str {
        &self.facts.workflow_plan_digest
    }
    pub(crate) fn model(&self) -> &str {
        &self.model
    }
    pub(crate) fn remaining_seconds(&self) -> u64 {
        self.deadline
            .saturating_duration_since(Instant::now())
            .as_secs()
    }
    pub(crate) fn workspace_claim_sha256(&self) -> &str {
        &self.workspace_claim_sha256
    }
    pub(crate) fn task(&self) -> &MissionTaskSpec {
        &self.facts.task
    }
    pub(crate) fn write_paths(&self) -> &[String] {
        &self.facts.task.write_paths
    }
    pub(crate) fn goal(&self) -> &str {
        &self.facts.task.objective
    }
    pub(crate) fn mission_objective(&self) -> &str {
        &self.facts.mission_objective
    }
    pub(crate) fn mission_acceptance_criteria(&self) -> &[String] {
        &self.facts.mission_acceptance_criteria
    }
    pub(crate) fn required_acceptance(&self) -> &[String] {
        &self.facts.required_acceptance
    }
    pub(crate) fn role_brief(&self) -> &str {
        &self.facts.role_brief
    }
    pub(crate) fn role_prompt(&self) -> &str {
        &self.facts.role_prompt
    }
}

fn reservation_for_mode(
    recovery: bool,
    binding: Option<&MissionProposalBinding>,
) -> Result<Option<MissionProposalBinding>, Box<dyn Error>> {
    match (recovery, binding) {
        (false, None) => Ok(None),
        (true, Some(binding)) => Ok(Some(binding.clone())),
        _ => Err(RECOVERY.into()),
    }
}

fn require_original_binding(
    original: Option<&MissionProposalBinding>,
    binding: &MissionProposalBinding,
) -> Result<(), Box<dyn Error>> {
    if original.is_some_and(|original| original != binding) {
        return Err(BINDING.into());
    }
    Ok(())
}

fn is_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn require_stable_binding(
    facts: &ClaimFacts,
    claim_sha256: &str,
    model: &str,
    binding: &MissionProposalBinding,
) -> Result<(), Box<dyn Error>> {
    if binding.provider != "personal.codex"
        || binding.mission_id != facts.mission_id
        || binding.occurrence_id != facts.occurrence_id
        || binding.mission_plan_sha256 != facts.mission_plan_sha256
        || binding.workflow_plan_digest != facts.workflow_plan_digest
        || binding.run_id != facts.run_id
        || binding.step_id != facts.step_id
        || binding.attempt != facts.attempt
        || binding.workspace_ref != facts.candidate_root
        || binding.workspace_claim_sha256 != claim_sha256
        || binding.model != model
        || !binding.scope_sha256.as_deref().is_some_and(is_hash)
        || !binding.pinned_scope_sha256.as_deref().is_some_and(is_hash)
        || !binding
            .host_descriptor_sha256
            .as_deref()
            .is_some_and(is_hash)
        || !is_hash(&binding.input_sha256)
        || !is_hash(&binding.native_config_sha256)
        || binding.instance_id.is_empty()
        || binding.native_provider_id.is_empty()
        || binding.native_session_id.is_empty()
        || binding.native_input_id.is_empty()
        || !binding.relative_file.is_empty()
        || !binding.base_sha256.is_empty()
    {
        return Err(BINDING.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod native_tests {
    use super::native_access;
    use crate::runtime::deepseek_harness::WorkflowAccess;

    #[cfg(windows)]
    #[test]
    fn confirmed_authority_rejects_acp_with_unconfirmed_workspace() {
        crate::mission::draft_workspace::with_native_codex_dispatch_fixture(
            |store, mission, _, fixture| {
                let prepared = store
                    .require_confirmed_draft_workspace(mission)
                    .unwrap()
                    .unwrap();
                let before = serde_json::to_value(store.get(&mission.mission_id).unwrap()).unwrap();
                for provider in ["acp.claude", "acp.opencode"] {
                    let step: crate::workflow::WorkflowStep = serde_json::from_value(serde_json::json!({
                        "id":"fix", "title":"fixture", "kind":"runtime", "role_id":"implementer",
                        "risk_level":"local_write", "execution_mode":"long_running", "runtime":{"provider":provider,"model":"acp:fixture:model",
                            "workspace_path":mission.workspace.root,"prompt":"never sent", "permission_mode":"full_access"}
                    })).unwrap();
                    let package: crate::workflow::WorkflowPackage = serde_json::from_value(serde_json::json!({
                        "schema_version":"workflow_package.v1", "id":format!("com.himind.mission.{}",mission.mission_id),
                        "version":"1.0.0", "name":"fixture", "description":"fixture", "min_agent_version":"0.3.90",
                        "supported_runtimes":[provider], "roles":{}, "steps":[step], "artifacts":[], "ui":{"mode":"standard"}
                    })).unwrap();
                    let error = super::check_confirmed_candidate(
                        &package,
                        &step,
                        &serde_json::json!({}),
                        store,
                        mission,
                        &prepared,
                        provider,
                        Some("acp:fixture:model"),
                        "default",
                        None,
                    )
                    .err()
                    .expect("native permission support must not bypass the confirmed workspace");
                    assert_eq!(
                        error.to_string(),
                        "scheduled Codex workspace differs from the confirmed candidate"
                    );
                }
                assert_eq!(
                    serde_json::to_value(store.get(&mission.mission_id).unwrap()).unwrap(),
                    before
                );
                assert!(!fixture.join("calls.txt").exists());
            },
        );
    }

    #[test]
    fn legacy_mode_does_not_opt_into_native_tools_from_a_permission_flag() {
        for permission in ["", "workspace_write", "full_access"] {
            assert_eq!(
                native_access("", permission, permission, false, false).unwrap(),
                None
            );
        }
        for mode in ["native", "native_tools ", "sparse", "unknown"] {
            assert!(native_access(mode, "full_access", "full_access", false, false).is_err());
        }
    }

    #[test]
    fn native_full_access_cannot_be_silently_downgraded_or_inferred() {
        assert_eq!(
            native_access("native_tools", "full_access", "full_access", false, false).unwrap(),
            Some(WorkflowAccess::Full)
        );
        for runtime in ["", "workspace_write", "read_only", "danger-full-access"] {
            assert!(native_access("native_tools", "full_access", runtime, false, false).is_err());
        }
        for mission in ["", "workspace_write"] {
            assert!(native_access("native_tools", mission, "full_access", false, false).is_err());
        }
    }

    #[test]
    fn native_workspace_development_preserves_the_confirmed_permission() {
        for mission in ["", "workspace_write"] {
            for runtime in ["", "workspace_write"] {
                assert_eq!(
                    native_access("native_tools", mission, runtime, false, false).unwrap(),
                    Some(WorkflowAccess::Write)
                );
            }
        }
        for mode in ["files_only", "read_only", "danger-full-access", "unknown"] {
            assert!(native_access("native_tools", mode, "", false, false).is_err());
        }
    }

    #[test]
    fn native_verification_always_uses_real_read_only_tools_after_full_implementation() {
        for mission in ["", "workspace_write", "full_access"] {
            for runtime in ["", "workspace_write"] {
                assert_eq!(
                    native_access("native_tools", mission, runtime, true, false).unwrap(),
                    Some(WorkflowAccess::Read)
                );
            }
            assert!(native_access("native_tools", mission, "full_access", true, true).is_err());
        }
    }

    #[test]
    fn native_read_only_task_does_not_acquire_full_access_from_its_mission() {
        assert_eq!(
            native_access("native_tools", "full_access", "full_access", false, true).unwrap(),
            Some(WorkflowAccess::Read)
        );
        assert_eq!(
            native_access("native_tools", "workspace_write", "", false, true).unwrap(),
            Some(WorkflowAccess::Read)
        );
    }
}
