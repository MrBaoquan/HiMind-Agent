use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::{WorkflowPackage, WorkflowStep};
use crate::agent_core_contracts::{
    InteractionEnvelope, InteractionPrincipal, InteractionSource, InteractionTransport,
    LocalApprovalStatus, LocalRun, LocalRunApproval, LocalRunArtifact, LocalRunExecutionPlan,
    LocalRunParentKind, LocalRunStatus, LocalRunStep, LocalRunUsage, LocalStepStatus, RunPauseKind,
    RuntimeEvent, RuntimeEventType, INTERACTION_ENVELOPE_SCHEMA_VERSION, LOCAL_RUN_SCHEMA_VERSION,
    RUNTIME_EVENT_SCHEMA_VERSION,
};
use crate::store::local_runs::{
    mission_proposals::{MissionProposalAdmission, MissionProposalBinding},
    new_run_lease_owner, LocalRunLedger,
};

mod review_invocation;
pub(crate) use review_invocation::ReviewInvocation;

pub(crate) trait WorkflowStepExecutor {
    fn bound_step_approval(&self, _step: &WorkflowStep) -> Result<Option<String>, Box<dyn Error>> {
        Ok(None)
    }

    /// Freeze the concrete execution target before requesting human approval.
    fn approval_target(
        &self,
        _package: &WorkflowPackage,
        _step: &WorkflowStep,
        _input: &Value,
    ) -> Result<Value, Box<dyn Error>> {
        Ok(Value::Null)
    }
    fn execute(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>>;

    /// Only a host executor with verified private transport authority opts in.
    /// Workflow input or a package field cannot select this delivery path.
    fn uses_private_mission_delivery(&self) -> bool {
        false
    }

    /// A direct step can use the runner's live attempt fence. Delegation,
    /// loops and ordinary executors keep their existing entry points.
    fn execute_attempt(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
        _attempt: &WorkflowStepAttempt<'_>,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        self.execute(package, step, input)
    }

    /// 能否被多个线程同时调用。
    ///
    /// 委派分支要真并发就必须让执行器跨线程使用。默认返回 `None`——既有执行器
    /// （含测试里的 `RefCell` 实现）不受影响，委派退回顺序执行；只有声明了自己
    /// 可以共享的实现才会真正并行。
    fn as_shared(&self) -> Option<&dyn SharedStepExecutor> {
        None
    }
}

/// 可在线程间共享的执行器。
///
/// 用独立 trait 而不是给 `WorkflowStepExecutor` 加 `Send + Sync` 约束：
/// 那会让所有既有实现（尤其是测试里带 `RefCell` 的）一起编译失败，
/// 而它们本来就不需要并发。
pub(crate) trait SharedStepExecutor: WorkflowStepExecutor + Send + Sync {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct WorkflowArtifactOutput {
    #[serde(default)]
    pub artifact_id: String,
    pub artifact_type: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct WorkflowStepExecution {
    #[serde(default)]
    pub output: Value,
    #[serde(default)]
    pub artifacts: Vec<WorkflowArtifactOutput>,
    #[serde(default)]
    pub usage: Option<LocalRunUsage>,
}

impl WorkflowStepExecution {
    pub(crate) fn output(output: Value) -> Self {
        Self {
            output,
            artifacts: Vec::new(),
            usage: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct WorkflowRunOutcome {
    pub run: LocalRun,
    pub blocked_step_id: String,
    pub completed_steps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct WorkflowArtifactVerification {
    pub artifact_id: String,
    pub artifact_type: String,
    pub uri: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub schema_validation: String,
    pub candidate_bound: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct WorkflowRunVerification {
    pub workflow_id: String,
    pub run_id: String,
    pub package_digest: String,
    pub signature_key_id: String,
    pub signature_algorithm: String,
    pub candidate_id: String,
    pub commit_sha: String,
    pub tree_digest: String,
    pub artifacts: Vec<WorkflowArtifactVerification>,
}

/// 一条委派分支的执行结果。
struct DelegateBranchResult {
    status: LocalRunStatus,
    /// 失败描述；成功时为空串。
    failure: String,
    /// 汇总进父步骤输出的分支记录。
    json: Value,
    artifacts: Vec<LocalRunArtifact>,
}

impl DelegateBranchResult {
    fn failed(branch: &super::WorkflowDelegateBranch, failure: String) -> Self {
        Self {
            status: LocalRunStatus::Failed,
            failure,
            json: serde_json::json!({
                "branch_id": branch.id,
                "role_id": branch.role_id,
                "run_id": String::new(),
                "status": LocalRunStatus::Failed,
                "output": Value::Null,
            }),
            artifacts: Vec::new(),
        }
    }
}

enum WorkflowStepOutcome {
    Execution(WorkflowStepExecution),
    LoopFeedback { iteration: u32, latest: Value },
}

pub(crate) struct WorkflowRunner {
    ledger: LocalRunLedger,
}

fn require_runner_owned_source(run: &LocalRun) -> Result<(), Box<dyn Error>> {
    // Reading a channel-owned run does not transfer its lifecycle to Workflow.
    // Keep every previously supported source's behavior unchanged.
    if run.source == InteractionSource::Channel {
        return Err("WORKFLOW_CHANNEL_RUN_NOT_OWNED".into());
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct WorkflowRunLeaseBusy(String);

impl std::fmt::Display for WorkflowRunLeaseBusy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "workflow run is leased by another worker: {}",
            self.0
        )
    }
}

impl Error for WorkflowRunLeaseBusy {}

struct RunLeaseGuard {
    ledger: LocalRunLedger,
    run_id: String,
    owner: String,
    stop_tx: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

/// Borrowed from the exact guard that started this step. Workflow JSON
/// describes the attempt but cannot construct this context or expose its owner.
pub(crate) struct WorkflowStepAttempt<'a> {
    lease: &'a RunLeaseGuard,
    step_id: &'a str,
    attempt: u32,
    private_delivery: bool,
}

/// Internal copy of the original Runner reservation for a connection thread.
/// Every observation rechecks the live owner/state atomically in the ledger.
pub(crate) struct WorkflowExecutorContext {
    ledger: LocalRunLedger,
    run_id: String,
    step_id: String,
    attempt: u32,
    owner: String,
    plan: crate::agent_core_contracts::LocalRunExecutionPlan,
}

impl WorkflowExecutorContext {
    pub(crate) fn observe(
        &self,
        binding: &crate::store::local_runs::session_executor::SessionExecutorBinding,
        initialized: bool,
    ) -> Result<crate::store::local_runs::session_executor::SessionExecutorBinding, String> {
        self.ledger
            .observe_workflow_executor(
                &self.run_id,
                &self.step_id,
                self.attempt,
                &self.owner,
                binding,
                initialized,
                &self.plan,
            )
            .map_err(|error| error.to_string())
    }
}

/// An observed host attempt, not a send/apply permit. Construction always reads
/// the original reservation first; a restored reservation can only be read.
pub(crate) struct PrivateMissionAttempt<'a, 'run> {
    owner: &'a WorkflowStepAttempt<'run>,
    ledger: &'a LocalRunLedger,
    package: &'a WorkflowPackage,
    step: &'a WorkflowStep,
    input: &'a Value,
    resources: &'a crate::mission::CheckRuntimeResources,
    mission_id: String,
    task_id: String,
    run: LocalRun,
    readback: Option<crate::store::local_runs::mission_proposals::MissionProposalReadback>,
}

impl PrivateMissionAttempt<'_, '_> {
    pub(crate) fn identity(&self) -> (&str, &str, u32) {
        (&self.run.run_id, &self.step.id, self.owner.attempt)
    }

    pub(crate) fn run(&self) -> &LocalRun {
        &self.run
    }

    pub(crate) fn ledger(&self) -> &LocalRunLedger {
        self.ledger
    }

    pub(crate) fn package(&self) -> &WorkflowPackage {
        self.package
    }

    pub(crate) fn step(&self) -> &WorkflowStep {
        self.step
    }

    pub(crate) fn input(&self) -> &Value {
        self.input
    }

    pub(crate) fn resources(&self) -> &crate::mission::CheckRuntimeResources {
        self.resources
    }

    pub(crate) fn mission_task(&self) -> (&str, &str) {
        (&self.mission_id, &self.task_id)
    }

    pub(crate) fn model(&self) -> Result<&str, Box<dyn Error>> {
        let runtime = self
            .step
            .runtime
            .as_ref()
            .ok_or("WORKFLOW_PRIVATE_RUNTIME_MISSING")?;
        let role = self.package.roles.get(&self.step.role_id);
        private_codex_model(role.map(|r| r.model.as_str()), &runtime.model)
    }

    pub(crate) fn readback(
        &self,
    ) -> Option<&crate::store::local_runs::mission_proposals::MissionProposalReadback> {
        self.readback.as_ref()
    }

    pub(crate) fn require_first(&self) -> Result<(), Box<dyn Error>> {
        if self.readback.is_some() {
            return Err("WORKFLOW_PRIVATE_ATTEMPT_READBACK_ONLY".into());
        }
        self.owner
            .require_active(self.ledger, self.package, self.step, self.input)?;
        // Do not cache absence while a slow native probe runs.
        if self
            .ledger
            .mission_proposal_readback(&self.run.run_id, &self.step.id, self.owner.attempt)?
            .is_some()
        {
            return Err("WORKFLOW_PRIVATE_ATTEMPT_READBACK_ONLY".into());
        }
        Ok(())
    }

    /// A restored context cannot obtain a send permit, even while its observer
    /// temporarily owns the run lease. The original owner remains private.
    pub(crate) fn reserve(
        &self,
        binding: &MissionProposalBinding,
    ) -> Result<MissionProposalAdmission<'_>, Box<dyn Error>> {
        self.require_first()?;
        self.owner.reserve_private_mission_proposal(binding)
    }

    pub(crate) fn directory(
        &self,
    ) -> Result<crate::mission::NativeAttemptDirectory, Box<dyn Error>> {
        if self.readback.is_none() {
            self.require_first()?;
        }
        self.resources.native_attempt_directory(
            &self.run.run_id,
            &self.step.id,
            self.owner.attempt,
            self.readback.is_some(),
        )
    }
}

fn private_codex_model<'a>(
    role: Option<&'a str>,
    runtime: &'a str,
) -> Result<&'a str, Box<dyn Error>> {
    role.map(str::trim)
        .filter(|model| !model.is_empty())
        .unwrap_or(runtime.trim())
        .strip_prefix("cli:codex:")
        .filter(|model| !model.is_empty())
        .ok_or_else(|| "WORKFLOW_PRIVATE_MODEL_REQUIRED".into())
}

/// VERIFY shares the private receipt lifecycle, but never the implementation
/// write grant. Mission identity and reviewer authority are checked again by
/// the typed adapter before any native operation or completion commit.
fn private_readonly_review_shape(package: &WorkflowPackage, step: &WorkflowStep) -> bool {
    package
        .id
        .strip_prefix("com.himind.mission.verify.")
        .is_some_and(|id| !id.is_empty())
        && package.steps.len() == 1
        && step.id == "VERIFY"
        && step.kind == "runtime"
        && step.capability_id.trim().is_empty()
        && step.role_id == "verifier"
        && step.risk_level == "read_only"
        && !step.approval_required
        && step.delegate.is_none()
        && step.loop_config.is_none()
        && step.runtime.as_ref().is_some_and(|runtime| {
            runtime.provider == "personal.codex"
                && runtime.allow_network != Some(true)
                && runtime.input_artifacts.is_empty()
        })
        && package
            .roles
            .get("verifier")
            .is_some_and(|role| role.runtime_provider == "personal.codex")
}

impl<'run> WorkflowStepAttempt<'run> {
    pub(crate) fn observe_private_mission_attempt<'a>(
        &'a self,
        ledger: &'a LocalRunLedger,
        package: &'a WorkflowPackage,
        step: &'a WorkflowStep,
        input: &'a Value,
        resources: &'a crate::mission::CheckRuntimeResources,
    ) -> Result<PrivateMissionAttempt<'a, 'run>, Box<dyn Error>> {
        if !self.private_delivery
            || ledger.path() != self.lease.ledger.path()
            || step.id != self.step_id
        {
            return Err("WORKFLOW_PRIVATE_MISSION_ATTEMPT_MISMATCH".into());
        }
        // Recovery cannot depend on require_active (a waiting/canceled attempt
        // may still need history). This read performs corruption/orphan checks.
        let readback =
            ledger.mission_proposal_readback(&self.lease.run_id, self.step_id, self.attempt)?;
        let run = ledger
            .get_run(&self.lease.run_id)?
            .ok_or("WORKFLOW_PRIVATE_RUN_MISSING")?;
        let interaction = ledger
            .get_interaction(&run.interaction_id)?
            .ok_or("WORKFLOW_PRIVATE_INPUT_MISSING")?;
        let persisted = &interaction.business_context;
        let mission = persisted
            .pointer("/input/mission_id")
            .and_then(Value::as_str)
            .ok_or("WORKFLOW_PRIVATE_MISSION_MISSING")?;
        let task = persisted
            .pointer("/input/task_id")
            .and_then(Value::as_str)
            .ok_or("WORKFLOW_PRIVATE_TASK_MISSING")?;
        if persisted.pointer("/workflow/id").and_then(Value::as_str) != Some(package.id.as_str())
            || input.get("mission_id").and_then(Value::as_str) != Some(mission)
            || input.get("task_id").and_then(Value::as_str) != Some(task)
            || input
                .pointer("/workflow_context/run/run_id")
                .and_then(Value::as_str)
                != Some(run.run_id.as_str())
            || input
                .pointer("/workflow_context/runtime_attempt")
                .and_then(Value::as_u64)
                != Some(u64::from(self.attempt))
            || run
                .execution_plan
                .as_ref()
                .is_none_or(|plan| plan.workflow_id != package.id)
        {
            return Err("WORKFLOW_PRIVATE_MISSION_INPUT_MISMATCH".into());
        }
        resources.require_identity(std::path::Path::new(&run.workspace_ref), mission, task)?;
        let context = PrivateMissionAttempt {
            owner: self,
            ledger,
            package,
            step,
            input,
            resources,
            mission_id: mission.into(),
            task_id: task.into(),
            run,
            readback,
        };
        if context.readback.is_none() {
            context.require_first()?;
        }
        Ok(context)
    }

    // The production adapter is wired separately after proving native profile
    // and candidate authority. No caller receives the underlying lease owner.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn reserve_private_mission_proposal(
        &self,
        binding: &MissionProposalBinding,
    ) -> Result<MissionProposalAdmission<'_>, Box<dyn Error>> {
        if !self.private_delivery
            || binding.run_id != self.lease.run_id
            || binding.step_id != self.step_id
            || binding.attempt != self.attempt
        {
            return Err("WORKFLOW_PRIVATE_MISSION_ATTEMPT_MISMATCH".into());
        }
        self.lease
            .ledger
            .reserve_mission_proposal(binding, &self.lease.owner)
    }

    pub(crate) fn require_active(
        &self,
        ledger: &LocalRunLedger,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
    ) -> Result<LocalRun, Box<dyn Error>> {
        if self.lease.ledger.path() != ledger.path()
            || self.step_id != step.id
            || input
                .pointer("/workflow_context/run/run_id")
                .and_then(Value::as_str)
                != Some(self.lease.run_id.as_str())
            || input
                .pointer("/workflow_context/runtime_attempt")
                .and_then(Value::as_u64)
                != Some(u64::from(self.attempt))
        {
            return Err("WORKFLOW_ACTIVE_ATTEMPT_IDENTITY_MISMATCH".into());
        }
        let run = ledger
            .get_run_under_live_lease(&self.lease.run_id, &self.lease.owner)?
            .ok_or("WORKFLOW_ACTIVE_ATTEMPT_LEASE_REQUIRED")?;
        if run.run_id != self.lease.run_id
            || run.status != LocalRunStatus::Running
            || run.pause_kind != RunPauseKind::None
            || run.current_step_id != self.step_id
            || !run.execution_plan.as_ref().is_some_and(|plan| {
                plan.workflow_id == package.id
                    && plan.active_step_ids.iter().any(|id| id == self.step_id)
            })
            || !run.steps.iter().any(|row| {
                row.step_id == self.step_id
                    && row.status == LocalStepStatus::Running
                    && row.attempt == self.attempt
            })
        {
            return Err("WORKFLOW_ACTIVE_ATTEMPT_STATE_CHANGED".into());
        }
        Ok(run)
    }

    pub(super) fn original_ledger(&self) -> &LocalRunLedger {
        &self.lease.ledger
    }

    pub(crate) fn executor_context(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
    ) -> Result<WorkflowExecutorContext, Box<dyn Error>> {
        let ledger = self.original_ledger();
        let run = self.require_active(ledger, package, step, input)?;
        Ok(WorkflowExecutorContext {
            ledger: ledger.clone(),
            run_id: self.lease.run_id.clone(),
            step_id: self.step_id.into(),
            attempt: self.attempt,
            owner: self.lease.owner.clone(),
            plan: run
                .execution_plan
                .ok_or("WORKFLOW_ACTIVE_ATTEMPT_STATE_CHANGED")?,
        })
    }
}

impl RunLeaseGuard {
    fn acquire(ledger: LocalRunLedger, run_id: &str) -> Result<Self, Box<dyn Error>> {
        let owner = new_run_lease_owner();
        if !ledger.acquire_run_lease(
            run_id,
            &owner,
            crate::store::local_runs::RUN_LEASE_TTL_SECONDS,
        )? {
            return Err(WorkflowRunLeaseBusy(run_id.to_owned()).into());
        }
        let (stop_tx, stop_rx) = mpsc::channel();
        let thread_ledger = ledger.clone();
        let thread_run_id = run_id.to_string();
        let thread_owner = owner.clone();
        let thread = thread::spawn(move || {
            let mut last_error = String::new();
            loop {
                match stop_rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let renewal = thread_ledger.renew_run_lease(
                            &thread_run_id,
                            &thread_owner,
                            crate::store::local_runs::RUN_LEASE_TTL_SECONDS,
                        );
                        let error = match renewal {
                            Ok(true) => String::new(),
                            Ok(false) => "lease row is no longer owned".to_string(),
                            Err(error) => error.to_string(),
                        };
                        if !error.is_empty() && error != last_error {
                            crate::app::crash::record_event(
                                "warn",
                                &format!(
                                    "workflow lease renewal failed for {thread_run_id}: {error}"
                                ),
                            );
                            eprintln!("workflow lease renewal failed for {thread_run_id}: {error}");
                            last_error = error;
                        } else if error.is_empty() {
                            last_error.clear();
                        }
                    }
                }
            }
        });
        Ok(Self {
            ledger,
            run_id: run_id.to_string(),
            owner,
            stop_tx,
            thread: Some(thread),
        })
    }
}

impl Drop for RunLeaseGuard {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = self.ledger.release_run_lease(&self.run_id, &self.owner);
    }
}

fn require_private_observation_run(
    lease: &RunLeaseGuard,
    package: &WorkflowPackage,
    step: &WorkflowStep,
    attempt: u32,
    expected_plan: &LocalRunExecutionPlan,
    workspace: &str,
) -> Result<LocalRun, Box<dyn Error>> {
    let run = lease
        .ledger
        .get_run_under_live_lease(&lease.run_id, &lease.owner)?
        .ok_or("WORKFLOW_PRIVATE_OBSERVATION_LEASE_REQUIRED")?;
    let waiting_readback = run.status == LocalRunStatus::Waiting
        && run.pause_kind == RunPauseKind::External
        && run.awaits_delivery_reconciliation();
    if !run.is_mission_workflow()
        || run.source != InteractionSource::Workflow
        || run.transport != InteractionTransport::Local
        || run.runtime_provider != "personal.codex"
        || run.workspace_ref != workspace
        || (package.id.starts_with("com.himind.mission.verify.")
            && !private_readonly_review_shape(package, step))
        || package.steps.len() != 1
        || run.steps.len() != 1
        || step.delegate.is_some()
        || step.loop_config.is_some()
        || (step.capability_id.trim().is_empty() && step.approval_required)
        || !step
            .runtime
            .as_ref()
            .is_some_and(|runtime| runtime.provider == "personal.codex")
        || run.current_step_id != step.id
        || !((run.status == LocalRunStatus::Running && run.pause_kind == RunPauseKind::None)
            || waiting_readback)
        || run.execution_plan.as_ref() != Some(expected_plan)
        || expected_plan.workflow_id != package.id
        || expected_plan.active_step_ids != [step.id.clone()]
        || !run.steps.iter().any(|state| {
            state.step_id == step.id
                && state.attempt == attempt
                && state.runtime_provider == run.runtime_provider
                && state.status
                    == if waiting_readback {
                        LocalStepStatus::Waiting
                    } else {
                        LocalStepStatus::Running
                    }
        })
    {
        return Err("WORKFLOW_PRIVATE_OBSERVATION_STATE_CHANGED".into());
    }
    Ok(run)
}

impl WorkflowRunner {
    /// Observe only an existing, exact private attempt. This entry point never
    /// invokes an executor, advances the attempt, or grants a replacement send.
    /// T is independent of the borrowed context, so only owned readback results
    /// can escape. Drop the observation lease before the caller can finalize.
    pub(crate) fn observe_reserved_private_mission_attempt<T>(
        &self,
        package: &WorkflowPackage,
        run_id: &str,
        step_id: &str,
        attempt: u32,
        workflow_input: &Value,
        resources: &crate::mission::CheckRuntimeResources,
        observe: impl for<'a, 'run> FnOnce(
            &PrivateMissionAttempt<'a, 'run>,
        ) -> Result<T, Box<dyn Error>>,
    ) -> Result<T, Box<dyn Error>> {
        if run_id.trim().is_empty() || step_id.trim().is_empty() || attempt == 0 {
            return Err("WORKFLOW_PRIVATE_OBSERVATION_IDENTITY_REQUIRED".into());
        }
        let lease = RunLeaseGuard::acquire(self.ledger.clone(), run_id)?;
        let run = self
            .ledger
            .get_run_under_live_lease(run_id, &lease.owner)?
            .ok_or("WORKFLOW_PRIVATE_OBSERVATION_LEASE_REQUIRED")?;
        let interaction = self
            .ledger
            .get_interaction(&run.interaction_id)?
            .ok_or("WORKFLOW_PRIVATE_INPUT_MISSING")?;
        let stored_input = interaction
            .business_context
            .get("input")
            .ok_or("WORKFLOW_PRIVATE_INPUT_MISSING")?;
        let patched = super::apply_execution_overrides(package, stored_input)?;
        let package = &patched;
        package.validate().map_err(std::io::Error::other)?;
        let workflow_input = super::with_launch_defaults(package, workflow_input);
        let expected_plan = Self::build_execution_plan(package, stored_input)?;
        if &workflow_input != stored_input
            || interaction
                .business_context
                .pointer("/workflow/id")
                .and_then(Value::as_str)
                != Some(package.id.as_str())
            || interaction
                .business_context
                .pointer("/workflow/version")
                .and_then(Value::as_str)
                != Some(package.version.as_str())
            || run.execution_plan.as_ref() != Some(&expected_plan)
        {
            return Err("WORKFLOW_PRIVATE_MISSION_INPUT_MISMATCH".into());
        }
        let step = package
            .steps
            .iter()
            .find(|step| step.id == step_id)
            .ok_or("WORKFLOW_PRIVATE_OBSERVATION_STEP_MISSING")?;
        require_private_observation_run(
            &lease,
            package,
            step,
            attempt,
            &expected_plan,
            &run.workspace_ref,
        )?;
        // Check durable reservation before constructing even the borrowed
        // context. Absence is a hold, never a first-attempt admission.
        if self
            .ledger
            .mission_proposal_readback(run_id, step_id, attempt)?
            .is_none()
        {
            return Err("WORKFLOW_PRIVATE_OBSERVATION_RESERVATION_REQUIRED".into());
        }
        let workflow_context =
            workflow_context_value(package, &run, &workflow_input, &self.ledger, None)?;
        let mut step_input =
            execution_input_from_context(package, &run, &workflow_input, &workflow_context, step)?;
        step_input["workflow_context"]["runtime_attempt"] = serde_json::json!(attempt);
        let execution_attempt = WorkflowStepAttempt {
            lease: &lease,
            step_id,
            attempt,
            private_delivery: true,
        };
        let context = execution_attempt.observe_private_mission_attempt(
            &self.ledger,
            package,
            step,
            &step_input,
            resources,
        )?;
        let readback = context
            .readback()
            .ok_or("WORKFLOW_PRIVATE_OBSERVATION_RESERVATION_REQUIRED")?;
        let binding = &readback.binding;
        if binding.run_id != run.run_id
            || binding.step_id != step.id
            || binding.attempt != attempt
            || binding.mission_id != context.mission_task().0
            || binding.workspace_ref != run.workspace_ref
            || binding.provider != run.runtime_provider
            || binding.model != context.model()?
            || binding.expected_workflow_id() != package.id
            || binding.is_readonly_review() != private_readonly_review_shape(package, step)
            || run
                .execution_plan
                .as_ref()
                .is_none_or(|plan| plan.plan_digest != binding.workflow_plan_digest)
        {
            return Err("WORKFLOW_PRIVATE_OBSERVATION_RESERVATION_MISMATCH".into());
        }
        require_private_observation_run(
            &lease,
            package,
            step,
            attempt,
            &expected_plan,
            &run.workspace_ref,
        )?;
        let observation = observe(&context)?;
        // A pause/cancel or replacement fence during native history lookup
        // cannot be projected as an eligible completion by this observer.
        require_private_observation_run(
            &lease,
            package,
            step,
            attempt,
            &expected_plan,
            &run.workspace_ref,
        )?;
        Ok(observation)
    }

    /// Project only a strictly attested unsuccessful original native turn.
    /// This acquires no sending or file application authority.
    #[cfg(windows)]
    pub(crate) fn finalize_private_mission_native_terminal(
        &self,
        terminal: &mut crate::runtime::codex_candidate::VerifiedNativeTerminal,
        verify_mission_claim: impl FnOnce(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.ledger
            .finalize_native_terminal(terminal, verify_mission_claim)
    }

    pub(crate) fn open_default() -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            ledger: LocalRunLedger::open_default()?,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_ledger(ledger: LocalRunLedger) -> Self {
        Self { ledger }
    }

    pub(crate) fn start(
        &self,
        agent_id: &str,
        package: &WorkflowPackage,
        request_id: &str,
        input: &Value,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.start_with_parent(agent_id, package, request_id, input, "")
    }

    pub(crate) fn start_in_workspace(
        &self,
        agent_id: &str,
        package: &WorkflowPackage,
        request_id: &str,
        input: &Value,
        trusted_workspace: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.start_with_parent_kind(
            agent_id,
            package,
            request_id,
            input,
            "",
            LocalRunParentKind::Retry,
            trusted_workspace,
            None,
        )
    }

    pub(crate) fn start_recorded(
        &self,
        agent_id: &str,
        package: &WorkflowPackage,
        request_id: &str,
        input: &Value,
        trusted_workspace: &str,
        fingerprint: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.start_with_parent_kind(
            agent_id,
            package,
            request_id,
            input,
            "",
            LocalRunParentKind::Retry,
            trusted_workspace,
            Some(fingerprint),
        )
    }

    /// 起一个从属运行。默认按「重做」记账：loop 迭代是现有唯一的子运行来源，
    /// 角色委派必须显式用 `start_delegated` 声明，否则会被算进返工率。
    pub(crate) fn start_with_parent(
        &self,
        agent_id: &str,
        package: &WorkflowPackage,
        request_id: &str,
        input: &Value,
        parent_run_id: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.start_with_parent_kind(
            agent_id,
            package,
            request_id,
            input,
            parent_run_id,
            LocalRunParentKind::Retry,
            "",
            None,
        )
    }

    /// 起一个委派给另一个角色的子运行：`parent_kind = delegate`，统计上算分工。
    pub(crate) fn start_delegated(
        &self,
        agent_id: &str,
        package: &WorkflowPackage,
        request_id: &str,
        input: &Value,
        parent_run_id: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.start_with_parent_kind(
            agent_id,
            package,
            request_id,
            input,
            parent_run_id,
            LocalRunParentKind::Delegate,
            "",
            None,
        )
    }

    fn start_with_parent_kind(
        &self,
        agent_id: &str,
        package: &WorkflowPackage,
        request_id: &str,
        input: &Value,
        parent_run_id: &str,
        parent_kind: LocalRunParentKind,
        trusted_workspace: &str,
        launch_fingerprint: Option<&str>,
    ) -> Result<LocalRun, Box<dyn Error>> {
        // 运行期覆盖先落到包上：它只影响本次运行，且只允许收紧风险边界。
        // 必须在 build_execution_plan 之前应用，否则计划会按未覆盖的图算出来。
        let patched = super::apply_execution_overrides(package, input)?;
        let package = &patched;
        package.validate().map_err(std::io::Error::other)?;
        // 无论从界面、定时计划还是命令行走进来，都先补齐启动表单声明的默认值，
        // 运行计划、上下文和步骤输入看到的是同一份输入。
        let merged_input = super::with_launch_defaults(package, input);
        let input = &merged_input;
        let mut now = timestamp();
        let execution_plan = Self::build_execution_plan(package, input)?;
        let completion_mode = execution_plan.completion_mode();
        let active_step_ids = execution_plan
            .active_step_ids
            .iter()
            .cloned()
            .collect::<HashSet<_>>();
        let package_digest = if package.source_root.is_dir() {
            super::store::package_digest(&package.source_root)?
        } else {
            String::new()
        };
        let signature_identity = if package.source_root.is_dir() {
            super::store::package_signature_identity(&package.source_root)?
        } else {
            None
        };
        let mut workflow_context = serde_json::json!({
            "id": package.id,
            "version": package.version,
            "package_digest": package_digest,
        });
        if let Some((key_id, algorithm)) = signature_identity {
            if let Some(object) = workflow_context.as_object_mut() {
                object.insert("signature_key_id".to_string(), Value::String(key_id));
                object.insert("signature_algorithm".to_string(), Value::String(algorithm));
            }
        }
        let interaction_id = format!("workflow_int_{request_id}");
        if self
            .ledger
            .channel_workflow_run(&format!("workflow_run_{request_id}"))?
            .is_some()
        {
            if let Some(previous) = self.ledger.get_interaction(&interaction_id)? {
                now = previous.created_at;
            }
        }
        let interaction = InteractionEnvelope {
            schema_version: INTERACTION_ENVELOPE_SCHEMA_VERSION.to_string(),
            interaction_id,
            correlation_id: request_id.to_string(),
            idempotency_key: format!("workflow:{}:{request_id}", package.id),
            source: InteractionSource::Workflow,
            transport: InteractionTransport::Local,
            principal: InteractionPrincipal {
                local_principal_id: "local-user".to_string(),
                delegated_user_id: String::new(),
                ai_client_id: String::new(),
            },
            agent_id: agent_id.to_string(),
            device_id: String::new(),
            workspace_ref: trusted_workspace.to_string(),
            business_context: serde_json::json!({
                "workflow": workflow_context,
                "input": input,
            }),
            reply_target: Value::Object(serde_json::Map::new()),
            attachments: Vec::new(),
            policy_context: match launch_fingerprint {
                Some(fingerprint) => serde_json::json!({
                    "workflow_launch_fingerprint": fingerprint,
                }),
                None => Value::Object(serde_json::Map::new()),
            },
            runtime_hint: package
                .supported_runtimes
                .first()
                .cloned()
                .unwrap_or_else(|| "himind.builtin".to_string()),
            created_at: now.clone(),
        };
        let mut run = LocalRun {
            schema_version: LOCAL_RUN_SCHEMA_VERSION.to_string(),
            run_id: format!("workflow_run_{request_id}"),
            interaction_id: interaction.interaction_id.clone(),
            parent_run_id: parent_run_id.to_string(),
            // 顶层运行没有父子语义：写 unspecified，避免空父运行却被标成「返工」。
            parent_kind: if parent_run_id.trim().is_empty() {
                LocalRunParentKind::Unspecified
            } else {
                parent_kind
            },
            source: InteractionSource::Workflow,
            transport: InteractionTransport::Local,
            status: LocalRunStatus::Queued,
            runtime_provider: interaction.runtime_hint.clone(),
            workspace_ref: input
                .get("workspace_root")
                .or_else(|| input.get("project_root"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            current_step_id: String::new(),
            pause_kind: crate::agent_core_contracts::RunPauseKind::None,
            completion_mode,
            execution_plan: Some(execution_plan),
            steps: package
                .steps
                .iter()
                .map(|step| LocalRunStep {
                    step_id: step.id.clone(),
                    title: step.title.clone(),
                    status: if active_step_ids.contains(&step.id) {
                        LocalStepStatus::Pending
                    } else {
                        LocalStepStatus::Skipped
                    },
                    capability_id: if step.capability_id.trim().is_empty() {
                        step.id.clone()
                    } else {
                        step.capability_id.clone()
                    },
                    runtime_provider: interaction.runtime_hint.clone(),
                    model: String::new(),
                    role_id: step.role_id.trim().to_string(),
                    attempt: 0,
                    started_at: String::new(),
                    finished_at: String::new(),
                    error: String::new(),
                })
                .collect(),
            approvals: package
                .steps
                .iter()
                .filter(|step| step.approval_required && active_step_ids.contains(&step.id))
                .map(|step| LocalRunApproval {
                    approval_id: format!(
                        "workflow_approval_{}_{}",
                        run_suffix(request_id),
                        step.id
                    ),
                    capability_id: if step.capability_id.trim().is_empty() {
                        step.id.clone()
                    } else {
                        step.capability_id.clone()
                    },
                    risk_level: step.risk_level.clone(),
                    status: LocalApprovalStatus::Pending,
                    owner: "local".to_string(),
                    expires_at: String::new(),
                })
                .collect(),
            artifacts: Vec::new(),
            usage: None,
            error: String::new(),
            created_at: now.clone(),
            updated_at: now,
        };
        run.validate().map_err(std::io::Error::other)?;
        if let Some(fingerprint) = launch_fingerprint {
            let (run, created) =
                self.ledger
                    .record_workflow_launch(&interaction, &run, fingerprint)?;
            if created {
                crate::agent_core_service::AgentCoreRunRecorder::with_ledger(self.ledger.clone())
                    .project(&run)?;
            }
            return Ok(run);
        }
        self.ledger.record_interaction(&interaction)?;
        self.persist_run(&mut run)?;
        Ok(run)
    }

    pub(crate) fn build_execution_plan(
        package: &WorkflowPackage,
        input: &Value,
    ) -> Result<LocalRunExecutionPlan, Box<dyn Error>> {
        let execution = input
            .get("execution")
            .or_else(|| input.pointer("/workflow_context/execution"));
        let requested_entrypoint = execution
            .and_then(|value| value.get("entrypoint"))
            .or_else(|| input.get("entrypoint"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let requested_exitpoint = execution
            .and_then(|value| value.get("exitpoint"))
            .or_else(|| input.get("exitpoint"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let seed_artifacts = execution
            .and_then(|value| value.get("seed_artifacts"))
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let mut unique_seed_artifacts = HashSet::new();
        for artifact_id in &seed_artifacts {
            if !unique_seed_artifacts.insert(artifact_id.as_str()) {
                return Err(format!("workflow seed artifact is duplicated: {artifact_id}").into());
            }
            if !package
                .artifacts
                .iter()
                .any(|artifact| artifact.id == *artifact_id)
            {
                return Err(format!(
                    "workflow seed artifact is not declared by the package: {artifact_id}"
                )
                .into());
            }
        }

        if package.execution_policy == "strict" {
            if !requested_entrypoint.is_empty() || !requested_exitpoint.is_empty() {
                return Err(
                    "strict workflow does not allow selecting entrypoint or exitpoint".into(),
                );
            }
            let entry_step_id = package
                .steps
                .first()
                .map(|step| step.id.clone())
                .ok_or("workflow has no entry step")?;
            let exit_step_id = package
                .steps
                .last()
                .map(|step| step.id.clone())
                .ok_or("workflow has no exit step")?;
            let active_step_ids = package
                .steps
                .iter()
                .map(|step| step.id.clone())
                .collect::<Vec<_>>();
            return Ok(plan_with_digest(LocalRunExecutionPlan {
                workflow_id: package.id.clone(),
                execution_policy: package.execution_policy.clone(),
                entrypoint: "full".to_string(),
                exitpoint: "full".to_string(),
                entry_step_id,
                exit_step_id,
                active_step_ids,
                seed_artifacts,
                assumptions: Vec::new(),
                plan_digest: String::new(),
            })?);
        }

        // 调用方没指定就用包声明的默认端点：启动一个工作流不该逼人先选入口出口。
        let requested_entrypoint = if requested_entrypoint.is_empty() {
            package.default_entrypoint.trim()
        } else {
            requested_entrypoint
        };
        let requested_exitpoint = if requested_exitpoint.is_empty() {
            package.default_exitpoint.trim()
        } else {
            requested_exitpoint
        };
        let entry = select_endpoint(&package.entrypoints, requested_entrypoint, "entrypoint")?;
        let exit = select_endpoint(&package.exits, requested_exitpoint, "exit")?;
        for requirement in &entry.requires {
            if !requirement_satisfied(requirement, &seed_artifacts, input) {
                return Err(format!(
                    "workflow entrypoint {} requires seed artifact or verifiable fact: {}",
                    entry.id, requirement
                )
                .into());
            }
        }
        let dependencies = package
            .steps
            .iter()
            .map(|step| (step.id.clone(), step.depends_on.clone()))
            .collect::<HashMap<_, _>>();
        let entry_dependencies = transitive_dependencies(&entry.at_step, &dependencies);
        let exit_dependencies = transitive_dependencies(&exit.at_step, &dependencies);
        let mut active = HashSet::new();
        active.insert(entry.at_step.clone());
        active.insert(exit.at_step.clone());
        for step in &package.steps {
            let dependencies = transitive_dependencies(&step.id, &dependencies);
            if dependencies.contains(&entry.at_step) && exit_dependencies.contains(&step.id) {
                active.insert(step.id.clone());
            }
        }
        if !active.contains(&exit.at_step) {
            return Err(format!(
                "workflow exit {} is not reachable from entrypoint {}",
                exit.id, entry.id
            )
            .into());
        }
        let active_step_ids = package
            .steps
            .iter()
            .filter(|step| active.contains(&step.id))
            .map(|step| step.id.clone())
            .collect::<Vec<_>>();
        let mut assumptions = entry.requires.clone();
        for dependency in entry_dependencies {
            assumptions.push(format!("step:{dependency}:satisfied_by_seed"));
        }
        Ok(plan_with_digest(LocalRunExecutionPlan {
            workflow_id: package.id.clone(),
            execution_policy: package.execution_policy.clone(),
            entrypoint: entry.id.clone(),
            exitpoint: exit.id.clone(),
            entry_step_id: entry.at_step.clone(),
            exit_step_id: exit.at_step.clone(),
            active_step_ids,
            seed_artifacts,
            assumptions,
            plan_digest: String::new(),
        })?)
    }

    pub(crate) fn run_ready(
        &self,
        package: &WorkflowPackage,
        run: LocalRun,
        workflow_input: &Value,
        executor: &dyn WorkflowStepExecutor,
    ) -> Result<WorkflowRunOutcome, Box<dyn Error>> {
        self.run_ready_internal(package, run, workflow_input, executor, true, None, false)
    }

    pub(crate) fn run_initial_launch(
        &self,
        package: &WorkflowPackage,
        run: LocalRun,
        workflow_input: &Value,
        executor: &dyn WorkflowStepExecutor,
    ) -> Result<WorkflowRunOutcome, Box<dyn Error>> {
        self.run_ready_internal(package, run, workflow_input, executor, true, None, true)
    }

    fn run_ready_internal(
        &self,
        package: &WorkflowPackage,
        mut run: LocalRun,
        workflow_input: &Value,
        executor: &dyn WorkflowStepExecutor,
        enforce_required_artifacts: bool,
        loop_context: Option<&Value>,
        initial_launch_only: bool,
    ) -> Result<WorkflowRunOutcome, Box<dyn Error>> {
        // 恢复运行也必须重放同一份覆盖：输入随 interaction 存过，恢复时后端拿不到
        // 原始调用参数，只能以存的 input 为准。否则「我批准过的这次多一层闸门」
        // 会在恢复后消失。
        let patched = super::apply_execution_overrides(package, workflow_input)?;
        let package = &patched;
        package.validate().map_err(std::io::Error::other)?;
        let merged_workflow_input = super::with_launch_defaults(package, workflow_input);
        let workflow_input = &merged_workflow_input;
        let load_run = |run_id: &str| -> Result<LocalRun, Box<dyn Error>> {
            self.ledger
                .get_run(run_id)?
                .ok_or_else(|| "workflow run is missing from the ledger".into())
        };
        // Use the persisted state before taking the terminal shortcut, and
        // refresh after claiming so a stale caller cannot replay an old step.
        run = load_run(&run.run_id)?;
        require_runner_owned_source(&run)?;
        let lease = if run.status.is_terminal() {
            None
        } else {
            match RunLeaseGuard::acquire(self.ledger.clone(), &run.run_id) {
                Ok(lease) => {
                    run = load_run(&run.run_id)?;
                    require_runner_owned_source(&run)?;
                    Some(lease)
                }
                Err(error) if error.is::<WorkflowRunLeaseBusy>() => {
                    let current = load_run(&run.run_id)?;
                    require_runner_owned_source(&current)?;
                    if current.status.is_terminal() {
                        return Ok(outcome(current, String::new(), Vec::new()));
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        };
        if initial_launch_only && !run.has_unstarted_workflow_launch() {
            return Ok(outcome(run, String::new(), Vec::new()));
        }
        if run.awaits_delivery_reconciliation() {
            return Ok(outcome(run, String::new(), Vec::new()));
        }
        if run.status == LocalRunStatus::Waiting && run.pause_kind == RunPauseKind::Approval {
            let blocked_step_id = run.current_step_id.clone();
            return Ok(outcome(run, blocked_step_id, Vec::new()));
        }
        if self.ledger.hold_uncertain_mission_delivery(&mut run)? {
            return Ok(outcome(run, String::new(), Vec::new()));
        }
        self.recover_codex_receipts(&mut run)?;
        // A committed usage receipt attests billing only. If a worker died
        // before recording the business outcome, preserve that failed attempt
        // and require an explicit retry with a fresh monotonically growing ID.
        for step in &package.steps {
            let state = run
                .steps
                .iter()
                .find(|s| s.step_id == step.id)
                .ok_or("workflow step missing")?;
            let recorded_outcome = self.ledger.list_events(&run.run_id)?.iter().any(|e| {
                e.step_id == step.id
                    && e.payload["runtime_attempt"].as_u64() == Some(state.attempt as u64)
                    && matches!(
                        e.event_type,
                        RuntimeEventType::ToolCompleted | RuntimeEventType::Error
                    )
            });
            if matches!(
                state.status,
                LocalStepStatus::Running | LocalStepStatus::Pending
            ) && !recorded_outcome
                && crate::runtime::codex_usage::read_receipt(
                    &crate::runtime::codex_usage::default_root(),
                    &format!("{}:{}:{}", run.run_id, step.id, state.attempt),
                )?
                .is_some()
            {
                let attempt = state.attempt;
                let state = run.steps.iter_mut().find(|s| s.step_id == step.id).unwrap();
                state.status = LocalStepStatus::Failed;
                state.error =
                    "receipt recovered after interrupted caller; business outcome unknown".into();
                run.status = LocalRunStatus::Failed;
                run.error = state.error.clone();
                self.persist_run(&mut run)?;
                self.append_event(&run,step,RuntimeEventType::Error,serde_json::json!({"error":run.error,
                    "runtime_attempt":attempt,"receipt_recovery_only":true,"business_success":false}))?;
            }
        }
        if run.status.is_terminal() {
            return Ok(outcome(run, String::new(), Vec::new()));
        }
        let mut completed_steps = Vec::new();

        loop {
            if let Some(current) = self.ledger.get_run(&run.run_id)? {
                if current.status == LocalRunStatus::Canceled {
                    return Ok(outcome(current, String::new(), completed_steps));
                }
                // 用户暂停：在步骤边界停住，不再推进。内存在 run 与台账可能不一致
                // （暂停是另一个调用写进去的），所以以台账为准。
                if current.pause_kind.is_user_pause() {
                    return Ok(outcome(current, String::new(), completed_steps));
                }
            }
            if !self.resume_feedback_loop(package, &mut run)? {
                let blocked_step_id = run.current_step_id.clone();
                return Ok(outcome(run, blocked_step_id, completed_steps));
            }
            if execution_plan_exit_reached(&run) {
                return self.finish_partial_run(package, run, completed_steps);
            }
            let Some(step) = next_ready_step(package, &run)? else {
                let all_succeeded = run.steps.iter().all(|step| {
                    matches!(
                        step.status,
                        LocalStepStatus::Succeeded | LocalStepStatus::Skipped
                    )
                });
                run.status = if all_succeeded {
                    LocalRunStatus::Succeeded
                } else if run
                    .steps
                    .iter()
                    .any(|step| step.status == LocalStepStatus::Failed)
                {
                    LocalRunStatus::Failed
                } else {
                    LocalRunStatus::Waiting
                };
                if all_succeeded && enforce_required_artifacts && run.completion_mode == "full" {
                    if let Err(error) = verify_run(package, &run) {
                        run.status = LocalRunStatus::Failed;
                        run.error = error.to_string();
                    }
                }
                run.current_step_id.clear();
                run.pause_kind = super::super::agent_core_contracts::RunPauseKind::None;
                run.updated_at = timestamp();
                self.persist_run(&mut run)?;
                return Ok(outcome(run, String::new(), completed_steps));
            };

            let condition_context =
                workflow_context_value(package, &run, workflow_input, &self.ledger, loop_context)?;
            if let Some(condition) = step.when.as_ref() {
                if !super::evaluate_condition(condition, &condition_context)? {
                    if let Some(run_step) = run
                        .steps
                        .iter_mut()
                        .find(|candidate| candidate.step_id == step.id)
                    {
                        run_step.status = LocalStepStatus::Skipped;
                        run_step.finished_at = timestamp();
                    }
                    run.updated_at = timestamp();
                    self.persist_run(&mut run)?;
                    self.append_event(
                        &run,
                        step,
                        RuntimeEventType::Progress,
                        serde_json::json!({"skipped": true, "reason": "condition_false"}),
                    )?;
                    continue;
                }
            }

            if step.approval_required
                && approval_status(&run, &step.id) != Some(LocalApprovalStatus::Approved)
            {
                if let Some(approval_id) = executor.bound_step_approval(step)? {
                    let approval = run
                        .approvals
                        .iter_mut()
                        .find(|approval| {
                            approval.capability_id == step.capability_id
                                && approval.approval_id.ends_with(&format!("_{}", step.id))
                        })
                        .ok_or("workflow approval state is missing")?;
                    approval.status = LocalApprovalStatus::Approved;
                    self.persist_run(&mut run)?;
                    self.append_event(
                        &run,
                        step,
                        RuntimeEventType::ApprovalResolved,
                        serde_json::json!({"decision":"approved", "bound_approval_id":approval_id}),
                    )?;
                    continue;
                }
                let approval_input = execution_input_from_context(
                    package,
                    &run,
                    workflow_input,
                    &condition_context,
                    step,
                )?;
                let frozen_target = executor.approval_target(package, step, &approval_input)?;
                if let Some(run_step) = run
                    .steps
                    .iter_mut()
                    .find(|candidate| candidate.step_id == step.id)
                {
                    run_step.status = LocalStepStatus::Waiting;
                }
                run.status = LocalRunStatus::Waiting;
                run.pause_kind = super::super::agent_core_contracts::RunPauseKind::Approval;
                run.current_step_id = step.id.clone();
                run.updated_at = timestamp();
                self.persist_run(&mut run)?;
                self.append_event(
                    &run,
                    &step,
                    RuntimeEventType::ApprovalRequested,
                    serde_json::json!({
                        "risk_level": step.risk_level,
                        "evidence": approval_dependency_outputs(step, &condition_context),
                        "execution_target": frozen_target,
                    }),
                )?;
                return Ok(outcome(run, step.id.clone(), completed_steps));
            }

            let private_delivery = executor.uses_private_mission_delivery();
            if private_delivery
                && (!run.is_mission_workflow()
                    || (package.id.starts_with("com.himind.mission.verify.")
                        && !private_readonly_review_shape(package, step))
                    || package.steps.len() != 1
                    || step.delegate.is_some()
                    || step.loop_config.is_some()
                    || (step.capability_id.trim().is_empty() && step.approval_required)
                    || !step
                        .runtime
                        .as_ref()
                        .is_some_and(|runtime| runtime.provider == "personal.codex"))
            {
                return Err("WORKFLOW_PRIVATE_MISSION_SCOPE_REQUIRED".into());
            }
            // A bound step already has its original provider. Auto discovery
            // is only an initial selection policy, including after a restart.
            let executor_provider = if step.runtime.is_some() {
                self.ledger
                    .workflow_executor_binding(&run.run_id, &step.id)?
                    .map(|binding| binding.instance.provider_id)
                    .or_else(|| super::runtime::declared_executor_provider(package, step))
            } else {
                None
            };
            let run_step = run
                .steps
                .iter_mut()
                .find(|candidate| candidate.step_id == step.id)
                .ok_or("workflow step state is missing")?;
            run_step.status = LocalStepStatus::Running;
            // Bind the observed CLI/ACP executor before its process starts. The
            // run-level default can name a different provider in mixed flows.
            if let Some(provider) = executor_provider {
                run_step.runtime_provider = provider;
            }
            run_step.attempt = run_step.attempt.saturating_add(1);
            let attempt = run_step.attempt;
            run_step.started_at = timestamp();
            run.current_step_id = step.id.clone();
            run.status = LocalRunStatus::Running;
            run.updated_at = timestamp();
            self.persist_run(&mut run)?;
            if run.status == LocalRunStatus::Canceled {
                return Ok(outcome(run, String::new(), completed_steps));
            }
            // This meter owns Codex CLI receipts, not every runtime attempt.
            // Use the original bound step provider in mixed-provider flows.
            if step.runtime.is_some()
                && !private_delivery
                && run.steps.iter().any(|state| {
                    state.step_id == step.id
                        && state.runtime_provider == crate::runtime::PROVIDER_CODEX
                })
            {
                crate::runtime::codex_usage_delivery::bind(
                    &self.ledger,
                    &crate::runtime::codex_usage::default_root(),
                    &format!("{}:{}:{attempt}", run.run_id, step.id),
                    &run.run_id,
                    &step.id,
                    attempt,
                )?;
            }
            if !private_delivery {
                self.append_event(
                    &run,
                    step,
                    RuntimeEventType::ToolStarted,
                    serde_json::json!({"runtime_attempt": attempt}),
                )?;
            }

            // 步骤输入在成功分支之外的脱敏快照：结构化证据要记录「这一步看到了什么」。
            // 只保留键名与长度，不落具体值——输入里可能有凭据句柄与业务数据。
            let mut step_input_snapshot = Value::Null;
            let result = if let Some(delegate) = step.delegate.as_ref() {
                self.execute_delegate_step(
                    package,
                    &run,
                    workflow_input,
                    executor,
                    step,
                    delegate,
                    &|| {
                        self.ledger
                            .get_run(&run.run_id)
                            .map(|current| {
                                current.is_some_and(|c| c.status == LocalRunStatus::Canceled)
                            })
                            .unwrap_or(false)
                    },
                )
            } else if let Some(loop_config) = step.loop_config.as_ref() {
                self.execute_loop_step(
                    package,
                    &run,
                    workflow_input,
                    executor,
                    step,
                    loop_config,
                    &condition_context,
                )
            } else if step.runtime.is_none()
                && step.capability_id.trim().is_empty()
                && step.approval_required
            {
                Ok(WorkflowStepOutcome::Execution(
                    WorkflowStepExecution::output(serde_json::json!({
                        "manual_approved": true,
                        "step_id": step.id,
                    })),
                ))
            } else {
                let mut step_input = execution_input_from_context(
                    package,
                    &run,
                    workflow_input,
                    &condition_context,
                    step,
                )?;
                step_input["workflow_context"]["runtime_attempt"] = serde_json::json!(run
                    .steps
                    .iter()
                    .find(|candidate| candidate.step_id == step.id)
                    .map(|step| step.attempt)
                    .unwrap_or(1));
                step_input_snapshot = summarize_step_input(&step_input);
                let execution_attempt = WorkflowStepAttempt {
                    lease: lease
                        .as_ref()
                        .ok_or("workflow attempt requires the run lease")?,
                    step_id: &step.id,
                    attempt,
                    private_delivery,
                };
                executor
                    .execute_attempt(package, step, &step_input, &execution_attempt)
                    .and_then(|execution| {
                        register_runtime_report(&self.ledger, package, &run.run_id, step, execution)
                    })
                    .map(WorkflowStepOutcome::Execution)
            };
            if let Some(uncertain) = result
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref::<super::runtime::NativeDeliveryUncertain>())
            {
                let owner = lease
                    .as_ref()
                    .ok_or("WORKFLOW_NATIVE_DELIVERY_LEASE_REQUIRED")?;
                let mut current = self
                    .ledger
                    .get_run_under_live_lease(&run.run_id, &owner.owner)?
                    .ok_or("WORKFLOW_NATIVE_DELIVERY_LEASE_REQUIRED")?;
                require_runner_owned_source(&current)?;
                let expected_identity = format!("{}:{}:{attempt}", run.run_id, step.id);
                if !run.is_mission_workflow()
                    || super::runtime::declared_acp_provider(package, step)
                        != Some(uncertain.provider.as_str())
                    || uncertain.identity != expected_identity
                    || current.interaction_id != run.interaction_id
                    || current.source != run.source
                    || current.workspace_ref != run.workspace_ref
                    || current.runtime_provider != run.runtime_provider
                    || current.execution_plan != run.execution_plan
                    || !matches!(
                        current.status,
                        LocalRunStatus::Running
                            | LocalRunStatus::Queued
                            | LocalRunStatus::Waiting
                            | LocalRunStatus::Canceled
                    )
                    || (current.status != LocalRunStatus::Canceled
                        && current.current_step_id != step.id)
                    || !current.steps.iter().any(|state| {
                        state.step_id == step.id
                            && state.attempt == attempt
                            && state.runtime_provider == uncertain.provider
                            && matches!(
                                state.status,
                                LocalStepStatus::Running
                                    | LocalStepStatus::Waiting
                                    | LocalStepStatus::Canceled
                            )
                    })
                    || !self
                        .ledger
                        .requires_mission_delivery_reconciliation(&current)?
                {
                    return Err("WORKFLOW_NATIVE_DELIVERY_ATTEMPT_MISMATCH".into());
                }
                // Persist diagnostics without settling ToolStarted. A paused
                // run is held on explicit resume; a canceled run stays canceled.
                let sequence = self.ledger.next_runtime_sequence(&current.run_id)?;
                self.ledger.append_event(&RuntimeEvent {
                    schema_version: RUNTIME_EVENT_SCHEMA_VERSION.into(),
                    event_id: format!("{}:{}:{sequence}", current.run_id, step.id),
                    run_id: current.run_id.clone(),
                    step_id: step.id.clone(),
                    capability_id: step.capability_id.clone(),
                    sequence,
                    occurred_at: timestamp(),
                    provider: uncertain.provider.clone(),
                    event_type: RuntimeEventType::Error,
                    payload: serde_json::json!({
                        "error": uncertain.failure.message,
                        "runtime_report": uncertain.failure.report,
                        "runtime_provenance": uncertain.failure.provenance,
                        "runtime_usage": uncertain.failure.usage,
                        "runtime_attempt": attempt,
                        "request_id": expected_identity,
                        "delivery_state": "uncertain",
                        "manual_takeover_required": true,
                    }),
                })?;
                if let Some(usage) = &uncertain.failure.usage {
                    crate::runtime::codex_usage_delivery::publish_attempt_usage(
                        &self.ledger,
                        &run.run_id,
                        &step.id,
                        attempt,
                        usage,
                    )?;
                    current = load_run(&run.run_id)?;
                }
                self.ledger.hold_uncertain_mission_delivery(&mut current)?;
                return Ok(outcome(current, String::new(), completed_steps));
            }
            let result = if private_delivery {
                let diagnostic = result.as_ref().err().and_then(|error| {
                    error.downcast_ref::<crate::agent_core_contracts::PrivateMissionSendError>()
                });
                let mut current = load_run(&run.run_id)?;
                if current.status == LocalRunStatus::Succeeded {
                    completed_steps.push(step.id.clone());
                }
                if current.status.is_terminal()
                    || current.awaits_delivery_reconciliation()
                    || self
                        .ledger
                        .hold_uncertain_mission_delivery_with_diagnostic(&mut current, diagnostic)?
                    || current.pause_kind.is_user_pause()
                {
                    return Ok(outcome(current, String::new(), completed_steps));
                }
                // Without a persisted start no permit could have escaped.
                // Never treat a raw executor return as proof of applied edits.
                match result {
                    Ok(_) => Err("WORKFLOW_PRIVATE_MISSION_APPLY_RECEIPT_REQUIRED".into()),
                    failure => failure,
                }
            } else {
                result
            };
            #[cfg(test)]
            {
                let attempt = run
                    .steps
                    .iter()
                    .find(|s| s.step_id == step.id)
                    .unwrap()
                    .attempt;
                if crate::runtime::codex_usage::read_receipt(
                    &crate::runtime::codex_usage::default_root(),
                    &format!("{}:{}:{attempt}", run.run_id, step.id),
                )?
                .is_some()
                {
                    crate::runtime::codex_usage_delivery::fail_after_receipt_commit()?;
                }
            }
            self.recover_codex_receipts(&mut run)?;
            let step_usage = match &result {
                Ok(WorkflowStepOutcome::Execution(execution)) => execution.usage.clone(),
                Err(error) => error
                    .downcast_ref::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>()
                    .and_then(|failure| failure.usage.clone()),
                _ => None,
            };
            let runtime_attempt = run
                .steps
                .iter()
                .find(|candidate| candidate.step_id == step.id)
                .map(|step| step.attempt)
                .unwrap_or(1);
            if let Some(usage) = &step_usage {
                let committed = crate::runtime::codex_usage_delivery::publish_attempt_usage(
                    &self.ledger,
                    &run.run_id,
                    &step.id,
                    runtime_attempt,
                    usage,
                )?;
                run.usage = committed.usage;
            }
            if let Some(current) = self.ledger.get_run(&run.run_id)? {
                if current.status == LocalRunStatus::Canceled {
                    return Ok(outcome(current, String::new(), completed_steps));
                }
            }
            let candidate = candidate_for_step(package, &run, step)?;
            let run_step = run
                .steps
                .iter_mut()
                .find(|candidate| candidate.step_id == step.id)
                .ok_or("workflow step state disappeared")?;
            run_step.finished_at = timestamp();
            match result {
                Ok(WorkflowStepOutcome::LoopFeedback { iteration, latest }) => {
                    run_step.status = LocalStepStatus::Waiting;
                    run_step.finished_at = timestamp();
                    run.status = LocalRunStatus::Waiting;
                    run.pause_kind = super::super::agent_core_contracts::RunPauseKind::Feedback;
                    run.current_step_id = step.id.clone();
                    run.updated_at = timestamp();
                    self.persist_run(&mut run)?;
                    self.append_event(
                        &run,
                        step,
                        RuntimeEventType::QuestionRequested,
                        serde_json::json!({
                            "question_id": format!("{}:{}:feedback", run.run_id, iteration),
                            "loop_id": step.id,
                            "iteration": iteration,
                            "prompt": "请提供下一轮开发需要处理的反馈",
                            "waiting_for_feedback": true,
                            "latest": latest,
                        }),
                    )?;
                    return Ok(outcome(run, step.id.clone(), completed_steps));
                }
                Ok(WorkflowStepOutcome::Execution(execution)) => {
                    if let Some(provider) = execution
                        .output
                        .get("provider")
                        .and_then(Value::as_str)
                        .filter(|value| !value.trim().is_empty())
                    {
                        run_step.runtime_provider = provider.to_string();
                    }
                    // 实际使用的模型：所有 Runtime 都写在同一处，前端不必按 provider 分支。
                    // 没有模型（确定性能力步骤）时保持空串，界面显示「未调用模型」。
                    if let Some(model) = execution
                        .output
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|value| !value.trim().is_empty())
                    {
                        run_step.model = model.to_string();
                    }
                    if let Some(message) = step_failure(step, &condition_context, &execution)? {
                        if tolerates_failure(step) {
                            let message = degraded_failure_message(&message);
                            run_step.status = LocalStepStatus::Skipped;
                            run_step.error = message.clone();
                            run_step.finished_at = timestamp();
                            run.updated_at = timestamp();
                            self.persist_run(&mut run)?;
                            self.append_event(
                                &run,
                                step,
                                RuntimeEventType::Error,
                                serde_json::json!({
                                    "error": message,
                                    "degraded": true,
                                    "on_failure": step.on_failure,
                                    "runtime_usage": step_usage,"runtime_attempt":runtime_attempt,
                                }),
                            )?;
                            continue;
                        }
                        run_step.status = LocalStepStatus::Failed;
                        run_step.error = message.clone();
                        run.status = LocalRunStatus::Failed;
                        run.error = message.clone();
                        run.current_step_id.clear();
                        run.updated_at = timestamp();
                        self.persist_run(&mut run)?;
                        self.append_event(
                            &run,
                            step,
                            RuntimeEventType::Error,
                            serde_json::json!({"error": message,"runtime_usage":step_usage,"runtime_attempt":runtime_attempt}),
                        )?;
                        // 运行失败也推出去：夜间定时任务挂掉时，没人守着界面。
                        notify_run_failed(package, &run, step, &message);
                        return Ok(outcome(run, String::new(), completed_steps));
                    }
                    let artifacts = normalize_artifacts(
                        package,
                        step,
                        &execution.artifacts,
                        candidate.as_ref(),
                    )?;
                    for artifact in artifacts {
                        merge_artifact(&mut run.artifacts, artifact);
                    }
                    run_step.status = LocalStepStatus::Succeeded;
                    completed_steps.push(step.id.clone());
                    run.updated_at = timestamp();
                    self.persist_run(&mut run)?;
                    self.append_event(
                        &run,
                        step,
                        RuntimeEventType::ToolCompleted,
                        serde_json::json!({
                            "output_recorded": !execution.output.is_null(),
                            "output": execution.output,
                            "runtime_usage": step_usage,"runtime_attempt":runtime_attempt,
                            "artifact_ids": run.artifacts.iter().map(|artifact| &artifact.artifact_id).collect::<Vec<_>>(),
                            // 结构化证据：回答「谁依据什么做了什么判断」，
                            // 不依赖各 Runtime 互不相同的原始对话格式。
                            "evidence": serde_json::json!({
                                "role_id": step.role_id,
                                "capability_id": step.capability_id,
                                "runtime_provider": run_step_provider(&run.run_id, step, &self.ledger),
                                "model": execution.output.get("model").cloned().unwrap_or(Value::Null),
                                "inputs": step_input_snapshot,
                                "artifact_ids": run.artifacts.iter().map(|artifact| &artifact.artifact_id).collect::<Vec<_>>(),
                            }),
                        }),
                    )?;
                }
                Err(error) => {
                    let message = error.to_string();
                    let mut runtime_report = None;
                    let mut runtime_provenance = None;
                    if let Some(failure) = error
                        .downcast_ref::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>(
                    ) {
                        runtime_report = failure.report.clone();
                        runtime_provenance = failure.provenance.clone();
                    }
                    if tolerates_failure(step) {
                        // The workflow declared this step as degradable, so a
                        // failure is recorded on the step and the run keeps
                        // going; downstream steps see the step as skipped and
                        // must handle the missing output themselves.
                        let message = degraded_failure_message(&message);
                        run_step.status = LocalStepStatus::Skipped;
                        run_step.error = message.clone();
                        run_step.finished_at = timestamp();
                        run.updated_at = timestamp();
                        self.persist_run(&mut run)?;
                        self.append_event(
                            &run,
                            step,
                            RuntimeEventType::Error,
                            serde_json::json!({
                                "error": message,
                                "degraded": true,
                                "on_failure": step.on_failure,
                                "runtime_report": runtime_report,
                                "runtime_usage": step_usage,"runtime_attempt":runtime_attempt,
                                "runtime_provenance":runtime_provenance,
                            }),
                        )?;
                        continue;
                    }
                    run_step.status = LocalStepStatus::Failed;
                    run_step.error = message.clone();
                    run.status = LocalRunStatus::Failed;
                    run.error = message.clone();
                    run.current_step_id.clear();
                    run.updated_at = timestamp();
                    self.persist_run(&mut run)?;
                    self.append_event(
                        &run,
                        step,
                        RuntimeEventType::Error,
                        serde_json::json!({"error": message, "runtime_report": runtime_report,"runtime_usage":step_usage,"runtime_attempt":runtime_attempt,"runtime_provenance":runtime_provenance}),
                    )?;
                    return Ok(outcome(run, String::new(), completed_steps));
                }
            }
        }
    }

    fn finish_partial_run(
        &self,
        package: &WorkflowPackage,
        mut run: LocalRun,
        completed_steps: Vec<String>,
    ) -> Result<WorkflowRunOutcome, Box<dyn Error>> {
        let plan = run
            .execution_plan
            .as_ref()
            .ok_or("partial workflow run is missing an execution plan")?;
        let exit_step_id = plan.exit_step_id.clone();
        let exitpoint = plan.exitpoint.clone();
        let plan_digest = plan.plan_digest.clone();
        let active = plan
            .active_step_ids
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let now = timestamp();
        for step in &mut run.steps {
            if active.contains(step.step_id.as_str()) && step.status == LocalStepStatus::Pending {
                step.status = LocalStepStatus::Skipped;
                step.finished_at = now.clone();
                step.error = format!("skipped after workflow exitpoint {exitpoint}");
            }
        }
        run.status = if run
            .steps
            .iter()
            .any(|step| step.status == LocalStepStatus::Failed)
        {
            LocalRunStatus::Failed
        } else {
            LocalRunStatus::Succeeded
        };
        run.current_step_id.clear();
        run.updated_at = now;
        self.persist_run(&mut run)?;
        if let Some(exit_step) = package.steps.iter().find(|step| step.id == exit_step_id) {
            self.append_event(
                &run,
                exit_step,
                RuntimeEventType::Progress,
                serde_json::json!({
                    "completion_mode": "partial",
                    "exitpoint": exitpoint,
                    "plan_digest": plan_digest,
                }),
            )?;
        }
        Ok(outcome(run, String::new(), completed_steps))
    }

    pub(crate) fn approve_step(
        &self,
        mut run: LocalRun,
        step_id: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.require_runner_ownership(&run)?;
        if run.current_step_id != step_id {
            return Err(
                format!("workflow run is not waiting for approval on step {step_id}").into(),
            );
        }
        let approval = run
            .approvals
            .iter_mut()
            .find(|approval| approval.approval_id == workflow_approval_id(&run.run_id, step_id))
            .ok_or("workflow step has no approval record")?;
        if approval.status != LocalApprovalStatus::Pending {
            return Err(format!("workflow approval for {step_id} is not pending").into());
        }
        approval.status = LocalApprovalStatus::Approved;
        let step = run
            .steps
            .iter_mut()
            .find(|step| step.step_id == step_id)
            .ok_or("workflow step state is missing")?;
        step.status = LocalStepStatus::Pending;
        run.status = LocalRunStatus::Queued;
        run.pause_kind = RunPauseKind::None;
        run.current_step_id.clear();
        run.updated_at = timestamp();
        self.persist_run(&mut run)?;
        self.append_approval_event(&run, step_id, "approved")?;
        Ok(run)
    }

    fn resume_feedback_loop(
        &self,
        package: &WorkflowPackage,
        run: &mut LocalRun,
    ) -> Result<bool, Box<dyn Error>> {
        self.require_runner_ownership(run)?;
        if run.status != LocalRunStatus::Waiting || run.current_step_id.trim().is_empty() {
            return Ok(true);
        }
        let Some(step) = package
            .steps
            .iter()
            .find(|step| step.id == run.current_step_id)
        else {
            return Ok(true);
        };
        let Some(loop_config) = step.loop_config.as_ref() else {
            return Ok(true);
        };
        if !loop_config.pause_for_feedback {
            return Ok(true);
        }
        if self.pending_loop_question(run, &step.id)?.is_some() {
            // Duplicate dispatch must preserve the waiting state rather than
            // sending the background caller down its run-failure path.
            return Ok(false);
        }
        if let Some(run_step) = run
            .steps
            .iter_mut()
            .find(|candidate| candidate.step_id == step.id)
        {
            run_step.status = LocalStepStatus::Pending;
        }
        run.status = LocalRunStatus::Queued;
        run.pause_kind = RunPauseKind::None;
        run.current_step_id.clear();
        run.updated_at = timestamp();
        self.persist_run(run)?;
        Ok(true)
    }

    /// Commit the exact currently waiting loop question and queue its original
    /// run. The caller owns the Mission dispatch lock and verifies the channel,
    /// Mission revision and task attempt in the same ledger transaction.
    pub(crate) fn resolve_mission_feedback_on(
        tx: &rusqlite::Transaction<'_>,
        question: &crate::store::local_runs::personal_mission_response::PendingMissionQuestion,
        pending_id: &str,
        feedback: &str,
    ) -> Result<(), Box<dyn Error>> {
        use crate::agent_core_contracts::RunPauseKind;
        use crate::store::local_runs::personal_mission_response::RESPONSE_UNAVAILABLE;
        use rusqlite::OptionalExtension;

        let feedback = feedback.trim();
        if feedback.is_empty() || feedback.len() > 8000 {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let payload: String = tx
            .query_row(
                "SELECT payload_json FROM local_runs WHERE run_id=?1 AND status='waiting'",
                [&question.run_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(RESPONSE_UNAVAILABLE)?;
        let mut run = LocalRun::decode_persisted(&payload)?;
        require_runner_owned_source(&run)?;
        if run.run_id != question.run_id
            || run.status != LocalRunStatus::Waiting
            || run.current_step_id != question.step_id
            || run.pause_kind != RunPauseKind::Feedback
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let step = run
            .steps
            .iter_mut()
            .find(|step| {
                step.step_id == question.step_id
                    && step.status == LocalStepStatus::Waiting
                    && step.attempt == question.step_attempt
            })
            .ok_or(RESPONSE_UNAVAILABLE)?;
        if crate::store::local_runs::personal_mission_response::read_question(
            tx,
            &question.run_id,
            &question.step_id,
        )? != Some((question.question_event_id.clone(), question.iteration))
        {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        let occurred_at = timestamp();
        let event = RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("mission-response:{pending_id}"),
            run_id: run.run_id.clone(),
            step_id: step.step_id.clone(),
            capability_id: step.capability_id.clone(),
            sequence: LocalRunLedger::next_runtime_sequence_in(tx, &run.run_id)?,
            occurred_at: occurred_at.clone(),
            provider: run.runtime_provider.clone(),
            event_type: RuntimeEventType::QuestionResolved,
            payload: serde_json::json!({
                "question_event_id": question.question_event_id,
                "loop_id": question.step_id,
                "iteration": question.iteration,
                "feedback": feedback,
                "resolved_at": occurred_at,
                "mission_response_id": pending_id,
            }),
        };
        if !LocalRunLedger::append_event_in(tx, &event)? {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        step.status = LocalStepStatus::Pending;
        run.status = LocalRunStatus::Queued;
        run.pause_kind = RunPauseKind::None;
        run.current_step_id.clear();
        run.updated_at = occurred_at;
        if !LocalRunLedger::save_run_in(tx, &run, false)? {
            return Err(RESPONSE_UNAVAILABLE.into());
        }
        Ok(())
    }

    pub(crate) fn record_loop_feedback(
        &self,
        package: &WorkflowPackage,
        run: LocalRun,
        feedback: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.require_runner_ownership(&run)?;
        if run.status != LocalRunStatus::Waiting || run.current_step_id.trim().is_empty() {
            return Err("workflow run is not waiting for loop feedback".into());
        }
        let step = package
            .steps
            .iter()
            .find(|step| step.id == run.current_step_id)
            .ok_or("workflow loop step state is missing")?;
        let loop_config = step
            .loop_config
            .as_ref()
            .filter(|loop_config| loop_config.pause_for_feedback)
            .ok_or("workflow run is not waiting for loop feedback")?;
        let feedback = feedback.trim();
        if feedback.is_empty() {
            return Err("workflow loop feedback is required".into());
        }
        if feedback.len() > 8000 {
            return Err("workflow loop feedback exceeds 8000 bytes".into());
        }
        let (question_event_id, iteration) = self
            .pending_loop_question(&run, &step.id)?
            .ok_or("workflow loop has no pending feedback question")?;
        if iteration > loop_config.max_iterations {
            return Err("workflow loop feedback iteration is invalid".into());
        }
        self.append_event(
            &run,
            step,
            RuntimeEventType::QuestionResolved,
            serde_json::json!({
                "question_event_id": question_event_id,
                "loop_id": step.id,
                "iteration": iteration,
                "feedback": feedback,
                "resolved_at": timestamp(),
            }),
        )?;
        Ok(run)
    }

    fn pending_loop_question(
        &self,
        run: &LocalRun,
        loop_id: &str,
    ) -> Result<Option<(String, u32)>, Box<dyn Error>> {
        let mut pending = None;
        for event in self.ledger.list_events(&run.run_id)? {
            if event.step_id != loop_id
                || event.payload.get("loop_id").and_then(Value::as_str) != Some(loop_id)
            {
                continue;
            }
            match event.event_type {
                RuntimeEventType::QuestionRequested => {
                    let iteration = event
                        .payload
                        .get("iteration")
                        .and_then(Value::as_u64)
                        .and_then(|value| u32::try_from(value).ok())
                        .ok_or("workflow feedback question iteration is invalid")?;
                    pending = Some((event.event_id, iteration));
                }
                RuntimeEventType::Progress
                    if event
                        .payload
                        .get("waiting_for_feedback")
                        .and_then(Value::as_bool)
                        == Some(true) =>
                {
                    let iteration = event
                        .payload
                        .get("iteration")
                        .and_then(Value::as_u64)
                        .and_then(|value| u32::try_from(value).ok())
                        .unwrap_or_default();
                    pending = Some((event.event_id, iteration));
                }
                RuntimeEventType::QuestionResolved => {
                    let question_event_id = event
                        .payload
                        .get("question_event_id")
                        .and_then(Value::as_str);
                    if question_event_id.is_none()
                        || pending.as_ref().is_some_and(|(pending_id, _)| {
                            Some(pending_id.as_str()) == question_event_id
                        })
                    {
                        pending = None;
                    }
                }
                _ => {}
            }
        }
        Ok(pending)
    }

    fn loop_history_from_events(
        &self,
        run: &LocalRun,
        loop_id: &str,
    ) -> Result<Vec<Value>, Box<dyn Error>> {
        use std::collections::BTreeMap;

        let mut by_iteration = BTreeMap::new();
        let mut feedback_by_iteration = BTreeMap::new();
        for event in self.ledger.list_events(&run.run_id)? {
            if event.payload.get("loop_id").and_then(Value::as_str) != Some(loop_id) {
                continue;
            }
            let Some(iteration) = event.payload.get("iteration").and_then(Value::as_u64) else {
                continue;
            };
            if event.event_type == RuntimeEventType::Progress {
                if let Some(latest) = event.payload.get("latest") {
                    by_iteration.insert(iteration, latest.clone());
                }
            } else if event.event_type == RuntimeEventType::QuestionResolved {
                if let Some(feedback) = event.payload.get("feedback").and_then(Value::as_str) {
                    feedback_by_iteration.insert(
                        iteration,
                        serde_json::json!({
                            "text": feedback,
                            "resolved_at": event.payload.get("resolved_at").cloned().unwrap_or(Value::Null),
                        }),
                    );
                }
            }
        }
        Ok(by_iteration
            .into_iter()
            .map(|(iteration, latest)| {
                let mut latest = latest;
                if let (Some(object), Some(feedback)) = (
                    latest.as_object_mut(),
                    feedback_by_iteration.get(&iteration),
                ) {
                    object.insert("user_feedback".to_string(), feedback.clone());
                }
                latest
            })
            .collect())
    }

    fn execute_loop_step(
        &self,
        package: &WorkflowPackage,
        parent_run: &LocalRun,
        workflow_input: &Value,
        executor: &dyn WorkflowStepExecutor,
        step: &WorkflowStep,
        loop_config: &super::WorkflowLoop,
        base_context: &Value,
    ) -> Result<WorkflowStepOutcome, Box<dyn Error>> {
        let mut history = self.loop_history_from_events(parent_run, &step.id)?;
        let mut artifacts = Vec::new();
        let child_package = WorkflowPackage {
            steps: loop_config.steps.clone(),
            candidate: None,
            execution_policy: "strict".to_string(),
            entrypoints: Vec::new(),
            default_entrypoint: String::new(),
            default_exitpoint: String::new(),
            exits: Vec::new(),
            ..package.clone()
        };
        // 子包是 strict 的单步骤包，不该继承父运行的入口/出口选择。
        let child_input = workflow_child_input(workflow_input, parent_run, &self.ledger)?;
        let start_iteration = u32::try_from(history.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1);
        for iteration in start_iteration..=loop_config.max_iterations {
            let request_id = run_suffix(&format!(
                "{}_loop_{}_{}",
                parent_run.run_id, step.id, iteration
            ));
            let last_user_feedback = history
                .last()
                .and_then(|latest| latest.get("user_feedback"))
                .cloned()
                .unwrap_or(Value::Null);
            let loop_context = serde_json::json!({
                "id": step.id,
                "iteration": iteration,
                "history": history.clone(),
                "last_user_feedback": last_user_feedback,
            });
            // Nested delegate children need the active iteration and its feedback too;
            // pass it as an internal context seed so implementation agents do not lose
            // the operator's correction at the next handoff.
            let mut iteration_input = child_input.clone();
            let mut parent_loops = iteration_input
                .get("_workflow_parent_loops")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            parent_loops.insert(step.id.clone(), loop_context.clone());
            iteration_input["_workflow_parent_loops"] = Value::Object(parent_loops);
            let child_run_id = format!("workflow_run_{request_id}");
            let mut child_run = if let Some(existing) = self.ledger.get_run(&child_run_id)? {
                existing
            } else {
                self.start_with_parent(
                    "local-agent",
                    &child_package,
                    &request_id,
                    &child_input,
                    &parent_run.run_id,
                )?
            };
            if child_run.status == LocalRunStatus::Queued && child_run.artifacts.is_empty() {
                // Only persisted receipts may seed a loop. A later revision wins over
                // the parent when starting a new iteration, including after a restart.
                let mut available = parent_run.artifacts.clone();
                if let Some(previous) = history.last().and_then(|v| v["run_id"].as_str()) {
                    let previous = self
                        .ledger
                        .get_run(previous)?
                        .ok_or("previous loop iteration is missing")?;
                    if previous.parent_run_id != parent_run.run_id
                        || previous.status != LocalRunStatus::Succeeded
                    {
                        return Err("invalid previous loop iteration".into());
                    }
                    for artifact in previous.artifacts {
                        merge_artifact(&mut available, artifact);
                    }
                }
                child_run.artifacts = available
                    .into_iter()
                    .filter(|a| {
                        loop_config.steps.iter().any(|s| {
                            s.runtime
                                .as_ref()
                                .is_some_and(|r| r.input_artifacts.contains(&a.artifact_id))
                        })
                    })
                    .collect();
                if !child_run.artifacts.is_empty() {
                    self.persist_run(&mut child_run)?;
                }
            }
            let outcome = if child_run.status.is_terminal() {
                WorkflowRunOutcome {
                    run: child_run,
                    blocked_step_id: String::new(),
                    completed_steps: Vec::new(),
                }
            } else {
                self.run_ready_internal(
                    &child_package,
                    child_run,
                    &iteration_input,
                    executor,
                    false,
                    Some(&loop_context),
                    false,
                )?
            };
            match outcome.run.status {
                LocalRunStatus::Succeeded => {}
                status => {
                    return Err(format!(
                        "workflow loop {} iteration {} ended with status {:?}: {}",
                        step.id, iteration, status, outcome.run.error
                    )
                    .into())
                }
            }
            let latest = loop_iteration_output(&outcome.run, &self.ledger)?;
            history.push(latest.clone());
            for artifact in &outcome.run.artifacts {
                if !parent_run.artifacts.contains(artifact) {
                    merge_artifact(&mut artifacts, artifact.clone());
                }
            }
            let mut evaluation_context = base_context.clone();
            if let Some(object) = evaluation_context.as_object_mut() {
                let loops = object
                    .entry("loops".to_string())
                    .or_insert_with(|| Value::Object(serde_json::Map::new()));
                loops[step.id.as_str()] = serde_json::json!({
                    "id": step.id,
                    "iteration": iteration,
                    "latest": latest,
                    "history": history.clone(),
                });
            }
            let should_exit = loop_config
                .exit_when
                .as_ref()
                .map(|condition| super::evaluate_condition(condition, &evaluation_context))
                .transpose()?
                .unwrap_or(false);
            let should_continue = loop_config
                .continue_when
                .as_ref()
                .map(|condition| super::evaluate_condition(condition, &evaluation_context))
                .transpose()?
                .unwrap_or(true);
            self.append_event(
                parent_run,
                step,
                RuntimeEventType::Progress,
                serde_json::json!({
                    "loop_id": step.id,
                    "iteration": iteration,
                    "should_exit": should_exit,
                    "should_continue": should_continue,
                    "latest": latest,
                }),
            )?;
            if should_exit || !should_continue {
                return Ok(WorkflowStepOutcome::Execution(WorkflowStepExecution {
                    output: serde_json::json!({
                        "loop_id": step.id,
                        "iterations": history,
                        "exit": if should_exit { "exit_when" } else { "continue_when_false" },
                    }),
                    artifacts: artifacts
                        .into_iter()
                        .map(local_artifact_to_output)
                        .collect(),
                    usage: None,
                }));
            }
            if loop_config.pause_for_feedback {
                return Ok(WorkflowStepOutcome::LoopFeedback { iteration, latest });
            }
        }
        Err(format!(
            "workflow loop {} reached max_iterations {} without exit",
            step.id, loop_config.max_iterations
        )
        .into())
    }

    /// 把一个步骤拆成多条并行子运行，各跑一条分支。
    ///
    /// 与 loop 的区别在语义和统计：
    /// - loop 反复执行**同一组步骤**，子运行是「重做」，计入 `rework_runs`；
    /// - delegate 把工作分给**不同角色**，子运行是「分工」，计入 `delegated_runs`。
    ///
    /// 每个分支起一条独立子运行（`start_delegated`），父运行收集各分支结果后继续推进。
    /// 只要达到 `min_succeeded` 就算这一步成功；未达标时整步失败并带上各分支的错误。
    fn execute_delegate_step(
        &self,
        package: &WorkflowPackage,
        parent_run: &LocalRun,
        workflow_input: &Value,
        executor: &dyn WorkflowStepExecutor,
        step: &WorkflowStep,
        delegate: &super::WorkflowDelegate,
        is_canceled: &(dyn Fn() -> bool + Sync),
    ) -> Result<WorkflowStepOutcome, Box<dyn Error>> {
        // 写工作区的 Agent 默认必须顺序执行：即便运行时能跨线程共享，多个
        // 子进程同时改同一工作树仍会互相覆盖。只有包显式声明 parallel 时才扇出。
        if delegate.strategy == "sequential" {
            return self.execute_delegate_branches_sequential(
                executor,
                parent_run,
                package,
                step,
                delegate,
                workflow_input,
                is_canceled,
            );
        }
        // 执行器若不能跨线程共享，安全地退回顺序执行。
        match executor.as_shared() {
            Some(shared) => self.execute_delegate_branches_parallel(
                shared,
                parent_run,
                package,
                step,
                delegate,
                workflow_input,
                is_canceled,
            ),
            None => self.execute_delegate_branches_sequential(
                executor,
                parent_run,
                package,
                step,
                delegate,
                workflow_input,
                is_canceled,
            ),
        }
    }

    /// 顺序执行各分支：既有执行器（含测试）走这条路径。
    #[allow(clippy::too_many_arguments)]
    fn execute_delegate_branches_sequential(
        &self,
        executor: &dyn WorkflowStepExecutor,
        parent_run: &LocalRun,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        delegate: &super::WorkflowDelegate,
        workflow_input: &Value,
        _is_canceled: &(dyn Fn() -> bool + Sync),
    ) -> Result<WorkflowStepOutcome, Box<dyn Error>> {
        let mut results = Vec::new();
        let mut artifacts = Vec::new();
        let mut failures = Vec::new();
        let mut succeeded = 0u32;

        for branch in &delegate.branches {
            let (child_package, child_run, child_input) =
                self.prepare_delegate_branch(package, parent_run, step, branch, workflow_input)?;
            let outcome = if child_run.status.is_terminal() {
                WorkflowRunOutcome {
                    run: child_run,
                    blocked_step_id: String::new(),
                    completed_steps: Vec::new(),
                }
            } else {
                self.run_ready_internal(
                    &child_package,
                    child_run,
                    &child_input,
                    executor,
                    false,
                    None,
                    false,
                )?
            };
            let collected = self.collect_delegate_branch(branch, outcome.run)?;
            for artifact in &collected.artifacts {
                merge_artifact(&mut artifacts, artifact.clone());
            }
            if collected.status == LocalRunStatus::Succeeded {
                succeeded = succeeded.saturating_add(1);
            } else {
                failures.push(collected.failure.clone());
            }
            results.push(collected.json);
        }
        self.finish_delegate_step(
            parent_run, step, delegate, results, artifacts, succeeded, failures,
        )
    }

    /// 真并发执行各分支。
    ///
    /// 每条分支在独立线程里跑自己的子运行；线程之间不共享可变状态——
    /// 子运行的状态都写在台账（SQLite）里，靠它同步，而不是靠内存里的锁。
    #[allow(clippy::too_many_arguments)]
    fn execute_delegate_branches_parallel(
        &self,
        executor: &dyn SharedStepExecutor,
        parent_run: &LocalRun,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        delegate: &super::WorkflowDelegate,
        workflow_input: &Value,
        is_canceled: &(dyn Fn() -> bool + Sync),
    ) -> Result<WorkflowStepOutcome, Box<dyn Error>> {
        // 先把子运行都起好，再一起跑：这样界面上能同时看到所有分支处于「进行中」，
        // 而不是一条一条冒出来。
        let mut prepared = Vec::new();
        for branch in &delegate.branches {
            prepared.push((
                branch,
                self.prepare_delegate_branch(package, parent_run, step, branch, workflow_input)?,
            ));
        }

        let collected = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for (branch, (child_package, child_run, child_input)) in prepared {
                let runner = self.clone_for_thread();
                let shared = executor;
                handles.push((
                    branch,
                    scope.spawn(move || {
                        // 线程之间只传 String：Box<dyn Error> 不是 Send，
                        // 跨线程搬运会编译失败，也没必要。
                        if is_canceled() {
                            return Err(format!(
                                "delegate branch {} cancelled before start",
                                branch.id
                            ));
                        }
                        let outcome = if child_run.status.is_terminal() {
                            WorkflowRunOutcome {
                                run: child_run,
                                blocked_step_id: String::new(),
                                completed_steps: Vec::new(),
                            }
                        } else {
                            runner
                                .run_ready_internal(
                                    &child_package,
                                    child_run,
                                    &child_input,
                                    shared,
                                    false,
                                    None,
                                    false,
                                )
                                .map_err(|error| error.to_string())?
                        };
                        runner
                            .collect_delegate_branch(branch, outcome.run)
                            .map_err(|error| error.to_string())
                    }),
                ));
            }
            let mut collected = Vec::new();
            for (branch, handle) in handles {
                match handle.join() {
                    Ok(Ok(item)) => collected.push(item),
                    Ok(Err(error)) => collected.push(DelegateBranchResult::failed(
                        branch,
                        format!("{}: {error}", branch.id),
                    )),
                    Err(_) => collected.push(DelegateBranchResult::failed(
                        branch,
                        format!("{}: branch thread panicked", branch.id),
                    )),
                }
            }
            Ok::<_, Box<dyn Error>>(collected)
        })?;

        let mut results = Vec::new();
        let mut artifacts = Vec::new();
        let mut failures = Vec::new();
        let mut succeeded = 0u32;
        for item in collected {
            if item.status == LocalRunStatus::Succeeded {
                succeeded = succeeded.saturating_add(1);
            } else {
                failures.push(item.failure.clone());
            }
            for artifact in &item.artifacts {
                merge_artifact(&mut artifacts, artifact.clone());
            }
            results.push(item.json);
        }
        self.finish_delegate_step(
            parent_run, step, delegate, results, artifacts, succeeded, failures,
        )
    }

    /// 线程里要用 runner，但 `&self` 不能跨线程；台账本身是「路径 + 超时」的句柄，克隆即可。
    fn clone_for_thread(&self) -> Self {
        Self {
            ledger: self.ledger.clone(),
        }
    }

    /// 起一条委派子运行（幂等：同一分支重跑时复用已有 run）。
    fn prepare_delegate_branch(
        &self,
        package: &WorkflowPackage,
        parent_run: &LocalRun,
        step: &WorkflowStep,
        branch: &super::WorkflowDelegateBranch,
        workflow_input: &Value,
    ) -> Result<(WorkflowPackage, LocalRun, Value), Box<dyn Error>> {
        // 父运行 id 已带 `workflow_run_` 前缀，直接拼会得到
        // `workflow_run_workflow_run_…`。剥掉一层再拼，子运行 id 才可读且可定位。
        let parent_suffix = parent_run
            .run_id
            .strip_prefix("workflow_run_")
            .unwrap_or(&parent_run.run_id);
        let request_id = run_suffix(&format!(
            "{parent_suffix}_delegate_{}_{}",
            step.id, branch.id
        ));
        let child_run_id = format!("workflow_run_{request_id}");
        // 分支的 runtime 必须自带：子运行要能独立执行，不继承父步骤配置。
        let runtime = branch
            .runtime
            .as_ref()
            .ok_or_else(|| format!("delegate branch {} is missing runtime", branch.id))?;
        let branch_step = WorkflowStep {
            id: branch.id.clone(),
            title: branch.title.clone(),
            kind: "runtime".to_string(),
            capability_id: String::new(),
            runtime: Some(runtime.clone()),
            delegate: None,
            loop_config: None,
            when: None,
            fail_when: None,
            candidate_action: String::new(),
            input: branch.input.clone(),
            execution_mode: "long_running".to_string(),
            risk_level: "local_write".to_string(),
            role_id: branch.role_id.clone(),
            approval_required: false,
            on_failure: String::new(),
            depends_on: Vec::new(),
        };
        let child_package = WorkflowPackage {
            steps: vec![branch_step],
            candidate: None,
            execution_policy: "strict".to_string(),
            entrypoints: Vec::new(),
            default_entrypoint: String::new(),
            default_exitpoint: String::new(),
            exits: Vec::new(),
            ..package.clone()
        };
        let child_input = workflow_child_input(workflow_input, parent_run, &self.ledger)?;
        let child_run = match self.ledger.get_run(&child_run_id)? {
            Some(existing) => existing,
            None => self.start_delegated(
                "local-agent",
                &child_package,
                &request_id,
                // 同 loop：strict 单步骤子包不继承父运行的入口/出口选择。
                &child_input,
                &parent_run.run_id,
            )?,
        };
        Ok((child_package, child_run, child_input))
    }

    /// 收一条分支的结果：成功时取它的步骤输出，失败时带上错误。
    fn collect_delegate_branch(
        &self,
        branch: &super::WorkflowDelegateBranch,
        run: LocalRun,
    ) -> Result<DelegateBranchResult, Box<dyn Error>> {
        let status = run.status.clone();
        let output = if status == LocalRunStatus::Succeeded {
            delegate_branch_output(&run, &self.ledger)?
        } else {
            Value::Null
        };
        let failure = if status == LocalRunStatus::Succeeded {
            String::new()
        } else if run.error.trim().is_empty() {
            format!("{}: {status:?}", branch.id)
        } else {
            format!("{}: {}", branch.id, run.error)
        };
        Ok(DelegateBranchResult {
            status: status.clone(),
            failure,
            json: serde_json::json!({
                "branch_id": branch.id,
                "role_id": branch.role_id,
                "run_id": run.run_id,
                "status": status,
                "output": output,
            }),
            artifacts: run.artifacts,
        })
    }

    /// 校验分支结果并把整步收成一次执行产出。
    #[allow(clippy::too_many_arguments)]
    fn finish_delegate_step(
        &self,
        parent_run: &LocalRun,
        step: &WorkflowStep,
        delegate: &super::WorkflowDelegate,
        results: Vec<Value>,
        artifacts: Vec<LocalRunArtifact>,
        succeeded: u32,
        failures: Vec<String>,
    ) -> Result<WorkflowStepOutcome, Box<dyn Error>> {
        let required = if delegate.min_succeeded == 0 {
            delegate.branches.len() as u32
        } else {
            delegate.min_succeeded
        };
        self.append_event(
            parent_run,
            step,
            RuntimeEventType::Progress,
            serde_json::json!({
                "delegate_id": step.id,
                "branches": delegate.branches.len(),
                "succeeded": succeeded,
                "required": required,
            }),
        )?;
        if succeeded < required {
            return Err(format!(
                "workflow delegate {} needs {} successful branch(es) but got {}: {}",
                step.id,
                required,
                succeeded,
                failures.join("; ")
            )
            .into());
        }
        Ok(WorkflowStepOutcome::Execution(WorkflowStepExecution {
            output: serde_json::json!({
                "delegate_id": step.id,
                "branches": results,
                "succeeded": succeeded,
            }),
            artifacts: artifacts
                .into_iter()
                .map(local_artifact_to_output)
                .collect(),
            usage: None,
        }))
    }

    /// 用户主动暂停。
    ///
    /// 语义边界：只在**步骤边界**生效，不打断正在执行的步骤——打断需要 kill
    /// Runtime 进程，成本高且中途状态不可控。所以暂停只是把运行标成
    /// `Waiting + pause_kind=User`，下一个步骤开始前由 `run_ready` 提前返回。
    pub(crate) fn pause(&self, mut run: LocalRun) -> Result<LocalRun, Box<dyn Error>> {
        self.require_runner_ownership(&run)?;
        if run.status.is_terminal() {
            return Err(format!("workflow run already finished: {}", run.run_id).into());
        }
        if run.status == LocalRunStatus::Waiting && !run.pause_kind.is_user_pause() {
            return Err(format!(
                "workflow run is waiting for {:?}, not paused by user: {}",
                run.pause_kind, run.run_id
            )
            .into());
        }
        run.status = LocalRunStatus::Waiting;
        run.pause_kind = RunPauseKind::User;
        run.updated_at = timestamp();
        self.persist_run(&mut run)?;
        self.append_run_event(
            &run,
            RuntimeEventType::Progress,
            serde_json::json!({ "paused_by": "user" }),
        )?;
        Ok(run)
    }

    /// 恢复一个被用户暂停的运行。
    ///
    /// 只接受 `pause_kind = User`：等审批、等反馈、等外部信号的运行各有自己的
    /// 恢复入口，用 resume 绕过它们等于跳过了本该发生的确认。
    pub(crate) fn resume_from_pause(&self, mut run: LocalRun) -> Result<LocalRun, Box<dyn Error>> {
        self.require_runner_ownership(&run)?;
        if run.status != LocalRunStatus::Waiting || !run.pause_kind.is_user_pause() {
            return Err(format!("workflow run is not paused by user: {}", run.run_id).into());
        }
        run.status = LocalRunStatus::Queued;
        run.pause_kind = RunPauseKind::None;
        run.updated_at = timestamp();
        self.persist_run(&mut run)?;
        self.append_run_event(
            &run,
            RuntimeEventType::Progress,
            serde_json::json!({ "resumed_by": "user" }),
        )?;
        Ok(run)
    }

    /// 不带步骤的运行级事件（暂停/恢复这类不归属任何步骤的动作）。
    fn append_run_event(
        &self,
        run: &LocalRun,
        event_type: RuntimeEventType,
        payload: Value,
    ) -> Result<(), Box<dyn Error>> {
        let sequence = self.ledger.next_runtime_sequence(&run.run_id)?;
        self.ledger.append_event(&RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("{}:run:{sequence}", run.run_id),
            run_id: run.run_id.clone(),
            step_id: String::new(),
            capability_id: String::new(),
            sequence,
            occurred_at: timestamp(),
            provider: run.runtime_provider.clone(),
            event_type,
            payload,
        })?;
        Ok(())
    }

    /// 重置一个步骤，让它和它的下游重新执行。
    ///
    /// 只重置目标步骤 + 沿 `depends_on` 反向传播到的下游：
    /// - 已经成功、且与目标无依赖关系的分支不动（重跑它会浪费已完成的工作）；
    /// - 目标步骤的审批记录一并清除（改了输入就该重新确认）；
    /// - 已终结的运行不能被重试，必须先重新入队（否则台账里会出现
    ///   「成功过又被改成排队」这种自相矛盾的记录）。
    pub(crate) fn retry_step(
        &self,
        mut run: LocalRun,
        step_id: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.require_runner_ownership(&run)?;
        if run.awaits_delivery_reconciliation()
            || self.ledger.requires_mission_delivery_reconciliation(&run)?
        {
            return Err(LocalRun::DELIVERY_UNCERTAIN.into());
        }
        self.recover_codex_receipts(&mut run)?;
        let step_id = step_id.trim();
        if step_id.is_empty() {
            return Err("retry_step requires a step id".into());
        }
        if !run.steps.iter().any(|step| step.step_id == step_id) {
            return Err(format!("workflow run has no step: {step_id}").into());
        }
        // 运行还在跑的时候重置步骤会和执行线程打架：让用户先暂停或取消。
        if run.status == LocalRunStatus::Running {
            return Err(format!(
                "cannot retry a step while the run is executing: {}",
                run.run_id
            )
            .into());
        }

        // 用包的依赖图算「需要重置的集合」。
        //
        // 包读不到时（已被卸载/版本已换）保守退化：重置目标步骤**及其之后的所有步骤**。
        // 不能只重置目标——那会留下「输入已变、下游却还是旧状态」的不一致组合，
        // 下游会拿着过期的上游输出继续跑。多重置几步是可接受的代价，不一致不是。
        let (targets, degraded) = match self.load_package_for_run(&run) {
            Ok(package) => (downstream_chain(&package.steps, step_id), false),
            Err(_) => {
                let mut from_target = std::collections::BTreeSet::new();
                let mut seen_target = false;
                for step in &run.steps {
                    if step.step_id == step_id {
                        seen_target = true;
                    }
                    if seen_target {
                        from_target.insert(step.step_id.clone());
                    }
                }
                (from_target, true)
            }
        };

        let mut reset = 0u32;
        for step in run.steps.iter_mut() {
            if !targets.contains(&step.step_id) {
                continue;
            }
            step.status = LocalStepStatus::Pending;
            step.started_at = String::new();
            step.finished_at = String::new();
            step.error = String::new();
            // Attempt IDs also bind immutable provider receipts. Never reuse an
            // ID after retry, including a restart between receipt and outcome.
            reset += 1;
        }
        // 目标步骤与下游的审批记录作废：输入变了，之前的批准不再适用。
        for approval in &mut run.approvals {
            if targets
                .iter()
                .any(|id| approval.approval_id == workflow_approval_id(&run.run_id, id))
            {
                approval.status = LocalApprovalStatus::Pending;
            }
        }
        run.error.clear();
        run.pause_kind = RunPauseKind::None;
        run.status = LocalRunStatus::Queued;
        run.current_step_id.clear();
        run.updated_at = timestamp();
        self.persist_run(&mut run)?;
        self.append_run_event(
            &run,
            RuntimeEventType::Progress,
            serde_json::json!({
                "retry_from": step_id,
                "reset_steps": targets.iter().cloned().collect::<Vec<_>>(),
                "reset_count": reset,
                // 包已不可读时用的是保守策略：重置目标之后的所有步骤。
                "degraded": degraded,
            }),
        )?;
        Ok(run)
    }

    fn recover_codex_receipts(&self, run: &mut LocalRun) -> Result<(), Box<dyn Error>> {
        for step in &run.steps {
            for attempt in 1..=step.attempt {
                let identity = format!("{}:{}:{attempt}", run.run_id, step.step_id);
                if let Some(recovered) = crate::runtime::codex_usage_delivery::recover(
                    &self.ledger,
                    &crate::runtime::codex_usage::default_root(),
                    &identity,
                    &run.run_id,
                    &step.step_id,
                    attempt,
                )? {
                    run.usage = recovered.usage;
                }
            }
        }
        Ok(())
    }

    /// 读回运行对应的包；包缺失或已卸载时返回错误，由调用方退化处理。
    fn load_package_for_run(&self, run: &LocalRun) -> Result<WorkflowPackage, Box<dyn Error>> {
        let interaction = self
            .ledger
            .get_interaction(&run.interaction_id)?
            .ok_or("workflow run interaction is missing")?;
        crate::workflow::WorkflowStore::open_default()?.load_for_run_interaction(&interaction)
    }

    pub(crate) fn reject_step(
        &self,
        mut run: LocalRun,
        step_id: &str,
    ) -> Result<LocalRun, Box<dyn Error>> {
        self.require_runner_ownership(&run)?;
        if run.current_step_id != step_id {
            return Err(
                format!("workflow run is not waiting for approval on step {step_id}").into(),
            );
        }
        let approval = run
            .approvals
            .iter_mut()
            .find(|approval| approval.approval_id == workflow_approval_id(&run.run_id, step_id))
            .ok_or("workflow step has no approval record")?;
        if approval.status != LocalApprovalStatus::Pending {
            return Err(format!("workflow approval for {step_id} is not pending").into());
        }
        approval.status = LocalApprovalStatus::Rejected;
        if let Some(step) = run.steps.iter_mut().find(|step| step.step_id == step_id) {
            step.status = LocalStepStatus::Canceled;
            step.finished_at = timestamp();
            step.error = "approval rejected".to_string();
        }
        run.status = LocalRunStatus::Canceled;
        run.error = format!("workflow approval rejected for {step_id}");
        run.current_step_id.clear();
        run.updated_at = timestamp();
        self.persist_run(&mut run)?;
        self.append_approval_event(&run, step_id, "rejected")?;
        Ok(run)
    }

    pub(crate) fn cancel(&self, run: LocalRun, reason: &str) -> Result<LocalRun, Box<dyn Error>> {
        self.require_runner_ownership(&run)?;
        let canceled_at = timestamp();
        #[cfg(test)]
        CANCEL_BEFORE_UPDATE.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        let (run, changed) = crate::runtime::codex_usage_delivery::update_caller(
            &self.ledger,
            &run.run_id,
            |run| {
                if require_runner_owned_source(run).is_err() {
                    return false;
                }
                if run.status.is_terminal() {
                    return false;
                }
                for step in &mut run.steps {
                    if matches!(
                        step.status,
                        LocalStepStatus::Succeeded
                            | LocalStepStatus::Failed
                            | LocalStepStatus::Canceled
                    ) {
                        continue;
                    }
                    step.status = LocalStepStatus::Canceled;
                    step.finished_at = canceled_at.clone();
                    step.error = reason.to_string();
                }
                for approval in &mut run.approvals {
                    if approval.status == LocalApprovalStatus::Pending {
                        approval.status = LocalApprovalStatus::Interrupted;
                    }
                }
                run.status = LocalRunStatus::Canceled;
                run.error = reason.to_string();
                run.current_step_id.clear();
                run.updated_at = canceled_at.clone();
                true
            },
        )?;
        // A source can change after entry validation. The transactional no-op
        // must remain a refusal, without appending a cancellation event.
        require_runner_owned_source(&run)?;
        #[cfg(test)]
        CANCEL_AFTER_UPDATE.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        if !changed {
            return Ok(run);
        }
        // update_caller atomically queued the latest cancellation projection.
        let sequence = self.ledger.next_runtime_sequence(&run.run_id)?;
        self.ledger.append_event(&RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("{}:workflow:{sequence}", run.run_id),
            run_id: run.run_id.clone(),
            step_id: "workflow".to_string(),
            capability_id: String::new(),
            sequence,
            occurred_at: canceled_at,
            provider: run.runtime_provider.clone(),
            event_type: RuntimeEventType::Error,
            payload: serde_json::json!({"canceled": true, "reason": reason}),
        })?;
        Ok(run)
    }

    fn append_event(
        &self,
        run: &LocalRun,
        step: &WorkflowStep,
        event_type: RuntimeEventType,
        payload: Value,
    ) -> Result<(), Box<dyn Error>> {
        let sequence = self.ledger.next_runtime_sequence(&run.run_id)?;
        self.ledger.append_event(&RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("{}:{}:{sequence}", run.run_id, step.id),
            run_id: run.run_id.clone(),
            step_id: step.id.clone(),
            capability_id: step.capability_id.clone(),
            sequence,
            occurred_at: timestamp(),
            provider: run
                .steps
                .iter()
                .find(|state| state.step_id == step.id)
                .map(|state| &state.runtime_provider)
                .filter(|provider| {
                    matches!(
                        provider.as_str(),
                        "acp.claude" | "acp.opencode" | "acp.deepseek-harness"
                    )
                })
                .unwrap_or(&run.runtime_provider)
                .clone(),
            event_type,
            payload,
        })?;
        Ok(())
    }

    fn require_runner_ownership(&self, run: &LocalRun) -> Result<(), Box<dyn Error>> {
        require_runner_owned_source(run)?;
        if let Some(current) = self.ledger.get_run(&run.run_id)? {
            require_runner_owned_source(&current)?;
        }
        Ok(())
    }

    fn persist_run(&self, run: &mut LocalRun) -> Result<(), Box<dyn Error>> {
        self.require_runner_ownership(run)?;
        if let Err(error) = self.ledger.save_run(run) {
            if error.to_string() == "terminal local run status cannot be changed" {
                if let Some(existing) = self.ledger.get_run(&run.run_id)? {
                    if existing.status == LocalRunStatus::Canceled {
                        *run = existing;
                        return Ok(());
                    }
                }
            }
            return Err(error);
        }
        crate::agent_core_service::AgentCoreRunRecorder::with_ledger(self.ledger.clone())
            .project(run)?;
        Ok(())
    }

    fn append_approval_event(
        &self,
        run: &LocalRun,
        step_id: &str,
        decision: &str,
    ) -> Result<(), Box<dyn Error>> {
        let step = run
            .steps
            .iter()
            .find(|step| step.step_id == step_id)
            .ok_or("workflow step state is missing")?;
        let sequence = self.ledger.next_runtime_sequence(&run.run_id)?;
        self.ledger.append_event(&RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("{}:{}:{sequence}", run.run_id, step.step_id),
            run_id: run.run_id.clone(),
            step_id: step.step_id.clone(),
            capability_id: step.capability_id.clone(),
            sequence,
            occurred_at: timestamp(),
            provider: run.runtime_provider.clone(),
            event_type: RuntimeEventType::ApprovalResolved,
            payload: serde_json::json!({ "decision": decision }),
        })?;
        Ok(())
    }
}

// Deterministic scheduling at the actual cancel entry/commit boundary. Never
// enabled by environment variables in production builds.
#[cfg(test)]
thread_local! {
    static CANCEL_BEFORE_UPDATE:std::cell::RefCell<Option<Box<dyn FnOnce()>>>=const {std::cell::RefCell::new(None)};
    static CANCEL_AFTER_UPDATE:std::cell::RefCell<Option<Box<dyn FnOnce()>>>=const {std::cell::RefCell::new(None)};
}

fn requirement_satisfied(requirement: &str, seed_artifacts: &[String], input: &Value) -> bool {
    if seed_artifacts.iter().any(|item| item == requirement) {
        return true;
    }
    let requirement = requirement.trim();
    let facts = input
        .get("facts")
        .or_else(|| input.get("workflow_facts"))
        .and_then(Value::as_object);
    if facts
        .and_then(|facts| facts.get(requirement))
        .is_some_and(|value| value.as_bool().unwrap_or(!value.is_null()))
    {
        return true;
    }
    let aliases = match requirement {
        "project" => &["project", "project_root", "repository_root"][..],
        "workspace" => &["workspace", "workspace_root", "project_root"][..],
        _ => &[requirement][..],
    };
    aliases.iter().any(|key| {
        input
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    })
}

/// Persist only explicitly declared, validated business JSON. The model cannot
/// supply a host path, digest or artifact receipt. Each revision has its own URI.
fn register_runtime_report(
    ledger: &LocalRunLedger,
    package: &WorkflowPackage,
    run_id: &str,
    step: &WorkflowStep,
    mut execution: WorkflowStepExecution,
) -> Result<WorkflowStepExecution, Box<dyn Error>> {
    let Some(runtime) = step
        .runtime
        .as_ref()
        .filter(|r| !r.output_artifact.is_empty())
    else {
        return Ok(execution);
    };
    let definition = package
        .artifacts
        .iter()
        .find(|a| {
            a.id == runtime.output_artifact
                && a.validation == "strict"
                && a.schema == runtime.result_schema
        })
        .ok_or("workflow runtime output_artifact contract is missing")?;
    let report = execution
        .output
        .get("report")
        .ok_or("workflow runtime report is missing")?;
    let bytes = serde_json::to_vec(report)?;
    if !execution.artifacts.is_empty()
        || bytes.len() as u64 > definition.max_bytes
        || !super::ai_service::validated_schema(package, &definition.schema)?.is_valid(report)
    {
        return Err(format!("invalid runtime artifact {}", definition.id).into());
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let scope = format!("{:x}", Sha256::digest(run_id.as_bytes()));
    let dir = ledger
        .path()
        .parent()
        .ok_or("workflow ledger has no parent")?
        .join("workflow-artifacts")
        .join(scope);
    std::fs::create_dir_all(&dir)?;
    let path = std::path::absolute(dir.join(format!("{digest}.json")))?;
    crate::store::atomic_file::atomic_write(&path, &bytes)?;
    execution.artifacts.push(WorkflowArtifactOutput {
        artifact_id: definition.id.clone(),
        artifact_type: definition.artifact_type.clone(),
        name: definition.name.clone(),
        uri: path.to_string_lossy().into_owned(),
        sha256: digest,
        size_bytes: bytes.len() as u64,
    });
    Ok(execution)
}

fn normalize_artifacts(
    package: &WorkflowPackage,
    step: &WorkflowStep,
    artifacts: &[WorkflowArtifactOutput],
    candidate: Option<&Value>,
) -> Result<Vec<LocalRunArtifact>, Box<dyn Error>> {
    let mut normalized = Vec::new();
    for artifact in artifacts {
        if artifact.artifact_type.trim().is_empty() {
            return Err(
                format!("workflow step {} returned an empty artifact type", step.id).into(),
            );
        }
        let definition = if artifact.artifact_id.trim().is_empty() {
            package
                .artifacts
                .iter()
                .find(|definition| definition.artifact_type == artifact.artifact_type)
        } else {
            package
                .artifacts
                .iter()
                .find(|definition| definition.id == artifact.artifact_id)
        }
        .ok_or_else(|| {
            format!(
                "workflow step {} returned an artifact not declared by the package: {}",
                step.id,
                if artifact.artifact_id.trim().is_empty() {
                    artifact.artifact_type.as_str()
                } else {
                    artifact.artifact_id.as_str()
                }
            )
        })?;
        if definition.artifact_type != artifact.artifact_type {
            return Err(format!(
                "workflow step {} artifact {} type does not match package declaration",
                step.id, definition.id
            )
            .into());
        }
        let normalized_artifact = LocalRunArtifact {
            artifact_id: definition.id.clone(),
            artifact_type: definition.artifact_type.clone(),
            name: if artifact.name.trim().is_empty() {
                definition.name.clone()
            } else {
                artifact.name.clone()
            },
            uri: artifact.uri.clone(),
            sha256: artifact.sha256.clone(),
            size_bytes: artifact.size_bytes,
        };
        validate_artifact_contract(package, definition, &normalized_artifact)?;
        validate_candidate_artifact_binding(definition, &normalized_artifact, candidate)?;
        normalized.push(normalized_artifact);
    }
    Ok(normalized)
}

fn validate_candidate_artifact_binding(
    definition: &super::WorkflowArtifact,
    artifact: &LocalRunArtifact,
    candidate: Option<&Value>,
) -> Result<(), Box<dyn Error>> {
    let Some(candidate) = candidate else {
        return Ok(());
    };
    let candidate_id = candidate
        .get("candidate_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let candidate_commit = candidate
        .get("commit_sha")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let candidate_tree = candidate
        .get("tree_digest")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(path) = artifact_path(&artifact.uri) else {
        return Ok(());
    };
    let Ok(instance) = serde_json::from_slice::<Value>(&std::fs::read(path)?) else {
        return Ok(());
    };
    let binding_required = matches!(
        definition.artifact_type.as_str(),
        "wechat_preview" | "wechat_experience_version" | "acceptance_report" | "release_record"
    );
    let artifact_candidate = instance.get("candidate_id").and_then(Value::as_str);
    let artifact_commit = instance.get("commit_sha").and_then(Value::as_str);
    let artifact_tree = instance.get("tree_digest").and_then(Value::as_str);
    if binding_required
        && (artifact_candidate.is_none() || artifact_commit.is_none() || artifact_tree.is_none())
    {
        return Err(format!(
            "workflow artifact {} must bind candidate_id, commit_sha and tree_digest",
            definition.id
        )
        .into());
    }
    if artifact_candidate.is_some_and(|value| value != candidate_id) {
        return Err(format!(
            "workflow artifact {} candidate_id does not match the frozen candidate",
            definition.id
        )
        .into());
    }
    if artifact_commit.is_some_and(|value| value != candidate_commit) {
        return Err(format!(
            "workflow artifact {} commit_sha does not match the frozen candidate",
            definition.id
        )
        .into());
    }
    if artifact_tree.is_some_and(|value| value != candidate_tree) {
        return Err(format!(
            "workflow artifact {} tree_digest does not match the frozen candidate",
            definition.id
        )
        .into());
    }
    if definition.artifact_type == "acceptance_report" {
        validate_acceptance_attestation(&instance)?;
    }
    Ok(())
}

fn validate_acceptance_attestation(instance: &Value) -> Result<(), Box<dyn Error>> {
    if instance.get("passed").and_then(Value::as_bool) != Some(true) {
        return Ok(());
    }
    let tester_id = instance
        .get("tester_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if tester_id.is_empty() {
        return Err("passed acceptance report must include tester_id".into());
    }
    let signature = instance
        .get("evidence_signature")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !signature.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err(
            "passed acceptance report must include evidence_signature=sha256:<64 hex chars>".into(),
        );
    }
    let chain = instance
        .get("responsibility_chain")
        .and_then(Value::as_array)
        .filter(|chain| !chain.is_empty())
        .ok_or("passed acceptance report must include responsibility_chain")?;
    for (index, actor) in chain.iter().enumerate() {
        let actor = actor
            .as_object()
            .ok_or_else(|| format!("acceptance responsibility_chain[{index}] must be an object"))?;
        for field in ["actor_id", "role", "action", "occurred_at"] {
            if actor
                .get(field)
                .and_then(Value::as_str)
                .is_none_or(|value| value.trim().is_empty())
            {
                return Err(
                    format!("acceptance responsibility_chain[{index}] is missing {field}").into(),
                );
            }
        }
    }
    let evidence_paths = instance
        .get("evidence_paths")
        .and_then(Value::as_array)
        .ok_or("acceptance report evidence_paths must be an array")?;
    let expected = evidence_manifest_signature(evidence_paths)?;
    if !signature.eq_ignore_ascii_case(&expected) {
        return Err("acceptance evidence_signature does not match evidence_paths".into());
    }
    Ok(())
}

fn evidence_manifest_signature(paths: &[Value]) -> Result<String, Box<dyn Error>> {
    let mut entries = Vec::new();
    for value in paths {
        let raw = value
            .as_str()
            .ok_or("acceptance evidence_paths entries must be strings")?
            .trim();
        if raw.is_empty() {
            return Err("acceptance evidence_paths entries cannot be empty".into());
        }
        let path = PathBuf::from(raw);
        let canonical = path
            .canonicalize()
            .map_err(|error| format!("acceptance evidence file is unavailable: {raw}: {error}"))?;
        let digest = Sha256::digest(std::fs::read(&canonical)?);
        // The producer signs the normalized artifact path, while the Agent
        // reads the canonical target to prevent a missing/deleted evidence
        // file from passing verification. Strip Windows' extended prefix so
        // the digest is stable across Go and Rust path APIs.
        let canonical_text = canonical.to_string_lossy().to_string();
        let normalized_path = canonical_text
            .strip_prefix(r"\\?\")
            .unwrap_or(&canonical_text)
            .to_string();
        entries.push(format!("{}|{:x}", normalized_path, digest));
    }
    if entries.is_empty() {
        return Err("acceptance report must include at least one evidence file".into());
    }
    entries.sort();
    Ok(format!(
        "sha256:{:x}",
        Sha256::digest(entries.join("\n").as_bytes())
    ))
}

/// A step opts into degradation with `on_failure: "continue"`. The failure then
/// stops the step instead of the run, so a workflow can keep producing its
/// deterministic output when an optional step (for example an AI insight) is
/// unavailable.
fn tolerates_failure(step: &WorkflowStep) -> bool {
    step.on_failure.trim().eq_ignore_ascii_case("continue")
}

fn degraded_failure_message(message: &str) -> String {
    format!("degraded after failure: {}", message.trim())
}

/// Recompute from durable attempt snapshots. Replay replaces one snapshot;
/// a new paid retry remains additive, even when it belongs to the same step.
/// Mixed/unknown currencies remain incomparable; a token count is not a price.
fn reconcile_step_usage(
    ledger: &LocalRunLedger,
    run_id: &str,
    step_id: &str,
    attempt: u32,
    usage: &LocalRunUsage,
) -> Result<LocalRunUsage, Box<dyn Error>> {
    let mut by_step = std::collections::BTreeMap::<(String, u64), LocalRunUsage>::new();
    for event in ledger.list_events(run_id)? {
        if let Some(value) = event
            .payload
            .get("runtime_usage")
            .filter(|value| !value.is_null())
        {
            let attempt = event
                .payload
                .get("runtime_attempt")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            by_step.insert(
                (event.step_id, attempt),
                serde_json::from_value(value.clone())?,
            );
        }
    }
    by_step.insert((step_id.to_string(), attempt as u64), usage.clone());
    let mut total = LocalRunUsage {
        input_tokens: 0,
        output_tokens: 0,
        estimated_cost: 0.0,
        currency: usage.currency.clone(),
        billing_owner: usage.billing_owner.clone(),
    };
    let comparable = by_step.values().all(|row| {
        !row.currency.trim().is_empty()
            && row.currency == usage.currency
            && row.estimated_cost.is_finite()
            && row.estimated_cost >= 0.0
    });
    for row in by_step.values() {
        total.input_tokens = total.input_tokens.saturating_add(row.input_tokens);
        total.output_tokens = total.output_tokens.saturating_add(row.output_tokens);
        if comparable {
            total.estimated_cost += row.estimated_cost;
        }
    }
    if !comparable {
        total.currency.clear();
        total.estimated_cost = 0.0;
    }
    if by_step
        .values()
        .any(|row| row.billing_owner != usage.billing_owner)
    {
        total.billing_owner = "mixed".into();
    }
    Ok(total)
}

fn step_failure(
    step: &WorkflowStep,
    condition_context: &Value,
    execution: &WorkflowStepExecution,
) -> Result<Option<String>, Box<dyn Error>> {
    let Some(condition) = step.fail_when.as_ref() else {
        return Ok(None);
    };
    let mut context = condition_context.clone();
    if let Some(steps) = context.get_mut("steps").and_then(Value::as_object_mut) {
        steps.insert(step.id.clone(), execution.output.clone());
    }
    if super::evaluate_condition(condition, &context)? {
        return Ok(Some(format!(
            "workflow step {} failed its fail_when condition",
            step.id
        )));
    }
    Ok(None)
}

fn validate_artifact_contract(
    package: &WorkflowPackage,
    definition: &super::WorkflowArtifact,
    artifact: &LocalRunArtifact,
) -> Result<(), Box<dyn Error>> {
    let path = artifact_path(&artifact.uri).ok_or_else(|| {
        format!(
            "workflow artifact {} requires a local file URI for validation",
            definition.id
        )
    })?;
    let metadata = std::fs::metadata(&path)?;
    if !metadata.is_file() {
        return Err(format!("workflow artifact {} is not a file", definition.id).into());
    }
    if metadata.len() > definition.max_bytes {
        return Err(format!(
            "workflow artifact {} exceeds max_bytes {}",
            definition.id, definition.max_bytes
        )
        .into());
    }
    if artifact.size_bytes != 0 && artifact.size_bytes != metadata.len() {
        return Err(format!(
            "workflow artifact {} size does not match the file",
            definition.id
        )
        .into());
    }
    if !definition.schema.trim().is_empty() {
        let root = package.source_root.canonicalize().map_err(|error| {
            format!(
                "workflow package root is unavailable for artifact {}: {error}",
                definition.id
            )
        })?;
        let schema_path = root.join(&definition.schema).canonicalize()?;
        if !schema_path.starts_with(&root) {
            return Err(format!(
                "workflow artifact {} schema escapes the package",
                definition.id
            )
            .into());
        }
        let schema: Value = serde_json::from_slice(&std::fs::read(&schema_path)?)?;
        let instance: Value = serde_json::from_slice(&std::fs::read(&path)?).map_err(|error| {
            format!(
                "workflow artifact {} must be valid JSON for schema validation: {error}",
                definition.id
            )
        })?;
        let validator = jsonschema::validator_for(&schema)?;
        let errors = validator
            .iter_errors(&instance)
            .map(|error| format!("{error} at {}", error.instance_path))
            .collect::<Vec<_>>();
        if !errors.is_empty() {
            let mode = if definition.validation == "advisory" {
                "advisory"
            } else {
                "strict"
            };
            let message = format!(
                "workflow artifact {} schema validation ({mode}) failed: {}",
                definition.id,
                errors.join("; ")
            );
            if mode == "advisory" {
                eprintln!("{message}");
            } else {
                return Err(message.into());
            }
        }
    }
    validate_artifact_digest(definition, &path, &artifact.sha256)
}

fn validate_artifact_digest(
    definition: &super::WorkflowArtifact,
    path: &std::path::Path,
    declared: &str,
) -> Result<(), Box<dyn Error>> {
    let declared = declared.trim();
    if declared.is_empty() {
        if definition.validation == "strict" {
            return Err(format!(
                "workflow artifact {} must include sha256 for strict validation",
                definition.id
            )
            .into());
        }
        return Ok(());
    }
    if declared.len() != 64 || !declared.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "workflow artifact {} sha256 must be a 64-character hexadecimal digest",
            definition.id
        )
        .into());
    }
    let actual = format!("{:x}", Sha256::digest(std::fs::read(path)?));
    if !actual.eq_ignore_ascii_case(declared) {
        return Err(format!(
            "workflow artifact {} sha256 does not match the file content",
            definition.id
        )
        .into());
    }
    Ok(())
}

pub(crate) fn artifact_path(uri: &str) -> Option<PathBuf> {
    let uri = uri.trim();
    if uri.is_empty() {
        return None;
    }
    if let Ok(parsed) = url::Url::parse(uri) {
        if parsed.scheme() == "file" {
            return parsed.to_file_path().ok();
        }
    }
    let path = PathBuf::from(uri);
    path.is_absolute().then_some(path)
}

fn merge_artifact(artifacts: &mut Vec<LocalRunArtifact>, artifact: LocalRunArtifact) {
    if let Some(existing) = artifacts
        .iter_mut()
        .find(|candidate| candidate.artifact_id == artifact.artifact_id)
    {
        *existing = artifact;
    } else {
        artifacts.push(artifact);
    }
}

/// 步骤输入的脱敏快照。
///
/// 目的不是完整留档，而是回答「这一步看到了什么」。凭据句柄、业务数据这类值
/// 不能落盘，所以只记键名、类型和规模——足以判断「它有没有拿到上游产物」，
/// 又不会把敏感内容写进台账。
fn summarize_step_input(input: &Value) -> Value {
    fn shape(value: &Value, depth: usize) -> Value {
        // 三层足够回答「这一步拿到了什么结构」；再深就与具体业务强耦合了。
        if depth > 3 {
            return Value::String("<nested>".to_string());
        }
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), shape(value, depth + 1)))
                    .collect(),
            ),
            Value::Array(items) => serde_json::json!({ "array_len": items.len() }),
            Value::String(text) => serde_json::json!({ "string_len": text.chars().count() }),
            Value::Number(number) => serde_json::json!({ "number": number.is_i64() }),
            Value::Bool(_) => serde_json::json!("boolean"),
            Value::Null => Value::Null,
        }
    }
    let mut summarized = shape(input, 0);
    // workflow_context 里的 steps 是上游输出，体积最大且已在别处留痕，只报键名。
    if let Some(context) = summarized
        .get_mut("workflow_context")
        .and_then(Value::as_object_mut)
    {
        if let Some(steps) = context.get_mut("steps").and_then(Value::as_object_mut) {
            for (_, value) in steps.iter_mut() {
                *value = Value::String("<upstream_output>".to_string());
            }
        }
    }
    summarized
}

/// 步骤实际用的 Runtime：执行器可能回填（例如 auto 解析成 codex），优先取回填值。
fn run_step_provider(run_id: &str, step: &WorkflowStep, ledger: &LocalRunLedger) -> String {
    ledger
        .get_run(run_id)
        .ok()
        .flatten()
        .and_then(|run| {
            run.steps
                .iter()
                .find(|item| item.step_id == step.id)
                .map(|item| item.runtime_provider.clone())
        })
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            step.runtime
                .as_ref()
                .map(|runtime| runtime.provider.clone())
                .unwrap_or_default()
        })
}

/// 从台账里读出某条运行的结构化证据（按步骤归拢）。
///
/// 证据写在 `tool_completed` 事件的 payload 里；这个函数把它抽成
/// 「step_id → evidence」的映射，供运行详情与审查台账直接消费。
pub(crate) fn collect_step_evidence(
    run_id: &str,
    ledger: &LocalRunLedger,
) -> Result<serde_json::Map<String, Value>, Box<dyn Error>> {
    let mut collected = serde_json::Map::new();
    for event in ledger.list_events(run_id)? {
        if event.event_type != RuntimeEventType::ToolCompleted {
            continue;
        }
        if let Some(evidence) = event.payload.get("evidence") {
            collected.insert(event.step_id, evidence.clone());
        }
    }
    Ok(collected)
}

/// 目标步骤 + 所有依赖它的下游（传递闭包）。
///
/// 依赖方向是「下游 `depends_on` 上游」，所以要反着找：谁依赖了 target。
fn downstream_chain(steps: &[WorkflowStep], target: &str) -> std::collections::BTreeSet<String> {
    fn collect(steps: &[WorkflowStep], out: &mut std::collections::BTreeMap<String, Vec<String>>) {
        for step in steps {
            out.entry(step.id.clone())
                .or_default()
                .extend(step.depends_on.iter().cloned());
            if let Some(loop_config) = step.loop_config.as_ref() {
                collect(&loop_config.steps, out);
            }
        }
    }
    let mut deps = std::collections::BTreeMap::new();
    collect(steps, &mut deps);

    let mut result = std::collections::BTreeSet::new();
    result.insert(target.to_string());
    // 反复扫到不再增长：图很小（步骤数 < 100），传递闭包直接迭代即可。
    loop {
        let before = result.len();
        for (step_id, dependencies) in &deps {
            if result.contains(step_id) {
                continue;
            }
            if dependencies
                .iter()
                .any(|dependency| result.contains(dependency))
            {
                result.insert(step_id.clone());
            }
        }
        if result.len() == before {
            break;
        }
    }
    result
}

/// 子运行用的输入：剥掉父运行的入口/出口选择。
///
/// 为什么必须剥：loop 与 delegate 会造一个 `execution_policy: "strict"` 的单步骤子包，
/// 但把父运行的完整 input 原样传下去。而 segmented 父包的 input 里带着
/// `execution: { entrypoint, exitpoint }`，strict 子包一看到它就拒绝启动
/// （"strict workflow does not allow selecting entrypoint or exitpoint"）。
///
/// 结果是：任何 segmented 包只要用户选了非默认入口，内部的 loop 或 delegate 必然失败。
/// 子包只有一个步骤、没有入口出口可言，这类选择对它是噪声，应当剥掉。
fn without_execution_selection(input: &Value) -> Value {
    let mut value = input.clone();
    let Some(object) = value.as_object_mut() else {
        return value;
    };
    object.remove("execution");
    object.remove("entrypoint");
    object.remove("exitpoint");
    if let Some(context) = object
        .get_mut("workflow_context")
        .and_then(Value::as_object_mut)
    {
        context.remove("execution");
    }
    value
}

/// 推送「运行失败」到外部通道。
///
/// 与审批推送同样的约束：独立线程、失败不上抛。运行已经失败了，
/// 通知再抛错只会掩盖真正的失败原因。
fn notify_run_failed(package: &WorkflowPackage, run: &LocalRun, step: &WorkflowStep, error: &str) {
    let run_id = run.run_id.clone();
    let workflow_name = package.name.clone();
    let step_title = step.title.clone();
    let error = error.to_string();
    let _ = std::thread::Builder::new()
        .name("himind-notify".to_string())
        .spawn(move || {
            let note = crate::notification_channels::run_failed_notification(
                &run_id,
                &workflow_name,
                &step_title,
                &error,
            );
            crate::notification_channels::dispatch(&note);
        });
}

fn loop_iteration_output(run: &LocalRun, ledger: &LocalRunLedger) -> Result<Value, Box<dyn Error>> {
    let mut steps = serde_json::Map::new();
    for event in ledger.list_events(&run.run_id)? {
        if event.event_type != RuntimeEventType::ToolCompleted {
            continue;
        }
        if let Some(output) = event.payload.get("output") {
            steps.insert(event.step_id, output.clone());
        }
    }
    Ok(serde_json::json!({
        "run_id": run.run_id,
        "status": run.status,
        "steps": steps,
        "artifacts": run.artifacts,
    }))
}

/// 汇总一条被委派子运行的产出。
///
/// 与 loop 的 `loop_iteration_output` 同一口径：只取 ToolCompleted 事件里的输出，
/// 不把子运行的完整事件流塞进父步骤输出。
fn delegate_branch_output(
    run: &LocalRun,
    ledger: &LocalRunLedger,
) -> Result<Value, Box<dyn Error>> {
    let mut steps = serde_json::Map::new();
    for event in ledger.list_events(&run.run_id)? {
        if event.event_type != RuntimeEventType::ToolCompleted {
            continue;
        }
        if let Some(output) = event.payload.get("output") {
            steps.insert(event.step_id, output.clone());
        }
    }
    Ok(serde_json::json!({
        "run_id": run.run_id,
        "status": run.status,
        "steps": steps,
    }))
}

fn local_artifact_to_output(artifact: LocalRunArtifact) -> WorkflowArtifactOutput {
    WorkflowArtifactOutput {
        artifact_id: artifact.artifact_id,
        artifact_type: artifact.artifact_type,
        name: artifact.name,
        uri: artifact.uri,
        sha256: artifact.sha256,
        size_bytes: artifact.size_bytes,
    }
}

fn validate_required_artifacts(
    package: &WorkflowPackage,
    run: &LocalRun,
) -> Result<(), Box<dyn Error>> {
    let missing = package
        .artifacts
        .iter()
        .filter(|artifact| artifact.required)
        .filter(|artifact| {
            !run.artifacts
                .iter()
                .any(|candidate| candidate.artifact_id == artifact.id)
        })
        .map(|artifact| artifact.id.as_str())
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "workflow completed without required artifacts: {}",
        missing.join(", ")
    )
    .into())
}

pub(crate) fn verify_run(
    package: &WorkflowPackage,
    run: &LocalRun,
) -> Result<WorkflowRunVerification, Box<dyn Error>> {
    package.validate().map_err(std::io::Error::other)?;
    validate_required_artifacts(package, run)?;
    let candidate = package
        .candidate
        .as_ref()
        .map(|policy| {
            let artifact = run
                .artifacts
                .iter()
                .find(|artifact| artifact.artifact_id == policy.artifact_id)
                .ok_or_else(|| {
                    format!(
                        "workflow run is missing candidate artifact {}",
                        policy.artifact_id
                    )
                })?;
            super::read_candidate(&artifact.uri)
        })
        .transpose()?;
    let candidate_id = candidate
        .as_ref()
        .and_then(|candidate| candidate.get("candidate_id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let commit_sha = candidate
        .as_ref()
        .and_then(|candidate| candidate.get("commit_sha"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let tree_digest = candidate
        .as_ref()
        .and_then(|candidate| candidate.get("tree_digest"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let package_digest = if package.source_root.is_dir() {
        super::store::package_digest(&package.source_root)?
    } else {
        String::new()
    };
    let (signature_key_id, signature_algorithm) = if package.source_root.is_dir() {
        super::store::package_signature_identity(&package.source_root)?.unwrap_or_default()
    } else {
        (String::new(), String::new())
    };
    if package
        .candidate
        .as_ref()
        .is_some_and(|policy| policy.required)
        && (candidate_id.is_empty() || commit_sha.is_empty() || tree_digest.is_empty())
    {
        return Err("workflow candidate identity is incomplete".into());
    }

    let mut artifacts = Vec::new();
    for artifact in &run.artifacts {
        let definition = package
            .artifacts
            .iter()
            .find(|definition| definition.id == artifact.artifact_id)
            .ok_or_else(|| {
                format!(
                    "workflow run contains undeclared artifact {}",
                    artifact.artifact_id
                )
            })?;
        if definition.artifact_type != artifact.artifact_type {
            return Err(format!(
                "workflow artifact {} type does not match package declaration",
                artifact.artifact_id
            )
            .into());
        }
        validate_artifact_contract(package, definition, artifact)?;
        validate_candidate_artifact_binding(definition, artifact, candidate.as_ref())?;
        let candidate_bound = !candidate_id.is_empty()
            && matches!(
                definition.artifact_type.as_str(),
                "wechat_preview"
                    | "wechat_experience_version"
                    | "acceptance_report"
                    | "release_record"
            );
        artifacts.push(WorkflowArtifactVerification {
            artifact_id: artifact.artifact_id.clone(),
            artifact_type: artifact.artifact_type.clone(),
            uri: artifact.uri.clone(),
            sha256: artifact.sha256.clone(),
            size_bytes: artifact.size_bytes,
            schema_validation: definition.validation.clone(),
            candidate_bound,
        });
    }
    Ok(WorkflowRunVerification {
        workflow_id: package.id.clone(),
        run_id: run.run_id.clone(),
        package_digest,
        signature_key_id,
        signature_algorithm,
        candidate_id,
        commit_sha,
        tree_digest,
        artifacts,
    })
}

fn workflow_context_value(
    package: &WorkflowPackage,
    run: &LocalRun,
    workflow_input: &Value,
    ledger: &LocalRunLedger,
    loop_context: Option<&Value>,
) -> Result<Value, Box<dyn Error>> {
    let mut output_map = serde_json::Map::new();
    for event in ledger.list_events(&run.run_id)? {
        if event.event_type != RuntimeEventType::ToolCompleted {
            continue;
        }
        if let Some(output) = event.payload.get("output") {
            output_map.insert(event.step_id, output.clone());
        }
    }
    let candidate = package
        .candidate
        .as_ref()
        .and_then(|policy| {
            run.artifacts
                .iter()
                .find(|artifact| artifact.artifact_id == policy.artifact_id)
        })
        .map(|artifact| super::read_candidate(&artifact.uri))
        .transpose()?;
    let mut loops = workflow_input
        .get("_workflow_parent_loops")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(loop_context) = loop_context {
        if let Some(loop_id) = loop_context.get("id").and_then(Value::as_str) {
            loops.insert(loop_id.to_string(), loop_context.clone());
        }
    }
    let mut public_input = workflow_input.clone();
    let parent_steps = public_input
        .as_object_mut()
        .and_then(|input| input.remove("_workflow_parent_steps"))
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    Ok(serde_json::json!({
        "workflow": {
            "id": package.id,
            "version": package.version,
        },
        "input": public_input,
        "steps": output_map,
        // Loop / Delegate child runs get an explicit, immutable projection of completed
        // parent steps. Keep it separate from this run's own `steps` namespace.
        "parent_steps": parent_steps,
        "candidate": candidate,
        "loops": loops,
        "artifacts": run.artifacts,
        "run": {
            "run_id": run.run_id,
            "status": run.status,
            "workspace_ref": run.workspace_ref,
        }
    }))
}

/// Child runs need the parent's completed outputs (review report / confirmed plan),
/// but must not inherit execution selection or let caller-supplied reserved data win.
fn workflow_child_input(
    workflow_input: &Value,
    parent_run: &LocalRun,
    ledger: &LocalRunLedger,
) -> Result<Value, Box<dyn Error>> {
    let mut input = without_execution_selection(workflow_input);
    let mut parent_steps = input
        .as_object_mut()
        .and_then(|object| object.remove("_workflow_parent_steps"))
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    for event in ledger.list_events(&parent_run.run_id)? {
        if event.event_type != RuntimeEventType::ToolCompleted {
            continue;
        }
        if let Some(output) = event.payload.get("output") {
            parent_steps.insert(event.step_id, output.clone());
        }
    }
    input["_workflow_parent_steps"] = Value::Object(parent_steps);
    Ok(input)
}

/// Approval UI evidence is opt-in by dependency: only completed direct prerequisites
/// of this approval step are exposed, never unrelated run outputs.
fn approval_dependency_outputs(step: &WorkflowStep, context: &Value) -> Value {
    let Some(outputs) = context.get("steps").and_then(Value::as_object) else {
        return Value::Object(serde_json::Map::new());
    };
    let mut evidence = serde_json::Map::new();
    for dependency in &step.depends_on {
        if let Some(output) = outputs.get(dependency) {
            evidence.insert(dependency.clone(), output.clone());
        }
    }
    Value::Object(evidence)
}

fn execution_input_from_context(
    package: &WorkflowPackage,
    run: &LocalRun,
    workflow_input: &Value,
    workflow_context: &Value,
    step: &WorkflowStep,
) -> Result<Value, Box<dyn Error>> {
    let candidate = candidate_for_step(package, run, step)?;
    let mut workflow_context = workflow_context.clone();
    workflow_context["step_id"] = Value::String(step.id.clone());
    let mut input = match workflow_input {
        Value::Object(object) => object.clone(),
        _ => serde_json::Map::new(),
    };
    input.remove("_workflow_parent_steps");
    input.remove("_workflow_parent_loops");
    if let Some(step_input) = step.input.as_object() {
        for (name, value) in step_input {
            input.insert(
                name.clone(),
                super::executor::resolve_workflow_input_templates(value, workflow_input),
            );
        }
    }
    input.remove(super::ai_service::receipt_key());
    // Artifact 以文件路径进入步骤输入：数据走文件，提示词只描述任务。
    if let Some(runtime) = step.runtime.as_ref() {
        if !runtime.input_artifacts.is_empty() {
            let mut artifacts = serde_json::Map::new();
            let mut artifact_receipts = serde_json::Map::new();
            for artifact_id in &runtime.input_artifacts {
                let artifact_id = artifact_id.trim();
                let artifact = run
                    .artifacts
                    .iter()
                    .find(|candidate| candidate.artifact_id == artifact_id)
                    .ok_or_else(|| {
                        format!(
                            "workflow step {} requires artifact {} before it can run",
                            step.id, artifact_id
                        )
                    })?;
                let path = artifact_path(&artifact.uri).ok_or_else(|| {
                    format!(
                        "workflow step {} cannot resolve artifact {} to a local file",
                        step.id, artifact_id
                    )
                })?;
                let definition = package
                    .artifacts
                    .iter()
                    .find(|a| a.id == artifact_id)
                    .ok_or("workflow input artifact is undeclared")?;
                validate_artifact_contract(package, definition, artifact)?;
                if runtime.provider.trim() == super::ai_service::PROVIDER {
                    artifact_receipts
                        .insert(artifact_id.to_string(), serde_json::json!(artifact.sha256));
                }
                artifacts.insert(
                    artifact_id.to_string(),
                    Value::String(path.to_string_lossy().to_string()),
                );
            }
            input.insert("input_artifacts".to_string(), Value::Object(artifacts));
            if runtime.provider.trim() == super::ai_service::PROVIDER {
                input.insert(
                    super::ai_service::receipt_key().to_string(),
                    Value::Object(artifact_receipts),
                );
            }
        }
    }
    if let Some(candidate) = candidate.as_ref() {
        input.insert("candidate".to_string(), candidate.clone());
    }
    for (name, value) in super::executor::candidate_freeze_inputs(package, step) {
        input.insert(name.to_string(), value);
    }
    input.insert("workflow_context".to_string(), workflow_context);
    Ok(Value::Object(input))
}

fn candidate_for_step(
    package: &WorkflowPackage,
    run: &LocalRun,
    step: &WorkflowStep,
) -> Result<Option<Value>, Box<dyn Error>> {
    if step.candidate_action != "require" {
        return Ok(None);
    }
    let policy = package
        .candidate
        .as_ref()
        .ok_or("workflow candidate action requires a candidate policy")?;
    let artifact = run
        .artifacts
        .iter()
        .find(|artifact| artifact.artifact_id == policy.artifact_id)
        .ok_or_else(|| {
            format!(
                "workflow step {} requires frozen candidate artifact {}",
                step.id, policy.artifact_id
            )
        })?;
    Ok(Some(super::read_candidate(&artifact.uri)?))
}

fn next_ready_step<'a>(
    package: &'a WorkflowPackage,
    run: &LocalRun,
) -> Result<Option<&'a WorkflowStep>, Box<dyn Error>> {
    for step in &package.steps {
        let run_step = run
            .steps
            .iter()
            .find(|candidate| candidate.step_id == step.id)
            .ok_or("workflow run is missing a package step")?;
        if run_step.status != LocalStepStatus::Pending {
            continue;
        }
        let dependencies_succeeded = step.depends_on.iter().all(|dependency| {
            run.steps
                .iter()
                .find(|candidate| candidate.step_id == *dependency)
                .is_some_and(|candidate| {
                    matches!(
                        candidate.status,
                        LocalStepStatus::Succeeded | LocalStepStatus::Skipped
                    )
                })
        });
        if dependencies_succeeded {
            return Ok(Some(step));
        }
    }
    Ok(None)
}

fn select_endpoint<'a>(
    endpoints: &'a [super::WorkflowEndpoint],
    requested: &str,
    label: &str,
) -> Result<&'a super::WorkflowEndpoint, Box<dyn Error>> {
    if !requested.is_empty() {
        return endpoints
            .iter()
            .find(|endpoint| endpoint.id == requested)
            .ok_or_else(|| format!("workflow {label} not found: {requested}").into());
    }
    if endpoints.len() == 1 {
        return Ok(&endpoints[0]);
    }
    Err(format!("workflow {label} selection is required").into())
}

fn transitive_dependencies(
    step_id: &str,
    dependencies: &HashMap<String, Vec<String>>,
) -> HashSet<String> {
    fn visit(
        step_id: &str,
        dependencies: &HashMap<String, Vec<String>>,
        result: &mut HashSet<String>,
    ) {
        let Some(items) = dependencies.get(step_id) else {
            return;
        };
        for dependency in items {
            if result.insert(dependency.clone()) {
                visit(dependency, dependencies, result);
            }
        }
    }

    let mut result = HashSet::new();
    visit(step_id, dependencies, &mut result);
    result
}

fn plan_with_digest(
    mut plan: LocalRunExecutionPlan,
) -> Result<LocalRunExecutionPlan, Box<dyn Error>> {
    let source = serde_json::to_vec(&serde_json::json!({
        "workflow_id": &plan.workflow_id,
        "execution_policy": &plan.execution_policy,
        "entrypoint": &plan.entrypoint,
        "exitpoint": &plan.exitpoint,
        "entry_step_id": &plan.entry_step_id,
        "exit_step_id": &plan.exit_step_id,
        "active_step_ids": &plan.active_step_ids,
        "seed_artifacts": &plan.seed_artifacts,
        "assumptions": &plan.assumptions,
    }))?;
    plan.plan_digest = format!("sha256:{:x}", Sha256::digest(source));
    Ok(plan)
}

fn execution_plan_exit_reached(run: &LocalRun) -> bool {
    let Some(plan) = run.execution_plan.as_ref() else {
        return false;
    };
    if run.completion_mode != "partial" {
        return false;
    }
    run.steps
        .iter()
        .find(|step| step.step_id == plan.exit_step_id)
        .is_some_and(|step| {
            matches!(
                step.status,
                LocalStepStatus::Succeeded | LocalStepStatus::Skipped
            )
        })
}

fn workflow_approval_id(run_id: &str, step_id: &str) -> String {
    let request_id = run_id.strip_prefix("workflow_run_").unwrap_or(run_id);
    format!("workflow_approval_{}_{step_id}", run_suffix(request_id))
}

fn approval_status(run: &LocalRun, step_id: &str) -> Option<LocalApprovalStatus> {
    run.approvals
        .iter()
        .find(|approval| approval.approval_id == workflow_approval_id(&run.run_id, step_id))
        .map(|approval| approval.status.clone())
}

fn outcome(
    run: LocalRun,
    blocked_step_id: String,
    completed_steps: Vec<String>,
) -> WorkflowRunOutcome {
    WorkflowRunOutcome {
        run,
        blocked_step_id,
        completed_steps,
    }
}

fn run_suffix(request_id: &str) -> String {
    request_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn timestamp() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn package() -> WorkflowPackage {
        WorkflowPackage {
            contributes: Default::default(),
            icon: String::new(),
            schema_version: super::super::WORKFLOW_PACKAGE_SCHEMA_VERSION.to_string(),
            id: "com.himind.workflow.runner-test".to_string(),
            version: "1.0.0".to_string(),
            distribution_targets: Vec::new(),
            name: "Runner test".to_string(),
            description: String::new(),
            release_notes: String::new(),
            min_agent_version: "0.3.47".to_string(),
            local_requirements: serde_json::json!({}),
            optional_providers: Vec::new(),
            capabilities: vec!["test.first".to_string(), "test.second".to_string()],
            roles: Default::default(),
            capability_alternatives: Default::default(),
            dependencies: Default::default(),
            candidate: None,
            execution_policy: "strict".to_string(),
            entrypoints: Vec::new(),
            default_entrypoint: String::new(),
            default_exitpoint: String::new(),
            exits: Vec::new(),
            steps: vec![
                WorkflowStep {
                    id: "STEP-1".to_string(),
                    title: "First".to_string(),
                    kind: "capability".to_string(),
                    capability_id: "test.first".to_string(),
                    runtime: None,
                    loop_config: None,
                    delegate: None,
                    when: None,
                    fail_when: None,
                    candidate_action: String::new(),
                    input: serde_json::json!({}),
                    execution_mode: "sync".to_string(),
                    role_id: String::new(),
                    risk_level: "read_only".to_string(),
                    approval_required: false,
                    on_failure: String::new(),
                    depends_on: Vec::new(),
                },
                WorkflowStep {
                    id: "STEP-2".to_string(),
                    title: "Second".to_string(),
                    kind: "capability".to_string(),
                    capability_id: "test.second".to_string(),
                    runtime: None,
                    loop_config: None,
                    delegate: None,
                    when: None,
                    fail_when: None,
                    candidate_action: String::new(),
                    input: serde_json::json!({}),
                    execution_mode: "sync".to_string(),
                    role_id: String::new(),
                    risk_level: "read_only".to_string(),
                    approval_required: false,
                    on_failure: String::new(),
                    depends_on: vec!["STEP-1".to_string()],
                },
                WorkflowStep {
                    id: "APPROVE".to_string(),
                    title: "Approve".to_string(),
                    kind: "manual".to_string(),
                    capability_id: String::new(),
                    runtime: None,
                    loop_config: None,
                    delegate: None,
                    when: None,
                    fail_when: None,
                    candidate_action: String::new(),
                    input: serde_json::json!({}),
                    execution_mode: "sync".to_string(),
                    role_id: String::new(),
                    risk_level: "R3".to_string(),
                    approval_required: true,
                    on_failure: String::new(),
                    depends_on: vec!["STEP-2".to_string()],
                },
            ],
            artifacts: Vec::new(),
            ui: super::super::WorkflowUi {
                mode: "standard".to_string(),
                entry: String::new(),
                surfaces: Vec::new(),
            },
            supported_runtimes: vec!["personal.codex".to_string()],
            created_at: String::new(),
            source_root: PathBuf::new(),
            connectors: Vec::new(),
        }
    }

    fn ledger(name: &str) -> LocalRunLedger {
        LocalRunLedger::new(
            std::env::temp_dir()
                .join(format!(
                    "himind-workflow-runner-{name}-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ))
                .join("local-runs.sqlite3"),
        )
    }

    fn ownership_storage_snapshot(ledger: &LocalRunLedger) -> Vec<(String, Vec<Vec<String>>)> {
        let db = rusqlite::Connection::open(ledger.path()).unwrap();
        [
            "local_runs",
            "runtime_events",
            "projection_outbox",
            "local_run_leases",
        ]
        .into_iter()
        .map(|table| {
            let mut query = db
                .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
                .unwrap();
            let columns = query.column_count();
            let rows = query
                .query_map([], |row| {
                    Ok((0..columns)
                        .map(|index| format!("{:?}", row.get_ref(index).unwrap()))
                        .collect::<Vec<_>>())
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            (table.to_string(), rows)
        })
        .collect()
    }

    fn inject_channel_source(ledger: &LocalRunLedger, run: &LocalRun) -> LocalRun {
        let mut channel = run.clone();
        channel.source = InteractionSource::Channel;
        channel.schema_version =
            crate::agent_core_contracts::CHANNEL_LOCAL_RUN_SCHEMA_VERSION.into();
        channel.validate().unwrap();
        // Fault injection models a shared writer taking ownership. Production
        // save_run deliberately cannot transfer an existing run to Channel.
        let db = rusqlite::Connection::open(ledger.path()).unwrap();
        assert_eq!(
            db.execute(
                "UPDATE local_runs SET payload_json=?2 WHERE run_id=?1",
                rusqlite::params![channel.run_id, serde_json::to_string(&channel).unwrap()],
            )
            .unwrap(),
            1
        );
        channel
    }

    #[test]
    fn channel_source_runner_run_ready_rejects_fresh_state_before_lease_or_execution() {
        for terminal in [false, true] {
            let runner = WorkflowRunner::with_ledger(ledger("channel-run-ready"));
            let workflow = package();
            let stale = runner
                .start(
                    "fixture",
                    &workflow,
                    "channel-ready",
                    &serde_json::json!({}),
                )
                .unwrap();
            let mut current = stale.clone();
            if terminal {
                current.status = LocalRunStatus::Succeeded;
                runner.ledger.save_run(&current).unwrap();
            }
            let channel = inject_channel_source(&runner.ledger, &current);
            let before = ownership_storage_snapshot(&runner.ledger);
            let executor = RecordingExecutor::default();
            for caller in [stale, channel.clone()] {
                let error = runner
                    .run_ready(&workflow, caller, &serde_json::json!({}), &executor)
                    .unwrap_err();
                assert_eq!(error.to_string(), "WORKFLOW_CHANNEL_RUN_NOT_OWNED");
                assert!(executor.steps.borrow().is_empty());
                assert_eq!(ownership_storage_snapshot(&runner.ledger), before);
                assert_eq!(
                    runner.ledger.get_run(&channel.run_id).unwrap(),
                    Some(channel.clone())
                );
            }
        }
    }

    #[test]
    fn channel_source_runner_controls_reject_current_and_stale_callers_without_writes() {
        for action in [
            "approve", "reject", "pause", "resume", "retry", "cancel", "persist",
        ] {
            let runner = WorkflowRunner::with_ledger(ledger("channel-controls"));
            let workflow = package();
            let started = runner
                .start("fixture", &workflow, action, &serde_json::json!({}))
                .unwrap();
            let mut run = runner
                .run_ready(
                    &workflow,
                    started,
                    &serde_json::json!({}),
                    &RecordingExecutor::default(),
                )
                .unwrap()
                .run;
            assert!(!run.approvals.is_empty());
            if action == "pause" {
                run.status = LocalRunStatus::Queued;
                run.pause_kind = RunPauseKind::None;
                run.current_step_id.clear();
                runner.ledger.save_run(&run).unwrap();
            } else if action == "resume" {
                run.pause_kind = RunPauseKind::User;
                runner.ledger.save_run(&run).unwrap();
            }
            let stale = run.clone();
            let channel = inject_channel_source(&runner.ledger, &run);
            let db = rusqlite::Connection::open(runner.ledger.path()).unwrap();
            db.execute(
                "INSERT INTO local_run_leases(run_id,owner,expires_at,heartbeat_at) VALUES(?1,'channel-owner',9223372036854775807,1)",
                [&run.run_id],
            )
            .unwrap();
            let before = ownership_storage_snapshot(&runner.ledger);
            for mut caller in [channel.clone(), stale] {
                let result = match action {
                    "approve" => runner.approve_step(caller, "APPROVE").map(|_| ()),
                    "reject" => runner.reject_step(caller, "APPROVE").map(|_| ()),
                    "pause" => runner.pause(caller).map(|_| ()),
                    "resume" => runner.resume_from_pause(caller).map(|_| ()),
                    "retry" => runner.retry_step(caller, "STEP-2").map(|_| ()),
                    "cancel" => runner.cancel(caller, "must not cancel channel").map(|_| ()),
                    "persist" => runner.persist_run(&mut caller),
                    _ => unreachable!(),
                };
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "WORKFLOW_CHANNEL_RUN_NOT_OWNED",
                    "{action}"
                );
                assert_eq!(
                    ownership_storage_snapshot(&runner.ledger),
                    before,
                    "{action}: payload/steps/approvals/events/projections/lease"
                );
                assert_eq!(
                    runner.ledger.get_run(&channel.run_id).unwrap(),
                    Some(channel.clone())
                );
            }
        }
    }

    #[test]
    fn channel_source_runner_loop_feedback_rejects_current_and_stale_callers_without_events() {
        let runner = WorkflowRunner::with_ledger(ledger("channel-feedback"));
        let mut workflow = package();
        let mut loop_step = workflow.steps[0].clone();
        let body = loop_step.clone();
        loop_step.id = "LOOP".into();
        loop_step.kind = "loop".into();
        loop_step.capability_id.clear();
        loop_step.execution_mode = "long_running".into();
        loop_step.loop_config = Some(Box::new(super::super::WorkflowLoop {
            max_iterations: 2,
            max_iterations_limit: 0,
            pause_for_feedback: true,
            continue_when: Some(super::super::WorkflowCondition {
                operator: "not_equals".into(),
                path: "loops.LOOP.latest.steps.STEP-1.step".into(),
                value: serde_json::json!("complete"),
                conditions: Vec::new(),
            }),
            exit_when: Some(super::super::WorkflowCondition {
                operator: "equals".into(),
                path: "loops.LOOP.latest.steps.STEP-1.step".into(),
                value: serde_json::json!("complete"),
                conditions: Vec::new(),
            }),
            steps: vec![body],
        }));
        workflow.steps = vec![loop_step];
        let started = runner
            .start(
                "fixture",
                &workflow,
                "channel-feedback",
                &serde_json::json!({}),
            )
            .unwrap();
        let stale = runner
            .run_ready(
                &workflow,
                started,
                &serde_json::json!({}),
                &RecordingExecutor::default(),
            )
            .unwrap()
            .run;
        assert_eq!(stale.status, LocalRunStatus::Waiting);
        assert!(runner
            .pending_loop_question(&stale, "LOOP")
            .unwrap()
            .is_some());
        let channel = inject_channel_source(&runner.ledger, &stale);
        let before = ownership_storage_snapshot(&runner.ledger);
        for caller in [channel.clone(), stale] {
            let error = runner
                .record_loop_feedback(&workflow, caller, "must not resolve channel question")
                .unwrap_err();
            assert_eq!(error.to_string(), "WORKFLOW_CHANNEL_RUN_NOT_OWNED");
            assert_eq!(ownership_storage_snapshot(&runner.ledger), before);
        }
    }

    #[test]
    fn channel_source_runner_cancel_rechecks_transaction_source_after_entry_validation() {
        let runner = WorkflowRunner::with_ledger(ledger("channel-cancel-race"));
        let stale = runner
            .start(
                "fixture",
                &package(),
                "channel-cancel-race",
                &serde_json::json!({}),
            )
            .unwrap();
        let after_transfer = std::rc::Rc::new(RefCell::new(None));
        let expected = after_transfer.clone();
        let ledger = runner.ledger.clone();
        let run = stale.clone();
        CANCEL_BEFORE_UPDATE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                inject_channel_source(&ledger, &run);
                let db = rusqlite::Connection::open(ledger.path()).unwrap();
                db.execute_batch("CREATE TRIGGER reject_channel_cancel_update BEFORE UPDATE ON local_runs BEGIN SELECT RAISE(ABORT,'channel cancellation must be a no-op'); END;").unwrap();
                *expected.borrow_mut() = Some(ownership_storage_snapshot(&ledger));
            }));
        });
        let error = runner
            .cancel(stale, "must not cancel transferred run")
            .unwrap_err();
        assert_eq!(error.to_string(), "WORKFLOW_CHANNEL_RUN_NOT_OWNED");
        assert_eq!(
            &ownership_storage_snapshot(&runner.ledger),
            after_transfer.borrow().as_ref().unwrap(),
            "the fresh Channel transaction must not change payload/events/projections/lease"
        );
    }

    #[test]
    fn channel_source_runner_guard_preserves_preexisting_sources() {
        for source in [
            InteractionSource::Dashboard,
            InteractionSource::Dingtalk,
            InteractionSource::Mcp,
            InteractionSource::Acp,
            InteractionSource::Cli,
            InteractionSource::Cron,
            InteractionSource::Tauri,
            InteractionSource::Local,
            InteractionSource::Workflow,
        ] {
            let runner = WorkflowRunner::with_ledger(ledger("runner-owned-sources"));
            let mut run = runner
                .start(
                    "fixture",
                    &package(),
                    "owned-source",
                    &serde_json::json!({}),
                )
                .unwrap();
            run.source = source.clone();
            runner.ledger.save_run(&run).unwrap();
            let paused = runner.pause(run).unwrap();
            assert_eq!(paused.source, source);
            assert_eq!(paused.status, LocalRunStatus::Waiting);
            assert_eq!(paused.pause_kind, RunPauseKind::User);
        }
    }

    #[test]
    fn a_step_can_degrade_instead_of_failing_the_run() {
        struct DegradeExecutor {
            seen: RefCell<Vec<String>>,
        }

        impl WorkflowStepExecutor for DegradeExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                self.seen.borrow_mut().push(step.id.clone());
                if step.id == "STEP-2" {
                    return Err("insight runtime is unavailable".into());
                }
                Ok(WorkflowStepExecution::output(serde_json::json!({
                    "ok": true
                })))
            }
        }

        let ledger = ledger("degraded-step");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let mut workflow = package();
        // The workflow declares the middle step as an optional enhancement.
        workflow.steps[1].on_failure = "continue".to_string();
        let run = runner
            .start(
                "agent-1",
                &workflow,
                "degrade-request",
                &serde_json::json!({}),
            )
            .unwrap();
        let executor = DegradeExecutor {
            seen: RefCell::new(Vec::new()),
        };
        let blocked = runner
            .run_ready(&workflow, run, &serde_json::json!({}), &executor)
            .unwrap();

        // The tolerated failure stops the step, not the run: the workflow still
        // reaches its approval gate instead of failing at the optional step.
        assert_eq!(blocked.blocked_step_id, "APPROVE");
        assert_eq!(blocked.run.status, LocalRunStatus::Waiting);
        let degraded = blocked
            .run
            .steps
            .iter()
            .find(|item| item.step_id == "STEP-2")
            .unwrap();
        // A tolerated failure keeps the reason visible while unblocking the run.
        assert_eq!(degraded.status, LocalStepStatus::Skipped);
        assert!(degraded.error.starts_with("degraded after failure"));
        assert!(ledger
            .list_events(&blocked.run.run_id)
            .unwrap()
            .iter()
            .any(|event| event.event_type == RuntimeEventType::Error));

        let approved = runner.approve_step(blocked.run, "APPROVE").unwrap();
        let completed = runner
            .run_ready(&workflow, approved, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(completed.run.status, LocalRunStatus::Succeeded);
        assert!(completed.run.error.is_empty());
    }

    #[test]
    fn a_step_failure_still_fails_the_run_by_default() {
        struct FailingExecutor;

        impl WorkflowStepExecutor for FailingExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                if step.id == "STEP-2" {
                    return Err("insight runtime is unavailable".into());
                }
                Ok(WorkflowStepExecution::output(serde_json::json!({
                    "ok": true
                })))
            }
        }

        let runner = WorkflowRunner::with_ledger(ledger("default-failure"));
        let workflow = package();
        let run = runner
            .start("agent-1", &workflow, "fail-request", &serde_json::json!({}))
            .unwrap();
        let outcome = runner
            .run_ready(&workflow, run, &serde_json::json!({}), &FailingExecutor)
            .unwrap();

        assert_eq!(outcome.run.status, LocalRunStatus::Failed);
        assert_eq!(
            outcome
                .run
                .steps
                .iter()
                .find(|item| item.step_id == "STEP-2")
                .unwrap()
                .status,
            LocalStepStatus::Failed
        );
    }

    #[test]
    fn skipped_dependency_satisfies_downstream_step() {
        let workflow = package();
        let runner = WorkflowRunner::with_ledger(ledger("skipped-dependency"));
        let mut run = runner
            .start(
                "agent-1",
                &workflow,
                "skipped-dependency",
                &serde_json::json!({}),
            )
            .unwrap();
        run.steps
            .iter_mut()
            .find(|step| step.step_id == "STEP-1")
            .unwrap()
            .status = LocalStepStatus::Skipped;

        let next = next_ready_step(&workflow, &run).unwrap().unwrap();
        assert_eq!(next.id, "STEP-2");
    }

    #[test]
    fn segmented_run_executes_only_the_selected_subgraph() {
        let runner = WorkflowRunner::with_ledger(ledger("segmented-plan"));
        let mut package = package();
        package.artifacts = vec![super::super::WorkflowArtifact {
            id: "candidate".to_string(),
            artifact_type: "candidate".to_string(),
            name: "Candidate".to_string(),
            schema: String::new(),
            required: false,
            validation: "advisory".to_string(),
            max_bytes: 1024,
        }];
        package.execution_policy = "segmented".to_string();
        package.entrypoints = vec![super::super::WorkflowEndpoint {
            id: "develop".to_string(),
            at_step: "STEP-2".to_string(),
            label: "Develop".to_string(),
            requires: vec!["candidate".to_string()],
            produces: Vec::new(),
        }];
        package.exits = vec![super::super::WorkflowEndpoint {
            id: "checkpoint".to_string(),
            at_step: "STEP-2".to_string(),
            label: "Checkpoint".to_string(),
            requires: Vec::new(),
            produces: vec!["development_checkpoint".to_string()],
        }];
        let input = serde_json::json!({
            "execution": {
                "entrypoint": "develop",
                "exitpoint": "checkpoint",
                "seed_artifacts": ["candidate"]
            }
        });
        let executor = RecordingExecutor::default();
        let run = runner
            .start("agent-1", &package, "segmented-plan", &input)
            .unwrap();
        assert_eq!(run.completion_mode, "partial");
        assert_eq!(
            run.execution_plan.as_ref().unwrap().active_step_ids,
            vec!["STEP-2"]
        );
        let outcome = runner.run_ready(&package, run, &input, &executor).unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
        assert_eq!(outcome.run.completion_mode, "partial");
        assert_eq!(executor.steps.borrow().as_slice(), &["STEP-2"]);
        let step_status = |step_id: &str| {
            outcome
                .run
                .steps
                .iter()
                .find(|step| step.step_id == step_id)
                .unwrap()
                .status
                .clone()
        };
        assert_eq!(step_status("STEP-1"), LocalStepStatus::Skipped);
        assert_eq!(step_status("STEP-2"), LocalStepStatus::Succeeded);
        assert_eq!(step_status("APPROVE"), LocalStepStatus::Skipped);
    }

    #[test]
    fn segmented_plan_requires_declared_seed_or_fact_for_entry_requirements() {
        let mut package = package();
        package.artifacts = vec![super::super::WorkflowArtifact {
            id: "candidate".to_string(),
            artifact_type: "candidate".to_string(),
            name: "Candidate".to_string(),
            schema: String::new(),
            required: false,
            validation: "advisory".to_string(),
            max_bytes: 1024,
        }];
        package.execution_policy = "segmented".to_string();
        package.entrypoints = vec![super::super::WorkflowEndpoint {
            id: "develop".to_string(),
            at_step: "STEP-2".to_string(),
            label: "Develop".to_string(),
            requires: vec!["candidate".to_string()],
            produces: Vec::new(),
        }];
        package.exits = vec![super::super::WorkflowEndpoint {
            id: "checkpoint".to_string(),
            at_step: "STEP-2".to_string(),
            label: "Checkpoint".to_string(),
            requires: Vec::new(),
            produces: Vec::new(),
        }];

        let missing = super::WorkflowRunner::build_execution_plan(
            &package,
            &serde_json::json!({
                "execution": {
                    "entrypoint": "develop",
                    "exitpoint": "checkpoint"
                }
            }),
        );
        assert!(missing
            .unwrap_err()
            .to_string()
            .contains("requires seed artifact"));

        let seeded = super::WorkflowRunner::build_execution_plan(
            &package,
            &serde_json::json!({
                "execution": {
                    "entrypoint": "develop",
                    "exitpoint": "checkpoint",
                    "seed_artifacts": ["candidate"]
                }
            }),
        );
        assert!(seeded.is_ok(), "{seeded:?}");
    }

    #[derive(Default)]
    struct RecordingExecutor {
        steps: RefCell<Vec<String>>,
    }

    impl WorkflowStepExecutor for RecordingExecutor {
        fn approval_target(
            &self,
            _package: &WorkflowPackage,
            step: &WorkflowStep,
            _input: &Value,
        ) -> Result<Value, Box<dyn Error>> {
            Ok(
                serde_json::json!({"capability_id":step.capability_id,"arguments":{"resource":"actual","binding_revision":"revision-1"},"args_digest":"frozen-digest"}),
            )
        }
        fn execute(
            &self,
            _package: &WorkflowPackage,
            step: &WorkflowStep,
            _input: &Value,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            self.steps.borrow_mut().push(step.id.clone());
            Ok(WorkflowStepExecution::output(
                serde_json::json!({"step": step.id}),
            ))
        }
    }

    #[test]
    fn direct_executor_receives_only_its_persisted_attempt() {
        struct InspectAttempt<'a>(&'a LocalRunLedger);

        impl WorkflowStepExecutor for InspectAttempt<'_> {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                panic!("direct execution omitted its runner attempt");
            }

            fn execute_attempt(
                &self,
                package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
                attempt: &WorkflowStepAttempt<'_>,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let active = attempt.require_active(self.0, package, step, input)?;
                let starts: Vec<_> = self
                    .0
                    .list_events(&active.run_id)?
                    .into_iter()
                    .filter(|e| e.event_type == RuntimeEventType::ToolStarted)
                    .collect();
                assert_eq!(starts.len(), 1);
                assert_eq!(starts[0].payload, serde_json::json!({"runtime_attempt": 1}));

                for (pointer, replacement) in [
                    ("/workflow_context/runtime_attempt", serde_json::json!(2)),
                    (
                        "/workflow_context/run/run_id",
                        serde_json::json!("other-run"),
                    ),
                ] {
                    let mut substituted = input.clone();
                    *substituted.pointer_mut(pointer).unwrap() = replacement;
                    assert_eq!(
                        attempt
                            .require_active(self.0, package, step, &substituted)
                            .unwrap_err()
                            .to_string(),
                        "WORKFLOW_ACTIVE_ATTEMPT_IDENTITY_MISMATCH"
                    );
                }
                assert_eq!(
                    attempt
                        .require_active(&ledger("wrong-attempt-ledger"), package, step, input)
                        .unwrap_err()
                        .to_string(),
                    "WORKFLOW_ACTIVE_ATTEMPT_IDENTITY_MISMATCH"
                );

                let db = rusqlite::Connection::open(self.0.path())?;
                let real_expiry = db.query_row(
                    "SELECT expires_at FROM local_run_leases WHERE run_id=?1",
                    [&active.run_id],
                    |row| row.get::<_, i64>(0),
                )?;
                db.execute(
                    "UPDATE local_run_leases SET expires_at=0 WHERE run_id=?1",
                    [&active.run_id],
                )?;
                assert_eq!(
                    attempt
                        .require_active(self.0, package, step, input)
                        .unwrap_err()
                        .to_string(),
                    "WORKFLOW_ACTIVE_ATTEMPT_LEASE_REQUIRED"
                );
                db.execute(
                    "UPDATE local_run_leases SET owner='successor',expires_at=9223372036854775807 WHERE run_id=?1",
                    [&active.run_id],
                )?;
                assert_eq!(
                    attempt
                        .require_active(self.0, package, step, input)
                        .unwrap_err()
                        .to_string(),
                    "WORKFLOW_ACTIVE_ATTEMPT_LEASE_REQUIRED"
                );
                db.execute(
                    "UPDATE local_run_leases SET owner=?2,expires_at=?3 WHERE run_id=?1",
                    rusqlite::params![active.run_id, attempt.lease.owner, real_expiry],
                )?;
                assert!(attempt.require_active(self.0, package, step, input).is_ok());

                let runner = WorkflowRunner::with_ledger(self.0.clone());
                runner.cancel(active, "test cancellation")?;
                assert_eq!(
                    attempt
                        .require_active(self.0, package, step, input)
                        .unwrap_err()
                        .to_string(),
                    "WORKFLOW_ACTIVE_ATTEMPT_STATE_CHANGED"
                );
                Ok(WorkflowStepExecution::output(Value::Null))
            }
        }

        let ledger = ledger("direct-attempt");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let mut package = package();
        package.steps.truncate(1);
        let input = serde_json::json!({});
        let run = runner
            .start("agent-1", &package, "direct-attempt", &input)
            .unwrap();
        let outcome = runner
            .run_ready(&package, run, &input, &InspectAttempt(&ledger))
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Canceled);
    }

    #[test]
    fn private_mission_crash_before_ack_reopens_as_the_same_held_attempt() {
        let ledger = ledger("private-delivery-crash");
        let output = crate::runtime::process::hidden_command(std::env::current_exe().unwrap())
            .args([
                "workflow::runner::tests::private_delivery_crash_worker",
                "--exact",
                "--ignored",
            ])
            .env("HIMIND_TEST_PRIVATE_DELIVERY_DB", ledger.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(91),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let mut recovered = ledger.recover_running_runs(true, 10).unwrap();
        assert_eq!(recovered.len(), 1);
        let run = recovered.pop().unwrap();
        assert!(run.awaits_delivery_reconciliation());
        let receipt = ledger
            .observe_mission_proposal_by_attempt(&run.run_id, "STEP-1", 1)
            .unwrap()
            .unwrap();
        assert_eq!(receipt.accepted_turn_id, None);
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let package = private_delivery_test_package();
        for _ in 0..2 {
            let recovery = runner
                .run_ready(
                    &package,
                    run.clone(),
                    &private_fixture_input(),
                    &PrivateBoundaryFixture {
                        ledger: &ledger,
                        mode: "must not dispatch",
                    },
                )
                .unwrap();
            assert!(recovery.run.awaits_delivery_reconciliation());
        }
        assert!(runner.retry_step(run.clone(), "STEP-1").is_err());
        assert!(runner.resume_from_pause(run.clone()).is_err());
        let events = ledger.list_events(&run.run_id).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.payload["delivery_state"] == "uncertain")
                .count(),
            1
        );
        assert_eq!(
            std::fs::read(ledger.path().with_file_name("private-sends.log")).unwrap(),
            b"sent\n"
        );
    }

    #[test]
    #[ignore = "private delivery abrupt-exit worker; launched by the parent test"]
    fn private_delivery_crash_worker() {
        let db = std::env::var_os("HIMIND_TEST_PRIVATE_DELIVERY_DB").unwrap();
        let ledger = LocalRunLedger::new(PathBuf::from(db));
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let package = private_delivery_test_package();
        let input = private_fixture_input();
        let run = runner
            .start("fixture", &package, "private-crash", &input)
            .unwrap();
        runner
            .run_ready(
                &package,
                run,
                &input,
                &PrivateBoundaryFixture {
                    ledger: &ledger,
                    mode: "crash-before-ack",
                },
            )
            .unwrap();
        panic!("fixture did not exit at the ACK boundary");
    }

    #[test]
    #[ignore = "worker for mission_executor_crash_after_write_does_not_redeliver"]
    fn mission_delivery_crash_worker() {
        use std::io::Write;

        struct ExitAfterEffect(std::path::PathBuf);
        impl WorkflowStepExecutor for ExitAfterEffect {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let mut effect = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.0)?;
                effect.write_all(b"wrote\n")?;
                effect.sync_all()?;
                std::process::exit(89);
            }
        }

        let root = std::path::PathBuf::from(
            std::env::var_os("HIMIND_TEST_MISSION_DELIVERY_ROOT").unwrap(),
        );
        let runner =
            WorkflowRunner::with_ledger(LocalRunLedger::new(root.join("local-runs.sqlite3")));
        let package = mission_delivery_test_package();
        let input = serde_json::json!({});
        let run = runner
            .start("fixture", &package, "mission-exit", &input)
            .unwrap();
        runner
            .run_ready(
                &package,
                run,
                &input,
                &ExitAfterEffect(root.join("external-effect.log")),
            )
            .unwrap();
        panic!("fixture must exit during execution");
    }

    #[test]
    fn mission_executor_crash_after_write_does_not_redeliver() {
        let ledger = ledger("mission-executor-crash");
        let root = ledger.path().parent().unwrap();
        let output = crate::runtime::process::hidden_command(std::env::current_exe().unwrap())
            .args([
                "workflow::runner::tests::mission_delivery_crash_worker",
                "--exact",
                "--ignored",
            ])
            .env("HIMIND_TEST_MISSION_DELIVERY_ROOT", root)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(89),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );

        let recovered = ledger.recover_running_runs(true, 10).unwrap();
        assert_eq!(recovered.len(), 1);
        let run = &recovered[0];
        assert!(run.awaits_delivery_reconciliation());
        assert_eq!(run.steps[0].status, LocalStepStatus::Waiting);
        assert_eq!(run.steps[0].attempt, 1);
        assert_eq!(run.current_step_id, "STEP-1");

        let runner = WorkflowRunner::with_ledger(ledger.clone());
        assert!(runner.retry_step(run.clone(), "STEP-1").is_err());
        assert!(runner.resume_from_pause(run.clone()).is_err());
        let executor = RecordingExecutor::default();
        for _ in 0..2 {
            assert!(runner
                .run_ready(
                    &mission_delivery_test_package(),
                    run.clone(),
                    &serde_json::json!({}),
                    &executor,
                )
                .unwrap()
                .run
                .awaits_delivery_reconciliation());
            assert!(ledger.recover_running_runs(true, 10).unwrap().is_empty());
        }
        assert!(executor.steps.borrow().is_empty());
        let events = ledger.list_events(&run.run_id).unwrap();
        assert!(!events
            .iter()
            .any(|event| event.event_type == RuntimeEventType::ToolCompleted));
        let uncertainties = events
            .iter()
            .filter(|event| event.payload["delivery_state"] == "uncertain")
            .collect::<Vec<_>>();
        assert_eq!(uncertainties.len(), 1);
        assert_eq!(
            uncertainties[0].payload["request_id"],
            format!("{}:STEP-1:1", run.run_id)
        );
        assert_eq!(
            std::fs::read(root.join("external-effect.log")).unwrap(),
            b"wrote\n"
        );
    }

    #[test]
    fn mission_competing_dispatch_and_recovery_cannot_touch_live_attempt() {
        struct BlockingExecutor {
            entered: mpsc::Sender<()>,
            finish: mpsc::Receiver<()>,
        }
        impl WorkflowStepExecutor for BlockingExecutor {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                self.entered.send(())?;
                self.finish.recv_timeout(Duration::from_secs(15))?;
                Ok(WorkflowStepExecution::output(
                    serde_json::json!({"ok": true}),
                ))
            }
        }

        let ledger = ledger("mission-competing-dispatch");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let package = mission_delivery_test_package();
        let input = serde_json::json!({});
        let run = runner
            .start("fixture", &package, "same-request", &input)
            .unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let worker_ledger = ledger.clone();
        let worker_run = run.clone();
        let worker = thread::spawn(move || {
            WorkflowRunner::with_ledger(worker_ledger)
                .run_ready(
                    &mission_delivery_test_package(),
                    worker_run,
                    &serde_json::json!({}),
                    &BlockingExecutor {
                        entered: entered_tx,
                        finish: finish_rx,
                    },
                )
                .unwrap()
        });
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();

        let competitor = RecordingExecutor::default();
        let mut stale_terminal = run.clone();
        stale_terminal.status = LocalRunStatus::Canceled;
        let competing = [run.clone(), stale_terminal]
            .map(|snapshot| runner.run_ready(&package, snapshot, &input, &competitor));
        let recovered = ledger.recover_running_runs(true, 10).unwrap();
        let failed = ledger
            .mark_run_failed(&run.run_id, "competing caller failed")
            .unwrap();
        let during = ledger.get_run(&run.run_id).unwrap().unwrap();
        finish_tx.send(()).unwrap();
        let outcome = worker.join().unwrap();

        for result in competing {
            assert!(matches!(result, Err(error) if error.is::<WorkflowRunLeaseBusy>()));
        }
        assert!(competitor.steps.borrow().is_empty());
        assert!(recovered.is_empty());
        assert!(!failed);
        assert_eq!(during.status, LocalRunStatus::Running);
        assert_eq!(during.steps[0].attempt, 1);
        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
        let events = ledger.list_events(&run.run_id).unwrap();
        for event_type in [
            RuntimeEventType::ToolStarted,
            RuntimeEventType::ToolCompleted,
        ] {
            let matching = events
                .iter()
                .filter(|event| event.event_type == event_type)
                .collect::<Vec<_>>();
            assert_eq!(matching.len(), 1);
            assert_eq!(matching[0].payload["runtime_attempt"], 1);
        }
    }

    #[test]
    fn stale_workflow_dispatch_does_not_redo_completed_steps_or_replace_terminal_state() {
        let ledger = ledger("stale-workflow-dispatch");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let package = package();
        let input = serde_json::json!({});
        let stale = runner
            .start("fixture", &package, "same-request", &input)
            .unwrap();
        let blocked = runner
            .run_ready(
                &package,
                stale.clone(),
                &input,
                &RecordingExecutor::default(),
            )
            .unwrap();
        assert_eq!(blocked.blocked_step_id, "APPROVE");

        let never = RecordingExecutor::default();
        let blocked_again = runner
            .run_ready(&package, stale.clone(), &input, &never)
            .unwrap();
        assert_eq!(blocked_again.blocked_step_id, "APPROVE");
        assert!(never.steps.borrow().is_empty());
        assert_eq!(blocked_again.run.steps[0].attempt, 1);
        assert_eq!(blocked_again.run, blocked.run);
        assert_eq!(
            ledger
                .list_events(&blocked_again.run.run_id)
                .unwrap()
                .iter()
                .filter(|event| event.event_type == RuntimeEventType::ApprovalRequested)
                .count(),
            1
        );

        let approved = runner.approve_step(blocked_again.run, "APPROVE").unwrap();
        assert_eq!(approved.pause_kind, RunPauseKind::None);
        let completed = runner
            .run_ready(&package, approved, &input, &never)
            .unwrap();
        assert_eq!(completed.run.status, LocalRunStatus::Succeeded);
        assert!(never.steps.borrow().is_empty());
        let approval_step = completed
            .run
            .steps
            .iter()
            .find(|step| step.step_id == "APPROVE")
            .unwrap();
        assert_eq!(approval_step.status, LocalStepStatus::Succeeded);
        assert_eq!(approval_step.attempt, 1);
        let completed_events = ledger.list_events(&completed.run.run_id).unwrap();
        assert_eq!(
            completed_events
                .iter()
                .filter(|event| event.step_id == "APPROVE"
                    && event.event_type == RuntimeEventType::ToolCompleted
                    && event.payload["output"]["manual_approved"] == true)
                .count(),
            1
        );
        let replay = runner.run_ready(&package, stale, &input, &never).unwrap();
        assert_eq!(replay.run, completed.run);
        assert!(never.steps.borrow().is_empty());
        assert_eq!(
            ledger.list_events(&completed.run.run_id).unwrap(),
            completed_events
        );
    }

    mod native_delivery_lifecycle {
        use super::*;
        use std::cell::Cell;

        struct NativeFailure<'a> {
            ledger: &'a LocalRunLedger,
            mode: &'a str,
            calls: Cell<usize>,
            at_return: RefCell<Option<(LocalRun, Vec<RuntimeEvent>)>>,
        }

        impl WorkflowStepExecutor for NativeFailure<'_> {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                panic!("original owned attempt required")
            }

            fn execute_attempt(
                &self,
                package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
                attempt: &WorkflowStepAttempt<'_>,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                self.calls.set(self.calls.get() + 1);
                let active = attempt.require_active(self.ledger, package, step, input)?;
                let identity = format!("{}:{}:{}", active.run_id, step.id, attempt.attempt);
                let runner = WorkflowRunner::with_ledger(self.ledger.clone());
                match self.mode {
                    "pause" => {
                        runner.pause(active.clone())?;
                    }
                    "cancel" => {
                        runner.cancel(active.clone(), "operator canceled")?;
                    }
                    "replace_lease" | "expire_lease" => {
                        let db = rusqlite::Connection::open(self.ledger.path())?;
                        if self.mode == "replace_lease" {
                            db.execute("UPDATE local_run_leases SET owner='fixture-other-owner' WHERE run_id=?1", [&active.run_id])?;
                        } else {
                            db.execute(
                                "UPDATE local_run_leases SET expires_at=0 WHERE run_id=?1",
                                [&active.run_id],
                            )?;
                        }
                    }
                    "replace_attempt" | "replace_provider" | "replace_plan" => {
                        let mut changed = active.clone();
                        match self.mode {
                            "replace_attempt" => changed.steps[0].attempt += 1,
                            "replace_provider" => {
                                changed.steps[0].runtime_provider = "acp.claude".into()
                            }
                            _ => changed
                                .execution_plan
                                .as_mut()
                                .unwrap()
                                .plan_digest
                                .push_str("-changed"),
                        }
                        self.ledger.save_run(&changed)?;
                    }
                    _ => {}
                }
                *self.at_return.borrow_mut() = Some((
                    self.ledger.get_run(&active.run_id)?.unwrap(),
                    self.ledger.list_events(&active.run_id)?,
                ));
                Err(Box::new(
                    crate::workflow::runtime::NativeDeliveryUncertain {
                        provider: if self.mode == "bad_provider" {
                            "acp.claude"
                        } else {
                            "acp.opencode"
                        }
                        .into(),
                        identity: if self.mode == "bad_identity" {
                            format!("{identity}-foreign")
                        } else {
                            identity
                        },
                        failure: crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                            message: "synthetic post-dispatch disconnect".into(),
                            report: None,
                            usage: Some(crate::agent_core_contracts::LocalRunUsage {
                                input_tokens: 13,
                                output_tokens: 2,
                                billing_owner: "fixture".into(),
                                estimated_cost: 0.0,
                                currency: String::new(),
                            }),
                            provenance: Some(serde_json::json!({"session_id":"fixture-session",
                            "prompt_dispatched":true,"native_stop_proven":false,
                            "automatic_retry_allowed":false,"native_events":{"last_sequence":2}})),
                        },
                    },
                ))
            }
        }

        fn acp_package() -> WorkflowPackage {
            let mut package = private_delivery_test_package();
            package.steps[0].runtime.as_mut().unwrap().provider = "acp.opencode".into();
            package.supported_runtimes.push("acp.opencode".into());
            package
        }

        #[test]
        fn original_attempt_disconnect_pause_cancel_and_restart_never_resend() {
            let _lock = crate::store::paths::test_env_lock();
            let _env = crate::runtime::process::codex_test_support::Environment::new();
            for mode in ["running", "pause", "cancel"] {
                let ledger = ledger(mode);
                let runner = WorkflowRunner::with_ledger(ledger.clone());
                let package = acp_package();
                let input = serde_json::json!({});
                let run = runner.start("fixture", &package, mode, &input).unwrap();
                let executor = NativeFailure {
                    ledger: &ledger,
                    mode,
                    calls: Cell::new(0),
                    at_return: RefCell::new(None),
                };
                let mut held = runner
                    .run_ready(&package, run.clone(), &input, &executor)
                    .unwrap()
                    .run;
                assert_eq!(held.run_id, run.run_id);
                assert_eq!(held.steps[0].attempt, 1);
                assert_eq!(held.steps[0].runtime_provider, "acp.opencode");
                assert!(ledger
                    .requires_mission_delivery_reconciliation(&held)
                    .unwrap());
                assert_eq!(held.usage.as_ref().unwrap().input_tokens, 13);
                let before_retry = ledger.list_events(&run.run_id).unwrap();
                assert!(
                    runner
                        .retry_step(run.clone(), "STEP-1")
                        .unwrap_err()
                        .to_string()
                        .contains(LocalRun::DELIVERY_UNCERTAIN),
                    "stale pre-dispatch snapshot: {mode}"
                );
                assert_eq!(ledger.list_events(&run.run_id).unwrap(), before_retry);
                assert_eq!(ledger.get_run(&run.run_id).unwrap().unwrap(), held);
                match mode {
                    "cancel" => {
                        assert_eq!(held.status, LocalRunStatus::Canceled);
                        assert_eq!(held.error, "operator canceled");
                    }
                    "pause" => {
                        assert_eq!(held.pause_kind, RunPauseKind::User);
                        assert!(runner
                            .retry_step(held.clone(), "STEP-1")
                            .unwrap_err()
                            .to_string()
                            .contains(LocalRun::DELIVERY_UNCERTAIN));
                        held = runner.resume_from_pause(held).unwrap();
                    }
                    _ => assert!(held.awaits_delivery_reconciliation()),
                }
                let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
                let restarted = WorkflowRunner::with_ledger(reopened.clone());
                for _ in 0..2 {
                    held = restarted
                        .run_ready(&package, held, &input, &executor)
                        .unwrap()
                        .run;
                }
                assert_eq!(executor.calls.get(), 1);
                assert_eq!(held.steps[0].attempt, 1);
                assert!(restarted.retry_step(held.clone(), "STEP-1").is_err());
                if mode != "cancel" {
                    assert!(held.awaits_delivery_reconciliation());
                }
                let events = reopened.list_events(&run.run_id).unwrap();
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| e.event_type == RuntimeEventType::ToolStarted)
                        .count(),
                    1
                );
                assert_eq!(
                    events
                        .iter()
                        .find(|e| e.event_type == RuntimeEventType::ToolStarted)
                        .unwrap()
                        .provider,
                    "acp.opencode"
                );
                assert!(!events
                    .iter()
                    .any(|e| e.event_type == RuntimeEventType::ToolCompleted));
                let diagnostic = events
                    .iter()
                    .find(|e| e.payload["runtime_provenance"]["session_id"] == "fixture-session")
                    .unwrap();
                assert_eq!(diagnostic.provider, "acp.opencode");
                assert_eq!(diagnostic.payload["runtime_attempt"], 1);
                assert_eq!(diagnostic.payload["delivery_state"], "uncertain");
                assert_eq!(
                    diagnostic.payload["runtime_provenance"]["native_stop_proven"],
                    false
                );
                assert_eq!(diagnostic.payload["runtime_usage"]["input_tokens"], 13);
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| e.event_id.ends_with(":delivery-uncertain"))
                        .count(),
                    usize::from(mode != "cancel")
                );
            }
        }

        #[test]
        fn mismatched_native_failure_cannot_write_to_substituted_attempt() {
            let _lock = crate::store::paths::test_env_lock();
            let _env = crate::runtime::process::codex_test_support::Environment::new();
            for mode in [
                "bad_identity",
                "bad_provider",
                "replace_attempt",
                "replace_provider",
                "replace_plan",
                "replace_lease",
                "expire_lease",
            ] {
                let ledger = ledger(mode);
                let runner = WorkflowRunner::with_ledger(ledger.clone());
                let package = acp_package();
                let input = serde_json::json!({});
                let run = runner.start("fixture", &package, mode, &input).unwrap();
                let executor = NativeFailure {
                    ledger: &ledger,
                    mode,
                    calls: Cell::new(0),
                    at_return: RefCell::new(None),
                };
                let error = runner
                    .run_ready(&package, run.clone(), &input, &executor)
                    .unwrap_err();
                assert_eq!(
                    error.to_string(),
                    if matches!(mode, "replace_lease" | "expire_lease") {
                        "WORKFLOW_NATIVE_DELIVERY_LEASE_REQUIRED"
                    } else {
                        "WORKFLOW_NATIVE_DELIVERY_ATTEMPT_MISMATCH"
                    },
                    "{mode}"
                );
                let before = executor.at_return.borrow();
                let (snapshot, events) = before.as_ref().unwrap();
                assert_eq!(&ledger.get_run(&run.run_id).unwrap().unwrap(), snapshot);
                assert_eq!(&ledger.list_events(&run.run_id).unwrap(), events);
                assert_eq!(executor.calls.get(), 1);
                if mode == "replace_lease" {
                    let owner: String = rusqlite::Connection::open(ledger.path())
                        .unwrap()
                        .query_row(
                            "SELECT owner FROM local_run_leases WHERE run_id=?1",
                            [&run.run_id],
                            |row| row.get(0),
                        )
                        .unwrap();
                    assert_eq!(owner, "fixture-other-owner");
                }
            }
        }
    }

    fn mission_delivery_test_package() -> WorkflowPackage {
        let mut package = package();
        package.id = "com.himind.mission.delivery-crash".into();
        package.steps.truncate(1);
        package.artifacts.clear();
        package
    }

    fn private_delivery_test_package() -> WorkflowPackage {
        let mut package = mission_delivery_test_package();
        let step = &mut package.steps[0];
        step.kind = "runtime".into();
        step.capability_id.clear();
        step.runtime = Some(
            serde_json::from_value(serde_json::json!({
                "provider":"personal.codex","prompt":"fixture request","tool_policy":"none"
            }))
            .unwrap(),
        );
        package
    }

    struct PrivateBoundaryFixture<'a> {
        ledger: &'a LocalRunLedger,
        mode: &'a str,
    }

    impl WorkflowStepExecutor for PrivateBoundaryFixture<'_> {
        fn uses_private_mission_delivery(&self) -> bool {
            true
        }

        fn execute(
            &self,
            _: &WorkflowPackage,
            _: &WorkflowStep,
            _: &Value,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            panic!("private transport reached an unfenced entry point");
        }

        fn execute_attempt(
            &self,
            package: &WorkflowPackage,
            step: &WorkflowStep,
            input: &Value,
            attempt: &WorkflowStepAttempt<'_>,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            use std::io::Write;

            let active = attempt.require_active(self.ledger, package, step, input)?;
            assert!(self
                .ledger
                .list_events(&active.run_id)?
                .iter()
                .all(|e| { e.event_type != RuntimeEventType::ToolStarted }));
            if self.mode == "preflight-failure" {
                return Err("fixture failed before reservation".into());
            }
            let mut binding = crate::store::local_runs::mission_proposals::tests::binding();
            let exact = b"only this private request";
            binding.run_id = active.run_id.clone();
            binding.step_id = step.id.clone();
            binding.mission_id = "delivery-crash".into();
            binding.workspace_ref = active.workspace_ref.clone();
            binding.workflow_plan_digest =
                active.execution_plan.as_ref().unwrap().plan_digest.clone();
            binding.provider = active.runtime_provider.clone();
            binding.input_sha256 = format!("{:x}", Sha256::digest(exact));

            let mut wrong = binding.clone();
            wrong.attempt += 1;
            assert_eq!(
                attempt
                    .reserve_private_mission_proposal(&wrong)
                    .err()
                    .unwrap()
                    .to_string(),
                "WORKFLOW_PRIVATE_MISSION_ATTEMPT_MISMATCH"
            );
            if self.mode == "cancel-before-reservation" {
                WorkflowRunner::with_ledger(self.ledger.clone())
                    .cancel(active, "fixture canceled")?;
                assert!(attempt.reserve_private_mission_proposal(&binding).is_err());
                return Err("fixture canceled".into());
            }
            if self.mode == "pause-before-reservation" {
                WorkflowRunner::with_ledger(self.ledger.clone()).pause(active)?;
                assert!(attempt.reserve_private_mission_proposal(&binding).is_err());
                return Err("fixture paused".into());
            }
            let MissionProposalAdmission::First(permit) =
                attempt.reserve_private_mission_proposal(&binding)?
            else {
                panic!("first exact dispatch must receive a one-use permit");
            };
            assert!(matches!(
                attempt.reserve_private_mission_proposal(&binding)?,
                MissionProposalAdmission::Observed(_)
            ));
            if self.mode == "unverified-success" {
                return Ok(WorkflowStepExecution::output(
                    serde_json::json!({"passed": true}),
                ));
            }
            let _: (_, ()) = permit.send_once(exact, |_| {
                let mut writes = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.ledger.path().with_file_name("private-sends.log"))?;
                writes.write_all(b"sent\n")?;
                writes.sync_all()?;
                if self.mode == "crash-before-ack" {
                    std::process::exit(91);
                }
                if self.mode == "pause-after-send" {
                    WorkflowRunner::with_ledger(self.ledger.clone()).pause(active)?;
                }
                if matches!(self.mode, "diagnostic-hold" | "diagnostic-not-sent") {
                    return Err(crate::agent_core_contracts::PrivateMissionSendError {
                        code: "CODEX_PROPOSAL_CANCELED",
                        send_class: if self.mode == "diagnostic-hold" {
                            "hold"
                        } else {
                            "not_sent"
                        },
                        cancel_code: Some("authority_sqlite_busy"),
                    }
                    .into());
                }
                if self.mode == "untyped-sensitive-error" {
                    return Err("PRIVATE_USER_PAYLOAD_SECRET_SENTINEL".into());
                }
                Err("fixture lost acknowledgement".into())
            })?;
            unreachable!("fixture only simulates an unacknowledged turn");
        }
    }

    fn private_fixture_input() -> Value {
        serde_json::json!({"workspace_root":"E:/isolated/private-fixture"})
    }

    #[test]
    fn private_host_model_alias_matches_runtime_whitespace_and_role_precedence() {
        assert_eq!(
            private_codex_model(Some("  "), " cli:codex:gpt-6.1-sol ").unwrap(),
            "gpt-6.1-sol"
        );
        assert_eq!(
            private_codex_model(Some(" cli:codex:role-model "), "cli:codex:step-model").unwrap(),
            "role-model"
        );
        assert!(private_codex_model(None, "cli:claude:model").is_err());
    }

    #[test]
    fn private_readonly_review_admission_rejects_other_roles_steps_and_mutating_shapes() {
        let mut value = serde_json::to_value(private_delivery_test_package()).unwrap();
        value["id"] = serde_json::json!("com.himind.mission.verify.fixture");
        value["roles"] = serde_json::json!({"verifier": {
            "label":"review", "runtime_provider":"personal.codex", "model":"cli:codex:reviewer"
        }});
        value["steps"][0]["id"] = serde_json::json!("VERIFY");
        value["steps"][0]["role_id"] = serde_json::json!("verifier");
        value["steps"][0]["risk_level"] = serde_json::json!("read_only");
        value["steps"][0]["approval_required"] = serde_json::json!(false);
        let package: WorkflowPackage = serde_json::from_value(value.clone()).unwrap();
        assert!(private_readonly_review_shape(&package, &package.steps[0]));
        for (pointer, replacement) in [
            ("/id", serde_json::json!("com.himind.mission.fixture")),
            ("/steps/0/id", serde_json::json!("IMPLEMENT")),
            ("/steps/0/role_id", serde_json::json!("implementer")),
            ("/steps/0/risk_level", serde_json::json!("local_write")),
            ("/steps/0/approval_required", serde_json::json!(true)),
            (
                "/steps/0/runtime/provider",
                serde_json::json!("personal.claude"),
            ),
            ("/steps/0/runtime/allow_network", serde_json::json!(true)),
            (
                "/roles/verifier/runtime_provider",
                serde_json::json!("personal.claude"),
            ),
        ] {
            let mut changed = value.clone();
            if let Some(slot) = changed.pointer_mut(pointer) {
                *slot = replacement;
            } else if pointer == "/steps/0/runtime/allow_network" {
                changed["steps"][0]["runtime"]["allow_network"] = replacement;
            } else {
                panic!("fixture pointer absent: {pointer}");
            }
            let changed: WorkflowPackage = serde_json::from_value(changed).unwrap();
            assert!(
                !private_readonly_review_shape(&changed, &changed.steps[0]),
                "{pointer}"
            );
        }
    }

    #[test]
    fn private_host_context_observes_original_before_slot_and_allows_waiting_readback() {
        struct Inspect<'a> {
            ledger: &'a LocalRunLedger,
            resources: &'a crate::mission::CheckRuntimeResources,
        }
        impl WorkflowStepExecutor for Inspect<'_> {
            fn uses_private_mission_delivery(&self) -> bool {
                true
            }
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                panic!("unfenced")
            }
            fn execute_attempt(
                &self,
                package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
                attempt: &WorkflowStepAttempt<'_>,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let context = attempt.observe_private_mission_attempt(
                    self.ledger,
                    package,
                    step,
                    input,
                    self.resources,
                )?;
                assert!(context.readback().is_none());
                assert_eq!(context.model()?, "gpt-6.1-sol");
                let directory = context.directory()?;
                assert!(context.directory().is_err()); // no overwrite of an orphan preparation
                let mut changed = input.clone();
                changed["mission_id"] = serde_json::json!("other");
                assert!(attempt
                    .observe_private_mission_attempt(
                        self.ledger,
                        package,
                        step,
                        &changed,
                        self.resources
                    )
                    .is_err());
                let active = attempt.require_active(self.ledger, package, step, input)?;
                let mut binding = crate::store::local_runs::mission_proposals::tests::binding();
                binding.run_id = active.run_id.clone();
                binding.step_id = step.id.clone();
                binding.mission_id = "delivery-crash".into();
                binding.workspace_ref = active.workspace_ref.clone();
                binding.provider = active.runtime_provider.clone();
                binding.workflow_plan_digest =
                    active.execution_plan.as_ref().unwrap().plan_digest.clone();
                assert!(matches!(
                    attempt.reserve_private_mission_proposal(&binding)?,
                    MissionProposalAdmission::First(_)
                ));
                assert_eq!(
                    context.require_first().err().unwrap().to_string(),
                    "WORKFLOW_PRIVATE_ATTEMPT_READBACK_ONLY"
                );
                WorkflowRunner::with_ledger(self.ledger.clone()).pause(active)?;
                let recovered = attempt.observe_private_mission_attempt(
                    self.ledger,
                    package,
                    step,
                    input,
                    self.resources,
                )?;
                assert!(recovered.readback().is_some());
                assert!(recovered.require_first().is_err());
                assert_eq!(recovered.directory()?.path(), directory.path());
                let path = directory.path().to_owned();
                drop(directory);
                std::fs::remove_dir(&path)?;
                std::fs::remove_dir(path.parent().unwrap())?;
                assert!(recovered.directory().is_err());
                assert!(!path.parent().unwrap().exists());
                Err("fixture holds the original reserved attempt".into())
            }
        }
        let root =
            std::env::temp_dir().join(format!("private-host-{:016x}", rand::random::<u64>()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let resources = crate::mission::CheckRuntimeResources::prepare_at(
            &workspace,
            "delivery-crash",
            "STEP-1",
            &root.join("cache"),
        )
        .unwrap();
        let ledger = LocalRunLedger::new(root.join("runs.sqlite"));
        let mut package = private_delivery_test_package();
        package.supported_runtimes = vec!["personal.codex".into()];
        package.steps[0].runtime.as_mut().unwrap().model = " cli:codex:gpt-6.1-sol ".into();
        let input = serde_json::json!({"mission_id":"delivery-crash","task_id":"STEP-1","workspace_root":workspace,
            "host_runtime_resources":{"root":"C:/not-a-grant"}});
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let run = runner
            .start("fixture", &package, "host-context", &input)
            .unwrap();
        let report = runner
            .run_ready(
                &package,
                run,
                &input,
                &Inspect {
                    ledger: &ledger,
                    resources: &resources,
                },
            )
            .unwrap();
        assert!(report.run.awaits_delivery_reconciliation());
        assert_eq!(
            ledger
                .list_events(&report.run.run_id)
                .unwrap()
                .iter()
                .filter(|e| e.event_type == RuntimeEventType::ToolStarted)
                .count(),
            1
        );
        drop(resources);
        std::fs::remove_dir_all(root).unwrap();
    }

    struct PrivateReadbackFixture {
        root: PathBuf,
        ledger: LocalRunLedger,
        package: WorkflowPackage,
        input: Value,
        resources: crate::mission::CheckRuntimeResources,
        run: LocalRun,
    }

    impl PrivateReadbackFixture {
        fn new(reserved: bool) -> Self {
            let root = std::env::temp_dir()
                .join(format!("private-readback-{:016x}", rand::random::<u64>()));
            let workspace = root.join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            let resources = crate::mission::CheckRuntimeResources::prepare_at(
                &workspace,
                "delivery-crash",
                "STEP-1",
                &root.join("cache"),
            )
            .unwrap();
            let ledger = LocalRunLedger::new(root.join("runs.sqlite"));
            let mut package = private_delivery_test_package();
            package.steps[0].runtime.as_mut().unwrap().model = "cli:codex:model-1".into();
            let input = serde_json::json!({
                "mission_id":"delivery-crash", "task_id":"STEP-1", "workspace_root":workspace,
            });
            let runner = WorkflowRunner::with_ledger(ledger.clone());
            let mut run = runner
                .start("fixture", &package, "private-readback", &input)
                .unwrap();
            if reserved {
                run = runner
                    .run_ready(
                        &package,
                        run,
                        &input,
                        &PrivateBoundaryFixture {
                            ledger: &ledger,
                            mode: "lost-ack",
                        },
                    )
                    .unwrap()
                    .run;
                assert!(run.awaits_delivery_reconciliation());
            } else {
                run.status = LocalRunStatus::Running;
                run.current_step_id = "STEP-1".into();
                run.steps[0].status = LocalStepStatus::Running;
                run.steps[0].attempt = 1;
                ledger.save_run(&run).unwrap();
            }
            Self {
                root,
                ledger,
                package,
                input,
                resources,
                run,
            }
        }

        /// Inject a persisted pause fence independently of save_run's stronger
        /// no-redelivery guard. Production cannot clear uncertainty this way;
        /// the observer must also reject such a snapshot rather than trust it.
        fn inject_pause_fence(&self, run: &LocalRun) {
            assert_eq!(run.run_id, self.run.run_id);
            assert_eq!(run.status, LocalRunStatus::Waiting);
            assert_eq!(run.pause_kind, RunPauseKind::User);
            let connection = rusqlite::Connection::open(self.ledger.path()).unwrap();
            let changed = connection
                .execute(
                    "UPDATE local_runs SET payload_json=?2 WHERE run_id=?1 AND status='waiting'",
                    rusqlite::params![run.run_id, serde_json::to_string(run).unwrap()],
                )
                .unwrap();
            assert_eq!(changed, 1);
        }

        fn cleanup(self) {
            let Self {
                root, resources, ..
            } = self;
            drop(resources);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn private_reserved_observer_reuses_original_attempt_without_sends_or_new_permits() {
        let fixture = PrivateReadbackFixture::new(true);
        let reopened = LocalRunLedger::new(fixture.ledger.path().to_path_buf());
        let runner = WorkflowRunner::with_ledger(reopened);
        let original_events = fixture.ledger.list_events(&fixture.run.run_id).unwrap();
        let callback_count = std::cell::Cell::new(0);
        for _ in 0..2 {
            let identity = runner
                .observe_reserved_private_mission_attempt(
                    &fixture.package,
                    &fixture.run.run_id,
                    "STEP-1",
                    1,
                    &fixture.input,
                    &fixture.resources,
                    |context| {
                        callback_count.set(callback_count.get() + 1);
                        let readback = context.readback().unwrap();
                        assert_eq!(
                            context.identity(),
                            (fixture.run.run_id.as_str(), "STEP-1", 1)
                        );
                        assert_eq!(context.ledger().path(), fixture.ledger.path());
                        assert_eq!(context.package().id, fixture.package.id);
                        assert_eq!(context.step().id, "STEP-1");
                        assert_eq!(context.input()["workflow_context"]["runtime_attempt"], 1);
                        assert!(std::ptr::eq(context.resources(), &fixture.resources));
                        assert!(context.require_first().is_err());
                        assert!(context.reserve(&readback.binding).is_err());
                        // Recovery cannot create an absent native attempt slot.
                        assert!(context.directory().is_err());
                        Ok((context.identity().0.to_owned(), context.identity().2))
                    },
                )
                .unwrap();
            assert_eq!(identity, (fixture.run.run_id.clone(), 1));
            // The observer's lease has gone before the owned result escapes.
            drop(RunLeaseGuard::acquire(fixture.ledger.clone(), &fixture.run.run_id).unwrap());
        }
        assert_eq!(callback_count.get(), 2);
        assert_eq!(
            fixture
                .ledger
                .get_run(&fixture.run.run_id)
                .unwrap()
                .unwrap(),
            fixture.run
        );
        assert_eq!(
            fixture.ledger.list_events(&fixture.run.run_id).unwrap(),
            original_events
        );
        assert_eq!(
            std::fs::read(fixture.root.join("private-sends.log")).unwrap(),
            b"sent\n"
        );
        assert!(fixture
            .ledger
            .mission_proposal_readback(&fixture.run.run_id, "STEP-1", 2)
            .unwrap()
            .is_none());
        fixture.cleanup();
    }

    #[test]
    fn private_reserved_observer_holds_missing_reservation_and_changed_input_or_attempt() {
        for reserved in [false, true] {
            let fixture = PrivateReadbackFixture::new(reserved);
            let runner = WorkflowRunner::with_ledger(fixture.ledger.clone());
            let before = fixture
                .ledger
                .get_run(&fixture.run.run_id)
                .unwrap()
                .unwrap();
            let never = |_: &PrivateMissionAttempt<'_, '_>| -> Result<(), Box<dyn Error>> {
                panic!("an unreserved or mismatched attempt cannot be observed")
            };
            assert!(runner
                .observe_reserved_private_mission_attempt(
                    &fixture.package,
                    "workflow_run_absent",
                    "STEP-1",
                    1,
                    &fixture.input,
                    &fixture.resources,
                    never,
                )
                .is_err());
            if !reserved {
                assert_eq!(
                    runner
                        .observe_reserved_private_mission_attempt(
                            &fixture.package,
                            &fixture.run.run_id,
                            "STEP-1",
                            1,
                            &fixture.input,
                            &fixture.resources,
                            never,
                        )
                        .unwrap_err()
                        .to_string(),
                    "WORKFLOW_PRIVATE_OBSERVATION_RESERVATION_REQUIRED"
                );
            } else {
                assert!(runner
                    .observe_reserved_private_mission_attempt(
                        &fixture.package,
                        &fixture.run.run_id,
                        "STEP-1",
                        2,
                        &fixture.input,
                        &fixture.resources,
                        never,
                    )
                    .is_err());
                let mut changed = fixture.input.clone();
                changed["task_id"] = serde_json::json!("other-task");
                assert!(runner
                    .observe_reserved_private_mission_attempt(
                        &fixture.package,
                        &fixture.run.run_id,
                        "STEP-1",
                        1,
                        &changed,
                        &fixture.resources,
                        never,
                    )
                    .is_err());
            }
            assert_eq!(
                fixture
                    .ledger
                    .get_run(&fixture.run.run_id)
                    .unwrap()
                    .unwrap(),
                before
            );
            fixture.cleanup();
        }
    }

    #[test]
    fn private_reserved_observer_cannot_displace_active_owner_or_pause_or_cancel() {
        for mode in ["owner", "pause", "cancel"] {
            let fixture = PrivateReadbackFixture::new(true);
            let runner = WorkflowRunner::with_ledger(fixture.ledger.clone());
            let lease = if mode == "owner" {
                Some(RunLeaseGuard::acquire(fixture.ledger.clone(), &fixture.run.run_id).unwrap())
            } else {
                let mut current = fixture.run.clone();
                if mode == "pause" {
                    current.pause_kind = RunPauseKind::User;
                    assert_eq!(
                        fixture.ledger.save_run(&current).unwrap_err().to_string(),
                        LocalRun::DELIVERY_UNCERTAIN
                    );
                    fixture.inject_pause_fence(&current);
                } else {
                    runner.cancel(current, "observer fixture canceled").unwrap();
                }
                None
            };
            let before = fixture
                .ledger
                .get_run(&fixture.run.run_id)
                .unwrap()
                .unwrap();
            let error = runner
                .observe_reserved_private_mission_attempt(
                    &fixture.package,
                    &fixture.run.run_id,
                    "STEP-1",
                    1,
                    &fixture.input,
                    &fixture.resources,
                    |_| -> Result<(), Box<dyn Error>> { panic!("held attempt reached readback") },
                )
                .unwrap_err();
            if mode == "owner" {
                assert!(error.is::<WorkflowRunLeaseBusy>());
            }
            assert_eq!(
                fixture
                    .ledger
                    .get_run(&fixture.run.run_id)
                    .unwrap()
                    .unwrap(),
                before
            );
            drop(lease);
            fixture.cleanup();
        }
    }

    #[test]
    fn private_reserved_observer_rechecks_pause_cancel_and_attempt_after_callback() {
        for mode in ["pause", "cancel", "attempt"] {
            let fixture = PrivateReadbackFixture::new(true);
            let runner = WorkflowRunner::with_ledger(fixture.ledger.clone());
            assert!(runner
                .observe_reserved_private_mission_attempt(
                    &fixture.package,
                    &fixture.run.run_id,
                    "STEP-1",
                    1,
                    &fixture.input,
                    &fixture.resources,
                    |_| {
                        let mut current = fixture.ledger.get_run(&fixture.run.run_id)?.unwrap();
                        match mode {
                            "pause" => current.pause_kind = RunPauseKind::User,
                            "cancel" => {
                                runner.cancel(current, "canceled during native history lookup")?;
                                return Ok("unusable owned observation".to_owned());
                            }
                            _ => current.steps[0].attempt = 2,
                        }
                        if mode == "pause" {
                            assert_eq!(
                                fixture.ledger.save_run(&current).unwrap_err().to_string(),
                                LocalRun::DELIVERY_UNCERTAIN
                            );
                            fixture.inject_pause_fence(&current);
                        } else {
                            fixture.ledger.save_run(&current)?;
                        }
                        Ok("unusable owned observation".to_owned())
                    },
                )
                .is_err());
            let current = fixture
                .ledger
                .get_run(&fixture.run.run_id)
                .unwrap()
                .unwrap();
            match mode {
                "pause" => assert_eq!(current.pause_kind, RunPauseKind::User),
                "cancel" => assert_eq!(current.status, LocalRunStatus::Canceled),
                _ => assert_eq!(current.steps[0].attempt, 2),
            }
            assert_eq!(
                std::fs::read(fixture.root.join("private-sends.log")).unwrap(),
                b"sent\n"
            );
            fixture.cleanup();
        }
    }

    #[test]
    fn private_mission_boundary_distinguishes_preflight_cancel_and_possible_send() {
        let package = private_delivery_test_package();
        let input = private_fixture_input();
        for (mode, expected, reserved) in [
            ("preflight-failure", LocalRunStatus::Failed, false),
            ("cancel-before-reservation", LocalRunStatus::Canceled, false),
            ("pause-before-reservation", LocalRunStatus::Waiting, false),
            ("pause-after-send", LocalRunStatus::Waiting, true),
            ("lost-ack", LocalRunStatus::Waiting, true),
            ("unverified-success", LocalRunStatus::Waiting, true),
        ] {
            let ledger = ledger(mode);
            let runner = WorkflowRunner::with_ledger(ledger.clone());
            let run = runner.start("fixture", &package, mode, &input).unwrap();
            let report = runner
                .run_ready(
                    &package,
                    run,
                    &input,
                    &PrivateBoundaryFixture {
                        ledger: &ledger,
                        mode,
                    },
                )
                .unwrap();
            assert_eq!(report.run.status, expected, "{mode}");
            let events = ledger.list_events(&report.run.run_id).unwrap();
            let starts: Vec<_> = events
                .iter()
                .filter(|e| e.event_type == RuntimeEventType::ToolStarted)
                .collect();
            assert_eq!(starts.len(), usize::from(reserved), "{mode}");
            assert_eq!(
                ledger
                    .observe_mission_proposal_by_attempt(&report.run.run_id, "STEP-1", 1)
                    .unwrap()
                    .is_some(),
                reserved
            );
            if reserved {
                assert_eq!(starts[0].payload["delivery_mode"], "private_proposal_v1");
                assert!(report.run.awaits_delivery_reconciliation());
            }
            assert!(!events
                .iter()
                .any(|e| e.event_type == RuntimeEventType::ToolCompleted));
            assert_eq!(
                ledger.path().with_file_name("private-sends.log").is_file(),
                matches!(mode, "lost-ack" | "pause-after-send")
            );
        }
    }

    #[test]
    fn private_mission_diagnostic_preserves_uncertainty_and_replay_fence() {
        for mode in [
            "diagnostic-hold",
            "diagnostic-not-sent",
            "untyped-sensitive-error",
        ] {
            let ledger = ledger(mode);
            let package = private_delivery_test_package();
            let input = private_fixture_input();
            let runner = WorkflowRunner::with_ledger(ledger.clone());
            let run = runner.start("fixture", &package, mode, &input).unwrap();
            let report = runner
                .run_ready(
                    &package,
                    run,
                    &input,
                    &PrivateBoundaryFixture {
                        ledger: &ledger,
                        mode,
                    },
                )
                .unwrap();
            assert!(report.run.awaits_delivery_reconciliation());
            let before = ledger.list_events(&report.run.run_id).unwrap();
            let held: Vec<_> = before
                .iter()
                .filter(|event| event.payload["delivery_state"] == "uncertain")
                .collect();
            assert_eq!(held.len(), 1);
            if mode == "untyped-sensitive-error" {
                assert!(held[0].payload.get("diagnostic_code").is_none());
            } else {
                assert_eq!(
                    held[0].payload["diagnostic_code"],
                    "CODEX_PROPOSAL_CANCELED"
                );
                assert_eq!(
                    held[0].payload["diagnostic_cancel_code"],
                    "authority_sqlite_busy"
                );
                assert_eq!(
                    held[0].payload["diagnostic_send_class"],
                    if mode == "diagnostic-hold" {
                        "hold"
                    } else {
                        "not_sent"
                    }
                );
            }
            assert!(!serde_json::to_string(&before)
                .unwrap()
                .contains("PRIVATE_USER_PAYLOAD_SECRET_SENTINEL"));
            for _ in 0..2 {
                let next = runner
                    .run_ready(
                        &package,
                        report.run.clone(),
                        &input,
                        &PrivateBoundaryFixture {
                            ledger: &ledger,
                            mode: "must not dispatch",
                        },
                    )
                    .unwrap();
                assert!(next.run.awaits_delivery_reconciliation());
            }
            assert_eq!(ledger.list_events(&report.run.run_id).unwrap(), before);
            assert_eq!(
                std::fs::read(ledger.path().with_file_name("private-sends.log")).unwrap(),
                b"sent\n"
            );
            assert!(ledger
                .mission_proposal_readback(&report.run.run_id, "STEP-1", 1)
                .unwrap()
                .unwrap()
                .usage
                .is_none());
        }
    }

    #[test]
    fn runtime_artifact_requires_approval_and_carries_validated_revisions_across_loop() {
        // The fixture reuses its request ID, so isolate the provider receipt
        // directory alongside the per-test caller ledger.
        let _env = crate::runtime::process::codex_test_support::Environment::new();
        use serde_json::json;
        #[derive(Default)]
        struct Reports(RefCell<Vec<u64>>);
        impl WorkflowStepExecutor for Reports {
            fn execute(
                &self,
                _: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let value = if step.id == "START" {
                    1
                } else {
                    let path = input["input_artifacts"]["record"].as_str().unwrap();
                    let body: Value = serde_json::from_slice(&std::fs::read(path)?)?;
                    assert_eq!(body.as_object().unwrap().len(), 1);
                    body["value"].as_u64().unwrap() + 1
                };
                self.0.borrow_mut().push(value);
                Ok(WorkflowStepExecution::output(
                    json!({"provider":"personal.codex","report":{"value":value},"done":value==3}),
                ))
            }
        }
        let runner = WorkflowRunner::with_ledger(ledger("runtime-materials"));
        let mut pkg = package();
        pkg.source_root = runner.ledger.path().parent().unwrap().join("package");
        std::fs::create_dir_all(&pkg.source_root).unwrap();
        std::fs::write(pkg.source_root.join("value.json"),br#"{"type":"object","properties":{"value":{"type":"integer"}},"required":["value"],"additionalProperties":false}"#).unwrap();
        pkg.artifacts = serde_json::from_value(json!([{"id":"record","name":"Record","artifact_type":"record","validation":"strict","schema":"value.json","required":true}])).unwrap();
        let mut start = pkg.steps[0].clone();
        start.kind = "runtime".into();
        start.id = "START".into();
        start.capability_id.clear();
        start.risk_level = "read_only".into();
        start.approval_required = true;
        start.runtime = Some(serde_json::from_value(json!({"provider":"personal.codex","prompt":"report","result_schema":"value.json","output_artifact":"record","timeout_seconds":60})).unwrap());
        let mut body = start.clone();
        body.id = "BODY".into();
        body.approval_required = false;
        body.runtime
            .as_mut()
            .unwrap()
            .input_artifacts
            .push("record".into());
        let mut repeat = body.clone();
        repeat.id = "REPEAT".into();
        repeat.depends_on = vec!["START".into()];
        repeat.kind = "loop".into();
        repeat.runtime = None;
        repeat.loop_config = Some(Box::new(super::super::WorkflowLoop {
            max_iterations: 2,
            max_iterations_limit: 0,
            pause_for_feedback: false,
            continue_when: None,
            exit_when: Some(super::super::WorkflowCondition {
                operator: "equals".into(),
                path: "loops.REPEAT.latest.steps.BODY.done".into(),
                value: json!(true),
                conditions: vec![],
            }),
            steps: vec![body.clone()],
        }));
        pkg.steps = vec![start, repeat];
        let mut bad = pkg.clone();
        bad.artifacts[0].validation = "advisory".into();
        assert!(bad.validate().unwrap_err().contains("output_artifact"));
        let input = json!({});
        let executor = Reports::default();
        let run = runner
            .start("agent-1", &pkg, "request/runtime", &input)
            .unwrap();
        let waiting = runner.run_ready(&pkg, run, &input, &executor).unwrap();
        assert!(executor.0.borrow().is_empty());
        assert_eq!(waiting.blocked_step_id, "START");
        assert!(approval_status(&waiting.run, "ART").is_none());
        let approved = runner.approve_step(waiting.run, "START").unwrap();
        let result = runner
            .run_ready(&pkg, approved, &input, &executor)
            .unwrap()
            .run;
        assert_eq!(result.status, LocalRunStatus::Succeeded, "{}", result.error);
        assert_eq!(executor.0.borrow().as_slice(), &[1, 2, 3]);
        assert_eq!(result.artifacts.len(), 1);
        let record = &result.artifacts[0];
        let path = artifact_path(&record.uri).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), br#"{"value":3}"#);
        std::fs::write(&path, br#"{"value":4}"#).unwrap();
        let error = execution_input_from_context(&pkg, &result, &input, &input, &body).unwrap_err();
        assert!(error.to_string().contains("sha256"), "{error}");
    }

    #[test]
    fn runner_blocks_at_approval_and_completes_after_approval() {
        let runner = WorkflowRunner::with_ledger(ledger("approval"));
        let package = package();
        let executor = RecordingExecutor::default();
        let run = runner
            .start("agent-1", &package, "request-1", &serde_json::json!({}))
            .unwrap();
        let blocked = runner
            .run_ready(&package, run, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(blocked.blocked_step_id, "APPROVE");
        assert_eq!(blocked.run.status, LocalRunStatus::Waiting);
        assert_eq!(executor.steps.borrow().as_slice(), &["STEP-1", "STEP-2"]);
        let approval_event = runner
            .ledger
            .list_events(&blocked.run.run_id)
            .unwrap()
            .into_iter()
            .find(|event| event.event_type == RuntimeEventType::ApprovalRequested)
            .expect("approval request must be persisted");
        assert_eq!(
            approval_event.payload["evidence"]["STEP-2"]["step"], "STEP-2",
            "approval must carry the declared direct prerequisite output"
        );
        assert_eq!(
            approval_event.payload["execution_target"]["arguments"]["resource"],
            "actual"
        );
        assert_eq!(
            approval_event.payload["execution_target"]["arguments"]["binding_revision"],
            "revision-1"
        );
        assert!(
            approval_event.payload["evidence"].get("STEP-1").is_none(),
            "approval evidence must not include unrelated ancestors"
        );
        let child_input = workflow_child_input(
            &serde_json::json!({
                "workspace_root": "C:/workspace",
                "execution": { "entrypoint": "ignored", "exitpoint": "ignored" }
            }),
            &blocked.run,
            &runner.ledger,
        )
        .unwrap();
        assert!(child_input.get("execution").is_none());
        let child_context =
            workflow_context_value(&package, &blocked.run, &child_input, &runner.ledger, None)
                .unwrap();
        assert_eq!(child_context["parent_steps"]["STEP-2"]["step"], "STEP-2");
        assert!(child_context["input"]
            .get("_workflow_parent_steps")
            .is_none());

        let approved = runner.approve_step(blocked.run, "APPROVE").unwrap();
        let completed = runner
            .run_ready(&package, approved, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(completed.blocked_step_id, "");
        assert_eq!(completed.run.status, LocalRunStatus::Succeeded);
    }

    #[test]
    fn run_steps_carry_the_declared_role() {
        let runner = WorkflowRunner::with_ledger(ledger("role-projection"));
        let mut package = package();
        package.steps[0].role_id = "software.implementer".to_string();
        package.steps[1].role_id = "software.verifier".to_string();
        let executor = RecordingExecutor::default();
        let run = runner
            .start("agent-1", &package, "request-role", &serde_json::json!({}))
            .unwrap();

        let role_of = |step_id: &str| {
            run.steps
                .iter()
                .find(|step| step.step_id == step_id)
                .map(|step| step.role_id.as_str())
                .unwrap_or("")
        };
        // 角色从工作流声明投影到运行台账；没有声明角色的步骤保持空串，
        // 界面据此决定不渲染徽标，而不是显示一个假角色。
        assert_eq!(role_of("STEP-1"), "software.implementer");
        assert_eq!(role_of("STEP-2"), "software.verifier");
        assert_eq!(role_of("APPROVE"), "");

        let finished = runner
            .run_ready(&package, run, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(finished.blocked_step_id, "APPROVE");
    }

    #[test]
    fn delegated_child_run_is_not_counted_as_rework() {
        let runner = WorkflowRunner::with_ledger(ledger("delegate-kind"));
        let package = package();
        let parent = runner
            .start(
                "agent-1",
                &package,
                "request-parent",
                &serde_json::json!({}),
            )
            .unwrap();
        let delegated = runner
            .start_delegated(
                "agent-1",
                &package,
                "request-child",
                &serde_json::json!({}),
                &parent.run_id,
            )
            .unwrap();
        let retried = runner
            .start_with_parent(
                "agent-1",
                &package,
                "request-retry",
                &serde_json::json!({}),
                &parent.run_id,
            )
            .unwrap();

        assert_eq!(parent.parent_kind, LocalRunParentKind::Unspecified);
        assert!(delegated.parent_kind.is_delegation());
        // 沿用旧入口建子运行的时间语义是「重做」，不能被新加的委派语义悄悄改掉。
        assert_eq!(retried.parent_kind, LocalRunParentKind::Retry);
    }

    #[test]
    fn runner_stops_on_step_failure() {
        struct FailingExecutor;
        impl WorkflowStepExecutor for FailingExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                if step.id == "STEP-2" {
                    return Err("inspect failed".into());
                }
                Ok(WorkflowStepExecution::output(Value::Null))
            }
        }

        let runner = WorkflowRunner::with_ledger(ledger("failure"));
        let package = package();
        let run = runner
            .start("agent-1", &package, "request-2", &serde_json::json!({}))
            .unwrap();
        let outcome = runner
            .run_ready(&package, run, &serde_json::json!({}), &FailingExecutor)
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Failed);
        assert_eq!(outcome.run.error, "inspect failed");
        assert_eq!(outcome.completed_steps, vec!["STEP-1"]);
    }

    #[test]
    fn runner_preserves_negative_runtime_report_and_usage_while_remaining_failed() {
        struct NegativeReview;
        impl WorkflowStepExecutor for NegativeReview {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                Err(Box::new(
                    crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                        provenance: None,
                        message: "CLI exited 1 with a negative review".into(),
                        report: Some(
                            serde_json::json!({"passed":false,"reasons":["missing evidence"]}),
                        ),
                        usage: Some(crate::agent_core_contracts::LocalRunUsage {
                            input_tokens: 17,
                            output_tokens: 3,
                            estimated_cost: 0.0,
                            currency: String::new(),
                            billing_owner: "test".into(),
                        }),
                    },
                ))
            }
        }
        let runner = WorkflowRunner::with_ledger(ledger("negative-runtime-review"));
        let package = package();
        let run = runner
            .start(
                "agent-1",
                &package,
                "negative-review",
                &serde_json::json!({}),
            )
            .unwrap();
        let outcome = runner
            .run_ready(&package, run, &serde_json::json!({}), &NegativeReview)
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Failed);
        assert_eq!(outcome.run.usage.unwrap().input_tokens, 17);
        let events = runner.ledger.list_events(&outcome.run.run_id).unwrap();
        assert!(!events
            .iter()
            .any(|event| event.event_type == RuntimeEventType::ToolCompleted));
        assert!(events
            .iter()
            .any(|event| event.event_type == RuntimeEventType::Error
                && event.payload["runtime_report"]["passed"] == false
                && event.payload["runtime_report"]["reasons"][0] == "missing evidence"));
    }

    #[cfg(windows)]
    #[test]
    fn executor_workflow_receipt_commit_crash_recovers_once_after_restart() {
        use crate::runtime::process::codex_test_support::Environment;
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        env.case(&serde_json::json!({}));
        let mut package = package();
        package.steps.truncate(1);
        package.steps[0].kind = "runtime".into();
        package.steps[0].capability_id.clear();
        package.steps[0].runtime = Some(
            serde_json::from_value(serde_json::json!({"provider":"personal.codex",
            "prompt":"receipt boundary fixture","workspace_path":env.root,"timeout_seconds":5}))
            .unwrap(),
        );
        struct Runtime;
        impl WorkflowStepExecutor for Runtime {
            fn execute(
                &self,
                p: &WorkflowPackage,
                s: &WorkflowStep,
                i: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                super::super::execute_runtime_step(p, s, i, None, &|| Ok(false))
            }
        }
        let ledger = LocalRunLedger::new(env.root.join("caller.sqlite3"));
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let run = runner
            .start(
                "fixture",
                &package,
                "receipt-boundary",
                &serde_json::json!({}),
            )
            .unwrap();
        let run_id = run.run_id.clone();
        crate::runtime::codex_usage_delivery::AFTER_COMMIT.with(|v| v.set(true));
        assert!(runner
            .run_ready(&package, run, &serde_json::json!({}), &Runtime)
            .err()
            .unwrap()
            .to_string()
            .contains("injected crash"));
        let crashed = ledger.get_run(&run_id).unwrap().unwrap();
        assert_eq!(crashed.steps[0].attempt, 1);
        assert_eq!(crashed.status, LocalRunStatus::Running);
        assert!(crashed.usage.is_none());
        let receipt_id = format!("{run_id}:{}:1", package.steps[0].id);
        let receipt = crate::runtime::codex_usage::read_receipt(
            &crate::runtime::codex_usage::default_root(),
            &receipt_id,
        )
        .unwrap()
        .unwrap();
        assert!(crate::runtime::codex_usage::increment(&receipt).is_some());
        std::fs::write(
            env.root.join("package.json"),
            serde_json::to_vec(&package).unwrap(),
        )
        .unwrap();
        let output = crate::runtime::process::hidden_command(std::env::current_exe().unwrap())
            .args([
                "workflow::runner::tests::receipt_recovery_restart_worker",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env("RECEIPT_RESTART_ROOT", &env.root)
            .env("RECEIPT_RESTART_RUN", &run_id)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed; 0 ignored"));
        let restarted = WorkflowRunner::with_ledger(LocalRunLedger::new(ledger.path()));
        let failed = restarted.ledger.get_run(&run_id).unwrap().unwrap();
        assert_eq!(failed.status, LocalRunStatus::Failed);
        assert_eq!(
            failed.usage.as_ref().unwrap().input_tokens,
            crate::runtime::codex_usage::increment(&receipt)
                .unwrap()
                .input_tokens
        );
        let mut replay = failed.clone();
        restarted.recover_codex_receipts(&mut replay).unwrap();
        assert_eq!(replay.usage, failed.usage);
        let events = ledger.list_events(&run_id).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.payload["usage_receipt"]["run_id"] == receipt_id)
                .count(),
            1
        );
        assert!(events
            .iter()
            .any(|e| e.event_type == RuntimeEventType::Error
                && e.payload["receipt_recovery_only"] == true));
        assert!(!events
            .iter()
            .any(|e| e.event_type == RuntimeEventType::ToolCompleted));
    }

    #[cfg(windows)]
    #[test]
    fn executor_workflow_cancel_ack_projection_survives_process_death_and_reconciles_legacy_overwrite(
    ) {
        use crate::runtime::process::codex_test_support::{wait_file, Environment};
        use std::process::Stdio;
        let _lock = crate::store::paths::test_env_lock();
        for legacy_overwrite in [false, true] {
            let env = Environment::new();
            env.case(&serde_json::json!({"usage_40_4":true}));
            let mut package = package();
            package.steps.truncate(1);
            package.source_root = env.root.clone();
            package.steps[0].kind = "runtime".into();
            package.steps[0].capability_id.clear();
            package.steps[0].runtime=Some(serde_json::from_value(serde_json::json!({"provider":"personal.codex",
                "prompt":"AC-05 deterministic CLI fixture, not a live model","workspace_path":env.root,"timeout_seconds":5})).unwrap());
            let ledger = LocalRunLedger::new(env.root.join("caller.sqlite3"));
            let runner = WorkflowRunner::with_ledger(ledger.clone());
            let run = runner
                .start("fixture", &package, "cancel-ack", &serde_json::json!({}))
                .unwrap();
            std::fs::write(
                env.root.join("package.json"),
                serde_json::to_vec(&package).unwrap(),
            )
            .unwrap();
            let mut command =
                crate::runtime::process::hidden_command(std::env::current_exe().unwrap());
            command
                .args([
                    "workflow::runner::tests::cancel_projection_process_worker",
                    "--exact",
                    "--ignored",
                    "--nocapture",
                ])
                .env("CANCEL_PROJECTION_ROOT", &env.root)
                .env("CANCEL_PROJECTION_RUN", &run.run_id)
                .env(
                    "CANCEL_PROJECTION_MODE",
                    if legacy_overwrite {
                        "legacy"
                    } else {
                        "current"
                    },
                )
                .stdout(Stdio::from(
                    std::fs::File::create(env.root.join("interrupted-worker.log")).unwrap(),
                ))
                .stderr(Stdio::inherit());
            let (mut child, tree) =
                crate::runtime::owned_tree::OwnedTree::spawn(&mut command).unwrap();
            wait_file(&env.root.join("cancel-committed"));
            assert!(
                child.try_wait().unwrap().is_none(),
                "worker must still be alive at committed barrier"
            );
            let before = ledger.get_run(&run.run_id).unwrap().unwrap();
            assert_eq!(before.status, LocalRunStatus::Canceled);
            if legacy_overwrite {
                assert!(before.usage.is_none());
            } else {
                assert_eq!(
                    (
                        before.usage.as_ref().unwrap().input_tokens,
                        before.usage.as_ref().unwrap().output_tokens
                    ),
                    (40, 4)
                );
            }
            child.kill().unwrap();
            let death = child.wait().unwrap();
            assert!(!death.success());
            drop(tree);
            // A separate OS process runs the same startup recovery entry. This
            // is real process termination, unlike AFTER_COMMIT error injection.
            let output = crate::runtime::process::hidden_command(std::env::current_exe().unwrap())
                .args([
                    "workflow::runner::tests::cancel_projection_process_worker",
                    "--exact",
                    "--ignored",
                    "--nocapture",
                ])
                .env("CANCEL_PROJECTION_ROOT", &env.root)
                .env("CANCEL_PROJECTION_RUN", &run.run_id)
                .env("CANCEL_PROJECTION_MODE", "restart")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed; 0 ignored")
            );
            assert_eq!(
                std::fs::read_to_string(env.root.join("provider.invocations"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
            let after = ledger.get_run(&run.run_id).unwrap().unwrap();
            assert_eq!(after.status, LocalRunStatus::Canceled);
            assert_eq!(
                (
                    after.usage.unwrap().input_tokens,
                    ledger
                        .get_run(&run.run_id)
                        .unwrap()
                        .unwrap()
                        .usage
                        .unwrap()
                        .output_tokens
                ),
                (40, 4)
            );
            let events = ledger.list_events(&run.run_id).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.payload.get("usage_receipt").is_some())
                    .count(),
                1
            );
            assert!(!events
                .iter()
                .any(|e| e.event_type == RuntimeEventType::ToolCompleted));
            println!("AC-05 actual_WorkflowRunner_cancel; stale_read=true; delivery_and_ACK=true; legacy_stale_save={legacy_overwrite}; OS_process_killed=true; restart_and_concurrent_recovery=true; usage=40/4; receipt_events=1; provider_calls=1; business_success=false");
        }
    }

    #[test]
    #[ignore = "only AC-05 parent invokes this real process barrier/restart worker"]
    fn cancel_projection_process_worker() {
        let root = PathBuf::from(std::env::var_os("CANCEL_PROJECTION_ROOT").unwrap());
        let run_id = std::env::var("CANCEL_PROJECTION_RUN").unwrap();
        let mode = std::env::var("CANCEL_PROJECTION_MODE").unwrap();
        let ledger = LocalRunLedger::new(root.join("caller.sqlite3"));
        if mode == "restart" {
            std::thread::scope(|scope| {
                let handles = (0..4)
                    .map(|_| {
                        scope.spawn(|| {
                            assert_eq!(
                                crate::runtime::codex_usage_delivery::recover_bound(
                                    &crate::runtime::codex_usage::default_root()
                                )
                                .unwrap(),
                                1
                            );
                        })
                    })
                    .collect::<Vec<_>>();
                for h in handles {
                    h.join().unwrap();
                }
            });
            for _ in 0..2 {
                assert_eq!(
                    crate::runtime::codex_usage_delivery::recover_bound(
                        &crate::runtime::codex_usage::default_root()
                    )
                    .unwrap(),
                    1
                );
            }
            let current = ledger.get_run(&run_id).unwrap().unwrap();
            assert_eq!(current.status, LocalRunStatus::Canceled);
            assert_eq!(
                (
                    current.usage.as_ref().unwrap().input_tokens,
                    current.usage.as_ref().unwrap().output_tokens
                ),
                (40, 4)
            );
            return;
        }
        let package: WorkflowPackage =
            serde_json::from_slice(&std::fs::read(root.join("package.json")).unwrap()).unwrap();
        struct Runtime {
            ledger: LocalRunLedger,
            root: PathBuf,
            run: String,
            legacy: bool,
        }
        impl WorkflowStepExecutor for Runtime {
            fn execute(
                &self,
                p: &WorkflowPackage,
                s: &WorkflowStep,
                i: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let stale = self.ledger.get_run(&self.run)?.unwrap();
                assert_eq!(stale.status, LocalRunStatus::Running);
                assert!(stale.usage.is_none());
                let result = super::super::execute_runtime_step(p, s, i, None, &|| Ok(false))?;
                let ledger = self.ledger.clone();
                let run = self.run.clone();
                let step = s.id.clone();
                CANCEL_BEFORE_UPDATE.with(|hook| {
                    *hook.borrow_mut() = Some(Box::new(move || {
                        let id = format!("{run}:{step}:1");
                        let delivered = crate::runtime::codex_usage_delivery::recover(
                            &ledger,
                            &crate::runtime::codex_usage::default_root(),
                            &id,
                            &run,
                            &step,
                            1,
                        )
                        .unwrap()
                        .unwrap();
                        assert_eq!(delivered.usage.unwrap().input_tokens, 40);
                        let db = rusqlite::Connection::open(
                            crate::runtime::codex_usage::default_root().join("usage.sqlite3"),
                        )
                        .unwrap();
                        assert_eq!(
                            db.query_row(
                                "SELECT delivered FROM caller_bindings WHERE run=?1",
                                [id],
                                |r| r.get::<_, u32>(0)
                            )
                            .unwrap(),
                            1
                        );
                    }))
                });
                let root = self.root.clone();
                let ledger = self.ledger.clone();
                let legacy = self.legacy;
                let stale_id = stale.run_id.clone();
                CANCEL_AFTER_UPDATE.with(|hook| {
                    *hook.borrow_mut() = Some(Box::new(move || {
                        if legacy {
                            // Explicit fault injection of the old full-snapshot
                            // writer AFTER ACK; not current cancel implementation.
                            let mut damaged = ledger.get_run(&stale_id).unwrap().unwrap();
                            damaged.usage = None;
                            ledger.save_run(&damaged).unwrap();
                        }
                        std::fs::write(root.join("cancel-committed"), b"durable").unwrap();
                        loop {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    }))
                });
                // Same cancel entry called by capability/service; service lookup
                // itself is reviewed, not claimed as a live MCP invocation.
                WorkflowRunner::with_ledger(self.ledger.clone())
                    .cancel(stale, "AC-05 canceled")
                    .unwrap();
                Ok(result)
            }
        }
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let run = ledger.get_run(&run_id).unwrap().unwrap();
        runner
            .run_ready(
                &package,
                run,
                &serde_json::json!({}),
                &Runtime {
                    ledger,
                    root,
                    run: run_id,
                    legacy: mode == "legacy",
                },
            )
            .unwrap();
        panic!("parent must kill worker before late-cancel compensation");
    }

    #[test]
    #[ignore = "invoked by receipt boundary restart test"]
    fn receipt_recovery_restart_worker() {
        let root = std::path::PathBuf::from(std::env::var_os("RECEIPT_RESTART_ROOT").unwrap());
        let run_id = std::env::var("RECEIPT_RESTART_RUN").unwrap();
        let package: WorkflowPackage =
            serde_json::from_slice(&std::fs::read(root.join("package.json")).unwrap()).unwrap();
        struct Never;
        impl WorkflowStepExecutor for Never {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                panic!("receipt recovery must not reexecute provider");
            }
        }
        let runner = WorkflowRunner::with_ledger(LocalRunLedger::new(root.join("caller.sqlite3")));
        assert_eq!(
            crate::runtime::codex_usage_delivery::recover_bound(
                &crate::runtime::codex_usage::default_root()
            )
            .unwrap(),
            1
        );
        // Exercise the host's real startup reconciliation, which requeues a
        // running step before WorkflowRunner sees the committed receipt.
        runner.ledger.recover_running_runs(true, 200).unwrap();
        let run = runner.ledger.get_run(&run_id).unwrap().unwrap();
        let result = runner
            .run_ready(&package, run, &serde_json::json!({}), &Never)
            .unwrap();
        assert_eq!(result.run.status, LocalRunStatus::Failed);
        assert!(result.run.usage.is_some());
        let again = runner
            .run_ready(&package, result.run, &serde_json::json!({}), &Never)
            .unwrap();
        assert_eq!(again.run.status, LocalRunStatus::Failed);
    }

    #[cfg(windows)]
    #[test]
    fn executor_ordinary_runtime_runner_rejects_matching_truncated_and_negative_finals() {
        use crate::runtime::process::codex_test_support::Environment;
        let _lock = crate::store::paths::test_env_lock();
        for (case, success) in [
            (serde_json::json!({"fallback_json":true}), false),
            (serde_json::json!({"negative":true}), false),
            (serde_json::json!({}), true),
        ] {
            let env = Environment::new();
            env.case(&case);
            std::fs::write(env.root.join("schema.json"),r#"{"type":"object","required":["passed"],"properties":{"passed":{"type":"boolean"}}}"#).unwrap();
            let mut package = package();
            package.steps.truncate(2);
            package.source_root = env.root.clone();
            package.steps[0].kind = "runtime".into();
            package.steps[0].capability_id.clear();
            package.steps[0].runtime = Some(
                serde_json::from_value(serde_json::json!({
                    "provider":"personal.codex","prompt":"fixture","workspace_path":env.root,
                    "result_schema":"schema.json","timeout_seconds":5
                }))
                .unwrap(),
            );
            struct RealRuntime(std::cell::Cell<u32>);
            impl WorkflowStepExecutor for RealRuntime {
                fn execute(
                    &self,
                    package: &WorkflowPackage,
                    step: &WorkflowStep,
                    input: &Value,
                ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                    if step.runtime.is_some() {
                        return super::super::execute_runtime_step(
                            package,
                            step,
                            input,
                            None,
                            &|| Ok(false),
                        );
                    }
                    self.0.set(self.0.get() + 1);
                    Ok(WorkflowStepExecution::output(serde_json::json!({})))
                }
            }
            let executor = RealRuntime(std::cell::Cell::new(0));
            let runner = WorkflowRunner::with_ledger(ledger("executor-ordinary"));
            let run = runner
                .start("fixture", &package, "ordinary", &serde_json::json!({}))
                .unwrap();
            let outcome = runner
                .run_ready(&package, run, &serde_json::json!({}), &executor)
                .unwrap();
            assert_eq!(
                outcome.run.status,
                if success {
                    LocalRunStatus::Succeeded
                } else {
                    LocalRunStatus::Failed
                }
            );
            assert_eq!(
                executor.0.get(),
                u32::from(success),
                "no downstream dispatch on invalid/negative final"
            );
            assert_eq!(outcome.run.usage.as_ref().unwrap().input_tokens, 1);
            let restored = runner.ledger.get_run(&outcome.run.run_id).unwrap().unwrap();
            assert_eq!(restored.status, outcome.run.status);
        }
    }

    #[test]
    fn executor_cancel_rebuild_preserves_comparable_cost_and_unknown_currency() {
        for (label, second_currency, expected_currency, expected_cost) in [
            ("known", "USD", "USD", 2.0),
            ("unknown", "", "", 0.0),
            ("mixed", "EUR", "", 0.0),
        ] {
            let runner = WorkflowRunner::with_ledger(ledger(&format!("cancel-cost-{label}")));
            let package = package();
            let stale = runner
                .start("fixture", &package, label, &serde_json::json!({}))
                .unwrap();
            assert!(stale.usage.is_none());
            for (index, currency) in ["USD", second_currency].iter().enumerate() {
                let usage = crate::agent_core_contracts::LocalRunUsage {
                    input_tokens: 10 * (index as u64 + 1),
                    output_tokens: 1,
                    estimated_cost: 1.0,
                    currency: (*currency).into(),
                    billing_owner: "user".into(),
                };
                runner
                    .append_event(
                        &stale,
                        &package.steps[index],
                        RuntimeEventType::UsageRecorded,
                        serde_json::json!({"runtime_usage":usage,"runtime_attempt":1}),
                    )
                    .unwrap();
            }
            for _ in 0..2 {
                let canceled = runner
                    .cancel(stale.clone(), "fixture cancellation")
                    .unwrap();
                assert_eq!(canceled.status, LocalRunStatus::Canceled);
                let total = canceled.usage.unwrap();
                assert_eq!((total.input_tokens, total.output_tokens), (30, 2));
                assert_eq!(total.currency, expected_currency);
                assert_eq!(total.estimated_cost, expected_cost);
                assert_eq!(total.billing_owner, "user");
            }
        }
    }

    fn paid_usage(cost: f64, owner: &str) -> LocalRunUsage {
        LocalRunUsage {
            input_tokens: (cost as u64) * 10,
            output_tokens: cost as u64,
            estimated_cost: cost,
            currency: "USD".into(),
            billing_owner: owner.into(),
        }
    }

    #[test]
    fn executor_fail_when_paid_usage_survives_both_branches_and_manual_cancel() {
        struct Paid {
            mixed: bool,
        }
        impl WorkflowStepExecutor for Paid {
            fn execute(
                &self,
                _: &WorkflowPackage,
                s: &WorkflowStep,
                _: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let second = s.id == "STEP-2";
                Ok(WorkflowStepExecution {
                    output: serde_json::json!({"passed":!second}),
                    artifacts: vec![],
                    usage: Some(paid_usage(
                        if second { 2.0 } else { 1.0 },
                        if second && self.mixed {
                            "user"
                        } else {
                            "local"
                        },
                    )),
                })
            }
        }
        for tolerate in [false, true] {
            for mixed in [false, true] {
                let mut p = package();
                p.steps[1].fail_when = Some(super::super::WorkflowCondition {
                    operator: "equals".into(),
                    path: "steps.STEP-2.passed".into(),
                    value: serde_json::json!(false),
                    conditions: vec![],
                });
                if tolerate {
                    p.steps[1].on_failure = "continue".into();
                }
                let runner = WorkflowRunner::with_ledger(ledger("paid-fail-when"));
                let run = runner
                    .start("fixture", &p, "paid-fail-when", &serde_json::json!({}))
                    .unwrap();
                let result = runner
                    .run_ready(&p, run, &serde_json::json!({}), &Paid { mixed })
                    .unwrap();
                assert_eq!(
                    result.run.status,
                    if tolerate {
                        LocalRunStatus::Waiting
                    } else {
                        LocalRunStatus::Failed
                    }
                );
                let restarted =
                    WorkflowRunner::with_ledger(LocalRunLedger::new(runner.ledger.path()));
                let canceled = restarted
                    .cancel(result.run, "paid failure cancellation")
                    .unwrap();
                assert_eq!(
                    canceled.status,
                    if tolerate {
                        LocalRunStatus::Canceled
                    } else {
                        LocalRunStatus::Failed
                    }
                );
                assert_eq!(
                    canceled.usage,
                    Some(LocalRunUsage {
                        billing_owner: if mixed {
                            "mixed".into()
                        } else {
                            "local".into()
                        },
                        ..paid_usage(3.0, "local")
                    })
                );
                let events = runner.ledger.list_events(&canceled.run_id).unwrap();
                assert!(events
                    .iter()
                    .any(|e| e.event_type == RuntimeEventType::Error
                        && e.step_id == "STEP-2"
                        && e.payload["runtime_attempt"] == 1
                        && e.payload["runtime_usage"]["estimated_cost"] == 2.0));
            }
        }
    }

    #[test]
    fn executor_ordinary_publish_snapshot_event_cancel_barrier_is_atomic() {
        use std::sync::{mpsc, Arc, Mutex};
        for error_path in [false, true] {
            let mut p = package();
            p.steps.truncate(2);
            let runner = WorkflowRunner::with_ledger(ledger("ordinary-publish"));
            let run = runner
                .start("fixture", &p, "ordinary-publish", &serde_json::json!({}))
                .unwrap();
            let handle = Arc::new(Mutex::new(None));
            struct Paid {
                ledger: LocalRunLedger,
                run: String,
                handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
                error_path: bool,
            }
            impl WorkflowStepExecutor for Paid {
                fn execute(
                    &self,
                    _: &WorkflowPackage,
                    s: &WorkflowStep,
                    _: &Value,
                ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                    let second = s.id == "STEP-2";
                    if second {
                        let ledger = self.ledger.clone();
                        let run_id = self.run.clone();
                        let handle = self.handle.clone();
                        crate::runtime::codex_usage_delivery::BEFORE_ATTEMPT_EVENT.with(|hook| {
                            *hook.borrow_mut() = Some(Box::new(move |uncommitted| {
                                assert_eq!(uncommitted.usage.as_ref().unwrap().estimated_cost, 3.0);
                                // The snapshot is USD3 inside the product transaction,
                                // while another connection still sees A and no B event.
                                let stale = ledger.get_run(&run_id).unwrap().unwrap();
                                assert_eq!(stale.usage.as_ref().unwrap().estimated_cost, 1.0);
                                assert!(!ledger
                                    .list_events(&run_id)
                                    .unwrap()
                                    .iter()
                                    .any(|e| e.step_id == "STEP-2"
                                        && e.payload["runtime_usage"].is_object()));
                                let (ready_tx, ready_rx) = mpsc::channel();
                                *handle.lock().unwrap() = Some(std::thread::spawn(move || {
                                    ready_tx.send(()).unwrap();
                                    let canceled = WorkflowRunner::with_ledger(ledger)
                                        .cancel(stale, "publish barrier cancel")
                                        .unwrap();
                                    assert_eq!(canceled.status, LocalRunStatus::Canceled);
                                    assert_eq!(canceled.usage, Some(paid_usage(3.0, "local")));
                                }));
                                ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                                crate::runtime::codex_usage_delivery::AFTER_ATTEMPT_COMMIT.with(
                                    |after| {
                                        *after.borrow_mut() = Some(Box::new(move || {
                                            handle.lock().unwrap().take().unwrap().join().unwrap();
                                        }))
                                    },
                                );
                            }))
                        });
                    }
                    if second && self.error_path {
                        return Err(Box::new(
                            crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                                message: "paid provider failure".into(),
                                usage: Some(paid_usage(2.0, "local")),
                                report: None,
                                provenance: None,
                            },
                        ));
                    }
                    Ok(WorkflowStepExecution {
                        output: serde_json::json!({}),
                        artifacts: vec![],
                        usage: Some(paid_usage(if second { 2.0 } else { 1.0 }, "local")),
                    })
                }
            }
            let id = run.run_id.clone();
            let result = runner.run_ready(
                &p,
                run,
                &serde_json::json!({}),
                &Paid {
                    ledger: runner.ledger.clone(),
                    run: id.clone(),
                    handle: handle.clone(),
                    error_path,
                },
            );
            // Cancel may win before or after the runner's next stale write;
            // neither scheduling order can split the paid-work transaction.
            assert!(
                handle.lock().unwrap().is_none(),
                "cancel completed at product commit barrier"
            );
            if let Err(error) = result {
                assert!(error.to_string().contains("terminal local run"));
            }
            let restarted = WorkflowRunner::with_ledger(LocalRunLedger::new(runner.ledger.path()));
            for _ in 0..3 {
                let restored = crate::runtime::codex_usage_delivery::publish_attempt_usage(
                    &restarted.ledger,
                    &id,
                    "STEP-2",
                    1,
                    &paid_usage(2.0, "local"),
                )
                .unwrap();
                assert_eq!(restored.status, LocalRunStatus::Canceled);
                assert_eq!(restored.usage, Some(paid_usage(3.0, "local")));
                assert_eq!(
                    restarted.cancel(restored, "repeat").unwrap().status,
                    LocalRunStatus::Canceled
                );
            }
            let output = crate::runtime::process::hidden_command(std::env::current_exe().unwrap())
                .args([
                    "workflow::runner::tests::ordinary_usage_restart_worker",
                    "--exact",
                    "--ignored",
                    "--nocapture",
                ])
                .env("ORDINARY_RESTART_DB", runner.ledger.path())
                .env("ORDINARY_RESTART_RUN", &id)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert_eq!(
                runner
                    .ledger
                    .list_events(&id)
                    .unwrap()
                    .iter()
                    .filter(|e| e.event_id == format!("{id}:attempt-usage:STEP-2:1"))
                    .count(),
                1
            );
        }
    }

    #[test]
    #[ignore = "invoked only by ordinary publication/cancel parent after committed barrier"]
    fn ordinary_usage_restart_worker() {
        let ledger = LocalRunLedger::new(std::env::var_os("ORDINARY_RESTART_DB").unwrap());
        let id = std::env::var("ORDINARY_RESTART_RUN").unwrap();
        for _ in 0..3 {
            let run = crate::runtime::codex_usage_delivery::publish_attempt_usage(
                &ledger,
                &id,
                "STEP-2",
                1,
                &paid_usage(2.0, "local"),
            )
            .unwrap();
            assert_eq!(run.status, LocalRunStatus::Canceled);
            assert_eq!(run.usage, Some(paid_usage(3.0, "local")));
            WorkflowRunner::with_ledger(ledger.clone())
                .cancel(run, "restart replay")
                .unwrap();
        }
    }

    #[test]
    fn executor_late_ordinary_usage_after_completed_cancel_projects_once() {
        for error_path in [false, true] {
            let runner = WorkflowRunner::with_ledger(ledger("late-ordinary"));
            let mut p = package();
            p.steps.truncate(2);
            let run = runner
                .start("fixture", &p, "late-ordinary", &serde_json::json!({}))
                .unwrap();
            struct Paid {
                ledger: LocalRunLedger,
                id: String,
                error_path: bool,
            }
            impl WorkflowStepExecutor for Paid {
                fn execute(
                    &self,
                    _: &WorkflowPackage,
                    s: &WorkflowStep,
                    _: &Value,
                ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                    if s.id == "STEP-2" {
                        let (release, ready) = std::sync::mpsc::sync_channel(0);
                        let ledger = self.ledger.clone();
                        let id = self.id.clone();
                        let cancel = std::thread::spawn(move || {
                            let runner = WorkflowRunner::with_ledger(ledger.clone());
                            let canceled = runner
                                .cancel(
                                    ledger.get_run(&id).unwrap().unwrap(),
                                    "actual completed cancellation",
                                )
                                .unwrap();
                            assert_eq!(canceled.status, LocalRunStatus::Canceled);
                            let db = rusqlite::Connection::open(ledger.path()).unwrap();
                            let raw:String=db.query_row("SELECT payload_json FROM projection_outbox WHERE aggregate_id=?1 ORDER BY id DESC LIMIT 1",[&id],|r|r.get(0)).unwrap();
                            let value: Value = serde_json::from_str(&raw).unwrap();
                            assert_eq!(value["run"]["usage"]["estimated_cost"], 1.0);
                            assert_eq!(value["run"]["status"], "canceled");
                            db.execute("UPDATE projection_outbox SET status='projected' WHERE aggregate_id=?1",[&id]).unwrap();
                            release.send(()).unwrap();
                        });
                        ready.recv_timeout(Duration::from_secs(5)).unwrap();
                        cancel.join().unwrap();
                        if self.error_path {
                            return Err(Box::new(
                                crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                                    message: "late paid failure".into(),
                                    usage: Some(paid_usage(2.0, "local")),
                                    report: None,
                                    provenance: None,
                                },
                            ));
                        }
                    }
                    Ok(WorkflowStepExecution {
                        output: serde_json::json!({}),
                        artifacts: vec![],
                        usage: Some(paid_usage(
                            if s.id == "STEP-2" { 2.0 } else { 1.0 },
                            "local",
                        )),
                    })
                }
            }
            let id = run.run_id.clone();
            let result = runner
                .run_ready(
                    &p,
                    run,
                    &serde_json::json!({}),
                    &Paid {
                        ledger: runner.ledger.clone(),
                        id: id.clone(),
                        error_path,
                    },
                )
                .unwrap()
                .run;
            assert_eq!(result.status, LocalRunStatus::Canceled);
            assert_eq!(result.usage, Some(paid_usage(3.0, "local")));
            assert_eq!(
                runner.ledger.get_run(&id).unwrap().unwrap().usage,
                result.usage
            );
            let db = rusqlite::Connection::open(runner.ledger.path()).unwrap();
            let raw:String=db.query_row("SELECT payload_json FROM projection_outbox WHERE aggregate_id=?1 ORDER BY id DESC LIMIT 1",[&id],|r|r.get(0)).unwrap();
            let value: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(value["run"], serde_json::to_value(&result).unwrap());
            db.execute(
                "UPDATE projection_outbox SET status='projected' WHERE aggregate_id=?1",
                [&id],
            )
            .unwrap();
            for _ in 0..3 {
                let restored = crate::runtime::codex_usage_delivery::publish_attempt_usage(
                    &runner.ledger,
                    &id,
                    "STEP-2",
                    1,
                    &paid_usage(2.0, "local"),
                )
                .unwrap();
                runner.cancel(restored, "terminal no-op").unwrap();
                let state:(String,String)=db.query_row("SELECT status,payload_json FROM projection_outbox WHERE aggregate_id=?1 ORDER BY id DESC LIMIT 1",[&id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
                assert_eq!(state, ("projected".into(), raw.clone()));
            }
            assert_eq!(
                runner
                    .ledger
                    .list_events(&id)
                    .unwrap()
                    .iter()
                    .filter(|e| e.event_id == format!("{id}:attempt-usage:STEP-2:1"))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn executor_terminal_cancel_is_transactional_noop_for_stale_and_current_callers() {
        for status in [
            LocalRunStatus::Succeeded,
            LocalRunStatus::Failed,
            LocalRunStatus::Canceled,
        ] {
            let runner = WorkflowRunner::with_ledger(ledger("terminal-noop"));
            let p = package();
            let stale = runner
                .start("fixture", &p, "terminal-noop", &serde_json::json!({}))
                .unwrap();
            let mut terminal = stale.clone();
            terminal.status = status.clone();
            terminal.current_step_id.clear();
            terminal.error = "preserved failure history".into();
            runner.ledger.save_run(&terminal).unwrap();
            runner.append_event(&terminal,&p.steps[0],RuntimeEventType::UsageRecorded,
                serde_json::json!({"runtime_usage":paid_usage(1.0,"local"),"runtime_attempt":1})).unwrap();
            crate::agent_core_service::AgentCoreRunRecorder::with_ledger(runner.ledger.clone())
                .project(&terminal)
                .unwrap();
            let db = rusqlite::Connection::open(runner.ledger.path()).unwrap();
            db.execute_batch("UPDATE projection_outbox SET status='projected'; CREATE TRIGGER reject_noop_update BEFORE UPDATE ON local_runs BEGIN SELECT RAISE(ABORT,'terminal no-op must not UPDATE'); END;").unwrap();
            let snapshot = || {
                ["local_runs", "runtime_events", "projection_outbox"].map(|table| {
                    let mut q = db
                        .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
                        .unwrap();
                    let columns = q.column_count();
                    let rows = q
                        .query_map([], |r| {
                            Ok((0..columns)
                                .map(|i| format!("{:?}", r.get_ref(i).unwrap()))
                                .collect::<Vec<_>>())
                        })
                        .unwrap()
                        .collect::<Result<Vec<_>, _>>()
                        .unwrap();
                    rows
                })
            };
            let before = snapshot();
            for caller in [stale, terminal.clone()] {
                assert_eq!(
                    serde_json::to_value(runner.cancel(caller, "must not replace").unwrap())
                        .unwrap(),
                    serde_json::to_value(&terminal).unwrap()
                );
                assert_eq!(
                    snapshot(),
                    before,
                    "payload/events/outbox all stay byte-identical"
                );
            }
        }
    }

    #[test]
    fn executor_paid_attempt_delivery_replay_is_additive_and_preserves_owner() {
        for mixed in [false, true] {
            let runner = WorkflowRunner::with_ledger(ledger("paid-attempt-replay"));
            let p = package();
            let run = runner
                .start("fixture", &p, "paid-attempt-replay", &serde_json::json!({}))
                .unwrap();
            let first = crate::runtime::codex_usage_delivery::publish_attempt_usage(
                &runner.ledger,
                &run.run_id,
                "STEP-1",
                1,
                &paid_usage(1.0, "local"),
            )
            .unwrap();
            assert_eq!(first.usage, Some(paid_usage(1.0, "local")));
            for _ in 0..2 {
                crate::runtime::codex_usage_delivery::publish_attempt_usage(
                    &runner.ledger,
                    &run.run_id,
                    "STEP-1",
                    2,
                    &paid_usage(2.0, if mixed { "user" } else { "local" }),
                )
                .unwrap();
            }
            let restored = WorkflowRunner::with_ledger(LocalRunLedger::new(runner.ledger.path()))
                .cancel(run, "restart cancel")
                .unwrap();
            assert_eq!(
                restored.usage,
                Some(LocalRunUsage {
                    billing_owner: if mixed {
                        "mixed".into()
                    } else {
                        "local".into()
                    },
                    ..paid_usage(3.0, "local")
                })
            );
        }
    }

    #[test]
    fn executor_ordinary_retry_entry_preserves_paid_failure_and_does_not_reexecute_completed_attempt(
    ) {
        struct PaidRetry(std::cell::Cell<u32>);
        impl WorkflowStepExecutor for PaidRetry {
            fn execute(
                &self,
                _: &WorkflowPackage,
                _: &WorkflowStep,
                input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                self.0.set(self.0.get() + 1);
                let attempt = input["workflow_context"]["runtime_attempt"]
                    .as_u64()
                    .unwrap();
                if attempt == 1 {
                    return Err(Box::new(
                        crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                            message: "original paid failure".into(),
                            usage: Some(paid_usage(1.0, "local")),
                            provenance: None,
                            report: None,
                        },
                    ));
                }
                assert_eq!(attempt, 2);
                Ok(WorkflowStepExecution {
                    output: serde_json::json!({}),
                    artifacts: vec![],
                    usage: Some(paid_usage(2.0, "local")),
                })
            }
        }
        let runner = WorkflowRunner::with_ledger(ledger("paid-retry-entry"));
        let mut p = package();
        p.steps.remove(1);
        p.id = "com.himind.workflow.paid-retry-uninstalled-fixture".into();
        p.steps[0].on_failure = "continue".into();
        p.steps[1].depends_on = vec!["STEP-1".into()];
        let provider = PaidRetry(std::cell::Cell::new(0));
        let run = runner
            .start("fixture", &p, "paid-retry-entry", &serde_json::json!({}))
            .unwrap();
        let failed = runner
            .run_ready(&p, run, &serde_json::json!({}), &provider)
            .unwrap()
            .run;
        assert_eq!(failed.status, LocalRunStatus::Waiting);
        assert_eq!(failed.steps[0].status, LocalStepStatus::Skipped);
        assert_eq!(failed.usage, Some(paid_usage(1.0, "local")));
        let retry = runner.retry_step(failed, "STEP-1").unwrap();
        let restarted = WorkflowRunner::with_ledger(LocalRunLedger::new(runner.ledger.path()));
        let done = restarted
            .run_ready(&p, retry, &serde_json::json!({}), &provider)
            .unwrap()
            .run;
        assert_eq!(done.status, LocalRunStatus::Waiting);
        assert_eq!(done.usage, Some(paid_usage(3.0, "local")));
        for _ in 0..2 {
            assert_eq!(
                restarted
                    .run_ready(&p, done.clone(), &serde_json::json!({}), &provider)
                    .unwrap()
                    .run
                    .usage,
                done.usage
            );
        }
        assert_eq!(provider.0.get(), 2);
        assert!(runner
            .ledger
            .list_events(&done.run_id)
            .unwrap()
            .iter()
            .any(|e| e.payload["error"] == "degraded after failure: original paid failure"));
    }

    #[test]
    fn executor_usage_replay_retry_restart_and_unknown_currency() {
        let runner = WorkflowRunner::with_ledger(ledger("executor-usage"));
        let package = package();
        let run = runner
            .start("fixture", &package, "usage", &serde_json::json!({}))
            .unwrap();
        let usage = |tokens, currency: &str| crate::agent_core_contracts::LocalRunUsage {
            input_tokens: tokens,
            output_tokens: 1,
            estimated_cost: 1.0,
            currency: currency.into(),
            billing_owner: "user".into(),
        };
        for (step, attempt, tokens) in [(0, 1, 10), (1, 1, 20), (1, 1, 20)] {
            runner.append_event(&run,&package.steps[step],RuntimeEventType::UsageRecorded,
                serde_json::json!({"runtime_usage":usage(tokens,"USD"),"runtime_attempt":attempt})).unwrap();
        }
        let restarted = WorkflowRunner::with_ledger(runner.ledger.clone());
        let total = super::reconcile_step_usage(
            &restarted.ledger,
            &run.run_id,
            &package.steps[0].id,
            2,
            &usage(7, "USD"),
        )
        .unwrap();
        assert_eq!(
            total.input_tokens, 37,
            "new retry is additive, duplicate snapshot is idempotent"
        );
        assert_eq!(total.estimated_cost, 3.0);
        let unknown = super::reconcile_step_usage(
            &restarted.ledger,
            &run.run_id,
            &package.steps[0].id,
            2,
            &usage(7, ""),
        )
        .unwrap();
        assert_eq!(unknown.input_tokens, 37);
        assert!(
            unknown.currency.is_empty(),
            "unknown cost must not be a comparable USD zero"
        );
    }

    #[test]
    fn runner_preserves_cancellation_that_arrives_during_a_step() {
        struct SlowExecutor {
            entered: mpsc::Sender<()>,
            canceled: mpsc::Receiver<()>,
        }
        impl WorkflowStepExecutor for SlowExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                _step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                self.entered.send(())?;
                // The cancellation must occur after this paid step entered,
                // and commit before it returns. Wall-clock sleeps allowed the
                // cancel thread to win before entry under parallel test load,
                // legitimately producing no usage and testing another path.
                self.canceled.recv_timeout(Duration::from_secs(10))?;
                let mut execution = WorkflowStepExecution::output(Value::Null);
                execution.usage = Some(crate::agent_core_contracts::LocalRunUsage {
                    input_tokens: 5,
                    output_tokens: 2,
                    estimated_cost: 0.0,
                    currency: String::new(),
                    billing_owner: "user".into(),
                });
                Ok(execution)
            }
        }

        let runner = WorkflowRunner::with_ledger(ledger("cancel-during-step"));
        let package = package();
        let run = runner
            .start(
                "agent-1",
                &package,
                "request-cancel",
                &serde_json::json!({}),
            )
            .unwrap();
        let run_id = run.run_id.clone();
        let cancel_runner = WorkflowRunner::with_ledger(runner.ledger.clone());
        let (entered, started) = mpsc::channel();
        let (canceled, committed) = mpsc::channel();
        let cancel_handle = thread::spawn(move || {
            started.recv_timeout(Duration::from_secs(10)).unwrap();
            let current = cancel_runner.ledger.get_run(&run_id).unwrap().unwrap();
            cancel_runner
                .cancel(current, "canceled during workflow step")
                .unwrap();
            canceled.send(()).unwrap();
        });
        let outcome = runner
            .run_ready(
                &package,
                run,
                &serde_json::json!({}),
                &SlowExecutor {
                    entered,
                    canceled: committed,
                },
            )
            .unwrap();
        cancel_handle.join().unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Canceled);
        assert_eq!(outcome.run.error, "canceled during workflow step");
        assert!(outcome.completed_steps.is_empty());
        assert_eq!(outcome.run.usage.as_ref().unwrap().input_tokens, 5);
        assert_eq!(
            runner
                .ledger
                .get_run(&outcome.run.run_id)
                .unwrap()
                .unwrap()
                .usage
                .unwrap()
                .output_tokens,
            2
        );
    }

    /// 步骤实际使用的模型必须落到 `LocalRunStep.model`：前端据此显示
    /// 「这一步用了哪个模型」，不再只有 builtin 有模型信息。
    #[test]
    fn runner_records_the_model_each_step_actually_used() {
        let _lock = crate::store::paths::test_env_lock();
        #[cfg(windows)]
        let _env = crate::runtime::process::codex_test_support::Environment::new();
        struct ModeledExecutor;
        impl WorkflowStepExecutor for ModeledExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                Ok(WorkflowStepExecution::output(serde_json::json!({
                    "provider": if step.id == "STEP-1" { "himind.builtin" } else { "acp.claude" },
                    "model": if step.id == "STEP-1" {
                        "himind:svc-a:deepseek-chat"
                    } else {
                        "claude-sonnet-4-5"
                    },
                })))
            }
        }

        let ledger = ledger("step-model-facts");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let mut package = package();
        package.artifacts.clear();
        package.candidate = None;
        package.execution_policy = "strict".to_string();
        package.entrypoints.clear();
        package.exits.clear();
        package.default_entrypoint.clear();
        package.default_exitpoint.clear();
        package.steps = vec![
            WorkflowStep {
                id: "STEP-1".to_string(),
                title: "Builtin".to_string(),
                kind: "runtime".to_string(),
                capability_id: String::new(),
                runtime: Some(super::super::WorkflowRuntimeStep {
                    runtime_instance_id: None,
                    permission_mode: String::new(),
                    provider: "himind.builtin".to_string(),
                    prompt: "a".to_string(),
                    workspace_path: String::new(),
                    result_schema: String::new(),
                    allow_network: None,
                    input_artifacts: Vec::new(),
                    output_artifact: String::new(),
                    tool_policy: String::new(),
                    model: "himind:svc-a:deepseek-chat".to_string(),
                    model_fallbacks: Vec::new(),
                    timeout_seconds: 60,
                }),
                delegate: None,
                loop_config: None,
                when: None,
                fail_when: None,
                candidate_action: String::new(),
                input: serde_json::json!({}),
                execution_mode: "sync".to_string(),
                role_id: String::new(),
                risk_level: "local_write".to_string(),
                approval_required: false,
                on_failure: String::new(),
                depends_on: Vec::new(),
            },
            WorkflowStep {
                id: "STEP-2".to_string(),
                title: "ACP".to_string(),
                kind: "runtime".to_string(),
                capability_id: String::new(),
                runtime: Some(super::super::WorkflowRuntimeStep {
                    runtime_instance_id: None,
                    permission_mode: String::new(),
                    provider: "acp.claude".to_string(),
                    prompt: "b".to_string(),
                    workspace_path: String::new(),
                    result_schema: String::new(),
                    allow_network: None,
                    input_artifacts: Vec::new(),
                    output_artifact: String::new(),
                    tool_policy: String::new(),
                    model: "acp:claude:claude-sonnet-4-5".to_string(),
                    model_fallbacks: Vec::new(),
                    timeout_seconds: 60,
                }),
                delegate: None,
                loop_config: None,
                when: None,
                fail_when: None,
                candidate_action: String::new(),
                input: serde_json::json!({}),
                execution_mode: "sync".to_string(),
                role_id: String::new(),
                risk_level: "local_write".to_string(),
                approval_required: false,
                on_failure: String::new(),
                depends_on: vec!["STEP-1".to_string()],
            },
        ];
        package.supported_runtimes = vec!["himind.builtin".to_string(), "acp.claude".to_string()];

        let run = runner
            .start(
                "agent-1",
                &package,
                "model-facts",
                &serde_json::json!({"workspace_root": "C:/w"}),
            )
            .unwrap();
        let outcome = runner
            .run_ready(
                &package,
                run,
                &serde_json::json!({"workspace_root": "C:/w"}),
                &ModeledExecutor,
            )
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
        let first = outcome
            .run
            .steps
            .iter()
            .find(|s| s.step_id == "STEP-1")
            .unwrap();
        assert_eq!(first.model, "himind:svc-a:deepseek-chat");
        assert_eq!(first.runtime_provider, "himind.builtin");
        let second = outcome
            .run
            .steps
            .iter()
            .find(|s| s.step_id == "STEP-2")
            .unwrap();
        assert_eq!(second.model, "claude-sonnet-4-5");
        assert_eq!(second.runtime_provider, "acp.claude");
    }

    #[test]
    fn runner_records_artifacts_and_passes_prior_output_to_resumed_steps() {
        struct ArtifactExecutor {
            second_step_input: RefCell<Value>,
            artifact_path: PathBuf,
        }

        impl WorkflowStepExecutor for ArtifactExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                if step.id == "STEP-1" {
                    return Ok(WorkflowStepExecution {
                        output: serde_json::json!({"value": 42}),
                        artifacts: vec![WorkflowArtifactOutput {
                            artifact_id: "record".to_string(),
                            artifact_type: "record".to_string(),
                            name: "Record".to_string(),
                            uri: self.artifact_path.to_string_lossy().to_string(),
                            sha256: format!(
                                "{:x}",
                                Sha256::digest(std::fs::read(&self.artifact_path).unwrap())
                            ),
                            size_bytes: 12,
                        }],
                        usage: None,
                    });
                }
                *self.second_step_input.borrow_mut() = input.clone();
                Ok(WorkflowStepExecution::output(
                    serde_json::json!({"ok": true}),
                ))
            }
        }

        let mut workflow = package();
        let artifact_root = std::env::temp_dir().join(format!(
            "himind-workflow-artifact-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&artifact_root).unwrap();
        let artifact_path = artifact_root.join("record.json");
        std::fs::write(&artifact_path, br#"{"value":42}"#).unwrap();
        std::fs::write(
            artifact_root.join("record.schema.json"),
            br#"{
              "type":"object",
              "required":["value"],
              "properties":{"value":{"type":"integer"}},
              "additionalProperties":false
            }"#,
        )
        .unwrap();
        workflow.source_root = artifact_root.clone();
        workflow.steps = vec![
            WorkflowStep {
                id: "STEP-1".to_string(),
                title: "First".to_string(),
                kind: "capability".to_string(),
                capability_id: "test.first".to_string(),
                runtime: None,
                loop_config: None,
                delegate: None,
                when: None,
                fail_when: None,
                candidate_action: String::new(),
                input: serde_json::json!({}),
                execution_mode: "sync".to_string(),
                role_id: String::new(),
                risk_level: "read_only".to_string(),
                approval_required: false,
                on_failure: String::new(),
                depends_on: Vec::new(),
            },
            WorkflowStep {
                id: "STEP-2".to_string(),
                title: "Second".to_string(),
                kind: "capability".to_string(),
                capability_id: "test.second".to_string(),
                runtime: None,
                loop_config: None,
                delegate: None,
                when: None,
                fail_when: None,
                candidate_action: String::new(),
                input: serde_json::json!({"fixed": true}),
                execution_mode: "sync".to_string(),
                role_id: String::new(),
                risk_level: "read_only".to_string(),
                approval_required: false,
                on_failure: String::new(),
                depends_on: vec!["STEP-1".to_string()],
            },
        ];
        workflow.artifacts = vec![super::super::WorkflowArtifact {
            id: "record".to_string(),
            artifact_type: "record".to_string(),
            name: "Record".to_string(),
            schema: "record.schema.json".to_string(),
            required: true,
            validation: "strict".to_string(),
            max_bytes: 1024,
        }];
        let executor = ArtifactExecutor {
            second_step_input: RefCell::new(Value::Null),
            artifact_path,
        };
        let runner = WorkflowRunner::with_ledger(ledger("artifacts"));
        let run = runner
            .start(
                "agent-1",
                &workflow,
                "request-artifact",
                &serde_json::json!({"root": true}),
            )
            .unwrap();
        let outcome = runner
            .run_ready(
                &workflow,
                run,
                &serde_json::json!({"root": true}),
                &executor,
            )
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
        assert_eq!(outcome.run.artifacts.len(), 1);
        let seen = executor.second_step_input.borrow();
        assert_eq!(seen["root"].as_bool(), Some(true));
        assert_eq!(seen["fixed"].as_bool(), Some(true));
        assert_eq!(seen["workflow_context"]["steps"]["STEP-1"]["value"], 42);
        let _ = std::fs::remove_dir_all(artifact_root);
    }

    #[test]
    fn strict_artifact_schema_rejects_invalid_content() {
        let root = std::env::temp_dir().join(format!(
            "himind-workflow-artifact-invalid-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("record.json"), br#"{"value":"wrong"}"#).unwrap();
        std::fs::write(
            root.join("record.schema.json"),
            br#"{
              "type":"object",
              "required":["value"],
              "properties":{"value":{"type":"integer"}},
              "additionalProperties":false
            }"#,
        )
        .unwrap();
        let definition = super::super::WorkflowArtifact {
            id: "record".to_string(),
            artifact_type: "record".to_string(),
            name: "Record".to_string(),
            schema: "record.schema.json".to_string(),
            required: true,
            validation: "strict".to_string(),
            max_bytes: 1024,
        };
        let artifact = LocalRunArtifact {
            artifact_id: "record".to_string(),
            artifact_type: "record".to_string(),
            name: "Record".to_string(),
            uri: root.join("record.json").to_string_lossy().to_string(),
            sha256: String::new(),
            size_bytes: 0,
        };
        let mut workflow = package();
        workflow.source_root = root.clone();
        assert!(
            validate_artifact_contract(&workflow, &definition, &artifact)
                .unwrap_err()
                .to_string()
                .contains("schema validation")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn strict_artifact_requires_matching_sha256() {
        let root = std::env::temp_dir().join(format!(
            "himind-workflow-artifact-digest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("record.json");
        std::fs::write(&path, br#"{"value":42}"#).unwrap();
        let definition = super::super::WorkflowArtifact {
            id: "record".to_string(),
            artifact_type: "record".to_string(),
            name: "Record".to_string(),
            schema: String::new(),
            required: true,
            validation: "strict".to_string(),
            max_bytes: 1024,
        };
        let mut workflow = package();
        workflow.source_root = root.clone();

        let missing = LocalRunArtifact {
            artifact_id: "record".to_string(),
            artifact_type: "record".to_string(),
            name: "Record".to_string(),
            uri: path.to_string_lossy().to_string(),
            sha256: String::new(),
            size_bytes: 0,
        };
        assert!(validate_artifact_contract(&workflow, &definition, &missing)
            .unwrap_err()
            .to_string()
            .contains("must include sha256"));

        let mismatched = LocalRunArtifact {
            sha256: "0".repeat(64),
            ..missing
        };
        assert!(
            validate_artifact_contract(&workflow, &definition, &mismatched)
                .unwrap_err()
                .to_string()
                .contains("does not match")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn fail_when_turns_successful_output_into_a_failed_step() {
        struct FailedAcceptanceExecutor;
        impl WorkflowStepExecutor for FailedAcceptanceExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                _step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                Ok(WorkflowStepExecution::output(serde_json::json!({
                    "passed": false
                })))
            }
        }

        let mut workflow = package();
        workflow.artifacts.clear();
        workflow.steps = vec![WorkflowStep {
            id: "WX-ACCEPTANCE".to_string(),
            title: "Acceptance".to_string(),
            kind: "capability".to_string(),
            capability_id: "test.first".to_string(),
            runtime: None,
            loop_config: None,
            delegate: None,
            when: None,
            fail_when: Some(super::super::WorkflowCondition {
                operator: "equals".to_string(),
                path: "steps.WX-ACCEPTANCE.passed".to_string(),
                value: serde_json::json!(false),
                conditions: Vec::new(),
            }),
            candidate_action: String::new(),
            input: serde_json::json!({}),
            execution_mode: "sync".to_string(),
            role_id: String::new(),
            risk_level: "local_write".to_string(),
            approval_required: false,
            on_failure: String::new(),
            depends_on: Vec::new(),
        }];
        let runner = WorkflowRunner::with_ledger(ledger("fail-when"));
        let run = runner
            .start("agent-1", &workflow, "fail-when", &serde_json::json!({}))
            .unwrap();
        let outcome = runner
            .run_ready(
                &workflow,
                run,
                &serde_json::json!({}),
                &FailedAcceptanceExecutor,
            )
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Failed);
        assert!(outcome.run.error.contains("fail_when"));
        assert_eq!(outcome.completed_steps.len(), 0);
    }

    #[test]
    fn candidate_binding_rejects_a_different_candidate_id() {
        let root = std::env::temp_dir().join(format!(
            "himind-workflow-binding-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let artifact_path = root.join("acceptance.json");
        std::fs::write(
            &artifact_path,
            br#"{
              "candidate_id":"candidate-other",
              "commit_sha":"commit-1",
              "tree_digest":"tree-1"
            }"#,
        )
        .unwrap();
        let definition = super::super::WorkflowArtifact {
            id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            schema: String::new(),
            required: true,
            validation: "strict".to_string(),
            max_bytes: 1024,
        };
        let artifact = LocalRunArtifact {
            artifact_id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            uri: artifact_path.to_string_lossy().to_string(),
            sha256: String::new(),
            size_bytes: 0,
        };
        let candidate = serde_json::json!({
            "candidate_id":"candidate-current",
            "commit_sha":"commit-1",
            "tree_digest":"tree-1"
        });
        let error = validate_candidate_artifact_binding(&definition, &artifact, Some(&candidate))
            .unwrap_err();
        assert!(error.to_string().contains("candidate_id"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn passed_acceptance_requires_stable_tester_id() {
        let root = std::env::temp_dir().join(format!(
            "himind-workflow-attestation-tester-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let evidence_path = root.join("acceptance.png");
        std::fs::write(&evidence_path, b"evidence").unwrap();
        let artifact_path = root.join("acceptance.json");
        std::fs::write(
            &artifact_path,
            serde_json::json!({
                "candidate_id": "candidate-current",
                "commit_sha": "commit-1",
                "tree_digest": "tree-1",
                "passed": true,
                "evidence_paths": [evidence_path.to_string_lossy()]
            })
            .to_string(),
        )
        .unwrap();
        let definition = super::super::WorkflowArtifact {
            id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            schema: String::new(),
            required: true,
            validation: "strict".to_string(),
            max_bytes: 4096,
        };
        let artifact = LocalRunArtifact {
            artifact_id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            uri: artifact_path.to_string_lossy().to_string(),
            sha256: String::new(),
            size_bytes: 0,
        };
        let candidate = serde_json::json!({
            "candidate_id": "candidate-current",
            "commit_sha": "commit-1",
            "tree_digest": "tree-1"
        });
        let error = validate_candidate_artifact_binding(&definition, &artifact, Some(&candidate))
            .unwrap_err();
        assert!(error.to_string().contains("tester_id"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn passed_acceptance_requires_a_non_empty_responsibility_chain() {
        let root = std::env::temp_dir().join(format!(
            "himind-workflow-attestation-chain-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let artifact_path = root.join("acceptance.json");
        std::fs::write(
            &artifact_path,
            serde_json::json!({
                "candidate_id": "candidate-current",
                "commit_sha": "commit-1",
                "tree_digest": "tree-1",
                "passed": true,
                "tester_id": "tester-1",
                "attested_at": "2026-09-18T10:00:00Z",
                "evidence_signature": format!("sha256:{}", "0".repeat(64)),
                "responsibility_chain": []
            })
            .to_string(),
        )
        .unwrap();
        let definition = super::super::WorkflowArtifact {
            id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            schema: String::new(),
            required: true,
            validation: "strict".to_string(),
            max_bytes: 4096,
        };
        let artifact = LocalRunArtifact {
            artifact_id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            uri: artifact_path.to_string_lossy().to_string(),
            sha256: String::new(),
            size_bytes: 0,
        };
        let candidate = serde_json::json!({
            "candidate_id": "candidate-current",
            "commit_sha": "commit-1",
            "tree_digest": "tree-1"
        });
        let error = validate_candidate_artifact_binding(&definition, &artifact, Some(&candidate))
            .unwrap_err();
        assert!(error.to_string().contains("responsibility_chain"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn verify_rejects_modified_acceptance_evidence() {
        let root = std::env::temp_dir().join(format!(
            "himind-workflow-attestation-signature-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let evidence_path = root.join("acceptance.png");
        std::fs::write(&evidence_path, b"original evidence").unwrap();
        let evidence_values = vec![Value::String(evidence_path.to_string_lossy().to_string())];
        let signature = evidence_manifest_signature(&evidence_values).unwrap();
        let artifact_path = root.join("acceptance.json");
        std::fs::write(
            &artifact_path,
            serde_json::json!({
                "candidate_id": "candidate-current",
                "commit_sha": "commit-1",
                "tree_digest": "tree-1",
                "passed": true,
                "tester_id": "tester-1",
                "attested_at": "2026-09-18T10:00:00Z",
                "responsibility_chain": [{
                    "actor_id": "tester-1",
                    "role": "tester",
                    "action": "accepted",
                    "occurred_at": "2026-09-18T10:00:00Z"
                }],
                "evidence_paths": [evidence_path.to_string_lossy()],
                "evidence_signature": signature
            })
            .to_string(),
        )
        .unwrap();
        let definition = super::super::WorkflowArtifact {
            id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            schema: String::new(),
            required: true,
            validation: "strict".to_string(),
            max_bytes: 4096,
        };
        let artifact = LocalRunArtifact {
            artifact_id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            uri: artifact_path.to_string_lossy().to_string(),
            sha256: String::new(),
            size_bytes: 0,
        };
        let candidate = serde_json::json!({
            "candidate_id": "candidate-current",
            "commit_sha": "commit-1",
            "tree_digest": "tree-1"
        });
        validate_candidate_artifact_binding(&definition, &artifact, Some(&candidate)).unwrap();
        std::fs::write(&evidence_path, b"modified evidence").unwrap();
        let error = validate_candidate_artifact_binding(&definition, &artifact, Some(&candidate))
            .unwrap_err();
        assert!(error.to_string().contains("does not match evidence_paths"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn failed_acceptance_does_not_require_attestation_fields() {
        let root = std::env::temp_dir().join(format!(
            "himind-workflow-attestation-failed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let artifact_path = root.join("acceptance.json");
        std::fs::write(
            &artifact_path,
            br#"{
              "candidate_id":"candidate-current",
              "commit_sha":"commit-1",
              "tree_digest":"tree-1",
              "passed":false
            }"#,
        )
        .unwrap();
        let definition = super::super::WorkflowArtifact {
            id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            schema: String::new(),
            required: true,
            validation: "strict".to_string(),
            max_bytes: 4096,
        };
        let artifact = LocalRunArtifact {
            artifact_id: "acceptance-report".to_string(),
            artifact_type: "acceptance_report".to_string(),
            name: "Acceptance".to_string(),
            uri: artifact_path.to_string_lossy().to_string(),
            sha256: String::new(),
            size_bytes: 0,
        };
        let candidate = serde_json::json!({
            "candidate_id": "candidate-current",
            "commit_sha": "commit-1",
            "tree_digest": "tree-1"
        });
        validate_candidate_artifact_binding(&definition, &artifact, Some(&candidate)).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    /// 输入快照只留形状，不留值。
    #[test]
    fn step_input_snapshot_keeps_shape_without_values() {
        let input = serde_json::json!({
            "workspace_root": "F:/secret-project",
            "api_key_handle": "cred-123",
            "viewports": ["1024", "768"],
            "workflow_context": {
                "steps": { "IMPLEMENT": { "diff": "very long output" } },
                "input": { "note": "x" }
            }
        });
        let snapshot = summarize_step_input(&input);

        // 字符串只报长度，不落内容。
        assert_eq!(snapshot["workspace_root"]["string_len"], 17);
        assert_eq!(snapshot["api_key_handle"]["string_len"], 8);
        // 数组只报元素个数。
        assert_eq!(snapshot["viewports"]["array_len"], 2);
        // 上游输出被替换成占位符：体积最大且已在别处留痕。
        assert_eq!(
            snapshot["workflow_context"]["steps"]["IMPLEMENT"],
            serde_json::json!("<upstream_output>")
        );
        // 其余结构保留键名，便于回答「这一步拿到了什么」。
        assert_eq!(
            snapshot["workflow_context"]["input"]["note"]["string_len"],
            1
        );

        let text = snapshot.to_string();
        assert!(!text.contains("secret-project"), "不得泄漏路径值");
        assert!(!text.contains("cred-123"), "不得泄漏凭据句柄值");
        assert!(!text.contains("very long output"), "不得把上游输出再存一遍");
    }

    /// 证据落盘后能按步骤读回来。
    #[test]
    fn step_evidence_is_recorded_and_collectable() {
        let ledger = ledger("evidence-collect");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let mut workflow = package();
        workflow.candidate = None;
        workflow.artifacts.clear();
        workflow.steps[0].role_id = "software.analyst".to_string();
        let executor = RecordingExecutor::default();
        let run = runner
            .start(
                "agent-1",
                &workflow,
                "evidence-run",
                &serde_json::json!({ "workspace_root": "F:/x" }),
            )
            .unwrap();
        let outcome = runner
            .run_ready(
                &workflow,
                run,
                &serde_json::json!({ "workspace_root": "F:/x" }),
                &executor,
            )
            .unwrap();
        assert_eq!(outcome.blocked_step_id, "APPROVE");

        let evidence = collect_step_evidence(&outcome.run.run_id, &ledger).unwrap();
        let first = evidence.get("STEP-1").expect("已完成的步骤必须有证据");
        assert_eq!(first["role_id"], "software.analyst");
        assert_eq!(first["capability_id"], "test.first");
        assert!(first["inputs"].is_object(), "证据必须带输入形状");
        // 未完成的步骤不应伪造证据。
        assert!(
            !evidence.contains_key("APPROVE"),
            "等待中的步骤没有完成事件"
        );
    }

    /// segmented 包选了非默认入口时，内部的 loop 不能因为继承入口选择而拒绝启动。
    ///
    /// 回归背景：子包被强制改成 strict，但 input 里还带着
    /// `execution: { entrypoint, exitpoint }`，strict 子包一看到就报
    /// "strict workflow does not allow selecting entrypoint or exitpoint"。
    #[test]
    fn segmented_entrypoint_does_not_break_inner_loop() {
        struct OkExecutor;
        impl WorkflowStepExecutor for OkExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                _step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                Ok(WorkflowStepExecution::output(
                    serde_json::json!({"passed": true}),
                ))
            }
        }

        let ledger = ledger("segmented-entry-loop");
        let runner = WorkflowRunner::with_ledger(ledger);
        let mut workflow = package();
        workflow.candidate = None;
        workflow.artifacts.clear();
        workflow.execution_policy = "segmented".to_string();
        workflow.entrypoints = vec![super::super::WorkflowEndpoint {
            id: "alt".to_string(),
            at_step: "DEV-LOOP".to_string(),
            label: "Alternative".to_string(),
            requires: Vec::new(),
            produces: Vec::new(),
        }];
        workflow.default_entrypoint = "alt".to_string();
        workflow.exits = vec![super::super::WorkflowEndpoint {
            id: "done".to_string(),
            at_step: "DEV-LOOP".to_string(),
            label: "Done".to_string(),
            requires: Vec::new(),
            produces: Vec::new(),
        }];
        workflow.default_exitpoint = "done".to_string();
        workflow.steps = vec![WorkflowStep {
            id: "DEV-LOOP".to_string(),
            title: "Loop".to_string(),
            kind: "loop".to_string(),
            capability_id: String::new(),
            runtime: None,
            delegate: None,
            loop_config: Some(Box::new(super::super::WorkflowLoop {
                max_iterations: 2,
                max_iterations_limit: 0,
                pause_for_feedback: false,
                continue_when: None,
                exit_when: Some(super::super::WorkflowCondition {
                    operator: "equals".to_string(),
                    path: "loops.DEV-LOOP.latest.steps.BODY.passed".to_string(),
                    value: serde_json::json!(true),
                    conditions: Vec::new(),
                }),
                steps: vec![WorkflowStep {
                    id: "BODY".to_string(),
                    title: "Body".to_string(),
                    kind: "capability".to_string(),
                    capability_id: "test.body".to_string(),
                    runtime: None,
                    delegate: None,
                    loop_config: None,
                    when: None,
                    fail_when: None,
                    candidate_action: String::new(),
                    input: serde_json::json!({}),
                    execution_mode: "sync".to_string(),
                    role_id: String::new(),
                    risk_level: "read_only".to_string(),
                    approval_required: false,
                    on_failure: String::new(),
                    depends_on: Vec::new(),
                }],
            })),
            when: None,
            fail_when: None,
            candidate_action: String::new(),
            input: serde_json::json!({}),
            execution_mode: "long_running".to_string(),
            role_id: String::new(),
            risk_level: "local_write".to_string(),
            approval_required: false,
            on_failure: String::new(),
            depends_on: Vec::new(),
        }];

        // 用户选了非默认入口：这正是触发 bug 的输入形态。
        let input = serde_json::json!({
            "execution": { "entrypoint": "alt", "exitpoint": "done" },
        });
        let run = runner
            .start("agent-1", &workflow, "segmented-loop", &input)
            .unwrap();
        let outcome = runner
            .run_ready(&workflow, run, &input, &OkExecutor)
            .unwrap();
        assert_eq!(
            outcome.run.status,
            LocalRunStatus::Succeeded,
            "segmented 入口下的 loop 不该被 strict 子包拒绝：{}",
            outcome.run.error
        );
    }

    #[test]
    fn execution_selection_is_stripped_from_child_input() {
        let input = serde_json::json!({
            "workspace_root": "F:/x",
            "execution": { "entrypoint": "audit", "exitpoint": "audited" },
            "entrypoint": "audit",
            "exitpoint": "audited",
            "workflow_context": {
                "execution": { "entrypoint": "audit" },
                "input": { "keep": "me" }
            }
        });
        let stripped = without_execution_selection(&input);
        assert_eq!(stripped["workspace_root"], "F:/x");
        assert!(stripped.get("execution").is_none());
        assert!(stripped.get("entrypoint").is_none());
        assert!(stripped.get("exitpoint").is_none());
        // workflow_context 里的同类字段也要剥，否则会被 build_execution_plan 再次读到。
        assert!(stripped["workflow_context"].get("execution").is_none());
        // 其它业务输入必须原样保留。
        assert_eq!(stripped["workflow_context"]["input"]["keep"], "me");
    }

    #[test]
    fn loop_executes_child_runs_until_exit_condition() {
        struct LoopExecutor {
            calls: RefCell<u32>,
            inputs: RefCell<Vec<Value>>,
        }
        impl WorkflowStepExecutor for LoopExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                _step: &WorkflowStep,
                input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                self.inputs.borrow_mut().push(input.clone());
                let mut calls = self.calls.borrow_mut();
                *calls += 1;
                let decision = if *calls >= 2 { "accepted" } else { "rejected" };
                Ok(WorkflowStepExecution::output(serde_json::json!({
                    "feedback": {"decision": decision}
                })))
            }
        }

        let ledger = ledger("loop");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let mut workflow = package();
        workflow.candidate = None;
        workflow.artifacts.clear();
        workflow.steps = vec![WorkflowStep {
            id: "DEV-LOOP".to_string(),
            title: "Development loop".to_string(),
            kind: "loop".to_string(),
            capability_id: String::new(),
            runtime: None,
            delegate: None,
            loop_config: Some(Box::new(super::super::WorkflowLoop {
                max_iterations: 4,
                max_iterations_limit: 0,
                pause_for_feedback: true,
                continue_when: Some(super::super::WorkflowCondition {
                    operator: "not_equals".to_string(),
                    path: "loops.DEV-LOOP.latest.steps.BODY.feedback.decision".to_string(),
                    value: serde_json::json!("accepted"),
                    conditions: Vec::new(),
                }),
                exit_when: Some(super::super::WorkflowCondition {
                    operator: "equals".to_string(),
                    path: "loops.DEV-LOOP.latest.steps.BODY.feedback.decision".to_string(),
                    value: serde_json::json!("accepted"),
                    conditions: Vec::new(),
                }),
                steps: vec![WorkflowStep {
                    id: "BODY".to_string(),
                    title: "Change and verify".to_string(),
                    kind: "capability".to_string(),
                    capability_id: "test.body".to_string(),
                    runtime: None,
                    loop_config: None,
                    delegate: None,
                    when: None,
                    fail_when: None,
                    candidate_action: String::new(),
                    input: serde_json::json!({}),
                    execution_mode: "sync".to_string(),
                    role_id: String::new(),
                    risk_level: "local_write".to_string(),
                    approval_required: false,
                    on_failure: String::new(),
                    depends_on: Vec::new(),
                }],
            })),
            when: None,
            fail_when: None,
            candidate_action: String::new(),
            input: serde_json::json!({}),
            execution_mode: "long_running".to_string(),
            role_id: String::new(),
            risk_level: "local_write".to_string(),
            approval_required: false,
            on_failure: String::new(),
            depends_on: Vec::new(),
        }];
        let run = runner
            .start("agent-1", &workflow, "loop-request", &serde_json::json!({}))
            .unwrap();
        let executor = LoopExecutor {
            calls: RefCell::new(0),
            inputs: RefCell::new(Vec::new()),
        };
        let outcome = runner
            .run_ready(&workflow, run.clone(), &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Waiting);
        let waiting_events = ledger.list_events(&outcome.run.run_id).unwrap();
        let missing_feedback = runner
            .run_ready(&workflow, run, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(missing_feedback.blocked_step_id, "DEV-LOOP");
        assert_eq!(missing_feedback.run, outcome.run);
        assert_eq!(executor.calls.borrow().to_owned(), 1);
        assert_eq!(
            ledger.list_events(&outcome.run.run_id).unwrap(),
            waiting_events
        );
        let run = runner
            .record_loop_feedback(&workflow, outcome.run, "请补充边界测试")
            .unwrap();
        let outcome = runner
            .run_ready(&workflow, run, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
        assert_eq!(outcome.run.pause_kind, RunPauseKind::None);
        assert_eq!(outcome.completed_steps, vec!["DEV-LOOP"]);
        let inputs = executor.inputs.borrow();
        assert_eq!(
            inputs[1]["workflow_context"]["loops"]["DEV-LOOP"]["history"][0]["user_feedback"]
                ["text"],
            "请补充边界测试"
        );
        let child_runs = ledger
            .list_runs(20)
            .unwrap()
            .into_iter()
            .filter(|run| run.parent_run_id == outcome.run.run_id)
            .collect::<Vec<_>>();
        assert_eq!(child_runs.len(), 2);
    }
    fn delegate_step(
        package: &WorkflowPackage,
        branch_count: usize,
        min_succeeded: u32,
    ) -> WorkflowStep {
        let branches = (0..branch_count)
            .map(|i| super::super::WorkflowDelegateBranch {
                id: format!("BRANCH-{i}"),
                title: format!("Branch {i}"),
                role_id: format!("software.role{i}"),
                runtime: Some(
                    serde_json::from_value(serde_json::json!({
                        "provider": "himind.fixture",
                        "prompt": "do the branch work"
                    }))
                    .unwrap(),
                ),
                input: serde_json::json!({}),
            })
            .collect();
        WorkflowStep {
            id: "FANOUT".to_string(),
            title: "Fan out".to_string(),
            kind: "delegate".to_string(),
            capability_id: String::new(),
            runtime: None,
            delegate: Some(Box::new(super::super::WorkflowDelegate {
                branches,
                strategy: "parallel".to_string(),
                min_succeeded,
            })),
            loop_config: None,
            when: None,
            fail_when: None,
            candidate_action: String::new(),
            input: serde_json::json!({}),
            execution_mode: "long_running".to_string(),
            risk_level: "local_write".to_string(),
            role_id: String::new(),
            approval_required: false,
            on_failure: String::new(),
            depends_on: Vec::new(),
        }
    }

    #[test]
    fn delegate_step_creates_one_child_run_per_branch() {
        let _lock = crate::store::paths::test_env_lock();
        #[cfg(windows)]
        let _env = crate::runtime::process::codex_test_support::Environment::new();
        let ledger = ledger("delegate-fanout");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let mut workflow = package();
        workflow.candidate = None;
        workflow.artifacts.clear();
        workflow.supported_runtimes = vec!["himind.fixture".to_string()];
        workflow.steps = vec![delegate_step(&workflow, 2, 2)];

        struct OkExecutor;
        impl WorkflowStepExecutor for OkExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                _step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                Ok(WorkflowStepExecution::output(
                    serde_json::json!({"ok": true}),
                ))
            }
        }

        let run = runner
            .start("agent-1", &workflow, "delegate-run", &serde_json::json!({}))
            .unwrap();
        let outcome = runner
            .run_ready(&workflow, run, &serde_json::json!({}), &OkExecutor)
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);

        // 两个分支各起一条独立子运行，都挂在父运行下且标为委派。
        let all = ledger.list_runs(50).unwrap();
        let children: Vec<_> = all
            .iter()
            .filter(|r| r.parent_run_id == outcome.run.run_id)
            .collect();
        assert_eq!(children.len(), 2, "each branch must produce one child run");
        for child in &children {
            assert_eq!(child.parent_kind, LocalRunParentKind::Delegate);
            assert_eq!(child.status, LocalRunStatus::Succeeded);
        }
        // 子运行的角色来自分支自己的 role_id，不继承父步骤。
        let roles: Vec<&str> = children
            .iter()
            .flat_map(|r| r.steps.iter().map(|s| s.role_id.as_str()))
            .collect();
        assert!(roles.contains(&"software.role0"));
        assert!(roles.contains(&"software.role1"));
    }

    #[test]
    fn delegated_agents_receive_completed_parent_plan_outputs() {
        let _lock = crate::store::paths::test_env_lock();
        #[cfg(windows)]
        let _env = crate::runtime::process::codex_test_support::Environment::new();
        use std::sync::{Arc, Mutex};

        struct ParentOutputExecutor {
            observed: Arc<Mutex<Vec<Value>>>,
        }
        impl super::super::SharedStepExecutor for ParentOutputExecutor {}
        impl WorkflowStepExecutor for ParentOutputExecutor {
            fn as_shared(&self) -> Option<&dyn super::super::SharedStepExecutor> {
                Some(self)
            }

            fn execute(
                &self,
                _package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                if step.id == "FIX-A" || step.id == "FIX-B" {
                    self.observed
                        .lock()
                        .unwrap()
                        .push(input["workflow_context"]["parent_steps"]["PLAN"].clone());
                }
                Ok(WorkflowStepExecution::output(if step.id == "PLAN" {
                    serde_json::json!({"summary": "approved plan", "task_ids": ["UI-1"]})
                } else {
                    serde_json::json!({"ok": true})
                }))
            }
        }

        let ledger = ledger("delegate-parent-plan");
        let runner = WorkflowRunner::with_ledger(ledger);
        let mut workflow = package();
        workflow.candidate = None;
        workflow.artifacts.clear();
        workflow.supported_runtimes = vec!["himind.fixture".to_string()];

        let mut plan = package().steps[0].clone();
        plan.id = "PLAN".to_string();
        plan.title = "Plan".to_string();
        plan.capability_id = "test.first".to_string();
        plan.depends_on.clear();

        let mut delegated = delegate_step(&workflow, 2, 2);
        delegated.id = "FIX".to_string();
        delegated.depends_on = vec!["PLAN".to_string()];
        if let Some(delegate) = delegated.delegate.as_mut() {
            delegate.branches[0].id = "FIX-A".to_string();
            delegate.branches[1].id = "FIX-B".to_string();
        }
        workflow.steps = vec![plan, delegated];

        let observed = Arc::new(Mutex::new(Vec::new()));
        let executor = ParentOutputExecutor {
            observed: observed.clone(),
        };
        let run = runner
            .start(
                "agent-1",
                &workflow,
                "delegate-plan",
                &serde_json::json!({}),
            )
            .unwrap();
        let outcome = runner
            .run_ready(&workflow, run, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
        let observed = observed.lock().unwrap();
        assert_eq!(
            observed.len(),
            2,
            "both delegated agents must receive the plan"
        );
        assert!(observed
            .iter()
            .all(|plan| { plan["summary"] == "approved plan" && plan["task_ids"][0] == "UI-1" }));
    }

    /// 并发验证：两个分支的执行区间必须重叠，而不是一前一后。
    /// 用两个挡板让分支互相等待——顺序执行会死锁，并发执行能通过。
    #[test]
    fn delegate_branches_run_concurrently() {
        let _lock = crate::store::paths::test_env_lock();
        #[cfg(windows)]
        let _env = crate::runtime::process::codex_test_support::Environment::new();
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Barrier;

        struct BarrierExecutor {
            barrier: Barrier,
            started: AtomicUsize,
        }
        // 只有标记为 shared 的执行器才会走并发路径。
        impl super::super::SharedStepExecutor for BarrierExecutor {}
        impl WorkflowStepExecutor for BarrierExecutor {
            fn as_shared(&self) -> Option<&dyn super::super::SharedStepExecutor> {
                Some(self)
            }
            fn execute(
                &self,
                _package: &WorkflowPackage,
                _step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                self.started.fetch_add(1, Ordering::SeqCst);
                // 两个分支都到达这里才放行：串行执行会在此永久阻塞（测试超时即失败）。
                self.barrier.wait();
                Ok(WorkflowStepExecution::output(
                    serde_json::json!({"ok": true}),
                ))
            }
        }

        let ledger = ledger("delegate-concurrent");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let mut workflow = package();
        workflow.candidate = None;
        workflow.artifacts.clear();
        workflow.supported_runtimes = vec!["himind.fixture".to_string()];
        workflow.steps = vec![delegate_step(&workflow, 2, 2)];

        let executor = BarrierExecutor {
            barrier: Barrier::new(2),
            started: AtomicUsize::new(0),
        };
        let run = runner
            .start(
                "agent-1",
                &workflow,
                "delegate-concurrent",
                &serde_json::json!({}),
            )
            .unwrap();
        let outcome = runner
            .run_ready(&workflow, run, &serde_json::json!({}), &executor)
            .unwrap();

        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
        // 两个分支都真正进入过执行器 —— 说明它们是并发运行的。
        assert_eq!(executor.started.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn sequential_delegate_does_not_overlap_shared_writers() {
        let _lock = crate::store::paths::test_env_lock();
        #[cfg(windows)]
        let _env = crate::runtime::process::codex_test_support::Environment::new();
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TrackingExecutor {
            active: AtomicUsize,
            maximum: AtomicUsize,
        }
        impl super::super::SharedStepExecutor for TrackingExecutor {}
        impl WorkflowStepExecutor for TrackingExecutor {
            fn as_shared(&self) -> Option<&dyn super::super::SharedStepExecutor> {
                Some(self)
            }

            fn execute(
                &self,
                _package: &WorkflowPackage,
                _step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.maximum.fetch_max(active, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(25));
                self.active.fetch_sub(1, Ordering::SeqCst);
                Ok(WorkflowStepExecution::output(
                    serde_json::json!({"ok": true}),
                ))
            }
        }

        let ledger = ledger("delegate-sequential");
        let runner = WorkflowRunner::with_ledger(ledger);
        let mut workflow = package();
        workflow.candidate = None;
        workflow.artifacts.clear();
        workflow.supported_runtimes = vec!["himind.fixture".to_string()];
        let mut step = delegate_step(&workflow, 3, 3);
        step.delegate.as_mut().unwrap().strategy = "sequential".to_string();
        workflow.steps = vec![step];

        let executor = TrackingExecutor {
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(0),
        };
        let run = runner
            .start(
                "agent-1",
                &workflow,
                "delegate-sequential",
                &serde_json::json!({}),
            )
            .unwrap();
        let outcome = runner
            .run_ready(&workflow, run, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
        assert_eq!(executor.maximum.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn retry_resets_target_and_downstream_only() {
        let mut pkg: WorkflowPackage = package();
        // STEP-1 → STEP-2 → APPROVE 是一条链；再造一条与它们无关的旁支。
        pkg.steps.push(WorkflowStep {
            id: "SIDE".to_string(),
            title: "Side".to_string(),
            kind: "capability".to_string(),
            capability_id: "test.first".to_string(),
            runtime: None,
            delegate: None,
            loop_config: None,
            when: None,
            fail_when: None,
            candidate_action: String::new(),
            input: serde_json::json!({}),
            execution_mode: "sync".to_string(),
            role_id: String::new(),
            risk_level: "read_only".to_string(),
            approval_required: false,
            on_failure: String::new(),
            depends_on: Vec::new(),
        });

        let chain = downstream_chain(&pkg.steps, "STEP-2");
        // STEP-2 与它的下游 APPROVE 要被重置。
        assert!(chain.contains("STEP-2"));
        assert!(chain.contains("APPROVE"));
        // 上游 STEP-1 已经成功，不该重跑。
        assert!(!chain.contains("STEP-1"), "重试不得回滚上游");
        // 无关旁支不动。
        assert!(!chain.contains("SIDE"), "无关分支不得被牵连");
    }

    #[test]
    fn retry_step_clears_approvals_and_requeues() {
        let ledger = ledger("retry-step");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let package = package();
        let executor = RecordingExecutor::default();
        let run = runner
            .start("agent-1", &package, "retry-run", &serde_json::json!({}))
            .unwrap();
        let blocked = runner
            .run_ready(&package, run, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(blocked.blocked_step_id, "APPROVE");

        let retried = runner.retry_step(blocked.run.clone(), "STEP-2").unwrap();
        assert_eq!(retried.status, LocalRunStatus::Queued);
        assert_eq!(retried.pause_kind, RunPauseKind::None);
        let step2 = retried
            .steps
            .iter()
            .find(|s| s.step_id == "STEP-2")
            .unwrap();
        assert_eq!(step2.status, LocalStepStatus::Pending);
        assert_eq!(
            step2.attempt,
            blocked
                .run
                .steps
                .iter()
                .find(|s| s.step_id == "STEP-2")
                .unwrap()
                .attempt,
            "retry must preserve immutable attempt identities"
        );
        assert!(step2.started_at.is_empty());
        // 下游 APPROVE 也重置，且它的审批记录作废。
        let approve = retried
            .steps
            .iter()
            .find(|s| s.step_id == "APPROVE")
            .unwrap();
        assert_eq!(approve.status, LocalStepStatus::Pending);
        assert!(
            retried
                .approvals
                .iter()
                .any(|a| a.approval_id.ends_with("APPROVE")
                    && a.status == LocalApprovalStatus::Pending),
            "重试下游必须作废对应的审批"
        );
        // 上游 STEP-1 保持成功。
        let step1 = retried
            .steps
            .iter()
            .find(|s| s.step_id == "STEP-1")
            .unwrap();
        assert_eq!(step1.status, LocalStepStatus::Succeeded);
    }

    #[test]
    fn retry_rejects_running_and_unknown_steps() {
        let ledger = ledger("retry-guard");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let package = package();
        let mut run = runner
            .start("agent-1", &package, "retry-guard", &serde_json::json!({}))
            .unwrap();
        run.status = LocalRunStatus::Running;
        assert!(
            runner.retry_step(run.clone(), "STEP-1").is_err(),
            "运行中不得重试单步"
        );
        run.status = LocalRunStatus::Queued;
        assert!(runner.retry_step(run, "NOPE").is_err(), "未知步骤必须报错");
    }

    #[test]
    fn paused_run_stops_advancing_until_resumed() {
        let ledger = ledger("pause-resume");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let package = package();
        let executor = RecordingExecutor::default();
        let run = runner
            .start("agent-1", &package, "pause-run", &serde_json::json!({}))
            .unwrap();

        // 暂停后推进：必须原地不动，且不执行任何步骤。
        let paused = runner.pause(run).unwrap();
        assert_eq!(paused.status, LocalRunStatus::Waiting);
        assert_eq!(paused.pause_kind, RunPauseKind::User);
        let blocked = runner
            .run_ready(&package, paused.clone(), &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(blocked.run.status, LocalRunStatus::Waiting);
        assert!(
            executor.steps.borrow().is_empty(),
            "暂停期间不得执行任何步骤"
        );

        // 恢复后从下一个步骤继续，行为与从未暂停一致。
        let resumed = runner.resume_from_pause(blocked.run).unwrap();
        assert_eq!(resumed.status, LocalRunStatus::Queued);
        assert_eq!(resumed.pause_kind, RunPauseKind::None);
        let outcome = runner
            .run_ready(&package, resumed, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(outcome.blocked_step_id, "APPROVE");
        assert_eq!(executor.steps.borrow().as_slice(), &["STEP-1", "STEP-2"]);
    }

    #[test]
    fn resume_does_not_bypass_approval_or_feedback_waits() {
        let ledger = ledger("pause-guard");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let package = package();
        let executor = RecordingExecutor::default();
        let run = runner
            .start("agent-1", &package, "guard-run", &serde_json::json!({}))
            .unwrap();
        let blocked = runner
            .run_ready(&package, run, &serde_json::json!({}), &executor)
            .unwrap();
        assert_eq!(blocked.blocked_step_id, "APPROVE");
        assert_eq!(
            blocked.run.pause_kind,
            RunPauseKind::Approval,
            "等审批的运行必须标注 pause_kind=Approval"
        );
        // 用 resume 绕过审批必须被拒绝：那等于跳过了本该发生的确认。
        let error = runner.resume_from_pause(blocked.run.clone()).unwrap_err();
        assert!(
            error.to_string().contains("not paused by user"),
            "实际：{error}"
        );
    }

    #[test]
    fn delegate_step_fails_when_too_few_branches_succeed() {
        let _lock = crate::store::paths::test_env_lock();
        #[cfg(windows)]
        let _env = crate::runtime::process::codex_test_support::Environment::new();
        let ledger = ledger("delegate-fail");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let mut workflow = package();
        workflow.candidate = None;
        workflow.artifacts.clear();
        workflow.supported_runtimes = vec!["himind.fixture".to_string()];
        workflow.steps = vec![delegate_step(&workflow, 2, 2)];

        // 第一个分支成功、第二个失败：要求两个都成功时整步失败。
        struct HalfExecutor {
            calls: std::cell::RefCell<u32>,
        }
        impl WorkflowStepExecutor for HalfExecutor {
            fn execute(
                &self,
                _package: &WorkflowPackage,
                step: &WorkflowStep,
                _input: &Value,
            ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
                let mut calls = self.calls.borrow_mut();
                *calls += 1;
                if step.id == "BRANCH-1" {
                    return Err("branch failed".into());
                }
                Ok(WorkflowStepExecution::output(Value::Null))
            }
        }

        let run = runner
            .start(
                "agent-1",
                &workflow,
                "delegate-fail",
                &serde_json::json!({}),
            )
            .unwrap();
        let outcome = runner
            .run_ready(
                &workflow,
                run,
                &serde_json::json!({}),
                &HalfExecutor {
                    calls: std::cell::RefCell::new(0),
                },
            )
            .unwrap();
        assert_eq!(outcome.run.status, LocalRunStatus::Failed);
        assert!(outcome.run.error.contains("needs 2 successful branch"));
    }
    #[test]
    fn native_runtime_meter_binding_uses_original_step_provider() {
        let _lock = crate::store::paths::test_env_lock();
        let _environment = crate::runtime::process::codex_test_support::Environment::new();
        let root = crate::runtime::codex_usage::default_root();
        // A fake executor exercises the actual runner boundary without a model.
        // ACP starts must not create a Codex meter, even when the run default
        // is Codex. A later real Codex step must still bind its own receipt.
        for provider in [
            "acp.deepseek-harness",
            "acp.opencode",
            "acp.claude",
            crate::runtime::PROVIDER_CODEX,
        ] {
            let ledger = ledger(&format!("provider-meter-{}", provider.replace('.', "-")));
            let runner = WorkflowRunner::with_ledger(ledger.clone());
            let mut package = private_delivery_test_package();
            package.steps[0].runtime.as_mut().unwrap().provider = provider.into();
            if !package.accepts_provider(provider) {
                package.optional_providers.push(provider.into());
            }
            let mut run = runner
                .start(
                    "fixture",
                    &package,
                    "provider-meter",
                    &serde_json::json!({}),
                )
                .unwrap();
            run.runtime_provider = crate::runtime::PROVIDER_CODEX.into();
            ledger.save_run(&run).unwrap();
            let outcome = runner
                .run_ready(
                    &package,
                    run,
                    &serde_json::json!({}),
                    &RecordingExecutor::default(),
                )
                .unwrap();
            assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
            assert_eq!(outcome.run.steps[0].runtime_provider, provider);
            let identity = format!("{}:{}:1", outcome.run.run_id, package.steps[0].id);
            let bound =
                crate::runtime::codex_usage_delivery::bound_caller(&root, &identity, &ledger)
                    .unwrap();
            if provider == crate::runtime::PROVIDER_CODEX {
                assert_eq!(bound.as_deref(), Some(outcome.run.run_id.as_str()));
            } else {
                assert_eq!(bound, None, "non-Codex provider {provider}");
                assert!(!root.join("usage.sqlite3").exists());
            }
        }
    }

    #[test]
    fn native_acp_event_provider_uses_original_step_in_a_mixed_workflow() {
        let _lock = crate::store::paths::test_env_lock();
        let _environment = crate::runtime::process::codex_test_support::Environment::new();
        let ledger = ledger("native-acp-event-provider");
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let package = private_delivery_test_package();
        let mut run = runner
            .start(
                "fixture",
                &package,
                "event-provider",
                &serde_json::json!({}),
            )
            .unwrap();
        run.runtime_provider = "personal.codex".into();
        for provider in ["acp.claude", "acp.opencode", "acp.deepseek-harness"] {
            run.steps[0].runtime_provider = provider.into();
            runner
                .append_event(
                    &run,
                    &package.steps[0],
                    RuntimeEventType::Error,
                    serde_json::json!({"synthetic":true}),
                )
                .unwrap();
            let events = ledger.list_events(&run.run_id).unwrap();
            assert_eq!(events.last().unwrap().provider, provider);
        }
        run.steps[0].runtime_provider.clear();
        runner
            .append_event(
                &run,
                &package.steps[0],
                RuntimeEventType::Error,
                serde_json::json!({"synthetic":true}),
            )
            .unwrap();
        let events = ledger.list_events(&run.run_id).unwrap();
        assert_eq!(events.last().unwrap().provider, "personal.codex");
    }
}
