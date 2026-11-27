use super::*;
use crate::agent_core_contracts::{InteractionEnvelope, InteractionPrincipal};
use crate::runtime::codex_candidate::{test_native_terminal, test_native_terminal_scope};
use serde_json::json;
use std::{fs, path::PathBuf};

struct Fixture {
    root: PathBuf,
    ledger: LocalRunLedger,
    binding: MissionProposalBinding,
    input: String,
    original_owner: String,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "native-terminal-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let candidate = root.join("candidate");
        let source = root.join("source");
        fs::create_dir_all(candidate.join(".git/objects")).unwrap();
        fs::create_dir_all(&source).unwrap();
        fs::write(candidate.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(candidate.join("a.rs"), "old source\r\n").unwrap();
        fs::write(source.join("a.rs"), "old source\r\n").unwrap();
        let (input, scope, pinned) = test_native_terminal_scope(&candidate, &source);
        let mut binding = super::super::tests::binding();
        binding.workspace_ref = candidate.to_string_lossy().into_owned();
        binding.provider = "personal.codex".into();
        binding.native_provider_id = "codex".into();
        binding.relative_file.clear();
        binding.base_sha256.clear();
        binding.input_sha256 = sha256(input.as_bytes());
        binding.scope_sha256 = Some(scope);
        binding.pinned_scope_sha256 = Some(pinned);
        binding.host_descriptor_sha256 = Some(sha256(b"attested fixture descriptor"));
        let ledger = LocalRunLedger::new(root.join("runs.sqlite3"));
        ledger
            .record_interaction(&InteractionEnvelope {
                schema_version: "interaction_envelope.v1".into(),
                interaction_id: "fixture-interaction".into(),
                idempotency_key: binding.run_id.clone(),
                correlation_id: binding.run_id.clone(),
                source: InteractionSource::Workflow,
                transport: InteractionTransport::Local,
                principal: InteractionPrincipal {
                    local_principal_id: "fixture".into(),
                    delegated_user_id: String::new(),
                    ai_client_id: String::new(),
                },
                agent_id: "fixture".into(),
                device_id: String::new(),
                workspace_ref: binding.workspace_ref.clone(),
                business_context: json!({}),
                reply_target: json!({}),
                attachments: vec![],
                policy_context: json!({}),
                runtime_hint: binding.provider.clone(),
                created_at: "1700000000".into(),
            })
            .unwrap();
        ledger
            .save_run(&super::super::tests::run(&binding))
            .unwrap();
        let original_owner = super::super::super::new_run_lease_owner();
        assert!(ledger
            .acquire_run_lease(&binding.run_id, &original_owner, 300)
            .unwrap());
        let MissionProposalAdmission::First(permit) = ledger
            .reserve_mission_proposal(&binding, &original_owner)
            .unwrap()
        else {
            panic!("first sender")
        };
        let sent = permit.send_once(input.as_bytes(), |_| Ok(())).unwrap().0;
        sent.record_accepted_turn("turn-1").unwrap();
        sent.record_live_usage(
            "session-1",
            "turn-1",
            MissionProposalTokenTotals {
                input_tokens: 9,
                output_tokens: 4,
                cached_input_tokens: 0,
                reasoning_output_tokens: 0,
                total_tokens: 13,
            },
        )
        .unwrap();
        drop(sent);
        Self {
            root,
            ledger,
            binding,
            input,
            original_owner,
        }
    }

    fn run(&self) -> LocalRun {
        self.ledger.get_run(&self.binding.run_id).unwrap().unwrap()
    }
    fn receipt(&self) -> MissionProposalReadback {
        self.ledger
            .mission_proposal_readback(
                &self.binding.run_id,
                &self.binding.step_id,
                self.binding.attempt,
            )
            .unwrap()
            .unwrap()
    }
    fn proof(&self, state: &str) -> VerifiedNativeTerminal {
        test_native_terminal(
            &self.receipt(),
            &self.input,
            state,
            &self.root.join("candidate"),
            &self.root.join("source"),
            self.run().execution_plan.unwrap(),
        )
        .unwrap()
        .unwrap()
    }
    fn release(&self) {
        assert!(self
            .ledger
            .release_run_lease(&self.binding.run_id, &self.original_owner)
            .unwrap());
    }
    fn count(&self) -> usize {
        self.ledger.list_events(&self.binding.run_id).unwrap().len()
    }
    fn set_run(&self, mutate: impl FnOnce(&mut LocalRun)) {
        let mut run = self.run();
        mutate(&mut run);
        self.ledger
            .connection()
            .unwrap()
            .execute(
                "UPDATE local_runs SET status=?2,payload_json=?3 WHERE run_id=?1",
                params![
                    run.run_id,
                    serde_json::to_value(&run.status).unwrap().as_str().unwrap(),
                    serde_json::to_string(&run).unwrap()
                ],
            )
            .unwrap();
    }
    fn assert_untouched(&self) {
        for folder in ["candidate", "source"] {
            assert_eq!(
                fs::read(self.root.join(folder).join("a.rs")).unwrap(),
                b"old source\r\n"
            );
        }
        assert_eq!(
            fs::read_dir(self.root.join("candidate/.git"))
                .unwrap()
                .count(),
            2,
            "no stage/journal/backup"
        );
    }
    fn progress(&self, phase: &str) {
        let sequence = self
            .ledger
            .next_runtime_sequence(&self.binding.run_id)
            .unwrap();
        self.ledger.append_event(&RuntimeEvent {
            schema_version:RUNTIME_EVENT_SCHEMA_VERSION.into(),event_id:format!("injected-{phase}"),run_id:self.binding.run_id.clone(),
            step_id:self.binding.step_id.clone(),capability_id:self.binding.step_id.clone(),sequence,occurred_at:unix_now_string(),
            provider:self.binding.provider.clone(),event_type:RuntimeEventType::Progress,
            payload:json!({"runtime_attempt":self.binding.attempt,"delivery_mode":"mission_sparse_apply_v1","phase":phase}),
        }).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // The exact private test tree is known; no production/data-home walk.
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn exact_failed_and_interrupted_are_one_failed_fact_with_original_reservation_and_unknown_usage() {
    for state in ["failed", "interrupted"] {
        let fixture = Fixture::new();
        let original = fixture.receipt().observation;
        let partial = read_usage(&fixture.ledger.connection().unwrap(), &fixture.binding)
            .unwrap()
            .unwrap()
            .totals;
        let mut terminal = fixture.proof(state);
        fixture.release();
        let failed = fixture
            .ledger
            .finalize_native_terminal(&mut terminal, |_| Ok(()))
            .unwrap();
        assert_eq!(failed.status, LocalRunStatus::Failed);
        assert_eq!(failed.steps[0].attempt, 1);
        assert!(failed.usage.is_none());
        assert_eq!(fixture.receipt().observation, original);
        assert!(fixture.receipt().usage.is_none());
        assert!(fixture.receipt().frozen_sparse.is_none());
        let usage = read_usage(&fixture.ledger.connection().unwrap(), &fixture.binding)
            .unwrap()
            .unwrap();
        assert_eq!(usage.totals, partial);
        assert!(usage.proposal_sha256.is_none());
        assert_eq!(fixture.count(), 2);
        let saved = serde_json::to_string(&failed).unwrap();
        let reopened = LocalRunLedger::new(fixture.ledger.path());
        for _ in 0..2 {
            let again = reopened
                .finalize_native_terminal(&mut terminal, |_| {
                    Err("no fresh authority needed for read-only exact replay".into())
                })
                .unwrap();
            assert_eq!(serde_json::to_string(&again).unwrap(), saved);
            assert_eq!(fixture.count(), 2);
        }
        let events = fixture.ledger.list_events(&fixture.binding.run_id).unwrap();
        assert_eq!(events[1].payload["file_application"], "not_started");
        assert_eq!(events[1].payload["usage_status"], "unknown");
        assert_eq!(events[1].payload["native_state"], state);
        assert!(matches!(
            fixture
                .ledger
                .reserve_mission_proposal(&fixture.binding, "observer")
                .unwrap(),
            MissionProposalAdmission::Observed(_)
        ));
        fixture.assert_untouched();
    }
}

#[test]
fn delivery_uncertain_hold_is_preserved_before_the_exact_terminal() {
    let fixture = Fixture::new();
    let mut run = fixture.run();
    assert!(fixture
        .ledger
        .hold_uncertain_mission_delivery(&mut run)
        .unwrap());
    let mut proof = fixture.proof("interrupted");
    let hold = fixture.ledger.list_events(&fixture.binding.run_id).unwrap()[1].clone();
    fixture.release();
    let failed = fixture
        .ledger
        .finalize_native_terminal(&mut proof, |_| Ok(()))
        .unwrap();
    assert!(!failed.awaits_delivery_reconciliation());
    assert_eq!(fixture.count(), 3);
    assert_eq!(
        fixture.ledger.list_events(&fixture.binding.run_id).unwrap()[1],
        hold
    );
    fixture
        .ledger
        .finalize_native_terminal(&mut proof, |_| Ok(()))
        .unwrap();
    assert_eq!(fixture.count(), 3);
    fixture.assert_untouched();
}

#[test]
fn live_owner_and_changed_expired_or_original_finalizer_lease_cannot_finalize() {
    let fixture = Fixture::new();
    let mut proof = fixture.proof("failed");
    assert!(fixture
        .ledger
        .finalize_native_terminal(&mut proof, |_| Ok(()))
        .is_err());
    assert_eq!(fixture.count(), 1);
    for change in ["replaced", "expired", "original"] {
        fixture.release();
        let owner = super::super::super::new_run_lease_owner();
        assert!(fixture
            .ledger
            .acquire_run_lease(&fixture.binding.run_id, &owner, 300)
            .unwrap());
        match change {
            "replaced" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute("UPDATE local_run_leases SET owner='different-owner'", [])
                    .unwrap();
            }
            "expired" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute("UPDATE local_run_leases SET expires_at=0", [])
                    .unwrap();
            }
            _ => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE local_run_leases SET owner=?1",
                        [&fixture.original_owner],
                    )
                    .unwrap();
            }
        }
        let attempted = if change == "original" {
            &fixture.original_owner
        } else {
            &owner
        };
        assert!(
            fixture
                .ledger
                .commit_native_terminal(&mut proof, attempted, |_| Ok(()))
                .is_err(),
            "{change}"
        );
        fixture
            .ledger
            .connection()
            .unwrap()
            .execute("DELETE FROM local_run_leases", [])
            .unwrap();
        assert!(fixture
            .ledger
            .acquire_run_lease(&fixture.binding.run_id, &fixture.original_owner, 300)
            .unwrap());
        assert_eq!(fixture.count(), 1);
        assert_eq!(fixture.run().status, LocalRunStatus::Running);
    }
    fixture.assert_untouched();
}

#[test]
fn changed_attempt_full_plan_workspace_pause_cancel_or_mission_authority_is_rejected_atomically() {
    for change in [
        "attempt",
        "plan",
        "workspace",
        "paused",
        "canceled",
        "mission",
    ] {
        let fixture = Fixture::new();
        let mut proof = fixture.proof("failed");
        fixture.release();
        fixture.set_run(|run| match change {
            "attempt" => run.steps[0].attempt += 1,
            "plan" => run
                .execution_plan
                .as_mut()
                .unwrap()
                .assumptions
                .push("changed".into()),
            "workspace" => run.workspace_ref.push_str("-other"),
            "paused" => {
                run.status = LocalRunStatus::Waiting;
                run.pause_kind = RunPauseKind::External;
            }
            "canceled" => run.status = LocalRunStatus::Canceled,
            _ => {}
        });
        assert!(
            fixture
                .ledger
                .finalize_native_terminal(&mut proof, |_| if change == "mission" {
                    Err("Mission claim changed".into())
                } else {
                    Ok(())
                })
                .is_err(),
            "{change}"
        );
        assert_eq!(fixture.count(), 1, "{change}");
        assert!(fixture.receipt().observation.terminal_sha256.is_none());
        fixture.assert_untouched();
    }
}

#[test]
fn sealed_frozen_batch_or_any_application_record_blocks_failure_even_after_proof_creation() {
    for change in [
        "sealed",
        "frozen",
        "batch",
        "intent",
        "completed",
        "journal",
    ] {
        let fixture = Fixture::new();
        let mut proof = fixture.proof("failed");
        match change {
            "sealed" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE private_mission_proposal_usage_v1 SET proposal_sha256=?1",
                        [sha256(b"answer")],
                    )
                    .unwrap();
            }
            "frozen" => {
                fixture.ledger.connection().unwrap().execute("UPDATE private_mission_proposals_v1 SET terminal_sha256=?1,target_sha256=?1,replacement=x'',frozen_at=1",[sha256(b"frozen")]).unwrap();
            }
            "batch" => {
                fixture.ledger.connection().unwrap().execute("INSERT INTO private_mission_sparse_batches_v1(run_id,step_id,attempt,native_turn_id,body_json,body_sha256,frozen_at) VALUES(?1,?2,?3,'turn-1','{}',?4,1)",params![fixture.binding.run_id,fixture.binding.step_id,fixture.binding.attempt,sha256(b"{}")]).unwrap();
            }
            _ => fixture.progress(change),
        }
        let before = fixture.count();
        fixture.release();
        assert!(
            fixture
                .ledger
                .finalize_native_terminal(&mut proof, |_| Ok(()))
                .is_err(),
            "{change}"
        );
        assert_eq!(fixture.count(), before, "{change}");
        assert_eq!(fixture.run().status, LocalRunStatus::Running);
        fixture.assert_untouched();
    }
}

#[test]
fn failed_without_exact_unique_event_or_with_changed_evidence_is_not_an_idempotent_success() {
    for change in ["missing", "state", "duplicate", "reservation"] {
        let fixture = Fixture::new();
        let mut proof = fixture.proof("failed");
        fixture.release();
        fixture
            .ledger
            .finalize_native_terminal(&mut proof, |_| Ok(()))
            .unwrap();
        let db = fixture.ledger.connection().unwrap();
        match change {
            "missing" => {
                db.execute(
                    "DELETE FROM runtime_events WHERE event_id=?1",
                    [event_id(&fixture.binding)],
                )
                .unwrap();
            }
            "state" => {
                db.execute("UPDATE runtime_events SET payload_json=json_set(payload_json,'$.payload.native_state','interrupted') WHERE event_id=?1",[event_id(&fixture.binding)]).unwrap();
            }
            "duplicate" => {
                drop(db);
                fixture.progress("intent");
            }
            _ => {
                db.execute(
                    "UPDATE private_mission_proposals_v1 SET accepted_turn_id='other-turn'",
                    [],
                )
                .unwrap();
            }
        }
        assert!(
            fixture
                .ledger
                .finalize_native_terminal(&mut proof, |_| Ok(()))
                .is_err(),
            "{change}"
        );
        fixture.assert_untouched();
    }
}

#[test]
fn failed_original_run_cannot_be_requeued_by_generic_retry_feedback_save_or_next_attempt_send() {
    let _lock = crate::store::paths::test_env_lock();
    struct Home(Option<std::ffi::OsString>);
    impl Drop for Home {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                None => std::env::remove_var("HIMIND_AGENT_HOME"),
            }
        }
    }
    let _home = Home(std::env::var_os("HIMIND_AGENT_HOME"));
    let fixture = Fixture::new();
    std::env::set_var("HIMIND_AGENT_HOME", fixture.root.join("isolated-home"));
    let mut proof = fixture.proof("failed");
    fixture.release();
    let failed = fixture
        .ledger
        .finalize_native_terminal(&mut proof, |_| Ok(()))
        .unwrap();
    let runner = crate::workflow::WorkflowRunner::with_ledger(fixture.ledger.clone());
    assert!(runner
        .retry_step(failed.clone(), &fixture.binding.step_id)
        .is_err());
    let package=serde_json::from_value(json!({"schema_version":"workflow_package.v1","id":"com.himind.fixture","version":"1.0.0","name":"fixture","min_agent_version":"0.3.93","steps":[],"ui":{"mode":"none"}})).unwrap();
    assert!(runner
        .record_loop_feedback(&package, failed.clone(), "retry it")
        .is_err());
    let mut queued = failed.clone();
    queued.status = LocalRunStatus::Queued;
    queued.steps[0].attempt += 1;
    queued.steps[0].status = LocalStepStatus::Pending;
    assert!(fixture.ledger.save_run(&queued).is_err());
    let mut changed_failed = failed.clone();
    changed_failed.steps[0].attempt += 1;
    assert_eq!(
        fixture
            .ledger
            .save_run(&changed_failed)
            .unwrap_err()
            .to_string(),
        "MISSION_NATIVE_TERMINAL_IMMUTABLE"
    );
    assert!(!fixture.ledger.save_run(&failed).unwrap());
    let mut next = fixture.binding.clone();
    next.attempt += 1;
    assert!(fixture
        .ledger
        .reserve_mission_proposal(&next, "replacement")
        .is_err());
    assert_eq!(fixture.run(), failed);
    assert_eq!(fixture.count(), 2);
    fixture.assert_untouched();

    // Corrupt duplicate markers must never turn this narrow protection off.
    // A general writer still cannot alter the committed Failed snapshot.
    let mut duplicate = fixture.ledger.list_events(&fixture.binding.run_id).unwrap()[1].clone();
    duplicate.event_id.push_str("-duplicate");
    duplicate.sequence = fixture
        .ledger
        .next_runtime_sequence(&fixture.binding.run_id)
        .unwrap();
    assert!(fixture.ledger.append_event(&duplicate).unwrap());
    assert_eq!(fixture.count(), 3);
    assert_eq!(
        fixture
            .ledger
            .save_run(&changed_failed)
            .unwrap_err()
            .to_string(),
        "MISSION_NATIVE_TERMINAL_IMMUTABLE"
    );
    assert!(!fixture.ledger.save_run(&failed).unwrap());
    assert_eq!(fixture.run(), failed);
}

#[test]
fn strict_proof_rejects_nonterminal_bad_input_missing_ack_and_success_usage_without_writes() {
    let fixture = Fixture::new();
    for state in ["inProgress", "unknown", "completed"] {
        let result = test_native_terminal(
            &fixture.receipt(),
            &fixture.input,
            state,
            &fixture.root.join("candidate"),
            &fixture.root.join("source"),
            fixture.run().execution_plan.unwrap(),
        );
        assert!(!matches!(result, Ok(Some(_))), "{state}");
    }
    for change in ["input", "ack", "usage"] {
        let mut receipt = fixture.receipt();
        let input = if change == "input" {
            "not the bound user bytes"
        } else {
            &fixture.input
        };
        if change == "ack" {
            receipt.observation.accepted_turn_id = None;
        }
        if change == "usage" {
            receipt.usage = Some(SealedMissionProposalUsage {
                native_turn_id: "turn-1".into(),
                proposal_sha256: sha256(b"answer"),
                totals: MissionProposalTokenTotals {
                    input_tokens: 9,
                    output_tokens: 4,
                    cached_input_tokens: 0,
                    reasoning_output_tokens: 0,
                    total_tokens: 13,
                },
            });
        }
        assert!(
            test_native_terminal(
                &receipt,
                input,
                "failed",
                &fixture.root.join("candidate"),
                &fixture.root.join("source"),
                fixture.run().execution_plan.unwrap()
            )
            .is_err(),
            "{change}"
        );
    }
    assert_eq!(fixture.count(), 1);
    fixture.assert_untouched();
}

#[test]
fn proof_requires_original_file_bytes_and_retains_only_read_pins_until_commit() {
    let fixture = Fixture::new();
    let candidate = fixture.root.join("candidate/a.rs");
    fs::write(&candidate, b"changed source\r\n").unwrap();
    assert!(test_native_terminal(
        &fixture.receipt(),
        &fixture.input,
        "failed",
        &fixture.root.join("candidate"),
        &fixture.root.join("source"),
        fixture.run().execution_plan.unwrap()
    )
    .is_err());
    fs::write(&candidate, b"old source\r\n").unwrap();
    let mut proof = fixture.proof("failed");
    assert!(
        fs::OpenOptions::new().write(true).open(&candidate).is_err(),
        "read pins deny concurrent byte mutation"
    );
    proof.verify_unchanged().unwrap();
    assert_eq!(fixture.count(), 1);
    fixture.assert_untouched();
}
