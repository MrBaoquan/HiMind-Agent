//! The exact human-confirmed scheduled VERIFY lane. Selection never falls back
//! to the legacy runtime when a private native proof is missing.
use super::*;
use crate::agent_core_contracts::{LocalRun, LocalRunStatus};
use crate::mission::{MissionTaskView, MissionView};
use crate::store::local_runs::LocalRunLedger;
use crate::workflow::ConfirmedCodexReview;
use crate::workspace_lease::RuntimeLeaseGuard;

pub(super) fn selected(mission: &MissionView) -> Result<bool, Box<dyn Error>> {
    Ok(crate::mission::is_human_scheduled(mission)
        && mission.workspace.execution_mode != "native_tools"
        && crate::mission::human_scheduled_reviewer(mission)?.executor == "personal.codex")
}

pub(super) struct Executor<'a> {
    mission_id: String,
    task_id: String,
    lease: &'a RuntimeLeaseGuard,
    canceled: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl<'a> Executor<'a> {
    pub(super) fn new(
        mission: &MissionView,
        task_id: &str,
        lease: Option<&'a RuntimeLeaseGuard>,
    ) -> Result<Self, Box<dyn Error>> {
        if !selected(mission)? {
            return Err("private review selection changed".into());
        }
        let current = mission.clone();
        Ok(Self {
            mission_id: mission.mission_id.clone(),
            task_id: task_id.into(),
            lease: lease.ok_or("scheduled review requires its live workspace guard")?,
            canceled: Arc::new(move || super::mission_should_stop(&current.mission_id, &current)),
        })
    }
}

impl WorkflowStepExecutor for Executor<'_> {
    fn uses_private_mission_delivery(&self) -> bool {
        true
    }
    fn execute(
        &self,
        _: &WorkflowPackage,
        _: &WorkflowStep,
        _: &Value,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        Err("scheduled review requires its host WorkflowRunner attempt".into())
    }
    fn execute_attempt(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
        owner: &WorkflowStepAttempt<'_>,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        if package.id != format!("com.himind.mission.verify.{}", self.mission_id)
            || step.id != "VERIFY"
            || step.role_id != "verifier"
            || step.risk_level != "read_only"
            || input.get("mission_id").and_then(Value::as_str) != Some(self.mission_id.as_str())
            || input.get("task_id").and_then(Value::as_str) != Some(self.task_id.as_str())
        {
            return Err("scheduled review execution identity changed".into());
        }
        let ledger = LocalRunLedger::open_default()?;
        let workspace = &step
            .runtime
            .as_ref()
            .ok_or("review runtime missing")?
            .workspace_path;
        let resources = crate::mission::CheckRuntimeResources::open_existing(
            Path::new(workspace),
            &self.mission_id,
            &self.task_id,
        )?;
        let context =
            owner.observe_private_mission_attempt(&ledger, package, step, input, &resources)?;
        let authority = ConfirmedCodexReview::first(&context, self.lease)?;
        let run_id = context.run().run_id.clone();
        let canceled = || -> Result<bool, Box<dyn Error>> {
            Ok((self.canceled)()
                || ledger
                    .get_run(&run_id)?
                    .is_none_or(|run| run.status == LocalRunStatus::Canceled))
        };
        let mut report = crate::runtime::codex_candidate::execute_confirmed_mission_review(
            &context, self.lease, &canceled,
        )?
        .ok_or("scheduled review has no sealed native report")?;
        let committed = owner.commit_private_mission_review(&mut report, |binding| {
            authority.recheck_binding(self.lease, binding)?;
            authority.require_candidate()
        })?;
        Ok(WorkflowStepExecution::output(
            json!({"source":"committed_private_review","run_id":committed.run_id,"run_status":committed.status}),
        ))
    }
}

/// Only the original reserved VERIFY may be observed. No start, retry or new
/// session is called here, including when history is incomplete or unavailable.
pub(super) fn reconcile(
    store: &MissionStore,
    expected: &MissionView,
    pending: &MissionTaskView,
    original: &LocalRun,
    lease: Option<&RuntimeLeaseGuard>,
) -> Result<Option<LocalRun>, Box<dyn Error>> {
    let mission = store.get(&expected.mission_id)?;
    if !selected(&mission)? {
        return Ok(None);
    }
    let task = mission
        .tasks
        .iter()
        .find(|task| task.spec.id == pending.spec.id && task.verification_run_id == original.run_id)
        .ok_or("readback no longer owns the original review attempt")?;
    let step = original
        .steps
        .iter()
        .find(|step| step.step_id == "VERIFY" && step.attempt != 0)
        .ok_or("original review attempt missing")?;
    let ledger = LocalRunLedger::open_default()?;
    let Some(saved) = ledger.mission_proposal_readback(&original.run_id, "VERIFY", step.attempt)?
    else {
        return Ok(None);
    };
    saved.binding.require_readonly_review()?;
    let lease = lease.ok_or("review readback requires its current workspace guard")?;
    let resources = crate::mission::CheckRuntimeResources::open_existing(
        Path::new(&mission.workspace.root),
        &mission.mission_id,
        &task.spec.id,
    )?;
    let package = super::verification_package(&mission, &task.spec)?;
    let interaction = ledger
        .get_interaction(&original.interaction_id)?
        .ok_or("original review interaction missing")?;
    let input = interaction
        .business_context
        .get("input")
        .ok_or("original review input missing")?;
    let runner = WorkflowRunner::open_default()?;
    let recovered = runner.observe_reserved_private_mission_attempt(
        &package,
        &original.run_id,
        "VERIFY",
        step.attempt,
        input,
        &resources,
        |context| {
            let authority = ConfirmedCodexReview::recover(context, lease)?;
            let canceled = || -> Result<bool, Box<dyn Error>> {
                Ok(super::mission_should_stop(&mission.mission_id, &mission))
            };
            let report = crate::runtime::codex_candidate::readback_confirmed_mission_review(
                context, lease, &canceled,
            )?;
            Ok(report.map(|report| (report, authority)))
        },
    )?;
    let Some((mut report, authority)) = recovered else {
        return Ok(None);
    };
    runner
        .finalize_private_mission_review(&mut report, |binding| {
            authority.recheck_binding(lease, binding)?;
            authority.require_candidate()
        })
        .map(Some)
}
