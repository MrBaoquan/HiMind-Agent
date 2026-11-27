//! Explicit installed-native protocol check. The fixture owns a real Runner
//! attempt, but is not a Mission grant. A separately gated tiny live fixture
//! may send exactly one read-only diagnostic turn; it never applies files.
use super::*;
use crate::runtime::codex_candidate::proposal_readback::{sender::startup, Observation};
use crate::store::local_runs::{
    mission_proposals::{MissionProposalAdmission, MissionProposalBinding},
    LocalRunLedger,
};
use crate::workflow::{
    WorkflowPackage, WorkflowRunner, WorkflowStep, WorkflowStepAttempt, WorkflowStepExecution,
    WorkflowStepExecutor,
};

struct ProtocolCheck<'a> {
    ledger: &'a LocalRunLedger,
    resources: &'a crate::mission::CheckRuntimeResources,
    result_path: PathBuf,
    archive_empty_fixture: bool,
    send_live_fixture: bool,
}

impl WorkflowStepExecutor for ProtocolCheck<'_> {
    fn uses_private_mission_delivery(&self) -> bool {
        true
    }

    fn execute(
        &self,
        _: &WorkflowPackage,
        _: &WorkflowStep,
        _: &Value,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        panic!("native protocol check requires the live Runner attempt");
    }

    fn execute_attempt(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
        owner: &WorkflowStepAttempt<'_>,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        let mut report = json!({"status":"running","stage":"observe",
            "layer":"real_native_protocol_with_isolated_runner_fixture",
            "history_fixture":if self.send_live_fixture {"one_isolated_live_fixture_turn"} else if self.archive_empty_fixture {"own_archived_empty_thread"} else {"unmaterialized_empty_thread"},
            "sent_turn_recovery_verified":false,
            "turn_start_sent":false,"model_called":false,"production_changed":false});
        let outcome = (|| -> Result<(), Box<dyn Error>> {
            let context = owner.observe_private_mission_attempt(
                self.ledger,
                package,
                step,
                input,
                self.resources,
            )?;
            report["stage"] = json!("prepare_config");
            let host = HostLaunch::prepare_first(&context, &|| Ok(false))?;
            report["native_source"] = host.descriptor.native_source.clone();
            report["config_qualification"] = serde_json::to_value(host.qualification.identity())?;
            report["descriptor_sha256"] = json!(host.descriptor_sha256());
            report["stage"] = json!("start_empty_thread");
            let thread = host.start_first(
                &context,
                Duration::from_secs(if self.send_live_fixture { 120 } else { 20 }),
            )?;
            report["native_thread_id"] = json!(thread.thread_id());
            let live_thread = thread.process.rpc.call_with_timeout(
                "thread/read",
                json!({"threadId":thread.thread_id(),"includeTurns":false}),
                Duration::from_secs(10),
            )?;
            if !crate::runtime::codex_candidate::proposal_readback::sender::has_empty_execution_environments(&live_thread) {
                return Err("CODEX_PROPOSAL_ENVIRONMENTS_UNVERIFIED".into());
            }
            report["live_thread_environments_empty"] = json!(true);
            report["stage"] = json!("startup_notifications");
            let mut started = false;
            let mut methods = Vec::new();
            let startup_deadline = Instant::now() + Duration::from_secs(5);
            for _ in 0..64 {
                let timeout = startup_deadline
                    .checked_duration_since(Instant::now())
                    .ok_or("native protocol startup deadline")?;
                let event = thread.notifications.recv_timeout(timeout)?;
                let method = event["method"].as_str().unwrap_or("missing").to_owned();
                methods.push(method.clone());
                report["startup_methods"] = json!(methods);
                startup(&event, thread.thread_id(), &mut started)
                    .map_err(|error| format!("{error}: {method}"))?;
                if started {
                    break;
                }
            }
            if !started {
                return Err("native protocol startup event limit".into());
            }
            if self.archive_empty_fixture {
                // The native implementation materializes a fresh persistent
                // thread only on its first user message. Archiving this
                // fixture-owned thread is an official no-model way to seed
                // disk history, never an operation of production readback.
                report["stage"] = json!("archive_own_empty_fixture");
                thread.process.rpc.call_with_timeout(
                    "thread/archive",
                    json!({"threadId":thread.thread_id()}),
                    Duration::from_secs(10),
                )?;
                report["fixture_archived"] = json!(true);
            }
            report["stage"] = json!("reserve_without_send");
            let (run_id, step_id, attempt) = context.identity();
            let fixture_input = if self.send_live_fixture {
                "Return exactly the JSON object {\"ok\":true}. Do not call tools or access files."
            } else {
                "never sent"
            };
            let binding = MissionProposalBinding {
                run_id: run_id.into(),
                step_id: step_id.into(),
                attempt,
                mission_id: context.mission_task().0.into(),
                occurrence_id: "schedule:native-host-protocol".into(),
                mission_plan_sha256: digest(b"isolated fixture plan"),
                workflow_plan_digest: host.descriptor.attempt.workflow_plan_digest.clone(),
                workspace_ref: host.descriptor.attempt.workspace.clone(),
                workspace_claim_sha256: digest(b"isolated fixture claim, no Mission grant"),
                relative_file: "fixture.txt".into(),
                base_sha256: digest(b"unchanged native protocol fixture\n"),
                input_sha256: digest(fixture_input.as_bytes()),
                provider: "personal.codex".into(),
                instance_id: host.descriptor.instance_id.clone(),
                native_provider_id: host.descriptor.provider.clone(),
                native_config_sha256: thread.config_sha256().into(),
                model: host.descriptor.model.clone(),
                native_session_id: thread.thread_id().into(),
                native_input_id: if self.send_live_fixture {
                    "native-host-protocol-live-once"
                } else {
                    "native-host-protocol-never-sent"
                }
                .into(),
                scope_sha256: None,
                pinned_scope_sha256: None,
                host_descriptor_sha256: Some(host.descriptor_sha256().into()),
                purpose: None,
                readonly_review_packet_sha256: None,
            };
            let MissionProposalAdmission::First(permit) =
                owner.reserve_private_mission_proposal(&binding)?
            else {
                return Err("protocol fixture unexpectedly already reserved".into());
            };
            if self.send_live_fixture {
                report["stage"] = json!("send_one_fixture_turn");
                report["turn_start_attempted"] = json!(true);
                std::fs::write(&self.result_path, serde_json::to_vec_pretty(&report)?)?;
                let sent = thread.send(permit, fixture_input,
                    &json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"],"additionalProperties":false}),
                    &|| false);
                let accepted = self
                    .ledger
                    .mission_proposal_readback(run_id, step_id, attempt)?
                    .and_then(|receipt| receipt.observation.accepted_turn_id);
                report["turn_start_sent"] = json!(accepted.is_some());
                report["accepted_turn_id"] = json!(accepted);
                report["model_called"] = if sent.is_ok() {
                    json!(true)
                } else if accepted.is_some() {
                    Value::Null
                } else {
                    json!(false)
                };
                std::fs::write(&self.result_path, serde_json::to_vec_pretty(&report)?)?;
                let proposal = sent.map_err(|error| format!("native fixture send: {error:?}"))?;
                if serde_json::from_str::<Value>(&proposal.answer)? != json!({"ok":true}) {
                    return Err("native fixture returned an unexpected object".into());
                }
                report["accepted_turn_id"] = json!(proposal.turn_id);
                report["answer"] = json!(proposal.answer);
                report["fixture_only_no_application"] = json!(true);
                return Ok(());
            }
            drop(permit); // Deliberately no send_once / turn/start.
            drop(thread);
            drop(host);
            report["stage"] = json!("recover_original_descriptor");
            let context = owner.observe_private_mission_attempt(
                self.ledger,
                package,
                step,
                input,
                self.resources,
            )?;
            let receipt = context
                .readback()
                .ok_or("reserved fixture receipt missing")?;
            let original_binding = receipt.binding.clone();
            let original_observation = receipt.observation.clone();
            let host = HostLaunch::recover(&context, &|| Ok(false))?;
            report["recovered_descriptor_sha256"] = json!(host.descriptor_sha256());
            report["stage"] = json!("read_original_empty_thread");
            let readback = host.readback(receipt, Duration::from_secs(20));
            if self.archive_empty_fixture {
                if readback?.observe()? != Observation::NoEvidence {
                    return Err("archived empty fixture unexpectedly contains a turn".into());
                }
                report["observation"] = json!("seeded_empty_history_no_evidence_no_resend");
            } else {
                match readback {
                    Err(error) if error == "CODEX_RPC_REJECTED" => {
                        // Rejection is not NoEvidence or proof of absence.
                        // It leaves the original reservation on hold.
                        report["readback_error"] = json!("CODEX_RPC_REJECTED");
                        report["observation"] = json!("rejected_history_original_reservation_held");
                    }
                    Err(error) => return Err(error.into()),
                    Ok(_) => return Err("unmaterialized fixture unexpectedly readable".into()),
                }
            }
            report["stage"] = json!("verify_original_unsent_reservation");
            let repeated = self
                .ledger
                .mission_proposal_readback(
                    &original_binding.run_id,
                    &original_binding.step_id,
                    original_binding.attempt,
                )?
                .ok_or("original reservation disappeared")?;
            if repeated.binding != original_binding
                || repeated.observation != original_observation
                || repeated.observation.accepted_turn_id.is_some()
                || repeated.observation.terminal_sha256.is_some()
                || context.require_first().is_ok()
                || !matches!(owner.reserve_private_mission_proposal(&original_binding)?, MissionProposalAdmission::Observed(observation) if observation == original_observation)
            {
                return Err("native history read changed the unsent reservation".into());
            }
            report["reservation_unchanged_no_new_send_permit"] = json!(true);
            Ok(())
        })();
        match outcome {
            Ok(()) => report["status"] = json!("passed"),
            Err(error) => {
                report["status"] = json!("failed");
                report["error"] = json!(error.to_string());
            }
        }
        std::fs::write(&self.result_path, serde_json::to_vec_pretty(&report)?)?;
        Err("native protocol fixture stops without applying files".into())
    }
}

#[test]
#[ignore = "Explicit installed HostLaunch with a fixture-owned archived empty thread; no model"]
fn actual_host_launch_archived_empty_fixture_readback_without_inference() {
    check_native_protocol(true, false);
}

#[test]
#[ignore = "Explicit installed HostLaunch preserves unmaterialized empty history on hold; no model"]
fn actual_host_launch_preserves_unsent_hold_without_inference() {
    check_native_protocol(false, false);
}

#[test]
#[ignore = "Explicit credentialed native live protocol diagnostic; one isolated read-only fixture turn"]
fn actual_host_launch_one_live_fixture_turn() {
    assert_eq!(
        std::env::var("HIMIND_HOST_PROTOCOL_LIVE_TEST").as_deref(),
        Ok("1")
    );
    check_native_protocol(false, true);
}

fn check_native_protocol(archive_empty_fixture: bool, send_live_fixture: bool) {
    assert_eq!(
        std::env::var("HIMIND_HOST_PROTOCOL_NATIVE_TEST").as_deref(),
        Ok("1")
    );
    let root = PathBuf::from(
        std::env::var_os("HIMIND_HOST_PROTOCOL_TEST_ROOT").expect("explicit fresh fixture root"),
    );
    assert!(root.is_absolute());
    std::fs::create_dir(&root).unwrap();
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(
        workspace.join("fixture.txt"),
        b"unchanged native protocol fixture\n",
    )
    .unwrap();
    let resources = crate::mission::CheckRuntimeResources::prepare_at(
        &workspace,
        "native-protocol",
        "STEP-1",
        &root.join("runtime"),
    )
    .unwrap();
    let ledger = LocalRunLedger::new(root.join("runs.sqlite3"));
    let package: WorkflowPackage = serde_json::from_value(json!({
        "schema_version":crate::workflow::WORKFLOW_PACKAGE_SCHEMA_VERSION,
        "id":"com.himind.mission.native-protocol","version":"1.0.0",
        "name":"Native Host protocol fixture","min_agent_version":"0.3.93",
        "execution_policy":"strict","supported_runtimes":["personal.codex"],
        "steps":[{"id":"STEP-1","title":"Protocol only","kind":"runtime",
            "execution_mode":"sync","runtime":{"provider":"personal.codex",
                "model":"cli:codex:gpt-6.1-sol","prompt":"never sent","tool_policy":"none"}}],
        "ui":{"mode":"standard"}
    }))
    .unwrap();
    let input =
        json!({"mission_id":"native-protocol","task_id":"STEP-1","workspace_root":workspace});
    let runner = WorkflowRunner::with_ledger(ledger.clone());
    let run = runner
        .start("fixture", &package, "native protocol only", &input)
        .unwrap();
    let result_path = root.join("native-result.json");
    let run_id = run.run_id.clone();
    let _outcome = runner
        .run_ready(
            &package,
            run,
            &input,
            &ProtocolCheck {
                ledger: &ledger,
                resources: &resources,
                result_path: result_path.clone(),
                archive_empty_fixture,
                send_live_fixture,
            },
        )
        .unwrap();
    let mut report: Value = serde_json::from_slice(&std::fs::read(&result_path).unwrap()).unwrap();
    assert_eq!(report["status"], "passed");
    // Reopen the host ledger and repeat the waiting run. The original attempt
    // must not invoke an executor or allocate another native session.
    struct NeverDispatch;
    impl WorkflowStepExecutor for NeverDispatch {
        fn uses_private_mission_delivery(&self) -> bool {
            true
        }
        fn execute(
            &self,
            _: &WorkflowPackage,
            _: &WorkflowStep,
            _: &Value,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            panic!("an uncertain original attempt must not dispatch again")
        }
    }
    let reopened = LocalRunLedger::new(ledger.path().to_owned());
    let held = reopened.get_run(&run_id).unwrap().unwrap();
    assert!(held.awaits_delivery_reconciliation());
    assert_eq!(held.steps[0].attempt, 1);
    WorkflowRunner::with_ledger(reopened.clone())
        .run_ready(&package, held, &input, &NeverDispatch)
        .unwrap();
    let held = reopened.get_run(&run_id).unwrap().unwrap();
    assert!(held.awaits_delivery_reconciliation());
    assert_eq!(held.steps[0].attempt, 1);
    report["host_ledger_reopened_no_redispatch"] = json!(true);
    std::fs::write(&result_path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    println!("native_protocol_result={}", report);
    assert_eq!(
        std::fs::read(workspace.join("fixture.txt")).unwrap(),
        b"unchanged native protocol fixture\n"
    );
}
