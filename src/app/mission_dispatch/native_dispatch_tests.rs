//! Real Mission/WorkflowRunner call sites with a synthetic tools-capable CLI.
//! This is process/permission/ownership coverage, not native model acceptance.
use super::{dispatch_task_with_executor, implementation_executor};
use crate::agent_core_contracts::{LocalRunStatus, RuntimeEventType};
use crate::mission::{MissionTaskSpec, MissionView};
use crate::store::local_runs::LocalRunLedger;
use serde_json::json;
use sha2::Digest;
use std::path::Path;

fn options() -> crate::Options {
    let mut options = crate::Options::from_env();
    options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
    options
}

fn task(mission: &MissionView) -> MissionTaskSpec {
    mission
        .tasks
        .iter()
        .find(|row| row.spec.id == "fix")
        .unwrap()
        .spec
        .clone()
}

fn calls(fixture: &Path) -> Vec<String> {
    std::fs::read_to_string(fixture.join("calls.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn native_dispatch_rechecks_lease_after_cli_final_before_accepting_success() {
    crate::mission::draft_workspace::with_native_codex_dispatch_fixture(
        |store, mission, source, fixture| {
            struct ResetHook;
            impl Drop for ResetHook {
                fn drop(&mut self) {
                    crate::workflow::BEFORE_NATIVE_RESULT_ACCEPT
                        .with(|hook| *hook.borrow_mut() = None);
                }
            }
            let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let observed = fired.clone();
            let workspace = mission.workspace.root.clone();
            crate::workflow::BEFORE_NATIVE_RESULT_ACCEPT.with(|hook| {
                assert!(hook.borrow().is_none());
                *hook.borrow_mut() = Some(Box::new(move || {
                    let leases =
                        crate::workspace_lease::list(&json!({"workspace_root":workspace})).unwrap();
                    let lease = leases["leases"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|lease| lease["runtime_managed"] == true)
                        .unwrap();
                    let released =
                        crate::workspace_lease::release(&json!({"lease_id":lease["lease_id"]}))
                            .unwrap();
                    assert_eq!(released["pending_runtime_drain"], true);
                    observed.store(true, std::sync::atomic::Ordering::Release);
                }));
            });
            let reset = ResetHook;
            let result =
                dispatch_task_with_executor(store, &options(), mission, &task(mission), None, None);
            drop(reset);
            assert!(fired.load(std::sync::atomic::Ordering::Acquire));
            let run_id = format!("workflow_run_mission_{}_fix", mission.mission_id);
            let ledger = LocalRunLedger::open_default().unwrap();
            let run = ledger.get_run(&run_id).unwrap().unwrap();
            assert_eq!(run.status, LocalRunStatus::Failed, "{result:?}; {run:?}");
            assert!(run.error.contains("lease"), "{run:?}");
            assert!(!ledger
                .list_events(&run_id)
                .unwrap()
                .iter()
                .any(|event| event.event_type == RuntimeEventType::ToolCompleted
                    && event.payload["runtime_attempt"] == 1));
            assert_eq!(
                std::fs::read_to_string(source.join("tracked.txt")).unwrap(),
                "user dirty edit\n"
            );
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|call| *call == "native-exec")
                    .count(),
                1
            );
        },
    );
}

#[test]
fn native_dispatch_accepts_the_original_result_after_manual_pause() {
    crate::mission::draft_workspace::with_native_codex_dispatch_fixture(
        |store, mission, source, fixture| {
            struct ResetHook;
            impl Drop for ResetHook {
                fn drop(&mut self) {
                    crate::workflow::BEFORE_NATIVE_RESULT_ACCEPT
                        .with(|hook| *hook.borrow_mut() = None);
                }
            }
            let id = mission.mission_id.clone();
            let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let observed = fired.clone();
            crate::workflow::BEFORE_NATIVE_RESULT_ACCEPT.with(|hook| {
                assert!(hook.borrow().is_none());
                *hook.borrow_mut() = Some(Box::new(move || {
                    crate::mission::MissionStore::open_default()
                        .unwrap()
                        .control(&id, "pause")
                        .unwrap();
                    observed.store(true, std::sync::atomic::Ordering::Release);
                }));
            });
            let reset = ResetHook;
            let result =
                dispatch_task_with_executor(store, &options(), mission, &task(mission), None, None);
            drop(reset);
            assert!(fired.load(std::sync::atomic::Ordering::Acquire));
            let run_id = format!("workflow_run_mission_{}_fix", mission.mission_id);
            let ledger = LocalRunLedger::open_default().unwrap();
            let run = ledger.get_run(&run_id).unwrap().unwrap();
            let result = result.unwrap();
            assert_eq!(run.status, LocalRunStatus::Succeeded, "{result}; {run:?}");
            assert_eq!(result["run_status"], "succeeded", "{result}");
            assert_eq!(result["verification_pending"], true, "{result}");
            assert!(ledger
                .list_events(&run_id)
                .unwrap()
                .iter()
                .any(|event| event.event_type == RuntimeEventType::ToolCompleted
                    && event.payload["runtime_attempt"] == 1));
            let paused = store.get(&mission.mission_id).unwrap();
            assert_eq!(paused.status, crate::mission::MissionStatus::Waiting);
            assert_eq!(
                paused.effective_wait.as_ref().unwrap().reason,
                "manual_pause"
            );
            assert_eq!(
                paused.tasks[0].status,
                crate::mission::TaskStatus::AwaitingVerification
            );
            assert_eq!(ledger.list_runs(10).unwrap().len(), 1);
            let options = options();
            let gateway = crate::capability::service::CapabilityGateway::new(
                options.clone(),
                std::sync::Arc::new(std::sync::Mutex::new(
                    crate::store::types::LocalWorkerStatus::default(),
                )),
            );
            let deferred = crate::app::mission_dispatch::dispatch_next(
                &gateway,
                &options,
                &mission.mission_id,
            )
            .unwrap();
            assert_eq!(deferred["dispatched"], false, "{deferred}");
            assert_eq!(ledger.list_runs(10).unwrap().len(), 1);
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|call| *call == "native-exec")
                    .count(),
                1
            );
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|call| *call == "native-review")
                    .count(),
                0
            );
            assert_eq!(
                std::fs::read_to_string(source.join("tracked.txt")).unwrap(),
                "user dirty edit\n"
            );
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|call| *call == "native-exec")
                    .count(),
                1
            );
        },
    );
}

#[test]
fn native_dispatch_drains_during_manual_pause_and_reviews_after_resume() {
    crate::mission::draft_workspace::with_native_codex_dispatch_fixture(
        |store, mission, _, fixture| {
            let hold = fixture.join("native-wait-before-write");
            std::fs::write(&hold, b"pause while the original native command is active").unwrap();
            let signal = fixture.join("native-ready");
            let mission_id = mission.mission_id.clone();
            let controller = std::thread::spawn(move || {
                let started = std::time::Instant::now();
                while !signal.exists() {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(15),
                        "synthetic native CLI never reached the pause boundary"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                let paused = crate::mission::MissionStore::open_default()
                    .unwrap()
                    .control(&mission_id, "pause")
                    .unwrap();
                assert_eq!(
                    paused.effective_wait.as_ref().unwrap().reason,
                    "manual_pause"
                );
                std::fs::remove_file(hold).unwrap();
            });
            let options = options();
            let result =
                dispatch_task_with_executor(store, &options, mission, &task(mission), None, None)
                    .unwrap();
            controller.join().unwrap();
            assert_eq!(result["run_status"], "succeeded", "{result}");
            assert_eq!(result["verification_pending"], true, "{result}");

            let ledger = LocalRunLedger::open_default().unwrap();
            let implementation_run = format!("workflow_run_mission_{}_fix", mission.mission_id);
            let run = ledger.get_run(&implementation_run).unwrap().unwrap();
            assert_eq!(run.status, LocalRunStatus::Succeeded);
            assert_eq!(run.steps[0].attempt, 1);
            let paused = store.get(&mission.mission_id).unwrap();
            assert_eq!(paused.status, crate::mission::MissionStatus::Waiting);
            assert_eq!(
                paused.effective_wait.as_ref().unwrap().reason,
                "manual_pause"
            );
            assert_eq!(
                paused.tasks[0].status,
                crate::mission::TaskStatus::AwaitingVerification
            );
            assert_eq!(paused.tasks[0].attempt_run_id, implementation_run);
            assert_eq!(ledger.list_runs(10).unwrap().len(), 1);

            let gateway = crate::capability::service::CapabilityGateway::new(
                options.clone(),
                std::sync::Arc::new(std::sync::Mutex::new(
                    crate::store::types::LocalWorkerStatus::default(),
                )),
            );
            let deferred = crate::app::mission_dispatch::dispatch_next(
                &gateway,
                &options,
                &mission.mission_id,
            )
            .unwrap();
            assert_eq!(deferred["dispatched"], false, "{deferred}");
            assert_eq!(ledger.list_runs(10).unwrap().len(), 1);
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|call| *call == "native-review")
                    .count(),
                0
            );

            store.control(&mission.mission_id, "resume").unwrap();
            let candidate = Path::new(&mission.workspace.root);
            let spec = task(mission);
            let identity = crate::mission::scoped_candidate_identity(
                candidate,
                spec.read_paths.iter().chain(&spec.write_paths),
            )
            .unwrap();
            let output_digest = format!("{:x}", sha2::Sha256::digest(b"\n"));
            let checks = spec
                .required_checks
                .iter()
                .map(|command| {
                    json!({
                        "command":command,"exit_code":0,
                        "detail":format!("source=host; output_sha256={output_digest}"),
                    })
                })
                .collect::<Vec<_>>();
            std::fs::write(
                fixture.join("verify-final.json"),
                serde_json::to_vec(&json!({
                    "passed":true,"verified_task_ids":["fix"],
                    "plan_sha256":mission.plan_sha256,
                    "candidate":{
                        "candidate_id":identity["candidate"]["candidate_id"],
                        "commit_sha":identity["candidate"]["commit_sha"],
                        "tree_digest":identity["candidate"]["tree_digest"],
                        "status_digest":identity["candidate"]["status_digest"],
                    },
                    "checks":checks,"reasons":[],
                }))
                .unwrap(),
            )
            .unwrap();
            let verified = crate::app::mission_dispatch::dispatch_next(
                &gateway,
                &options,
                &mission.mission_id,
            )
            .unwrap();
            assert_eq!(verified["passed"], true, "{verified}");
            assert_eq!(verified["verification"], true, "{verified}");
            let completed = store.get(&mission.mission_id).unwrap();
            assert_eq!(completed.status, crate::mission::MissionStatus::Completed);
            assert_eq!(completed.tasks[0].attempt_run_id, implementation_run);
            assert!(!completed.tasks[0].verification_run_id.is_empty());
            assert_eq!(ledger.list_runs(10).unwrap().len(), 2);
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|call| *call == "native-exec")
                    .count(),
                1
            );
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|call| *call == "native-review")
                    .count(),
                1
            );
        },
    );
}

#[test]
fn native_dispatch_uses_full_access_cli_tools_and_reuses_the_same_completed_run() {
    crate::mission::draft_workspace::with_native_codex_dispatch_fixture(
        |store, mission, source, fixture| {
            assert_eq!(mission.workspace.execution_mode, "native_tools");
            assert_eq!(mission.workspace.permission_mode, "full_access");
            assert_eq!(mission.workspace.write_scope, ["."]);
            let options = options();
            assert!(!implementation_executor(&options, mission, "fix", None)
                .unwrap()
                .uses_private_mission_delivery());
            let source_before = std::fs::read(source.join("tracked.txt")).unwrap();
            let spec = task(mission);
            let result =
                dispatch_task_with_executor(store, &options, mission, &spec, None, None).unwrap();
            assert_eq!(result["dispatched"], true, "{result}");
            assert_eq!(result["run_status"], "succeeded", "{result}");
            assert_eq!(result["verification_pending"], true, "{result}");
            let expected_run = format!("workflow_run_mission_{}_fix", mission.mission_id);
            assert_eq!(result["run_id"], expected_run);
            let candidate = Path::new(&mission.workspace.root);
            assert_eq!(
                std::fs::read_to_string(candidate.join("tracked.txt")).unwrap(),
                "native fixture implementation\n"
            );
            assert_eq!(
                std::fs::read_to_string(candidate.join("native-created.mjs")).unwrap(),
                "export const nativeFixture = true;\n"
            );
            assert_eq!(
                std::fs::read(source.join("tracked.txt")).unwrap(),
                source_before
            );
            assert!(!source.join("native-created.mjs").exists());
            let args = std::fs::read_to_string(fixture.join("native-args.txt")).unwrap();
            assert!(args.contains("-s\ndanger-full-access\n"), "{args}");
            assert!(args.contains("-a\nnever\n"), "{args}");
            assert!(!args.contains("--strict-config"));
            assert!(!args.contains("mcp_servers"));
            let ledger = LocalRunLedger::open_default().unwrap();
            let run = ledger.get_run(&expected_run).unwrap().unwrap();
            assert_eq!(run.status, LocalRunStatus::Succeeded);
            assert_eq!(run.steps[0].attempt, 1);
            assert!(ledger
                .mission_proposal_readback(&expected_run, "fix", 1)
                .unwrap()
                .is_none());
            let events = ledger.list_events(&expected_run).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.event_type == RuntimeEventType::ToolStarted)
                    .count(),
                1
            );
            assert!(events
                .iter()
                .any(|e| e.event_type == RuntimeEventType::ToolCompleted
                    && e.payload["runtime_attempt"] == 1));
            // Read through the product API, not the journal internals. Event
            // cursors observe the same immutable attempt and cannot dispatch.
            let calls_before_read = calls(fixture);
            let request = json!({"mission_id":mission.mission_id,"run_id":expected_run,
                "after_sequence":0,"limit":2});
            let first = crate::mission::executor_events::read(&request).unwrap();
            assert_eq!(first["schema_version"], "mission_executor_events.v1");
            assert_eq!(first["executor_identity"], format!("{expected_run}:fix:1"));
            assert_eq!(first["observation_only"], true);
            assert_eq!(first["page"]["events"].as_array().unwrap().len(), 2);
            assert_eq!(first["page"]["has_more"], true);
            let cursor = first["page"]["next_sequence"].as_u64().unwrap();
            let next = crate::mission::executor_events::read(&json!({
                "mission_id":mission.mission_id,"run_id":expected_run,
                "after_sequence":cursor,"limit":100,
            }))
            .unwrap();
            let native_events = next["page"]["events"].as_array().unwrap();
            assert!(native_events
                .iter()
                .all(|event| event["sequence"].as_u64().unwrap() > cursor));
            assert!(native_events
                .iter()
                .any(|event| event["observation"]["item_kind"] == "file_change"
                    && event["observation"]["status"] == "completed"));
            assert!(native_events
                .iter()
                .any(|event| event["observation"]["event_kind"] == "turn.completed"));
            assert_eq!(next["page"]["has_more"], false);
            let unrelated = store
                .create(&crate::mission::MissionCreateInput {
                    title: "Unrelated native Mission".into(),
                    objective: "Must not read another Mission's attempt".into(),
                    workspace: mission.workspace.clone(),
                    acceptance_criteria: vec!["Keep run ownership".into()],
                })
                .unwrap();
            assert!(crate::mission::executor_events::read(&json!({
                "mission_id":unrelated.mission_id,"run_id":expected_run,
            }))
            .is_err());
            assert!(crate::mission::executor_events::read(&json!({
                "mission_id":mission.mission_id,"run_id":"workflow_run_unrelated",
            }))
            .is_err());
            assert_eq!(calls(fixture), calls_before_read);
            assert_eq!(ledger.get_run(&expected_run).unwrap().unwrap(), run);
            let current = store.get(&mission.mission_id).unwrap();
            let review_evidence = super::verification_execution_evidence::build(
                &current, &spec, &run, &events, &ledger,
            )
            .unwrap();
            assert_eq!(review_evidence["local_run_id"], expected_run);
            assert_eq!(
                review_evidence["executor_identity"],
                format!("{expected_run}:fix:1")
            );
            assert_eq!(review_evidence["executor"]["state"], "bound");
            assert_eq!(review_evidence["process"]["state"], "observed");
            assert_eq!(
                review_evidence["process"]["observation"]["parent_pid"],
                std::process::id()
            );
            assert!(
                review_evidence["process"]["observation"]["pid"]
                    .as_u64()
                    .unwrap()
                    > 0
            );
            assert_eq!(review_evidence["native_events"]["state"], "observed");
            assert_eq!(
                review_evidence["native_events"]["summary"]["terminal_observation"],
                "completed"
            );
            assert_eq!(review_evidence["business_completion_proven"], false);
            assert_eq!(review_evidence["publication_proven"], false);
            // Reopening the host ledger and projecting a large model report
            // must preserve host evidence, without querying a companion gateway.
            let reopened = LocalRunLedger::open_default().unwrap();
            assert_eq!(
                review_evidence,
                super::verification_execution_evidence::build(
                    &current, &spec, &run, &events, &reopened,
                )
                .unwrap()
            );
            let projected = super::verification_prompt_input(&json!({
                "host_execution_evidence":review_evidence,
                "implementation_output":{"summary":"untrusted report".repeat(6000)},
            }));
            assert_eq!(projected["host_execution_evidence"], review_evidence);
            let mut foreign = run.clone();
            foreign.run_id.push_str("-foreign");
            assert!(super::verification_execution_evidence::build(
                &current, &spec, &foreign, &events, &ledger,
            )
            .is_err());
            let mut missing_process = events.clone();
            for event in &mut missing_process {
                if let Some(policy) = event
                    .payload
                    .pointer_mut("/output/codex/candidate_policy")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    policy.remove("host_process");
                    policy.insert("untrusted_text".into(), json!("must not be forwarded"));
                }
                if event.event_type == RuntimeEventType::ToolCompleted {
                    event.payload["output"]["host_process"] =
                        json!({"pid":999,"source":"model_claim"});
                }
            }
            let missing = super::verification_execution_evidence::build(
                &current,
                &spec,
                &run,
                &missing_process,
                &ledger,
            )
            .unwrap();
            assert_eq!(missing["process"]["state"], "unavailable");
            assert!(!missing.to_string().contains("must not be forwarded"));
            let repeat =
                dispatch_task_with_executor(store, &options, &current, &spec, None, None).unwrap();
            assert_eq!(repeat["dispatched"], false, "{repeat}");
            assert_eq!(ledger.get_run(&expected_run).unwrap().unwrap(), run);
            assert_eq!(ledger.list_runs(10).unwrap().len(), 1);
            let observed = calls(fixture);
            assert_eq!(
                observed
                    .iter()
                    .filter(|line| *line == "native-exec")
                    .count(),
                1,
                "a repeated dispatch must not send another native request: {observed:?}"
            );
            assert!(
                !observed
                    .iter()
                    .any(|line| line == "exec" || line == "config/read" || line == "debug/models"),
                "legacy sparse runner was entered: {observed:?}"
            );
        },
    );
}

#[test]
fn native_dispatch_losing_the_original_runtime_lease_terminates_before_writes() {
    crate::mission::draft_workspace::with_native_codex_dispatch_fixture(
        |store, mission, source, fixture| {
            let candidate = Path::new(&mission.workspace.root);
            let before = std::fs::read(candidate.join("tracked.txt")).unwrap();
            std::fs::write(
                fixture.join("native-wait-before-write"),
                b"wait for lease loss",
            )
            .unwrap();
            let signal = fixture.join("native-ready");
            let workspace = mission.workspace.root.clone();
            let owner = format!("occurrence-workspace:{}:fix", mission.mission_id);
            let controller = std::thread::spawn(move || {
                let started = std::time::Instant::now();
                while !signal.exists() {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(15),
                        "synthetic native CLI never reached the lease-loss boundary"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                let leases =
                    crate::workspace_lease::list(&json!({"workspace_root":workspace})).unwrap();
                let lease = leases["leases"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|lease| {
                        lease["runtime_managed"] == true && lease["owner_session"] == owner
                    })
                    .expect("the running native fixture must hold its original lease");
                let released =
                    crate::workspace_lease::release(&json!({"lease_id":lease["lease_id"]}))
                        .unwrap();
                assert_eq!(released["released"], true);
            });
            let result =
                dispatch_task_with_executor(store, &options(), mission, &task(mission), None, None);
            controller.join().unwrap();
            let ledger = LocalRunLedger::open_default().unwrap();
            let run_id = format!("workflow_run_mission_{}_fix", mission.mission_id);
            let run = ledger.get_run(&run_id).unwrap().unwrap();
            assert_eq!(run.status, LocalRunStatus::Failed, "{result:?}; {run:?}");
            assert!(run.error.contains("lease"), "{run:?}");
            assert_eq!(run.steps[0].attempt, 1);
            assert_eq!(
                std::fs::read(candidate.join("tracked.txt")).unwrap(),
                before
            );
            assert!(!candidate.join("native-created.mjs").exists());
            assert_eq!(
                std::fs::read_to_string(source.join("tracked.txt")).unwrap(),
                "user dirty edit\n"
            );
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|line| *line == "native-exec")
                    .count(),
                1
            );
            assert!(ledger
                .mission_proposal_readback(&run_id, "fix", 1)
                .unwrap()
                .is_none());
        },
    );
}

#[test]
fn native_dispatch_stop_terminates_the_bound_cli_before_candidate_writes() {
    crate::mission::draft_workspace::with_native_codex_dispatch_fixture(
        |store, mission, source, fixture| {
            let before =
                std::fs::read(Path::new(&mission.workspace.root).join("tracked.txt")).unwrap();
            std::fs::write(
                fixture.join("native-wait-before-write"),
                b"wait for exact Mission stop",
            )
            .unwrap();
            let signal = fixture.join("native-ready");
            let id = mission.mission_id.clone();
            let controller = std::thread::spawn(move || {
                let started = std::time::Instant::now();
                while !signal.exists() {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(15),
                        "synthetic native CLI never reached the stop boundary"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                crate::mission::MissionStore::open_default()
                    .unwrap()
                    .control(&id, "pause")
                    .unwrap();
                let ledger = LocalRunLedger::open_default().unwrap();
                let run_id = format!("workflow_run_mission_{id}_fix");
                let current = ledger.get_run(&run_id).unwrap().unwrap();
                crate::workflow::WorkflowRunner::open_default()
                    .unwrap()
                    .cancel(current, "synthetic native exact-run stop")
                    .unwrap();
            });
            let result =
                dispatch_task_with_executor(store, &options(), mission, &task(mission), None, None);
            controller.join().unwrap();
            let ledger = LocalRunLedger::open_default().unwrap();
            let id = format!("workflow_run_mission_{}_fix", mission.mission_id);
            let run = ledger.get_run(&id).unwrap().unwrap();
            assert_eq!(run.status, LocalRunStatus::Canceled, "{result:?}; {run:?}");
            assert_eq!(run.steps[0].attempt, 1);
            assert_eq!(
                std::fs::read(Path::new(&mission.workspace.root).join("tracked.txt")).unwrap(),
                before
            );
            assert!(!Path::new(&mission.workspace.root)
                .join("native-created.mjs")
                .exists());
            assert_eq!(
                std::fs::read_to_string(source.join("tracked.txt")).unwrap(),
                "user dirty edit\n"
            );
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|line| *line == "native-exec")
                    .count(),
                1
            );
            assert!(ledger
                .mission_proposal_readback(&id, "fix", 1)
                .unwrap()
                .is_none());
        },
    );
}

/// Mutate only the fixture's original persisted authority after its owned CLI
/// has started, before that process is allowed to write. A broken polling fence
/// is released after ten seconds so this regression fails instead of hanging.
fn assert_native_inflight_attempt_fence(mutation: &'static str) {
    crate::mission::draft_workspace::with_native_codex_dispatch_fixture(
        |store, mission, source, fixture| {
            let candidate = Path::new(&mission.workspace.root);
            let before = std::fs::read(candidate.join("tracked.txt")).unwrap();
            let hold = fixture.join("native-wait-before-write");
            std::fs::write(&hold, b"wait for original Runner authority loss").unwrap();
            let signal = fixture.join("native-ready");
            let run_id = format!("workflow_run_mission_{}_fix", mission.mission_id);
            let original_run_id = run_id.clone();
            let foreign_workspace = source.to_string_lossy().into_owned();
            let completed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let observed = completed.clone();
            let controller = std::thread::spawn(move || {
                struct ReleaseHold(std::path::PathBuf);
                impl Drop for ReleaseHold {
                    fn drop(&mut self) {
                        let _ = std::fs::remove_file(&self.0);
                    }
                }
                let _hold = ReleaseHold(hold);
                let started = std::time::Instant::now();
                while !signal.exists() {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(15),
                        "synthetic native CLI never reached the attempt-loss boundary"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                let ledger = LocalRunLedger::open_default().unwrap();
                let current = ledger.get_run(&run_id).unwrap().unwrap();
                assert_eq!(current.status, LocalRunStatus::Running);
                assert_eq!(current.steps[0].attempt, 1);
                let connection = rusqlite::Connection::open(ledger.path()).unwrap();
                let changed = match mutation {
                    "owner" => connection.execute(
                        "UPDATE local_run_leases SET owner='foreign-native-owner' WHERE run_id=?1",
                        [&run_id],
                    ),
                    "expiry" => connection.execute(
                        "UPDATE local_run_leases SET expires_at=0 WHERE run_id=?1",
                        [&run_id],
                    ),
                    "attempt" => connection.execute(
                        "UPDATE local_runs SET payload_json=json_set(payload_json,'$.steps[0].attempt',2) WHERE run_id=?1",
                        [&run_id],
                    ),
                    "provider" => connection.execute(
                        "UPDATE local_runs SET payload_json=json_set(payload_json,'$.steps[0].runtime_provider','acp.opencode') WHERE run_id=?1",
                        [&run_id],
                    ),
                    "workspace" => connection.execute(
                        "UPDATE local_runs SET workspace_ref=?2,payload_json=json_set(payload_json,'$.workspace_ref',?2) WHERE run_id=?1",
                        rusqlite::params![run_id, foreign_workspace],
                    ),
                    "input" => connection.execute(
                        "UPDATE local_interactions SET payload_json=json_set(payload_json,'$.business_context.input.mission_id','foreign-mission') WHERE interaction_id=?1",
                        [&current.interaction_id],
                    ),
                    _ => panic!("unknown fixture mutation: {mutation}"),
                }
                .unwrap();
                assert_eq!(changed, 1, "{mutation}");
                drop(connection);
                let changed_at = std::time::Instant::now();
                while !observed.load(std::sync::atomic::Ordering::Acquire) {
                    if changed_at.elapsed() >= std::time::Duration::from_secs(10) {
                        return true;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                false
            });
            let result =
                dispatch_task_with_executor(store, &options(), mission, &task(mission), None, None);
            completed.store(true, std::sync::atomic::Ordering::Release);
            assert!(
                !controller.join().unwrap(),
                "native transport did not stop at its original {mutation} fence: {result:?}"
            );
            let ledger = LocalRunLedger::open_default().unwrap();
            let run = ledger.get_run(&original_run_id).unwrap().unwrap();
            assert_ne!(
                run.status,
                LocalRunStatus::Succeeded,
                "{mutation}: {result:?}"
            );
            assert_eq!(
                std::fs::read(candidate.join("tracked.txt")).unwrap(),
                before
            );
            assert!(!candidate.join("native-created.mjs").exists());
            assert_eq!(
                std::fs::read_to_string(source.join("tracked.txt")).unwrap(),
                "user dirty edit\n"
            );
            assert_eq!(ledger.list_runs(10).unwrap().len(), 1);
            assert!(!ledger
                .list_events(&original_run_id)
                .unwrap()
                .iter()
                .any(|event| event.event_type == RuntimeEventType::ToolCompleted
                    && event.payload["runtime_attempt"] == 1));
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|call| *call == "native-exec")
                    .count(),
                1
            );
            if mutation == "owner" {
                let connection = rusqlite::Connection::open(ledger.path()).unwrap();
                let owner: String = connection
                    .query_row(
                        "SELECT owner FROM local_run_leases WHERE run_id=?1",
                        [&original_run_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    owner, "foreign-native-owner",
                    "polling must not reacquire authority"
                );
            }
        },
    );
}

#[test]
fn native_dispatch_inflight_original_runner_owner_and_expiry_loss_stop_before_writes() {
    for mutation in ["owner", "expiry"] {
        assert_native_inflight_attempt_fence(mutation);
    }
}

#[test]
fn native_dispatch_inflight_replaced_original_step_attempt_stops_before_writes() {
    assert_native_inflight_attempt_fence("attempt");
}

#[test]
fn native_dispatch_inflight_substituted_durable_run_identity_stops_before_writes() {
    for mutation in ["provider", "workspace", "input"] {
        assert_native_inflight_attempt_fence(mutation);
    }
}

// These are real JSON-RPC subprocesses with deterministic native tools, not
// model calls. Plans, prepared receipts, leases, checks and settlement use the
// original production APIs; no confirmed authority is changed for the test.
fn change_native_scheduled_plan(
    store: &crate::mission::MissionStore,
    mission: &MissionView,
    add_pending: bool,
) -> MissionView {
    let message = serde_json::from_value(json!({
        "request_id":"native-steering-instruction", "expected_plan_revision":mission.plan_revision,
        "expected_plan_sha256":mission.plan_sha256, "kind":"instruction",
        "message":"更新尚未启动的功能检查", "target_task_ids":[]
    }))
    .unwrap();
    store.submit_message(&mission.mission_id, &message).unwrap();
    store
        .record_instruction_status(
            &mission.mission_id,
            "native-steering-instruction",
            "analyzing",
            "正在分析",
        )
        .unwrap();
    let execution = &mission.tasks[0].spec.execution;
    let catalog = serde_json::from_value(json!({
        "workflow_id":"", "workflow_version":"", "workflow_sha256":"", "source":"workflow",
        "roles":[], "experts":[], "executors":[{"executor":execution.executor,"label":"Fixture","available":true,"reason":"",
            "models":[{"alias":execution.model,"label":"Fixture","service_id":"","service_label":""}]}]
    })).unwrap();
    let mut proposal = json!({
        "mission_id":mission.mission_id, "request_id":"native-steering-change",
        "instruction_request_id":"native-steering-instruction", "expected_plan_revision":mission.plan_revision,
        "expected_plan_sha256":mission.plan_sha256, "summary":"更新功能检查", "rationale":"用户明确调向"
    });
    if add_pending {
        let mut pending = task(mission);
        pending.id = "remaining".into();
        pending.depends_on = vec!["fix".into()];
        pending.write_paths.clear();
        proposal["added_tasks"] = json!([pending]);
    } else {
        proposal["updates"] = json!([{"task_id":"fix","required_checks":["node --test native-created.test.mjs","node --check native-created.mjs","git diff --check"]}]);
    }
    store
        .record_plan_change_proposal(&serde_json::from_value(proposal).unwrap(), &catalog)
        .unwrap();
    let apply = serde_json::from_value(json!({
        "mission_id":mission.mission_id, "request_id":"native-steering-change",
        "expected_plan_revision":mission.plan_revision, "expected_plan_sha256":mission.plan_sha256
    }))
    .unwrap();
    store
        .apply_plan_change(&apply, &catalog, Some("fixture-user"))
        .unwrap();
    let revised = store.get(&mission.mission_id).unwrap();
    assert_eq!(revised.plan_revision, mission.plan_revision + 1);
    assert!(store
        .require_confirmed_draft_workspace(&revised)
        .unwrap()
        .is_some());
    revised
}

#[test]
fn native_scheduled_plan_change_retains_the_inflight_implementation_result() {
    crate::mission::draft_workspace::with_native_codex_dispatch_fixture(
        |store, mission, _, fixture| {
            struct ClearHook;
            impl Drop for ClearHook {
                fn drop(&mut self) {
                    crate::workflow::BEFORE_NATIVE_RESULT_ACCEPT
                        .with(|hook| *hook.borrow_mut() = None);
                }
            }
            let id = mission.mission_id.clone();
            let fired = std::rc::Rc::new(std::cell::Cell::new(false));
            let observed = fired.clone();
            crate::workflow::BEFORE_NATIVE_RESULT_ACCEPT.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    let store = crate::mission::MissionStore::open_default().unwrap();
                    let current = store.get(&id).unwrap();
                    assert_eq!(current.tasks[0].status, crate::mission::TaskStatus::Running);
                    change_native_scheduled_plan(&store, &current, true);
                    observed.set(true);
                }));
            });
            let reset = ClearHook;
            let result =
                dispatch_task_with_executor(store, &options(), mission, &task(mission), None, None)
                    .unwrap();
            drop(reset);
            assert!(fired.get());
            assert_eq!(result["run_status"], "succeeded", "{result}");
            assert_eq!(result["verification_pending"], true, "{result}");
            let current = store.get(&mission.mission_id).unwrap();
            assert_eq!(current.plan_revision, mission.plan_revision + 1);
            assert_eq!(
                current.tasks[0].status,
                crate::mission::TaskStatus::AwaitingVerification
            );
            assert_eq!(current.tasks[1].status, crate::mission::TaskStatus::Blocked);
            assert!(current.tasks[1].attempt_run_id.is_empty());
            assert_eq!(
                calls(fixture)
                    .iter()
                    .filter(|call| *call == "native-exec")
                    .count(),
                1
            );
        },
    );
}

fn assert_native_acp_mission_success(provider: &str, version: &str, change_plan: bool) {
    crate::mission::draft_workspace::with_native_acp_dispatch_fixture(
        provider,
        |store, mission, source, fixture| {
            let revised;
            let mission = if change_plan {
                revised = change_native_scheduled_plan(store, mission, false);
                &revised
            } else {
                mission
            };
            struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
            impl Drop for Restore {
                fn drop(&mut self) {
                    for (key, value) in &self.0 {
                        match value {
                            Some(value) => std::env::set_var(key, value),
                            None => std::env::remove_var(key),
                        }
                    }
                }
            }
            let _restore = Restore(
                ["HIMIND_ACP_STDIO_PROFILES_JSON", "HIMIND_ACP_TRACE"]
                    .into_iter()
                    .map(|key| (key, std::env::var_os(key)))
                    .collect(),
            );
            let peer = fixture.join("native-acp-peer.mjs");
            std::fs::write(&peer, r#"import readline from 'node:readline';
import fs from 'node:fs';import path from 'node:path';import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
const home=process.env.ACP_FIXTURE_HOME,provider=process.env.ACP_FIXTURE_PROVIDER;
const claude=provider==='acp.claude',sid=provider+'-fixture-'+process.pid;
const log=v=>fs.appendFileSync(path.join(home,'acp-calls.jsonl'),JSON.stringify(v)+'\n');
const emit=v=>process.stdout.write(JSON.stringify(v)+'\n');
const update=u=>emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:sid,update:u}});
let readonly=false,mode=claude?'default':'build';
const configs=()=>[{id:'model',name:'Model',type:'select',currentValue:'fixture-model',options:[{value:'fixture-model',name:'Fixture'}]},
{id:'mode',name:'Mode',type:'select',currentValue:mode,options:claude?
 [{value:'default',name:'Default',_meta:{kind:'standard'}},{value:'bypassPermissions',name:'Full',_meta:{kind:'full_access'}}]:[{value:'build',name:'Build'}]}];
for await(const line of readline.createInterface({input:process.stdin})){
 const r=JSON.parse(line);if(!r.method)continue;let result;
 if(r.method==='initialize')result={protocolVersion:1,agentInfo:{name:claude?'@agentclientprotocol/claude-agent-acp':'OpenCode',version:process.env.ACP_FIXTURE_VERSION}};
 else if(r.method==='session/new'){
  const options=r.params._meta?.claudeCode?.options;
  const permissions=JSON.parse(process.env.OPENCODE_CONFIG_CONTENT||'{}').permissions;
  readonly=claude?!!options:permissions?.[0]?.effect==='deny';
  if(claude&&readonly){assert.deepEqual(options.tools,['Read','Glob','Grep']);assert.equal(options.strictMcpConfig,true);assert.deepEqual(r.params.mcpServers,[]);}
  if(!claude){assert.deepEqual(permissions,readonly?[{action:'*',resource:'*',effect:'deny'},{action:'read',resource:'*',effect:'allow'}]:[{action:'*',resource:'*',effect:'allow'}]);if(readonly)assert.deepEqual(r.params.mcpServers,[]);}
  log({kind:'session',provider,sid,readonly,cwd:r.params.cwd});result={sessionId:sid,configOptions:configs()};
 }else if(r.method==='session/set_config_option'){
  assert.equal(r.params.configId,'mode');mode=r.params.value;
  assert.equal(mode,readonly?'default':'bypassPermissions');result={configOptions:configs()};
 }else if(r.method==='session/prompt'){
  assert.equal(r.params.sessionId,sid);if(claude)assert.equal(mode,readonly?'default':'bypassPermissions');
  const prompt=r.params.prompt.map(x=>x.text||'').join('');
  const input=JSON.parse(prompt.split('Workflow context (JSON):\n')[1].split('\n')[0]);
  const review=!!input.host_checks;assert.equal(review,readonly);
  log({kind:'prompt',provider,sid,readonly,mission_id:input.mission_id,task_id:input.task_id});
  update({sessionUpdate:'tool_call',toolCallId:'read',kind:'read',title:'Read candidate',status:'in_progress'});
  assert.ok(fs.readFileSync('tracked.txt','utf8').length>0);
  update({sessionUpdate:'tool_call_update',toolCallId:'read',status:'completed'});
  let report;
  if(review){
   assert.match(fs.readFileSync('native-created.mjs','utf8'),/twice/);
   assert.match(fs.readFileSync('native-created.test.mjs','utf8'),/node:test/);
   assert.ok(input.host_checks.length>=2);assert.ok(input.host_checks.every(c=>c.exit_code===0&&c.output_sha256));
   report={passed:true,verified_task_ids:[input.task_id],plan_sha256:input.expected_plan_sha256,candidate:input.candidate_before,
    checks:input.host_checks.map(c=>({command:c.command,exit_code:c.exit_code,detail:'source=host; output_sha256='+c.output_sha256})),reasons:[]};
  }else{
   update({sessionUpdate:'tool_call',toolCallId:'write',kind:'edit',title:'Implement candidate',status:'in_progress'});
   fs.writeFileSync('tracked.txt','native ACP fixture implementation\n');
   fs.writeFileSync('native-created.mjs','export const twice = n => n * 2;\n');
   fs.writeFileSync('native-created.test.mjs',"import test from 'node:test';import assert from 'node:assert/strict';import {twice} from './native-created.mjs';test('twice handles signed values',()=>{assert.equal(twice(3),6);assert.equal(twice(-2),-4);});\n");
   update({sessionUpdate:'tool_call_update',toolCallId:'write',status:'completed'});
   update({sessionUpdate:'tool_call',toolCallId:'test',kind:'execute',title:'Run functional test',status:'in_progress'});
   const test=spawnSync(process.execPath,['--test','native-created.test.mjs'],{encoding:'utf8',windowsHide:true});
   log({kind:'functional-test',provider,sid,status:test.status,stdout:test.stdout});assert.equal(test.status,0,test.stderr);
   update({sessionUpdate:'tool_call_update',toolCallId:'test',status:'completed'});
   report={passed:true,summary:'Synthetic ACP native implementation and functional test',evidence:['node --test native-created.test.mjs: exit 0']};
  }
  update({sessionUpdate:'agent_message_chunk',content:{type:'text',text:JSON.stringify(report)}});
  result={stopReason:'end_turn',usage:{inputTokens:2,outputTokens:1}};
 }else throw new Error('Unexpected ACP method '+r.method);
 emit({jsonrpc:'2.0',id:r.id,result});
}
"#).unwrap();
            std::env::set_var("HIMIND_ACP_TRACE", "off");
            std::env::set_var(
                "HIMIND_ACP_STDIO_PROFILES_JSON",
                json!({(provider):{
                    "executable":"node","args":[peer],"version":"synthetic",
                    "permission_policy":"deny","env":{"ACP_FIXTURE_HOME":fixture,
                        "ACP_FIXTURE_PROVIDER":provider,"ACP_FIXTURE_VERSION":version}
                }})
                .to_string(),
            );
            let options = options();
            let spec = task(mission);
            assert_eq!(spec.execution.executor, provider);
            let original_source = std::fs::read(source.join("tracked.txt")).unwrap();
            let implementation =
                dispatch_task_with_executor(store, &options, mission, &spec, None, None).unwrap();
            assert_eq!(
                implementation["run_status"], "succeeded",
                "{implementation}"
            );
            assert_eq!(
                implementation["verification_pending"], true,
                "{implementation}"
            );
            let run_id = implementation["run_id"].as_str().unwrap();
            let candidate = Path::new(&mission.workspace.root);
            assert_eq!(
                std::fs::read_to_string(candidate.join("tracked.txt")).unwrap(),
                "native ACP fixture implementation\n"
            );
            let before_review =
                crate::mission::scoped_candidate_identity(candidate, ["."]).unwrap();
            let pending_mission = store.get(&mission.mission_id).unwrap();
            let pending = pending_mission
                .tasks
                .iter()
                .find(|t| t.spec.id == "fix")
                .unwrap();
            let verified =
                super::run_verification(store, &options, &pending_mission, pending).unwrap();
            assert_eq!(verified["passed"], true, "{verified}");
            assert_eq!(verified["mission"]["status"], "completed", "{verified}");
            let after_review = crate::mission::scoped_candidate_identity(candidate, ["."]).unwrap();
            let before_files = before_review["files"].as_object().unwrap();
            let after_files = after_review["files"].as_object().unwrap();
            for (path, hash) in before_files {
                assert_eq!(
                    after_files.get(path),
                    Some(hash),
                    "readonly review and publication changed business file {path}"
                );
            }
            // Publication happens after the readonly review. Permit only the
            // exact checkpoint and lock derived from its durable preparation.
            let preparation = store
                .scheduled_completion_preparation(&mission.mission_id)
                .unwrap()
                .unwrap();
            let checkpoint_id = preparation["checkpoint"]["checkpoint_id"].as_str().unwrap();
            let checkpoint_path = format!(".himind/checkpoints/{checkpoint_id}.json");
            let mut added = after_files
                .keys()
                .filter(|p| !before_files.contains_key(*p))
                .cloned()
                .collect::<Vec<_>>();
            added.sort();
            assert_eq!(
                added,
                vec![checkpoint_path.clone(), format!("{checkpoint_path}.lock")]
            );
            let checkpoint: serde_json::Value =
                serde_json::from_slice(&std::fs::read(candidate.join(&checkpoint_path)).unwrap())
                    .unwrap();
            assert_eq!(checkpoint, preparation["checkpoint"]);
            assert_eq!(
                std::fs::read(source.join("tracked.txt")).unwrap(),
                original_source
            );
            assert!(!source.join("native-created.mjs").exists());
            let ledger = LocalRunLedger::open_default().unwrap();
            let review_id = verified["run_id"].as_str().unwrap();
            assert_ne!(review_id, run_id);
            let mut sessions = Vec::new();
            for (id, step, review) in [(run_id, "fix", false), (review_id, "VERIFY", true)] {
                let run = ledger.get_run(id).unwrap().unwrap();
                assert_eq!(run.status, LocalRunStatus::Succeeded);
                assert_eq!(run.steps[0].attempt, 1);
                assert_eq!(run.steps[0].runtime_provider, provider);
                let events = ledger.list_events(id).unwrap();
                let completed = events
                    .iter()
                    .filter(|e| e.event_type == RuntimeEventType::ToolCompleted)
                    .collect::<Vec<_>>();
                assert_eq!(completed.len(), 1);
                let output = &completed[0].payload["output"];
                assert_eq!(output["acp"]["provider"], provider);
                assert_eq!(output["acp"]["model"], "fixture-model");
                assert_eq!(
                    output["acp"]["native_permission_mode"],
                    if provider == "acp.claude" {
                        if review {
                            "default"
                        } else {
                            "bypassPermissions"
                        }
                    } else if review {
                        "read_only"
                    } else {
                        "full_access"
                    }
                );
                sessions.push(output["acp"]["session_id"].as_str().unwrap().to_owned());
                let page = crate::mission::executor_events::read(&json!({
                    "mission_id":mission.mission_id,"run_id":id,"limit":100
                }))
                .unwrap();
                assert_eq!(page["executor_identity"], format!("{id}:{step}:1"));
                assert_eq!(page["observation_only"], true);
                assert!(
                    page["page"]["events"].as_array().unwrap().len() >= 5,
                    "{page}"
                );
                assert!(ledger
                    .mission_proposal_readback(id, step, 1)
                    .unwrap()
                    .is_none());
            }
            assert_ne!(sessions[0], sessions[1]);
            let log = || std::fs::read_to_string(fixture.join("acp-calls.jsonl")).unwrap();
            let before_replay = log();
            let rows = before_replay
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(rows.iter().filter(|r| r["kind"] == "prompt").count(), 2);
            assert_eq!(
                rows.iter()
                    .filter(|r| r["kind"] == "functional-test" && r["status"] == 0)
                    .count(),
                1
            );
            assert!(rows
                .iter()
                .any(|r| r["kind"] == "session" && r["readonly"] == true));
            let final_mission = store.get(&mission.mission_id).unwrap();
            let repeat =
                dispatch_task_with_executor(store, &options, &final_mission, &spec, None, None)
                    .unwrap();
            assert_eq!(repeat["dispatched"], false, "{repeat}");
            assert_eq!(log(), before_replay);
            assert_eq!(ledger.list_runs(10).unwrap().len(), 2);
            assert!(store
                .workspace_claim(&mission.workspace.root)
                .unwrap()
                .is_none());
        },
    );
}

#[test]
fn native_claude_dispatch_and_independent_readonly_review_settle_original_attempts() {
    assert_native_acp_mission_success("acp.claude", "0.78.0", false);
}

#[test]
fn native_scheduled_plan_change_dispatches_reviews_and_publishes_the_new_revision() {
    assert_native_acp_mission_success("acp.claude", "0.78.0", true);
}

#[test]
fn native_opencode_dispatch_and_independent_readonly_review_settle_original_attempts() {
    for version in ["2.4.0", "2.4.1"] {
        assert_native_acp_mission_success("acp.opencode", version, false);
    }
}
