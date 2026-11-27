//! Real LocalRun/SQLite transactions and real Windows read-only file pins.
//! test_readonly_review_report is explicitly a fixture, never native evidence.
use super::*;
use crate::agent_core_contracts::{InteractionEnvelope, InteractionPrincipal};
use crate::runtime::codex_candidate::{test_readonly_review_report, ReadonlyReviewReport};
use crate::store::local_runs::mission_proposals::readonly_review::tests as review;
use serde_json::{json, Value};
use std::{cell::Cell, fs, path::PathBuf};

struct Trial {
    files: PathBuf,
    receipt: review::Fixture,
    raw: String,
}

impl Trial {
    fn prepare() -> (Self, ReadonlyReviewReport) {
        let files = std::env::temp_dir().join(format!(
            "readonly-completion-{}-{:032x}",
            std::process::id(),
            rand::random::<u128>()
        ));
        fs::create_dir(&files).unwrap();
        let candidate = files.join("candidate");
        let source = files.join("source");
        fs::create_dir(&candidate).unwrap();
        fs::create_dir(&source).unwrap();
        fs::create_dir(candidate.join(".git")).unwrap();
        fs::create_dir(candidate.join(".git/objects")).unwrap();
        fs::write(candidate.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(candidate.join("a.rs"), b"new\n").unwrap();
        fs::write(source.join("a.rs"), b"old\n").unwrap();
        let mut receipt = review::Fixture::new();
        receipt.binding.workspace_ref = candidate.to_string_lossy().into_owned();
        let mut run = receipt
            .ledger
            .get_run(&receipt.binding.run_id)
            .unwrap()
            .unwrap();
        run.workspace_ref = receipt.binding.workspace_ref.clone();
        receipt
            .ledger
            .connection()
            .unwrap()
            .execute(
                "UPDATE local_runs SET payload_json=?2 WHERE run_id=?1",
                params![run.run_id, serde_json::to_string(&run).unwrap()],
            )
            .unwrap();
        receipt
            .ledger
            .record_interaction(&InteractionEnvelope {
                schema_version: "interaction_envelope.v1".into(),
                interaction_id: "fixture-interaction".into(),
                idempotency_key: receipt.binding.run_id.clone(),
                correlation_id: receipt.binding.run_id.clone(),
                source: InteractionSource::Workflow,
                transport: InteractionTransport::Local,
                principal: InteractionPrincipal {
                    local_principal_id: "fixture".into(),
                    delegated_user_id: String::new(),
                    ai_client_id: String::new(),
                },
                agent_id: "fixture".into(),
                device_id: String::new(),
                workspace_ref: receipt.binding.workspace_ref.clone(),
                business_context: json!({}),
                reply_target: json!({}),
                attachments: vec![],
                policy_context: json!({}),
                runtime_hint: receipt.binding.provider.clone(),
                created_at: "1700000000".into(),
            })
            .unwrap();
        let raw=json!({
            "passed":false,"verified_task_ids":[],"plan_sha256":receipt.binding.mission_plan_sha256,
            "candidate":{"candidate_id":"fixture-candidate","commit_sha":"1".repeat(40),"tree_digest":sha256(b"tree"),"status_digest":sha256(b"status")},
            "checks":[{"command":"host.diff-check.v1","exit_code":0,"detail":"host passed; reviewer still reports a problem"}],
            "reasons":["negative native-shaped fixture verdict must remain negative"],
        }).to_string();
        let trial = Self {
            files,
            receipt,
            raw,
        };
        let report = trial.report(trial.raw.clone());
        let MissionProposalAdmission::First(sender) = trial
            .receipt
            .ledger
            .reserve_mission_proposal(&trial.receipt.binding, &trial.receipt.owner)
            .unwrap()
        else {
            panic!("unique original send permit required");
        };
        let sent = sender.send_once(review::INPUT, |_| Ok(())).unwrap().0;
        sent.record_accepted_turn("turn-1").unwrap();
        sent.record_live_usage(
            &trial.receipt.binding.native_session_id,
            "turn-1",
            review::totals(),
        )
        .unwrap();
        sent.seal_live_usage(
            &trial.receipt.binding.native_session_id,
            "turn-1",
            &sha256(trial.raw.as_bytes()),
        )
        .unwrap();
        sent.persist_readonly_review(&report).unwrap();
        (trial, report)
    }

    fn report(&self, raw: String) -> ReadonlyReviewReport {
        let implementation:FrozenBatch=serde_json::from_value(json!({
            "schema":"himind.mission.sparse_edits.v1","scope_sha256":sha256(b"implementation scope"),"answer_sha256":sha256(b"original implementation answer"),
            "files":[{"path":"a.rs","base_bytes":4,"base_sha256":sha256(b"old\n"),"target_bytes":4,"target_sha256":sha256(b"new\n"),"edits":[{"start_byte":0,"end_byte":3,"replacement":"new"}]}],
        })).unwrap();
        test_readonly_review_report(
            &self.files.join("candidate"),
            &self.files.join("source"),
            self.receipt.binding.clone(),
            raw,
            implementation,
        )
        .unwrap()
    }

    fn run(&self) -> LocalRun {
        self.receipt
            .ledger
            .get_run(&self.receipt.binding.run_id)
            .unwrap()
            .unwrap()
    }
    fn completed_count(&self) -> i64 {
        self.receipt.ledger.connection().unwrap().query_row("SELECT COUNT(*) FROM runtime_events WHERE run_id=?1 AND event_type='tool_completed'",[&self.receipt.binding.run_id],|row|row.get(0)).unwrap()
    }
    fn output(&self) -> Value {
        let raw:String=self.receipt.ledger.connection().unwrap().query_row("SELECT payload_json FROM runtime_events WHERE run_id=?1 AND event_type='tool_completed'",[&self.receipt.binding.run_id],|row|row.get(0)).unwrap();
        serde_json::from_str::<RuntimeEvent>(&raw).unwrap().payload["output"].clone()
    }
    fn set_run(&self, mutate: impl FnOnce(&mut LocalRun)) {
        let mut run = self.run();
        mutate(&mut run);
        self.receipt
            .ledger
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
}

impl Drop for Trial {
    fn drop(&mut self) {
        // Only known files of this fixture; no recursive traversal/deletion.
        for path in ["candidate/a.rs", "candidate/.git/HEAD", "source/a.rs"] {
            let _ = fs::remove_file(self.files.join(path));
        }
        for path in [
            "candidate/.git/objects",
            "candidate/.git",
            "candidate",
            "source",
        ] {
            let _ = fs::remove_dir(self.files.join(path));
        }
        let _ = fs::remove_dir(&self.files);
    }
}

#[test]
fn readonly_completion_preserves_negative_raw_report_and_real_usage() {
    let (trial, mut report) = Trial::prepare();
    let completed = trial
        .receipt
        .ledger
        .commit_readonly_review(&mut report, &trial.receipt.owner, |binding| {
            assert!(binding == &trial.receipt.binding);
            Ok(())
        })
        .unwrap();
    assert_eq!(completed.status, LocalRunStatus::Succeeded);
    assert_eq!(completed.steps[0].status, LocalStepStatus::Succeeded);
    assert_eq!(completed.steps[0].attempt, trial.receipt.binding.attempt);
    assert_eq!(
        completed
            .usage
            .as_ref()
            .map(|u| (u.input_tokens, u.output_tokens)),
        Some((9, 4))
    );
    let output = trial.output();
    assert_eq!(output["passed"], false);
    assert_eq!(output["verified_task_ids"], json!([]));
    assert_eq!(output["codex"]["native_turn_id"], "turn-1");
    assert_eq!(
        output["codex"]["report_sha256"],
        sha256(trial.raw.as_bytes())
    );
    let persisted = trial
        .receipt
        .ledger
        .readonly_review_readback(&trial.receipt.binding)
        .unwrap()
        .unwrap();
    assert_eq!(persisted.raw_answer(), trial.raw);
    assert!(persisted.observation().terminal_sha256.is_none());
    assert_eq!(
        fs::read(trial.files.join("candidate/a.rs")).unwrap(),
        b"new\n"
    );
    assert_eq!(fs::read(trial.files.join("source/a.rs")).unwrap(), b"old\n");
}

#[test]
fn readonly_completion_same_attempt_is_committed_once_and_replay_is_read_only() {
    let (trial, mut report) = Trial::prepare();
    let first = trial
        .receipt
        .ledger
        .commit_readonly_review(&mut report, &trial.receipt.owner, |_| Ok(()))
        .unwrap();
    let events_before = trial
        .receipt
        .ledger
        .list_events(&trial.receipt.binding.run_id)
        .unwrap();
    let second = trial
        .receipt
        .ledger
        .commit_readonly_review(&mut report, &trial.receipt.owner, |_| Ok(()))
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(trial.completed_count(), 1);
    assert_eq!(
        trial
            .receipt
            .ledger
            .list_events(&trial.receipt.binding.run_id)
            .unwrap(),
        events_before
    );
}

#[test]
fn readonly_completion_requires_matching_current_owner_and_live_lease() {
    for missing in [true, false] {
        let (trial, mut report) = Trial::prepare();
        let before = trial.run();
        let called = Cell::new(false);
        let owner = if missing {
            trial
                .receipt
                .ledger
                .release_run_lease(&trial.receipt.binding.run_id, &trial.receipt.owner)
                .unwrap();
            trial.receipt.owner.clone()
        } else {
            "workflow-pid-0-wrong-owner".into()
        };
        assert!(trial
            .receipt
            .ledger
            .commit_readonly_review(&mut report, &owner, |_| {
                called.set(true);
                Ok(())
            })
            .is_err());
        assert!(!called.get());
        assert_eq!(trial.run(), before);
        assert_eq!(trial.completed_count(), 0);
    }
}

#[test]
fn readonly_completion_rejects_stop_user_pause_and_approval_pause() {
    for pause in ["stop", "user", "approval"] {
        let (trial, mut report) = Trial::prepare();
        trial.set_run(|run| match pause {
            "stop" => {
                run.status = LocalRunStatus::Canceled;
                run.steps[0].status = LocalStepStatus::Canceled;
                run.current_step_id.clear();
                run.error = "user stopped original turn".into();
            }
            _ => {
                run.status = LocalRunStatus::Waiting;
                run.pause_kind = if pause == "user" {
                    RunPauseKind::User
                } else {
                    RunPauseKind::Approval
                };
                run.steps[0].status = LocalStepStatus::Waiting;
            }
        });
        let before = trial.run();
        assert!(
            trial
                .receipt
                .ledger
                .commit_readonly_review(&mut report, &trial.receipt.owner, |_| panic!(
                    "stop/pause must reject before independent callback"
                ))
                .is_err(),
            "{pause}"
        );
        assert_eq!(trial.run(), before);
        assert_eq!(trial.completed_count(), 0);
    }
}

#[test]
fn readonly_completion_rejects_conflicting_native_report_without_changing_state() {
    let (trial, report) = Trial::prepare();
    drop(report);
    let before = trial.run();
    let mut changed: Value = serde_json::from_str(&trial.raw).unwrap();
    changed["passed"] = true.into();
    changed["verified_task_ids"] = json!(["implementation-task"]);
    let mut conflicting = trial.report(changed.to_string());
    assert!(trial
        .receipt
        .ledger
        .commit_readonly_review(&mut conflicting, &trial.receipt.owner, |_| panic!(
            "conflict must reject before Mission callback"
        ))
        .is_err());
    assert_eq!(trial.run(), before);
    assert_eq!(trial.completed_count(), 0);
    assert_eq!(
        trial
            .receipt
            .ledger
            .readonly_review_readback(&trial.receipt.binding)
            .unwrap()
            .unwrap()
            .raw_answer(),
        trial.raw
    );
}

#[test]
fn readonly_completion_claim_refusal_rolls_back_then_retries_the_original_report() {
    let (trial, mut report) = Trial::prepare();
    let before = trial.run();
    assert!(trial
        .receipt
        .ledger
        .commit_readonly_review(&mut report, &trial.receipt.owner, |_| Err(
            "current workspace claim revoked".into()
        ))
        .is_err());
    assert_eq!(trial.run(), before);
    assert_eq!(trial.completed_count(), 0);
    trial
        .receipt
        .ledger
        .commit_readonly_review(&mut report, &trial.receipt.owner, |_| Ok(()))
        .unwrap();
    assert_eq!(trial.completed_count(), 1);
    assert_eq!(trial.output()["passed"], false);
    let count: i64 = trial
        .receipt
        .ledger
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM private_mission_proposals_v1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        count, 1,
        "retry must not create a replacement native reservation"
    );
}

#[test]
fn readonly_completion_can_reconcile_exact_delivery_uncertain_attempt() {
    let (trial, mut report) = Trial::prepare();
    let mut interrupted = trial.run();
    assert!(trial
        .receipt
        .ledger
        .hold_uncertain_mission_delivery(&mut interrupted)
        .unwrap());
    assert!(interrupted.awaits_delivery_reconciliation());
    let completed = trial
        .receipt
        .ledger
        .commit_readonly_review(&mut report, &trial.receipt.owner, |_| Ok(()))
        .unwrap();
    assert_eq!(completed.run_id, trial.receipt.binding.run_id);
    assert_eq!(completed.steps[0].attempt, 1);
    assert_eq!(trial.completed_count(), 1);
    assert_eq!(trial.output()["passed"], false);
}

#[test]
fn readonly_completion_report_keeps_target_handles_pinned_through_commit() {
    let (trial, mut report) = Trial::prepare();
    assert!(fs::write(trial.files.join("candidate/a.rs"), b"bad\n").is_err());
    assert!(fs::rename(
        trial.files.join("candidate/a.rs"),
        trial.files.join("candidate/renamed.rs")
    )
    .is_err());
    trial
        .receipt
        .ledger
        .commit_readonly_review(&mut report, &trial.receipt.owner, |_| Ok(()))
        .unwrap();
    assert_eq!(
        fs::read(trial.files.join("candidate/a.rs")).unwrap(),
        b"new\n"
    );
}
