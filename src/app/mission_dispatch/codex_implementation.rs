//! The scheduled implementation route owns no alternate Mission state machine.
//! Native delivery and host application commit through the original Runner.
use super::*;
use crate::agent_core_contracts::{LocalRun, LocalRunStatus};
use crate::mission::{CheckRuntimeResources, MissionTaskView, MissionView};
use crate::store::local_runs::LocalRunLedger;
use crate::workflow::ConfirmedCodexImplementation;
use crate::workspace_lease::RuntimeLeaseGuard;

#[cfg(test)]
mod dispatch_integration;

/// Selection is deliberately weaker than authorization. Once selected, any
/// missing proof is a refusal; it must never select the legacy writer instead.
pub(super) fn selected(mission: &MissionView, task_id: &str) -> Result<bool, Box<dyn Error>> {
    if !crate::mission::is_human_scheduled(mission)
        || mission.workspace.execution_mode == "native_tools"
    {
        return Ok(false);
    }
    let task = mission
        .tasks
        .iter()
        .find(|task| task.spec.id == task_id)
        .ok_or("scheduled implementation task is missing")?;
    Ok(task.spec.execution.executor == "personal.codex")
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
        if !selected(mission, task_id)? {
            return Err("private implementation selection changed".into());
        }
        let prepared = MissionStore::open_default()?
            .require_confirmed_draft_workspace(mission)?
            .ok_or("scheduled implementation has no confirmed independent candidate")?;
        if Path::new(&prepared.candidate.candidate_root).canonicalize()?
            != Path::new(&mission.workspace.root).canonicalize()?
        {
            return Err("private implementation does not support a different task worktree".into());
        }
        let lease = lease.ok_or("scheduled implementation requires its live workspace guard")?;
        let current = mission.clone();
        Ok(Self {
            mission_id: mission.mission_id.clone(),
            task_id: task_id.into(),
            lease,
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
        _package: &WorkflowPackage,
        _step: &WorkflowStep,
        _input: &Value,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        Err("scheduled implementation requires its host WorkflowRunner attempt".into())
    }

    fn execute_attempt(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
        owner: &WorkflowStepAttempt<'_>,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        if input.get("mission_id").and_then(Value::as_str) != Some(self.mission_id.as_str())
            || input.get("task_id").and_then(Value::as_str) != Some(self.task_id.as_str())
            || package.id != format!("com.himind.mission.{}", self.mission_id)
            || step.id != self.task_id
        {
            return Err("scheduled implementation execution identity changed".into());
        }
        let ledger = LocalRunLedger::open_default()?;
        let workspace = &step
            .runtime
            .as_ref()
            .ok_or("implementation runtime missing")?
            .workspace_path;
        // implementation_input allocated this before starting the run. A retry
        // or crash cannot invent a replacement allocation from business JSON.
        let resources = existing_resources(Path::new(workspace), &self.mission_id, &self.task_id)?;
        let context =
            owner.observe_private_mission_attempt(&ledger, package, step, input, &resources)?;
        let authority = ConfirmedCodexImplementation::first(&context, self.lease)?;
        let run_id = context.run().run_id.clone();
        let canceled = || -> Result<bool, Box<dyn Error>> {
            Ok((self.canceled)()
                || ledger
                    .get_run(&run_id)?
                    .is_none_or(|run| run.status == LocalRunStatus::Canceled))
        };
        let mut completion =
            crate::runtime::codex_candidate::execute_confirmed_mission_implementation(
                &context, self.lease, &canceled,
            )?;
        // This callback runs inside a LocalRun transaction. Authority recheck
        // reads only Mission/claim/workspace lease, never this LocalRun ledger.
        let committed = owner
            .commit_private_mission_implementation(&mut completion, |binding| {
                authority.recheck_binding(self.lease, binding)
            })?;
        // Runner reloads the durable commit; this return is not a success proof.
        Ok(WorkflowStepExecution::output(json!({
            "source":"committed_private_implementation", "run_id":committed.run_id,
            "run_status":committed.status, "pending_host_checks":true,
        })))
    }
}

fn existing_resources(
    workspace: &Path,
    mission_id: &str,
    task_id: &str,
) -> Result<CheckRuntimeResources, Box<dyn Error>> {
    let persisted = MissionStore::open_default()?.get(mission_id)?;
    if workspace.canonicalize()? != Path::new(&persisted.workspace.root).canonicalize()? {
        return Err("private implementation resources require the confirmed candidate root".into());
    }
    CheckRuntimeResources::open_existing(workspace, mission_id, task_id)
}

pub(super) fn reconcile(
    store: &MissionStore,
    expected: &MissionView,
    pending: &MissionTaskView,
    original: &LocalRun,
    lease: Option<&RuntimeLeaseGuard>,
) -> Result<Option<LocalRun>, Box<dyn Error>> {
    let mission = store.get(&expected.mission_id)?;
    if !selected(&mission, &pending.spec.id)? {
        return Ok(None);
    }
    let task = mission
        .tasks
        .iter()
        .find(|task| task.spec.id == pending.spec.id && task.attempt_run_id == original.run_id)
        .ok_or("readback no longer owns the original Mission attempt")?;
    let step = original
        .steps
        .iter()
        .find(|step| step.step_id == task.spec.id && step.attempt != 0)
        .ok_or("readback original implementation attempt is missing")?;
    let ledger = LocalRunLedger::open_default()?;
    if ledger
        .mission_proposal_readback(&original.run_id, &step.step_id, step.attempt)?
        .is_none()
    {
        // Older/unknown deliveries have no qualified HostLaunch reservation.
        // Their absence is never permission to create a new thread or prompt.
        return Ok(None);
    }
    let lease = lease.ok_or("readback requires its current workspace guard")?;
    let resources = existing_resources(
        Path::new(&mission.workspace.root),
        &mission.mission_id,
        &task.spec.id,
    )?;
    let package = super::mission_task_package(store, &mission, &task.spec)?;
    let interaction = ledger
        .get_interaction(&original.interaction_id)?
        .ok_or("readback original interaction is missing")?;
    let input = interaction
        .business_context
        .get("input")
        .ok_or("readback original workflow input is missing")?;
    let runner = WorkflowRunner::open_default()?;
    let recovered = runner.observe_reserved_private_mission_attempt(
        &package,
        &original.run_id,
        &step.step_id,
        step.attempt,
        input,
        &resources,
        |context| {
            let authority = ConfirmedCodexImplementation::recover(context, lease)?;
            let canceled = || -> Result<bool, Box<dyn Error>> {
                Ok(super::mission_should_stop(&mission.mission_id, &mission))
            };
            let completion =
                crate::runtime::codex_candidate::readback_confirmed_mission_implementation(
                    context, lease, &canceled,
                )?;
            Ok(completion.map(|completion| (completion, authority)))
        },
    )?;
    // The observation guard is gone before finalize acquires the original run.
    let Some((completion, authority)) = recovered else {
        return Ok(None);
    };
    match completion {
        crate::runtime::codex_candidate::ImplementationReadback::Applied(mut completion) => runner
            .finalize_private_mission_readback(&mut completion, |binding| {
                authority.recheck_binding(lease, binding)
            })
            .map(Some),
        crate::runtime::codex_candidate::ImplementationReadback::Unsuccessful(mut terminal) => {
            runner
                .finalize_private_mission_native_terminal(&mut terminal, |binding| {
                    authority.recheck_binding(lease, binding)
                })
                .map(Some)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection_fixture() -> (
        crate::runtime::process::codex_test_support::Environment,
        MissionView,
    ) {
        use crate::runtime::process::codex_test_support::Environment;
        let env = Environment::new();
        std::env::set_var("HIMIND_AGENT_HOME", env.root.join("home"));
        let workspace = env.root.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("input.txt"), "original").unwrap();
        let store = MissionStore::open_default().unwrap();
        let created = store.create(&serde_json::from_value(json!({
            "title":"selection", "workspace":{"root":workspace,"read_scope":["input.txt"],"write_scope":["input.txt"]}
        })).unwrap()).unwrap();
        let plan = serde_json::from_value(json!({
            "summary":"selection", "tasks":[{"id":"implement","title":"implement","objective":"fixture",
            "read_paths":["input.txt"],"write_paths":["input.txt"],"acceptance_criteria":["bounded"],
            "required_checks":["node -e \"process.exit(0)\""],"execution":{"executor":"personal.codex","role_id":"implementer","model":"cli:codex:gpt-6.1-sol"}}],
            "required_acceptance":[],"budget":{"max_rounds":10,"max_minutes":10,"max_repair_attempts":1}
        })).unwrap();
        let proposed = store.propose_plan(&created.mission_id, &plan).unwrap();
        let mission = store
            .confirm_plan(
                &created.mission_id,
                &proposed.plan_sha256,
                &["implement".into()],
                &["input.txt".into()],
                &[],
                &[],
                "fixture",
            )
            .unwrap();
        (env, mission)
    }

    fn scheduler(mission: &mut MissionView, source: &str) {
        mission.handoff = Some(
            serde_json::from_value(json!({
                "idempotency_key":"fixture", "source_client":source,"source_reference":"occurrence",
                "request_sha256":"a".repeat(64),"received_at":"2026-11-22T00:00:00Z"
            }))
            .unwrap(),
        );
    }

    #[test]
    fn private_selection_does_not_capture_other_providers_or_preauthorization() {
        let _lock = crate::store::paths::test_env_lock();
        let (_env, mut mission) = selection_fixture();
        assert!(!selected(&mission, "implement").unwrap());
        scheduler(&mut mission, "scheduler-candidate");
        assert!(!selected(&mission, "implement").unwrap());
        scheduler(&mut mission, "scheduler");
        assert!(selected(&mission, "implement").unwrap());
        mission.tasks[0].spec.execution.executor = "acp.claude-code".into();
        assert!(!selected(&mission, "implement").unwrap());
        assert!(selected(&mission, "VERIFY").is_err());
    }

    #[test]
    fn missing_scheduled_proof_refuses_instead_of_selecting_legacy_writer() {
        let _lock = crate::store::paths::test_env_lock();
        let (_env, mut mission) = selection_fixture();
        scheduler(&mut mission, "scheduler");
        let options = Options::from_env();
        let result = super::super::implementation_executor(&options, &mission, "implement", None);
        assert!(result.is_err());
        assert!(
            !super::super::mission_executor(&options, &mission).uses_private_mission_delivery(),
            "ordinary and VERIFY executor must retain their original contract"
        );
    }
}
