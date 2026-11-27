use super::*;
use crate::agent_core_contracts::{
    LocalRunExecutionPlan, LocalRunParentKind, LocalRunStep, LOCAL_RUN_SCHEMA_VERSION,
};
use std::{cell::Cell, path::PathBuf};

#[test]
fn readonly_recovery_requires_exact_review_workflow_and_retains_no_write_grant() {
    use super::super::readonly_review::tests as review;
    let fixture = review::Fixture::new();
    drop(fixture.send(true));
    assert!(fixture
        .ledger
        .release_run_lease(&fixture.binding.run_id, &fixture.owner)
        .unwrap());
    let observer = crate::store::local_runs::new_run_lease_owner();
    assert!(fixture
        .ledger
        .acquire_run_lease(&fixture.binding.run_id, &observer, 300)
        .unwrap());
    let saved = fixture
        .ledger
        .mission_proposal_readback(
            &fixture.binding.run_id,
            &fixture.binding.step_id,
            fixture.binding.attempt,
        )
        .unwrap()
        .unwrap();
    let plan = fixture
        .ledger
        .get_run(&fixture.binding.run_id)
        .unwrap()
        .unwrap()
        .execution_plan
        .unwrap();
    let authority = MissionProposalRecoveryAuthority {
        ledger: &fixture.ledger,
        binding: fixture.binding.clone(),
        receipt: saved.observation.clone(),
        current_owner: observer,
        workflow_plan: plan,
        observer_identity: Box::new(|| Ok(())),
        verify_mission_claim: Box::new(|_| Ok(())),
        verify_usage_budget: None,
    };
    let native = crate::runtime::codex_candidate::test_completed_readback(
        &saved,
        std::str::from_utf8(review::INPUT).unwrap(),
        review::RAW,
        review::totals(),
    );
    let authority = authority
        .seal_recovered_completion(&native, |_, _| Ok(()))
        .unwrap();
    assert!(authority.binding().is_readonly_review());
    let unrelated = Fixture::new(true, false);
    assert_eq!(
        authority
            .freeze_sparse_for_application("turn-1", &unrelated.batch, unrelated.pinned())
            .err()
            .unwrap()
            .to_string(),
        "MISSION_PROPOSAL_READONLY_WRITE_FORBIDDEN"
    );
    assert!(fixture
        .ledger
        .mission_proposal_readback(
            &fixture.binding.run_id,
            &fixture.binding.step_id,
            fixture.binding.attempt
        )
        .unwrap()
        .unwrap()
        .frozen_sparse
        .is_none());
}

#[test]
fn readonly_recovery_does_not_accept_implementation_workflow_or_changed_full_plan() {
    use super::super::readonly_review::tests as review;
    for change in ["workflow", "plan", "role"] {
        let fixture = review::Fixture::new();
        drop(fixture.send(true));
        assert!(fixture
            .ledger
            .release_run_lease(&fixture.binding.run_id, &fixture.owner)
            .unwrap());
        let observer = crate::store::local_runs::new_run_lease_owner();
        assert!(fixture
            .ledger
            .acquire_run_lease(&fixture.binding.run_id, &observer, 300)
            .unwrap());
        let mut run = fixture
            .ledger
            .get_run(&fixture.binding.run_id)
            .unwrap()
            .unwrap();
        let expected = run.execution_plan.clone().unwrap();
        match change {
            "workflow" => {
                run.execution_plan.as_mut().unwrap().workflow_id =
                    format!("com.himind.mission.{}", fixture.binding.mission_id)
            }
            "plan" => run
                .execution_plan
                .as_mut()
                .unwrap()
                .assumptions
                .push("changed full plan".into()),
            _ => run.steps[0].role_id = "implementer".into(),
        }
        let mut db = fixture.ledger.connection().unwrap();
        db.execute(
            "UPDATE local_runs SET payload_json=?2 WHERE run_id=?1",
            params![run.run_id, serde_json::to_string(&run).unwrap()],
        )
        .unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        assert!(
            recovery_capability(&tx, &fixture.binding, &observer, &expected).is_err(),
            "{change}"
        );
    }
}

#[test]
fn readonly_recovery_seals_native_completion_before_budget_refusal_without_sparse_facts() {
    use super::super::readonly_review::tests as review;
    let fixture = review::Fixture::new();
    drop(fixture.send(false));
    fixture
        .ledger
        .connection()
        .unwrap()
        .execute("DELETE FROM private_mission_proposal_usage_v1", [])
        .unwrap();
    fixture
        .ledger
        .connection()
        .unwrap()
        .execute(
            "UPDATE private_mission_proposals_v1 SET accepted_turn_id=NULL",
            [],
        )
        .unwrap();
    fixture
        .ledger
        .release_run_lease(&fixture.binding.run_id, &fixture.owner)
        .unwrap();
    let observer = crate::store::local_runs::new_run_lease_owner();
    assert!(fixture
        .ledger
        .acquire_run_lease(&fixture.binding.run_id, &observer, 300)
        .unwrap());
    let saved = fixture
        .ledger
        .mission_proposal_readback(
            &fixture.binding.run_id,
            &fixture.binding.step_id,
            fixture.binding.attempt,
        )
        .unwrap()
        .unwrap();
    let authority = MissionProposalRecoveryAuthority {
        ledger: &fixture.ledger,
        binding: fixture.binding.clone(),
        receipt: saved.observation.clone(),
        current_owner: observer,
        workflow_plan: fixture
            .ledger
            .get_run(&fixture.binding.run_id)
            .unwrap()
            .unwrap()
            .execution_plan
            .unwrap(),
        observer_identity: Box::new(|| Ok(())),
        verify_mission_claim: Box::new(|_| Ok(())),
        verify_usage_budget: None,
    };
    let native = crate::runtime::codex_candidate::test_completed_readback(
        &saved,
        std::str::from_utf8(review::INPUT).unwrap(),
        review::RAW,
        review::totals(),
    );
    assert!(authority
        .seal_recovered_completion(&native, |_, _| Err(
            "current budget refuses remaining work".into()
        ))
        .is_err());
    let after = fixture
        .ledger
        .mission_proposal_readback(
            &fixture.binding.run_id,
            &fixture.binding.step_id,
            fixture.binding.attempt,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        after.observation.accepted_turn_id.as_deref(),
        Some("turn-1")
    );
    assert_eq!(
        after.usage.unwrap().proposal_sha256,
        sha256(review::RAW.as_bytes())
    );
    assert!(after.observation.terminal_sha256.is_none());
    assert!(after.frozen_sparse.is_none());
    assert!(fixture
        .ledger
        .readonly_review_readback(&fixture.binding)
        .unwrap()
        .is_none());
}

const INPUT: &[u8] = b"one original native input";
const PROPOSAL: &str = r#"{"schema":"fixture.reply.v1"}"#;
const JOURNAL: &str = r#"{"schema":"fixture.physical_plan.v1","stage":"original-stage-id"}"#;

struct Fixture {
    directory: PathBuf,
    ledger: LocalRunLedger,
    binding: MissionProposalBinding,
    batch: FrozenBatch,
    original_owner: String,
}

impl Fixture {
    fn new(sealed: bool, frozen: bool) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "mission-recovery-{}-{:032x}",
            std::process::id(),
            rand::random::<u128>(),
        ));
        std::fs::create_dir(&directory).unwrap();
        let ledger = LocalRunLedger::new(directory.join("runs.sqlite3"));
        let mut binding = super::super::tests::binding();
        binding.provider = "personal.codex".into();
        binding.native_provider_id = "codex".into();
        binding.relative_file.clear();
        binding.base_sha256.clear();
        binding.input_sha256 = sha256(INPUT);
        binding.scope_sha256 = Some(sha256(b"scope"));
        binding.pinned_scope_sha256 = Some(sha256(b"physical preimage"));
        binding.host_descriptor_sha256 = Some(sha256(b"original host descriptor"));
        let batch: FrozenBatch = serde_json::from_value(serde_json::json!({
            "schema":"himind.mission.sparse_edits.v1",
            "scope_sha256":binding.scope_sha256,
            "answer_sha256":sha256(PROPOSAL.as_bytes()),
            "files":[{"path":"a.rs","base_bytes":4,"base_sha256":sha256(b"old\n"),
                "target_bytes":4,"target_sha256":sha256(b"new\n"),
                "edits":[{"start_byte":0,"end_byte":3,"replacement":"new"}]}],
        }))
        .unwrap();
        ledger.save_run(&fixture_run(&binding)).unwrap();
        let original_owner = crate::store::local_runs::new_run_lease_owner();
        assert!(ledger
            .acquire_run_lease(&binding.run_id, &original_owner, 300)
            .unwrap());
        let MissionProposalAdmission::First(sender) = ledger
            .reserve_mission_proposal(&binding, &original_owner)
            .unwrap()
        else {
            panic!("first reservation required")
        };
        let sent = sender.send_once(INPUT, |_| Ok(())).unwrap().0;
        sent.record_accepted_turn("turn-1").unwrap();
        sent.record_live_usage(
            "session-1",
            "turn-1",
            MissionProposalTokenTotals {
                input_tokens: 9,
                output_tokens: 4,
                total_tokens: 13,
                cached_input_tokens: 0,
                reasoning_output_tokens: 0,
            },
        )
        .unwrap();
        if sealed {
            sent.seal_live_usage("session-1", "turn-1", batch.answer_sha256())
                .unwrap();
        }
        if frozen {
            sent.freeze_sparse("turn-1", &batch).unwrap();
        }
        Self {
            directory,
            ledger,
            binding,
            batch,
            original_owner,
        }
    }

    fn rotate(&self) -> String {
        assert!(self
            .ledger
            .release_run_lease(&self.binding.run_id, &self.original_owner)
            .unwrap());
        let owner = crate::store::local_runs::new_run_lease_owner();
        assert!(self
            .ledger
            .acquire_run_lease(&self.binding.run_id, &owner, 300)
            .unwrap());
        owner
    }

    // Only this private unit-test module bypasses the opaque Runner borrow.
    // All production construction goes through authorize_* with its context.
    fn completion_authority<'a>(&'a self, owner: &str) -> MissionProposalRecoveryAuthority<'a> {
        let receipt = self
            .ledger
            .mission_proposal_readback(
                &self.binding.run_id,
                &self.binding.step_id,
                self.binding.attempt,
            )
            .unwrap()
            .unwrap()
            .observation;
        MissionProposalRecoveryAuthority {
            ledger: &self.ledger,
            binding: self.binding.clone(),
            receipt,
            current_owner: owner.into(),
            workflow_plan: fixture_run(&self.binding).execution_plan.unwrap(),
            observer_identity: Box::new(|| Ok(())),
            verify_mission_claim: Box::new(|_| Ok(())),
            verify_usage_budget: None,
        }
    }

    fn authority<'a>(&'a self, owner: &str) -> MissionProposalRecoveryAuthority<'a> {
        // SQL-fence tests explicitly install a test-only no-op budget check.
        // The production factory state remains completion-only until typed seal.
        let mut authority = self.completion_authority(owner);
        authority.verify_usage_budget = Some(Box::new(|_, _| Ok(())));
        authority
    }

    fn permit<'a>(&'a self, owner: &str) -> RecoverySparseApplyPermit<'a> {
        self.authority(owner)
            .freeze_sparse_for_application("turn-1", &self.batch, self.pinned())
            .unwrap()
    }

    fn pinned(&self) -> &str {
        self.binding.pinned_scope_sha256.as_deref().unwrap()
    }
    fn target(&self) -> String {
        sha256(b"physical target")
    }

    fn count(&self, table: &str) -> i64 {
        self.ledger
            .connection()
            .unwrap()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn set_run(&self, mutate: impl FnOnce(&mut LocalRun)) {
        // Explicit corruption/stop-fence injection: do not use save_run to
        // silently undo the production delivery-uncertain protection.
        let mut run = self.ledger.get_run(&self.binding.run_id).unwrap().unwrap();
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

    fn interrupted_intent(&self, owner: &str) {
        let result = self.permit(owner).write_once_journaled(
            self.pinned(),
            &self.target(),
            &self.batch,
            JOURNAL,
            |active| {
                active()?;
                Err("simulated process boundary".into())
            },
        );
        assert!(result.is_err());
        assert_eq!(
            self.ledger
                .sparse_application_state(&self.binding, &self.batch)
                .unwrap(),
            SparseApplicationState::Intent(self.target())
        );
        assert_eq!(
            self.ledger
                .sparse_application_journal(&self.binding, &self.batch)
                .unwrap(),
            Some(JOURNAL.into())
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for entry in std::fs::read_dir(&self.directory).unwrap().flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
        let _ = std::fs::remove_dir(&self.directory);
    }
}

fn fixture_run(binding: &MissionProposalBinding) -> LocalRun {
    LocalRun {
        schema_version: LOCAL_RUN_SCHEMA_VERSION.into(),
        run_id: binding.run_id.clone(),
        interaction_id: "fixture-interaction".into(),
        parent_run_id: String::new(),
        parent_kind: LocalRunParentKind::Unspecified,
        source: InteractionSource::Workflow,
        transport: InteractionTransport::Local,
        status: LocalRunStatus::Running,
        runtime_provider: binding.provider.clone(),
        workspace_ref: binding.workspace_ref.clone(),
        current_step_id: binding.step_id.clone(),
        pause_kind: RunPauseKind::None,
        completion_mode: "full".into(),
        execution_plan: Some(LocalRunExecutionPlan {
            workflow_id: format!("com.himind.mission.{}", binding.mission_id),
            execution_policy: "default".into(),
            entrypoint: "full".into(),
            exitpoint: "full".into(),
            entry_step_id: binding.step_id.clone(),
            exit_step_id: binding.step_id.clone(),
            active_step_ids: vec![binding.step_id.clone()],
            seed_artifacts: vec![],
            assumptions: vec![],
            plan_digest: binding.workflow_plan_digest.clone(),
        }),
        steps: vec![LocalRunStep {
            step_id: binding.step_id.clone(),
            title: "Implement".into(),
            status: LocalStepStatus::Running,
            capability_id: "implement".into(),
            runtime_provider: binding.provider.clone(),
            model: String::new(),
            role_id: "worker".into(),
            attempt: binding.attempt,
            started_at: "1700000000".into(),
            finished_at: String::new(),
            error: String::new(),
        }],
        approvals: vec![],
        artifacts: vec![],
        usage: None,
        error: String::new(),
        created_at: "1700000000".into(),
        updated_at: "1700000000".into(),
    }
}

#[test]
fn recovered_unfrozen_turn_freezes_once_and_applies_without_new_send_or_attempt() {
    let fixture = Fixture::new(true, false);
    let owner = fixture.rotate();
    assert_eq!(fixture.count("private_mission_sparse_batches_v1"), 0);
    drop(fixture.permit(&owner));
    assert_eq!(fixture.count("private_mission_sparse_batches_v1"), 1);
    let writes = Cell::new(0);
    fixture
        .permit(&owner)
        .write_once_journaled(
            fixture.pinned(),
            &fixture.target(),
            &fixture.batch,
            JOURNAL,
            |active| {
                active()?;
                writes.set(writes.get() + 1);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(writes.get(), 1);
    assert_eq!(fixture.count("private_mission_proposals_v1"), 1);
    assert_eq!(fixture.count("private_mission_sparse_batches_v1"), 1);
    assert_eq!(fixture.count("runtime_events"), 3);
    assert_eq!(
        fixture
            .ledger
            .get_run(&fixture.binding.run_id)
            .unwrap()
            .unwrap()
            .steps[0]
            .attempt,
        1
    );
    assert!(fixture
        .permit(&owner)
        .write_once_journaled(
            fixture.pinned(),
            &fixture.target(),
            &fixture.batch,
            JOURNAL,
            |_| {
                writes.set(writes.get() + 1);
                Ok(())
            },
        )
        .is_err());
    assert_eq!(writes.get(), 1);
    assert_eq!(fixture.count("runtime_events"), 3);
}

#[test]
fn recovery_rejects_original_replaced_expired_owner_and_changed_attempt_or_stop() {
    for case in [
        "original", "replaced", "expired", "attempt", "paused", "approval", "canceled",
    ] {
        let fixture = Fixture::new(true, true);
        let owner = if case == "original" {
            fixture.original_owner.clone()
        } else {
            fixture.rotate()
        };
        match case {
            "replaced" => {
                fixture
                    .ledger
                    .release_run_lease(&fixture.binding.run_id, &owner)
                    .unwrap();
                let replacement = crate::store::local_runs::new_run_lease_owner();
                assert!(fixture
                    .ledger
                    .acquire_run_lease(&fixture.binding.run_id, &replacement, 300)
                    .unwrap());
            }
            "expired" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute("UPDATE local_run_leases SET expires_at=0", [])
                    .unwrap();
            }
            "attempt" => fixture.set_run(|run| run.steps[0].attempt += 1),
            "paused" | "approval" => fixture.set_run(|run| {
                run.status = LocalRunStatus::Waiting;
                run.steps[0].status = LocalStepStatus::Waiting;
                run.pause_kind = if case == "paused" {
                    RunPauseKind::User
                } else {
                    RunPauseKind::Approval
                };
            }),
            "canceled" => fixture.set_run(|run| {
                run.status = LocalRunStatus::Canceled;
                run.steps[0].status = LocalStepStatus::Canceled;
            }),
            _ => {}
        }
        assert!(
            fixture
                .authority(&owner)
                .freeze_sparse_for_application("turn-1", &fixture.batch, fixture.pinned(),)
                .is_err(),
            "{case}"
        );
        assert_eq!(fixture.count("runtime_events"), 1, "{case}");
    }
}

#[test]
fn permission_is_rechecked_after_grant_and_before_any_application_callback() {
    for case in ["canceled", "expired", "attempt", "paused", "replaced"] {
        let fixture = Fixture::new(true, true);
        let owner = fixture.rotate();
        let permit = fixture.permit(&owner);
        match case {
            "expired" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute("UPDATE local_run_leases SET expires_at=0", [])
                    .unwrap();
            }
            "attempt" => fixture.set_run(|run| run.steps[0].attempt += 1),
            "paused" => fixture.set_run(|run| {
                run.status = LocalRunStatus::Waiting;
                run.pause_kind = RunPauseKind::User;
                run.steps[0].status = LocalStepStatus::Waiting;
            }),
            "replaced" => {
                fixture
                    .ledger
                    .release_run_lease(&fixture.binding.run_id, &owner)
                    .unwrap();
                let replacement = crate::store::local_runs::new_run_lease_owner();
                assert!(fixture
                    .ledger
                    .acquire_run_lease(&fixture.binding.run_id, &replacement, 300)
                    .unwrap());
            }
            _ => fixture.set_run(|run| {
                run.status = LocalRunStatus::Canceled;
                run.steps[0].status = LocalStepStatus::Canceled;
            }),
        }
        let called = Cell::new(false);
        assert!(permit
            .write_once_journaled(
                fixture.pinned(),
                &fixture.target(),
                &fixture.batch,
                JOURNAL,
                |_| {
                    called.set(true);
                    Ok(())
                }
            )
            .is_err());
        assert!(!called.get());
        assert_eq!(fixture.count("runtime_events"), 1);
    }
}

#[test]
fn journal_corruption_is_not_repaired_or_used_as_continuation_authority() {
    for case in ["body", "hash", "completed_extra"] {
        let fixture = Fixture::new(true, true);
        let owner = fixture.rotate();
        fixture.interrupted_intent(&owner);
        match case {
            "body" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE runtime_events SET payload_json=json_set(payload_json,
                 '$.payload.application_journal','{}') WHERE event_type='progress'",
                        [],
                    )
                    .unwrap();
            }
            "hash" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE runtime_events SET payload_json=json_set(payload_json,
                 '$.payload.application_journal_sha256',?1) WHERE event_type='progress'",
                        params![sha256(b"replacement")],
                    )
                    .unwrap();
            }
            _ => {
                fixture
                    .permit(&owner)
                    .reconcile_complete(
                        fixture.pinned(),
                        &fixture.target(),
                        &fixture.batch,
                        JOURNAL,
                        |active| active(),
                    )
                    .unwrap();
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE runtime_events SET payload_json=json_set(payload_json,
                     '$.payload.application_journal','{}') WHERE event_type='progress'
                     AND json_extract(payload_json,'$.payload.phase')='completed'",
                        [],
                    )
                    .unwrap();
            }
        }
        let before = fixture.count("runtime_events");
        assert!(fixture
            .ledger
            .sparse_application_journal(&fixture.binding, &fixture.batch)
            .is_err());
        let permit = fixture.permit(&owner);
        assert!(permit.journal().is_err());
        let called = Cell::new(false);
        assert!(permit
            .resume_journaled(
                fixture.pinned(),
                &fixture.target(),
                &fixture.batch,
                JOURNAL,
                |_| {
                    called.set(true);
                    Ok(())
                }
            )
            .is_err());
        assert!(!called.get());
        assert_eq!(fixture.count("runtime_events"), before);
    }
}

#[test]
fn missing_usage_wrong_answer_turn_and_original_start_commitment_cannot_authorize_recovery() {
    for case in [
        "unsealed",
        "missing_usage",
        "wrong_answer",
        "wrong_turn",
        "wrong_start",
    ] {
        let fixture = Fixture::new(case != "unsealed", false);
        let owner = fixture.rotate();
        match case {
            "missing_usage" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute("DELETE FROM private_mission_proposal_usage_v1", [])
                    .unwrap();
            }
            "wrong_answer" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE private_mission_proposal_usage_v1 SET proposal_sha256=?1",
                        params![sha256(b"different completed answer")],
                    )
                    .unwrap();
            }
            "wrong_turn" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE private_mission_proposals_v1 SET accepted_turn_id='turn-other'",
                        [],
                    )
                    .unwrap();
            }
            "wrong_start" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE runtime_events SET payload_json=json_set(payload_json,
                    '$.payload.dispatch_claim_sha256',?1)",
                        params![sha256(b"different original owner")],
                    )
                    .unwrap();
            }
            _ => {}
        }
        // A wrong turn is rejected already by typed readback; every other
        // mutation is checked when trying to obtain the application grant.
        let readback = fixture.ledger.mission_proposal_readback(
            &fixture.binding.run_id,
            &fixture.binding.step_id,
            fixture.binding.attempt,
        );
        if case == "wrong_turn" {
            assert!(readback.is_err());
            continue;
        }
        assert!(
            fixture
                .authority(&owner)
                .freeze_sparse_for_application("turn-1", &fixture.batch, fixture.pinned(),)
                .is_err(),
            "{case}"
        );
        assert_eq!(fixture.count("private_mission_sparse_batches_v1"), 0);
        assert_eq!(fixture.count("runtime_events"), 1);
    }
}

#[test]
fn exact_intent_continuation_runs_once_without_replacing_journal_or_intent() {
    let fixture = Fixture::new(true, true);
    let owner = fixture.rotate();
    fixture.interrupted_intent(&owner);
    assert_eq!(fixture.count("runtime_events"), 2);
    let continued = Cell::new(0);
    fixture
        .permit(&owner)
        .resume_journaled(
            fixture.pinned(),
            &fixture.target(),
            &fixture.batch,
            JOURNAL,
            |active| {
                active()?;
                continued.set(continued.get() + 1);
                active()?;
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(continued.get(), 1);
    assert_eq!(fixture.count("runtime_events"), 3);
    assert!(fixture
        .permit(&owner)
        .resume_journaled(
            fixture.pinned(),
            &fixture.target(),
            &fixture.batch,
            JOURNAL,
            |_| {
                continued.set(continued.get() + 1);
                Ok(())
            },
        )
        .is_err());
    assert_eq!(continued.get(), 1);
    assert_eq!(fixture.count("runtime_events"), 3);
}

#[test]
fn all_target_intent_reconciles_without_write_and_completed_recheck_is_idempotent() {
    let fixture = Fixture::new(true, true);
    let owner = fixture.rotate();
    fixture.interrupted_intent(&owner);
    let verified = Cell::new(0);
    for expected_events in [3, 3] {
        fixture
            .permit(&owner)
            .reconcile_complete(
                fixture.pinned(),
                &fixture.target(),
                &fixture.batch,
                JOURNAL,
                |active| {
                    active()?;
                    verified.set(verified.get() + 1);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(fixture.count("runtime_events"), expected_events);
    }
    assert_eq!(verified.get(), 2);
    assert_eq!(
        fixture
            .ledger
            .sparse_application_journal(&fixture.binding, &fixture.batch)
            .unwrap(),
        Some(JOURNAL.into())
    );
}

#[test]
fn conflicting_journal_target_or_frozen_continuation_never_enters_callback() {
    for case in ["journal", "target", "frozen", "missing_journal"] {
        let fixture = Fixture::new(true, true);
        let owner = fixture.rotate();
        if case != "frozen" {
            if case == "missing_journal" {
                assert!(fixture
                    .permit(&owner)
                    .write_once(
                        fixture.pinned(),
                        &fixture.target(),
                        &fixture.batch,
                        |_| Err("interrupted old non-journaled intent".into()),
                    )
                    .is_err());
            } else {
                fixture.interrupted_intent(&owner);
            }
        }
        let original_count = fixture.count("runtime_events");
        let called = Cell::new(false);
        let target = if case == "target" {
            sha256(b"other target")
        } else {
            fixture.target()
        };
        let journal = if case == "journal" {
            r#"{"stage":"replacement"}"#
        } else {
            JOURNAL
        };
        assert!(
            fixture
                .permit(&owner)
                .resume_journaled(fixture.pinned(), &target, &fixture.batch, journal, |_| {
                    called.set(true);
                    Ok(())
                },)
                .is_err(),
            "{case}"
        );
        assert!(!called.get(), "{case}");
        assert_eq!(fixture.count("runtime_events"), original_count);
    }
}

#[test]
fn delivery_uncertain_original_attempt_can_continue_but_pause_or_claim_revocation_cannot() {
    let fixture = Fixture::new(true, true);
    let mut run = fixture
        .ledger
        .get_run(&fixture.binding.run_id)
        .unwrap()
        .unwrap();
    assert!(fixture
        .ledger
        .hold_uncertain_mission_delivery(&mut run)
        .unwrap());
    assert!(run.awaits_delivery_reconciliation());
    let owner = fixture.rotate();
    fixture
        .permit(&owner)
        .write_once_journaled(
            fixture.pinned(),
            &fixture.target(),
            &fixture.batch,
            JOURNAL,
            |active| active(),
        )
        .unwrap();
    assert_eq!(
        fixture
            .ledger
            .get_run(&fixture.binding.run_id)
            .unwrap()
            .unwrap(),
        run
    );
    assert_eq!(fixture.count("runtime_events"), 4); // start, hold, intent, completed

    let fixture = Fixture::new(true, true);
    let owner = fixture.rotate();
    let allowed = Cell::new(true);
    let mut authority = fixture.authority(&owner);
    authority.verify_mission_claim = Box::new(|_| {
        if allowed.get() {
            Ok(())
        } else {
            Err("mission claim revoked".into())
        }
    });
    let permit = authority
        .freeze_sparse_for_application("turn-1", &fixture.batch, fixture.pinned())
        .unwrap();
    assert!(permit
        .write_once_journaled(
            fixture.pinned(),
            &fixture.target(),
            &fixture.batch,
            JOURNAL,
            |active| {
                allowed.set(false);
                active()
            },
        )
        .is_err());
    assert_eq!(fixture.count("runtime_events"), 2); // intent survives, completed absent
}

fn recovered_totals(input: u64, output: u64) -> MissionProposalTokenTotals {
    MissionProposalTokenTotals {
        input_tokens: input,
        output_tokens: output,
        total_tokens: input + output,
        cached_input_tokens: 0,
        reasoning_output_tokens: 0,
    }
}

fn snapshot(fixture: &Fixture) -> MissionProposalReadback {
    fixture
        .ledger
        .mission_proposal_readback(
            &fixture.binding.run_id,
            &fixture.binding.step_id,
            fixture.binding.attempt,
        )
        .unwrap()
        .unwrap()
}

fn native_completion<'a>(
    receipt: &'a MissionProposalReadback,
    proposal: &str,
    totals: MissionProposalTokenTotals,
) -> crate::runtime::codex_candidate::RecoveredReadback<'a> {
    crate::runtime::codex_candidate::test_completed_readback(
        receipt,
        std::str::from_utf8(INPUT).unwrap(),
        proposal,
        totals,
    )
}

#[test]
fn factory_completion_only_state_cannot_freeze_even_an_original_sealed_recipe() {
    let fixture = Fixture::new(true, true);
    let owner = fixture.rotate();
    let authority = fixture.completion_authority(&owner);
    assert!(authority.verify_usage_budget.is_none());
    let error = authority
        .freeze_sparse_for_application("turn-1", &fixture.batch, fixture.pinned())
        .err()
        .expect("factory state must require typed completion and budget authorization");
    assert_eq!(
        error.to_string(),
        "MISSION_SPARSE_RECOVERY_COMPLETION_AUTHORITY_REQUIRED"
    );
    assert_eq!(fixture.count("runtime_events"), 1);
    assert_eq!(fixture.count("private_mission_sparse_batches_v1"), 1);
    assert_eq!(
        fixture
            .ledger
            .sparse_application_state(&fixture.binding, &fixture.batch)
            .unwrap(),
        SparseApplicationState::Frozen
    );
}

#[test]
fn typed_completion_restores_missing_ack_and_usage_before_freezing_original_recipe() {
    let fixture = Fixture::new(false, false);
    fixture
        .ledger
        .connection()
        .unwrap()
        .execute("DELETE FROM private_mission_proposal_usage_v1", [])
        .unwrap();
    fixture
        .ledger
        .connection()
        .unwrap()
        .execute(
            "UPDATE private_mission_proposals_v1 SET accepted_turn_id=NULL",
            [],
        )
        .unwrap();
    let owner = fixture.rotate();
    let before = snapshot(&fixture);
    assert!(before.usage.is_none());
    assert!(before.observation.accepted_turn_id.is_none());
    let native = native_completion(&before, PROPOSAL, recovered_totals(9, 4));
    let authority = fixture
        .completion_authority(&owner)
        .seal_recovered_completion(&native, |_, _| Ok(()))
        .unwrap();
    let recorded = snapshot(&fixture);
    assert_eq!(
        recorded.observation.accepted_turn_id.as_deref(),
        Some("turn-1")
    );
    assert_eq!(
        recorded.usage.as_ref().unwrap().totals,
        recovered_totals(9, 4)
    );
    assert_eq!(
        recorded.usage.as_ref().unwrap().proposal_sha256,
        sha256(PROPOSAL.as_bytes())
    );
    assert!(recorded.frozen_sparse.is_none());
    assert_eq!(fixture.count("runtime_events"), 1);
    assert_eq!(fixture.count("private_mission_proposals_v1"), 1);
    let original_owner: String = fixture
        .ledger
        .connection()
        .unwrap()
        .query_row(
            "SELECT owner FROM private_mission_proposals_v1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(original_owner, fixture.original_owner);
    drop(
        authority
            .freeze_sparse_for_application("turn-1", &fixture.batch, fixture.pinned())
            .unwrap(),
    );
    assert_eq!(fixture.count("private_mission_sparse_batches_v1"), 1);
    assert_eq!(
        fixture
            .ledger
            .get_run(&fixture.binding.run_id)
            .unwrap()
            .unwrap()
            .steps[0]
            .attempt,
        1
    );
}

#[test]
fn typed_completion_monotonically_replaces_prefix_and_repeated_seal_does_not_add_usage() {
    let fixture = Fixture::new(false, false);
    let owner = fixture.rotate();
    let totals = recovered_totals(13, 7);
    for _ in 0..2 {
        let receipt = snapshot(&fixture);
        let native = native_completion(&receipt, PROPOSAL, totals);
        drop(
            fixture
                .completion_authority(&owner)
                .seal_recovered_completion(&native, |_, _| Ok(()))
                .unwrap(),
        );
        assert_eq!(snapshot(&fixture).usage.unwrap().totals, totals);
        assert_eq!(fixture.count("private_mission_proposal_usage_v1"), 1);
        assert_eq!(fixture.count("runtime_events"), 1);
    }
}

#[test]
fn typed_completion_rejects_changed_binding_turn_answer_or_nonmonotone_usage() {
    for case in [
        "binding",
        "turn",
        "answer",
        "prefix_decrease",
        "sealed_usage_change",
    ] {
        let fixture = Fixture::new(matches!(case, "answer" | "sealed_usage_change"), false);
        let owner = fixture.rotate();
        let mut receipt = snapshot(&fixture);
        let expected = receipt.observation.clone();
        let expected_usage = read_usage(&fixture.ledger.connection().unwrap(), &fixture.binding)
            .unwrap()
            .unwrap();
        // A forged fixture projection can create typed *test* evidence, but
        // production callers have no such constructor. The ledger still rejects
        // every original identity/monotonicity conflict before committing it.
        receipt.usage = None;
        if case == "binding" {
            receipt.binding.model = "different-model".into();
        }
        if case == "turn" {
            receipt.observation.accepted_turn_id = Some("other-turn".into());
        }
        let proposal = if case == "answer" {
            r#"{"different":"answer"}"#
        } else {
            PROPOSAL
        };
        let totals = match case {
            "prefix_decrease" => recovered_totals(8, 4),
            "sealed_usage_change" => recovered_totals(10, 4),
            _ => recovered_totals(9, 4),
        };
        let native = native_completion(&receipt, proposal, totals);
        assert!(
            fixture
                .completion_authority(&owner)
                .seal_recovered_completion(&native, |_, _| Ok(()))
                .is_err(),
            "{case}"
        );
        let after = snapshot(&fixture);
        assert_eq!(after.observation, expected, "{case}");
        let after_usage = read_usage(&fixture.ledger.connection().unwrap(), &fixture.binding)
            .unwrap()
            .unwrap();
        assert_eq!(after_usage.native_turn_id, expected_usage.native_turn_id);
        assert_eq!(after_usage.totals, expected_usage.totals);
        assert_eq!(after_usage.proposal_sha256, expected_usage.proposal_sha256);
        assert_eq!(fixture.count("runtime_events"), 1);
    }
}

#[test]
fn completed_usage_is_retained_when_budget_refuses_application_and_guard_is_rechecked() {
    let fixture = Fixture::new(false, false);
    let owner = fixture.rotate();
    let receipt = snapshot(&fixture);
    let native = native_completion(&receipt, PROPOSAL, recovered_totals(9, 4));
    assert!(fixture
        .completion_authority(&owner)
        .seal_recovered_completion(&native, |_, _| Err(
            "actual Mission token/cost budget disallows application".into()
        ),)
        .is_err());
    assert_eq!(
        snapshot(&fixture).usage.unwrap().totals,
        recovered_totals(9, 4)
    );
    assert_eq!(fixture.count("private_mission_sparse_batches_v1"), 0);
    assert_eq!(fixture.count("runtime_events"), 1);

    let allowed = Cell::new(true);
    let receipt = snapshot(&fixture);
    let native = native_completion(&receipt, PROPOSAL, recovered_totals(9, 4));
    let authority = fixture
        .completion_authority(&owner)
        .seal_recovered_completion(&native, |_, totals| {
            assert_eq!(totals, recovered_totals(9, 4));
            if allowed.get() {
                Ok(())
            } else {
                Err("Mission budget changed after completion seal".into())
            }
        })
        .unwrap();
    allowed.set(false);
    assert!(authority
        .freeze_sparse_for_application("turn-1", &fixture.batch, fixture.pinned())
        .is_err());
    assert_eq!(
        snapshot(&fixture).usage.unwrap().totals,
        recovered_totals(9, 4)
    );
    assert_eq!(fixture.count("private_mission_sparse_batches_v1"), 0);
}

#[test]
fn typed_completion_does_not_write_ack_or_usage_after_attempt_stop_or_lease_loss() {
    for case in ["canceled", "attempt", "expired"] {
        let fixture = Fixture::new(false, false);
        let owner = fixture.rotate();
        let receipt = snapshot(&fixture);
        let native = native_completion(&receipt, PROPOSAL, recovered_totals(13, 7));
        let authority = fixture.completion_authority(&owner);
        match case {
            "attempt" => fixture.set_run(|run| run.steps[0].attempt += 1),
            "expired" => {
                fixture
                    .ledger
                    .connection()
                    .unwrap()
                    .execute("UPDATE local_run_leases SET expires_at=0", [])
                    .unwrap();
            }
            _ => fixture.set_run(|run| {
                run.status = LocalRunStatus::Canceled;
                run.steps[0].status = LocalStepStatus::Canceled;
            }),
        }
        assert!(authority
            .seal_recovered_completion(&native, |_, _| Ok(()))
            .is_err());
        assert!(snapshot(&fixture).usage.is_none());
        assert_eq!(
            read_usage(&fixture.ledger.connection().unwrap(), &fixture.binding)
                .unwrap()
                .unwrap()
                .totals,
            recovered_totals(9, 4)
        );
        assert_eq!(fixture.count("runtime_events"), 1);
    }
}

#[test]
fn usage_insert_failure_rolls_back_lost_ack_recovery_without_a_partial_seal() {
    let fixture = Fixture::new(false, false);
    fixture
        .ledger
        .connection()
        .unwrap()
        .execute("DELETE FROM private_mission_proposal_usage_v1", [])
        .unwrap();
    fixture
        .ledger
        .connection()
        .unwrap()
        .execute(
            "UPDATE private_mission_proposals_v1 SET accepted_turn_id=NULL",
            [],
        )
        .unwrap();
    fixture
        .ledger
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER deny_recovered_usage BEFORE INSERT ON private_mission_proposal_usage_v1
         BEGIN SELECT RAISE(ABORT,'controlled usage insert failure'); END;",
        )
        .unwrap();
    let owner = fixture.rotate();
    let receipt = snapshot(&fixture);
    let native = native_completion(&receipt, PROPOSAL, recovered_totals(9, 4));
    assert!(fixture
        .completion_authority(&owner)
        .seal_recovered_completion(&native, |_, _| Ok(()))
        .is_err());
    let recorded = snapshot(&fixture);
    assert!(recorded.observation.accepted_turn_id.is_none());
    assert!(recorded.usage.is_none());
    assert_eq!(fixture.count("private_mission_proposal_usage_v1"), 0);
    assert_eq!(fixture.count("runtime_events"), 1);
}

#[test]
fn budget_revocation_after_freeze_prevents_first_intent_and_callback() {
    let fixture = Fixture::new(false, false);
    let owner = fixture.rotate();
    let allowed = Cell::new(true);
    let receipt = snapshot(&fixture);
    let native = native_completion(&receipt, PROPOSAL, recovered_totals(9, 4));
    let authority = fixture
        .completion_authority(&owner)
        .seal_recovered_completion(&native, |_, _| {
            if allowed.get() {
                Ok(())
            } else {
                Err("budget revoked after freeze".into())
            }
        })
        .unwrap();
    let permit = authority
        .freeze_sparse_for_application("turn-1", &fixture.batch, fixture.pinned())
        .unwrap();
    allowed.set(false);
    assert!(permit.journal().is_err());
    let called = Cell::new(false);
    assert!(permit
        .write_once_journaled(
            fixture.pinned(),
            &fixture.target(),
            &fixture.batch,
            JOURNAL,
            |_| {
                called.set(true);
                Ok(())
            }
        )
        .is_err());
    assert!(!called.get());
    assert_eq!(fixture.count("runtime_events"), 1);
    assert_eq!(fixture.count("private_mission_sparse_batches_v1"), 1);
}
