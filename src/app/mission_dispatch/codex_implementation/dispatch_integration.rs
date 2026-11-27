//! Production app call-site coverage with an isolated, non-native CLI sentinel.
//! The setup executor below creates only an unsent reservation. None of the
//! calls under test supplies an executor override or invokes a native model.
use super::super::{
    dispatch_task_with_executor, implementation_input, mission_task_package,
    resume_or_reconcile_attempt, scheduled_runtime_lease,
};
use crate::agent_core_contracts::{LocalRun, LocalRunStatus, RuntimeEventType};
use crate::mission::{CheckRuntimeResources, MissionStore, MissionTaskSpec, MissionView};
use crate::store::local_runs::mission_proposals::{
    MissionProposalAdmission, MissionProposalBinding,
};
use crate::store::local_runs::{new_run_lease_owner, LocalRunLedger};
use crate::workflow::{
    ConfirmedCodexImplementation, WorkflowPackage, WorkflowRunner, WorkflowStep,
    WorkflowStepAttempt, WorkflowStepExecution, WorkflowStepExecutor,
};
use crate::workspace_lease::RuntimeLeaseGuard;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::path::Path;

const PRIVATE_SOURCE_REFUSAL: &str = "CODEX_PROPOSAL_NATIVE_SOURCE_REJECTED";

fn options() -> crate::Options {
    let mut options = crate::Options::from_env();
    options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
    options
}

fn task(mission: &MissionView) -> MissionTaskSpec {
    mission
        .tasks
        .iter()
        .find(|task| task.spec.id == "fix")
        .expect("confirmed fixture task")
        .spec
        .clone()
}

fn run_id(mission: &MissionView) -> String {
    format!("workflow_run_mission_{}_fix", mission.mission_id)
}

fn workspace_bytes(mission: &MissionView, source: &Path) -> Vec<Vec<u8>> {
    [source, Path::new(&mission.workspace.root)]
        .into_iter()
        .flat_map(|root| {
            ["tracked.txt", "new.txt"]
                .into_iter()
                .map(move |file| std::fs::read(root.join(file)).unwrap())
        })
        .collect()
}

fn calls(sentinel: &Path) -> Vec<String> {
    match std::fs::read_to_string(sentinel.join("calls.txt")) {
        Ok(value) => value.lines().map(str::to_owned).collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read sentinel calls: {error}"),
    }
}

fn assert_private_refusal(
    store: &MissionStore,
    mission: &MissionView,
    sentinel: &Path,
    result: &Result<Value, Box<dyn Error>>,
) -> LocalRun {
    let ledger = LocalRunLedger::open_default().unwrap();
    let run = ledger
        .get_run(&run_id(mission))
        .unwrap()
        .unwrap_or_else(|| panic!("actual dispatch did not bind its LocalRun: {result:?}"));
    assert_eq!(run.status, LocalRunStatus::Failed, "{result:?}; {run:?}");
    assert!(
        run.error.contains(PRIVATE_SOURCE_REFUSAL)
            || run
                .steps
                .iter()
                .any(|step| step.error.contains(PRIVATE_SOURCE_REFUSAL)),
        "must reach private HostLaunch, not an earlier app refusal: {result:?}; {run:?}"
    );
    assert_eq!(run.steps.len(), 1);
    assert_eq!(run.steps[0].step_id, "fix");
    assert_eq!(run.steps[0].attempt, 1);
    assert!(ledger
        .mission_proposal_readback(&run.run_id, "fix", 1)
        .unwrap()
        .is_none());
    let events = ledger.list_events(&run.run_id).unwrap();
    assert!(events.iter().all(|event| !matches!(
        event.event_type,
        RuntimeEventType::ToolStarted | RuntimeEventType::ToolCompleted
    )));
    assert_eq!(ledger.list_runs(10).unwrap().len(), 1);
    let current = store.get(&mission.mission_id).unwrap();
    let pending = current
        .tasks
        .iter()
        .find(|row| row.spec.id == "fix")
        .unwrap();
    assert_eq!(pending.attempt_run_id, run.run_id);
    assert!(pending.verification_run_id.is_empty());
    let observed = calls(sentinel);
    assert!(
        !observed.is_empty(),
        "app must pass the sentinel version probe"
    );
    assert!(
        observed.iter().all(|call| call == "version"),
        "legacy config/exec and native sends are forbidden: {observed:?}"
    );
    run
}

#[test]
fn first_dispatch_uses_private_route_before_any_legacy_writer() {
    crate::mission::draft_workspace::with_codex_dispatch_fixture(
        |store, mission, source, sentinel| {
            let before = workspace_bytes(mission, source);
            let result =
                dispatch_task_with_executor(store, &options(), mission, &task(mission), None, None);
            let run = assert_private_refusal(store, mission, sentinel, &result);
            assert_eq!(run.run_id, run_id(mission));
            assert_eq!(workspace_bytes(mission, source), before);
        },
    );
}

struct QueuedAttempt {
    run: LocalRun,
    package: WorkflowPackage,
    input: Value,
}

/// Reproduce only the durable pre-execution part of dispatch. The actual test
/// then enters resume_or_reconcile_attempt without an executor override.
fn queued_attempt(store: &MissionStore, mission: &MissionView) -> QueuedAttempt {
    let task = task(mission);
    let lease = scheduled_runtime_lease(mission, &task.id)
        .unwrap()
        .expect("human-scheduled fixture workspace lease");
    let package = mission_task_package(store, mission, &task).unwrap();
    let input = implementation_input(store, mission, &task).unwrap();
    let request = format!("mission_{}_{}", mission.mission_id, task.id);
    let expected = format!("workflow_run_{request}");
    store
        .begin_task_attempt_in_workspace(
            &mission.mission_id,
            &task.id,
            &expected,
            Some(&mission.workspace.root),
        )
        .unwrap();
    let protected =
        crate::mission::protected_files(Path::new(&mission.workspace.root), &task).unwrap();
    store
        .append_event(
            &mission.mission_id,
            "task_baseline_captured",
            &task.id,
            "isolated fixture reproduces the host pre-execution boundary",
            json!({
                "protected_baseline":{"provenance":"host_before_execution","files":protected,
                    "excluded_peer_write_paths":[]},
                "implementation_run_id":expected,"plan_sha256":mission.plan_sha256
            }),
        )
        .unwrap();
    let run = WorkflowRunner::open_default()
        .unwrap()
        .start("local-agent", &package, &request, &input)
        .unwrap();
    assert_eq!(run.run_id, expected);
    assert_eq!(run.status, LocalRunStatus::Queued);
    assert_eq!(run.steps[0].attempt, 0);
    drop(lease);
    QueuedAttempt {
        run,
        package,
        input,
    }
}

#[test]
fn queued_dispatch_reuses_original_run_and_private_route() {
    crate::mission::draft_workspace::with_codex_dispatch_fixture(
        |store, mission, source, sentinel| {
            let before = workspace_bytes(mission, source);
            let queued = queued_attempt(store, mission);
            let current = store.get(&mission.mission_id).unwrap();
            let pending = current
                .tasks
                .iter()
                .find(|row| row.spec.id == "fix")
                .unwrap();
            let result = resume_or_reconcile_attempt(store, &options(), &current, pending);
            let run = assert_private_refusal(store, mission, sentinel, &result);
            assert_eq!(run.run_id, queued.run.run_id);
            // Executing the original queued run is one attempt, not a resend.
            assert_eq!(run.steps[0].attempt, 1);
            assert_eq!(workspace_bytes(mission, source), before);
        },
    );
}

/// Setup only: obtain a sealed context through the real Runner and authority,
/// reserve its original attempt, then stop without consuming the send permit.
/// This is not passed to the app dispatch/recovery calls being tested.
struct SeedReserved<'a> {
    ledger: &'a LocalRunLedger,
    resources: &'a CheckRuntimeResources,
    lease: &'a RuntimeLeaseGuard,
}

impl WorkflowStepExecutor for SeedReserved<'_> {
    fn uses_private_mission_delivery(&self) -> bool {
        true
    }

    fn execute(
        &self,
        _: &WorkflowPackage,
        _: &WorkflowStep,
        _: &Value,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        panic!("reservation setup requires a real Runner attempt")
    }

    fn execute_attempt(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
        owner: &WorkflowStepAttempt<'_>,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        let context = owner.observe_private_mission_attempt(
            self.ledger,
            package,
            step,
            input,
            self.resources,
        )?;
        let authority = ConfirmedCodexImplementation::first(&context, self.lease)?;
        let digest = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        let binding = MissionProposalBinding {
            run_id: authority.run_id().into(),
            step_id: authority.step_id().into(),
            attempt: authority.attempt(),
            mission_id: authority.mission_id().into(),
            occurrence_id: authority.occurrence_id().into(),
            mission_plan_sha256: authority.plan_sha256().into(),
            workflow_plan_digest: authority.workflow_plan_digest().into(),
            workspace_ref: authority.candidate_root().into(),
            workspace_claim_sha256: authority.workspace_claim_sha256().into(),
            relative_file: String::new(),
            base_sha256: String::new(),
            input_sha256: digest(b"fixture unsent input"),
            provider: "personal.codex".into(),
            instance_id: "app-wiring-unsent-instance".into(),
            native_provider_id: "fixture-native-provider".into(),
            native_config_sha256: digest(b"fixture unsent native configuration"),
            model: authority.model().into(),
            native_session_id: "app-wiring-unsent-session".into(),
            native_input_id: "app-wiring-unsent-input".into(),
            // These well-formed commitments grant no native history, frozen
            // recipe, usage or application. Their absence must remain a hold.
            scope_sha256: Some(digest(b"fixture unsent scope")),
            pinned_scope_sha256: Some(digest(b"fixture unsent pinned scope")),
            host_descriptor_sha256: Some(digest(b"fixture unsent descriptor")),
            purpose: None,
            readonly_review_packet_sha256: None,
        };
        authority.require_binding(&binding)?;
        match context.reserve(&binding)? {
            MissionProposalAdmission::First(permit) => drop(permit),
            MissionProposalAdmission::Observed(_) => {
                return Err("reservation setup unexpectedly reused a previous record".into());
            }
        }
        Err("fixture reserved original attempt without sending".into())
    }
}

#[test]
fn uncertain_dispatch_observes_original_lease_and_never_resends() {
    crate::mission::draft_workspace::with_codex_dispatch_fixture(
        |store, mission, source, sentinel| {
            let before = workspace_bytes(mission, source);
            let queued = queued_attempt(store, mission);
            let current = store.get(&mission.mission_id).unwrap();
            let lease = scheduled_runtime_lease(&current, "fix").unwrap().unwrap();
            let resources = CheckRuntimeResources::open_existing(
                Path::new(&mission.workspace.root),
                &mission.mission_id,
                "fix",
            )
            .unwrap();
            let ledger = LocalRunLedger::open_default().unwrap();
            let held = WorkflowRunner::open_default()
                .unwrap()
                .run_ready(
                    &queued.package,
                    queued.run,
                    &queued.input,
                    &SeedReserved {
                        ledger: &ledger,
                        resources: &resources,
                        lease: &lease,
                    },
                )
                .unwrap()
                .run;
            // This historical receipt deliberately has no HostLaunch allocation.
            // Recovery must reopen that existing-only boundary, not bypass it
            // because usage is absent or create a native attempt to fill it in.
            let resource_input = resources.input();
            let native_attempt_root =
                Path::new(resource_input["root"].as_str().unwrap()).join("native-proposals-v1");
            assert!(!native_attempt_root.exists());
            let missing_host_error = resources
                .native_attempt_directory(&held.run_id, "fix", 1, true)
                .err()
                .expect("fixture deliberately omitted durable HostLaunch preparation");
            assert_eq!(
                missing_host_error
                    .downcast_ref::<std::io::Error>()
                    .expect("missing native attempt must be an I/O boundary refusal")
                    .kind(),
                std::io::ErrorKind::NotFound,
            );
            let expected_missing_host_error = missing_host_error.to_string();
            drop(resources);
            drop(lease);
            assert!(held.awaits_delivery_reconciliation());
            assert_eq!(held.steps[0].attempt, 1);
            let original = ledger
                .mission_proposal_readback(&held.run_id, "fix", 1)
                .unwrap()
                .expect("Runner setup persisted the original private reservation");
            assert!(original.usage.is_none());
            assert!(original.frozen_sparse.is_none());
            let original_run = serde_json::to_value(&held).unwrap();
            let original_events =
                serde_json::to_value(ledger.list_events(&held.run_id).unwrap()).unwrap();
            assert!(
                calls(sentinel).is_empty(),
                "setup never probes a native process"
            );

            // This assertion distinguishes real app->observer wiring from the
            // previous unconditional uncertain JSON response.
            let blocker = new_run_lease_owner();
            assert!(ledger
                .acquire_run_lease(&held.run_id, &blocker, 300)
                .unwrap());
            let current = store.get(&mission.mission_id).unwrap();
            let pending = current
                .tasks
                .iter()
                .find(|row| row.spec.id == "fix")
                .unwrap();
            let blocked = resume_or_reconcile_attempt(store, &options(), &current, pending);
            let still_owned = ledger.renew_run_lease(&held.run_id, &blocker, 300).unwrap();
            assert!(ledger.release_run_lease(&held.run_id, &blocker).unwrap());
            let blocked = blocked.unwrap();
            assert!(still_owned, "reconciliation must not displace a live owner");
            assert_eq!(blocked["reason_code"], LocalRun::DELIVERY_UNCERTAIN);
            assert_eq!(blocked["run_id"], held.run_id);
            assert_eq!(
                blocked["reconciliation_error"],
                format!("workflow run is leased by another worker: {}", held.run_id)
            );

            // With its original owner released, actual recovery must report the
            // exact missing HostLaunch boundary before probing any native history.
            for _ in 0..2 {
                let current = store.get(&mission.mission_id).unwrap();
                let pending = current
                    .tasks
                    .iter()
                    .find(|row| row.spec.id == "fix")
                    .unwrap();
                let result =
                    resume_or_reconcile_attempt(store, &options(), &current, pending).unwrap();
                assert_eq!(result["reason_code"], LocalRun::DELIVERY_UNCERTAIN);
                assert_eq!(result["run_id"], held.run_id);
                assert_eq!(result["manual_takeover_required"], true);
                assert_eq!(
                    result["reconciliation_error"], expected_missing_host_error,
                    "must refuse the fixture's known missing durable host state: {result}",
                );
                assert!(
                    !native_attempt_root.exists(),
                    "recovery must not repair the missing host state"
                );
            }
            let after = ledger.get_run(&held.run_id).unwrap().unwrap();
            assert_eq!(serde_json::to_value(&after).unwrap(), original_run);
            assert_eq!(
                serde_json::to_value(ledger.list_events(&held.run_id).unwrap()).unwrap(),
                original_events
            );
            let receipt = ledger
                .mission_proposal_readback(&held.run_id, "fix", 1)
                .unwrap()
                .unwrap();
            assert!(receipt.binding == original.binding);
            assert_eq!(receipt.observation, original.observation);
            assert!(receipt.usage.is_none());
            assert!(receipt.frozen_sparse.is_none());
            let events = ledger.list_events(&held.run_id).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.event_type == RuntimeEventType::ToolStarted)
                    .count(),
                1
            );
            assert!(!events
                .iter()
                .any(|event| event.event_type == RuntimeEventType::ToolCompleted));
            assert_eq!(ledger.list_runs(10).unwrap().len(), 1);
            let current = store.get(&mission.mission_id).unwrap();
            let pending = current
                .tasks
                .iter()
                .find(|row| row.spec.id == "fix")
                .unwrap();
            assert_eq!(pending.attempt_run_id, held.run_id);
            assert!(pending.verification_run_id.is_empty());
            assert!(
                calls(sentinel).is_empty(),
                "recovery must not start a process"
            );
            assert_eq!(workspace_bytes(mission, source), before);
        },
    );
}
