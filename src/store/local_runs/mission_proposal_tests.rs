use super::*;
use crate::agent_core_contracts::{
    LocalRunExecutionPlan, LocalRunParentKind, LocalRunStep, RuntimeEvent, RuntimeEventType,
    LOCAL_RUN_SCHEMA_VERSION, RUNTIME_EVENT_SCHEMA_VERSION,
};
use crate::store::local_runs::new_run_lease_owner;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Barrier;

const EXACT_INPUT: &[u8] = b"exact eventual native input";
const BODY: &str = "updated animation body kept only in the private receipt\n";
const CHILD_DIR: &str = "HIMIND_PRIVATE_PROPOSAL_TEST_CHILD_ONLY";
const CHILD_PHASE: &str = "HIMIND_PRIVATE_PROPOSAL_TEST_CHILD_PHASE";
const TEST_ROOT: &str = "HIMIND_PRIVATE_PROPOSAL_TEST_ROOT";

struct FixtureDir(PathBuf);

impl FixtureDir {
    fn create() -> Self {
        let root = std::env::var_os(TEST_ROOT)
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = root.join(format!(
            "private-proposal-{}-{:032x}",
            std::process::id(),
            rand::random::<u128>()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn ledger(&self, name: &str) -> LocalRunLedger {
        LocalRunLedger::new(self.0.join(name))
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        // Test databases only; do not recursively traverse a temporary tree.
        for entry in std::fs::read_dir(&self.0).unwrap().flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

pub(crate) fn binding() -> MissionProposalBinding {
    MissionProposalBinding {
        run_id: "workflow_run_fixture".into(),
        step_id: "implement".into(),
        attempt: 1,
        mission_id: "fixture-mission".into(),
        occurrence_id: "fixture-occurrence".into(),
        mission_plan_sha256: sha256(b"mission plan"),
        workflow_plan_digest: format!("sha256:{}", sha256(b"workflow plan")),
        workspace_ref: "E:/fixture/worktree".into(),
        workspace_claim_sha256: sha256(b"workspace claim"),
        relative_file: "frontend/src/animation.css".into(),
        base_sha256: sha256(b"original animation body\n"),
        input_sha256: sha256(EXACT_INPUT),
        provider: "fixture.native".into(),
        instance_id: "instance-1".into(),
        native_provider_id: "fixture".into(),
        native_config_sha256: sha256(b"effective native configuration"),
        model: "model-1".into(),
        native_session_id: "session-1".into(),
        native_input_id: "input-1".into(),
        scope_sha256: None,
        pinned_scope_sha256: None,
        host_descriptor_sha256: None,
        purpose: None,
        readonly_review_packet_sha256: None,
    }
}

#[test]
fn optional_host_descriptor_hash_preserves_legacy_binding_encoding() {
    let mut binding = binding();
    let original = binding.encoded().unwrap();
    assert!(!original.contains("host_descriptor_sha256"));
    let decoded: MissionProposalBinding = serde_json::from_str(&original).unwrap();
    assert!(decoded.host_descriptor_sha256.is_none());
    assert_eq!(decoded.encoded().unwrap(), original);
    binding.host_descriptor_sha256 = Some("not-a-digest".into());
    assert!(binding.encoded().is_err());
    binding.host_descriptor_sha256 = Some(sha256(b"immutable host descriptor"));
    assert_ne!(binding.encoded().unwrap(), original);
}

pub(super) fn run(binding: &MissionProposalBinding) -> LocalRun {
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
            capability_id: binding.step_id.clone(),
            runtime_provider: binding.provider.clone(),
            model: String::new(),
            role_id: "implementer".into(),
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

fn event(
    ledger: &LocalRunLedger,
    binding: &MissionProposalBinding,
    event_type: RuntimeEventType,
    payload: serde_json::Value,
) {
    let sequence = ledger.next_runtime_sequence(&binding.run_id).unwrap();
    ledger
        .append_event(&RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.into(),
            event_id: format!("{}:{sequence}", binding.run_id),
            run_id: binding.run_id.clone(),
            step_id: binding.step_id.clone(),
            capability_id: binding.step_id.clone(),
            sequence,
            occurred_at: "1700000000".into(),
            provider: binding.provider.clone(),
            event_type,
            payload,
        })
        .unwrap();
}

fn started(ledger: &LocalRunLedger, binding: &MissionProposalBinding, owner: &str) {
    event(
        ledger,
        binding,
        RuntimeEventType::ToolStarted,
        json!({
            "runtime_attempt": binding.attempt, "delivery_mode": "private_proposal_v1",
        "dispatch_claim_sha256": mission_proposal_start_commitment(owner, &binding.run_id, &binding.step_id, binding.attempt)
        }),
    );
}

fn establish(ledger: &LocalRunLedger, binding: &MissionProposalBinding) -> String {
    ledger.save_run(&run(binding)).unwrap();
    let owner = new_run_lease_owner();
    assert!(ledger
        .acquire_run_lease(&binding.run_id, &owner, 300)
        .unwrap());
    owner
}

pub(crate) fn start_codex_sender_fixture(
    ledger: &LocalRunLedger,
    workspace: &str,
    native_thread: &str,
    input: &str,
    native_provider: &str,
) -> (MissionProposalBinding, String) {
    start_codex_sender_fixture_with_scope(
        ledger,
        workspace,
        native_thread,
        input,
        native_provider,
        None,
    )
}

pub(crate) fn start_codex_sender_fixture_with_scope(
    ledger: &LocalRunLedger,
    workspace: &str,
    native_thread: &str,
    input: &str,
    native_provider: &str,
    scope: Option<&str>,
) -> (MissionProposalBinding, String) {
    let mut binding = binding();
    binding.workspace_ref = workspace.into();
    binding.native_session_id = native_thread.into();
    binding.provider = "personal.codex".into();
    binding.native_provider_id = native_provider.into();
    binding.model = "gpt-6.1-sol".into();
    binding.input_sha256 = sha256(input.as_bytes());
    if let Some(scope) = scope {
        binding.relative_file.clear();
        binding.base_sha256.clear();
        binding.scope_sha256 = Some(scope.into());
    }
    let owner = establish(ledger, &binding);
    (binding, owner)
}

fn terminal<'a>(
    binding: &'a MissionProposalBinding,
    terminal_hash: &'a str,
    body: &'a str,
) -> MissionProposalNativeTerminal<'a> {
    MissionProposalNativeTerminal {
        instance_id: &binding.instance_id,
        native_session_id: &binding.native_session_id,
        native_input_id: &binding.native_input_id,
        native_turn_id: "turn-1",
        model: &binding.model,
        relative_file: &binding.relative_file,
        base_sha256: &binding.base_sha256,
        terminal_sha256: terminal_hash,
        replacement: body,
    }
}

fn first<'a>(
    ledger: &'a LocalRunLedger,
    binding: &MissionProposalBinding,
    owner: &str,
) -> MissionProposalSendPermit<'a> {
    match ledger.reserve_mission_proposal(binding, owner).unwrap() {
        MissionProposalAdmission::First(permit) => permit,
        MissionProposalAdmission::Observed(_) => panic!("expected the unique first permit"),
    }
}

fn sent<'a>(
    ledger: &'a LocalRunLedger,
    binding: &MissionProposalBinding,
    owner: &str,
) -> MissionProposalSentPermit<'a> {
    first(ledger, binding, owner)
        .send_once(EXACT_INPUT, |bytes| {
            assert_eq!(bytes, EXACT_INPUT);
            Ok(())
        })
        .unwrap()
        .0
}

fn token_totals(input_tokens: u64, output_tokens: u64) -> MissionProposalTokenTotals {
    MissionProposalTokenTotals {
        input_tokens,
        output_tokens,
        cached_input_tokens: 0,
        reasoning_output_tokens: 0,
        total_tokens: input_tokens + output_tokens,
    }
}

#[cfg(windows)]
pub(crate) fn pin_and_freeze_fixture<'a>(
    ledger: &'a LocalRunLedger,
    binding: &MissionProposalBinding,
    pinned_sha256: &str,
    batch: &FrozenBatch,
) -> (String, FrozenSparseApplyPermit<'a>) {
    let owner = establish(ledger, binding);
    let permit = sent(ledger, binding, &owner);
    permit.record_accepted_turn("turn-1").unwrap();
    permit
        .record_live_usage("session-1", "turn-1", token_totals(9, 4))
        .unwrap();
    permit
        .seal_live_usage("session-1", "turn-1", batch.answer_sha256())
        .unwrap();
    (
        owner,
        permit
            .freeze_sparse_for_application("turn-1", batch, pinned_sha256)
            .unwrap(),
    )
}

#[test]
fn usage_cannot_be_sealed_by_an_unacknowledged_or_expired_attempt() {
    let dir = FixtureDir::create();
    let ledger = dir.ledger("usage.sqlite3");
    let binding = binding();
    let owner = establish(&ledger, &binding);
    let permit = sent(&ledger, &binding, &owner);
    let record = |thread, turn, usage| permit.record_live_usage(thread, turn, usage);
    let answer = sha256(b"native final");
    error_is(
        record("session-1", "turn-1", token_totals(9, 4)),
        "MISSION_PROPOSAL_USAGE_ACK_REQUIRED",
    );
    permit.record_accepted_turn("turn-1").unwrap();
    error_is(
        record("session-2", "turn-1", token_totals(9, 4)),
        "MISSION_PROPOSAL_USAGE_IDENTITY_MISMATCH",
    );
    error_is(
        record("session-1", "turn-2", token_totals(9, 4)),
        "MISSION_PROPOSAL_USAGE_ACK_REQUIRED",
    );
    error_is(
        permit.seal_live_usage("session-1", "turn-1", &answer),
        "MISSION_PROPOSAL_USAGE_MISSING_OR_CHANGED",
    );
    record("session-1", "turn-1", token_totals(9, 4)).unwrap();
    record("session-1", "turn-1", token_totals(9, 4)).unwrap();
    error_is(
        record("session-1", "turn-1", token_totals(8, 5)),
        "MISSION_PROPOSAL_USAGE_CONFLICT",
    );
    record("session-1", "turn-1", token_totals(18, 8)).unwrap();
    assert!(ledger
        .mission_proposal_readback(&binding.run_id, &binding.step_id, 1)
        .unwrap()
        .unwrap()
        .usage
        .is_none());
    assert!(ledger.release_run_lease(&binding.run_id, &owner).unwrap());
    error_is(
        permit.seal_live_usage("session-1", "turn-1", &answer),
        "MISSION_PROPOSAL_ACTIVE_LEASE_REQUIRED",
    );
    assert!(ledger
        .mission_proposal_readback(&binding.run_id, &binding.step_id, 1)
        .unwrap()
        .unwrap()
        .usage
        .is_none());
}

fn error_is<T>(result: Result<T, Box<dyn Error>>, code: &str) {
    match result {
        Ok(_) => panic!("expected {code}"),
        Err(error) => assert_eq!(error.to_string(), code),
    }
}

fn only_observed(
    ledger: &LocalRunLedger,
    binding: &MissionProposalBinding,
    owner: &str,
) -> MissionProposalObservation {
    match ledger.reserve_mission_proposal(binding, owner).unwrap() {
        MissionProposalAdmission::Observed(receipt) => receipt,
        MissionProposalAdmission::First(_) => panic!("unexpected second send permit"),
    }
}

#[test]
fn contenders_get_one_permit_with_binding_and_native_input_conflicts() {
    let fixture = FixtureDir::create();
    let ledger = fixture.ledger("runs.sqlite3");
    let binding = binding();
    let owner = establish(&ledger, &binding);
    let start = Barrier::new(8);
    let results = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..8 {
            handles.push(scope.spawn(|| {
                // Distinct handles/connections to the same durable DB.
                let contender = ledger.clone();
                start.wait();
                matches!(
                    contender
                        .reserve_mission_proposal(&binding, &owner)
                        .unwrap(),
                    MissionProposalAdmission::First(_)
                )
            }));
        }
        handles
            .into_iter()
            .map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|granted| **granted).count(), 1);

    let mut drift = binding.clone();
    drift.model = "different-model".into();
    error_is(
        ledger.reserve_mission_proposal(&drift, &owner),
        "MISSION_PROPOSAL_BINDING_CONFLICT",
    );

    let mut other = binding.clone();
    other.run_id = "other_run".into();
    let other_owner = establish(&ledger, &other);
    error_is(
        ledger.reserve_mission_proposal(&other, &other_owner),
        "MISSION_PROPOSAL_NATIVE_INPUT_ALREADY_BOUND",
    );
    assert_eq!(ledger.observe_mission_proposal(&other).unwrap(), None);
}

#[test]
fn freeze_spends_permit_and_never_projects_replacement_or_owner() {
    let fixture = FixtureDir::create();
    let ledger = fixture.ledger("runs.sqlite3");
    let binding = binding();
    let owner = establish(&ledger, &binding);
    let permit = sent(&ledger, &binding, &owner);
    let prepared = only_observed(&ledger, &binding, &owner);
    assert_eq!(prepared.terminal_sha256, None);
    assert_eq!(prepared.target_sha256, None);
    assert_eq!(prepared.accepted_turn_id, None);
    let expected_terminal = sha256(b"verified native stream");
    let frozen = permit
        .freeze(&terminal(&binding, &expected_terminal, BODY))
        .unwrap();
    assert_eq!(frozen.binding_sha256, prepared.binding_sha256);
    assert_eq!(
        frozen.terminal_sha256.as_deref(),
        Some(expected_terminal.as_str())
    );
    assert_eq!(frozen.target_sha256, Some(sha256(BODY.as_bytes())));
    assert_eq!(frozen.accepted_turn_id.as_deref(), Some("turn-1"));
    assert_eq!(only_observed(&ledger, &binding, ""), frozen);
    assert_eq!(
        ledger
            .observe_mission_proposal_by_attempt(&binding.run_id, &binding.step_id, 1)
            .unwrap(),
        Some(frozen)
    );
    let read = ledger.mission_proposal_read_connection().unwrap();
    assert!(read
        .execute("DELETE FROM private_mission_proposals_v1", [])
        .is_err());
    let stored: Vec<u8> = read
        .query_row(
            "SELECT replacement FROM private_mission_proposals_v1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, BODY.as_bytes());
    let outward = json!({"run":ledger.get_run(&binding.run_id).unwrap(),
        "runtime_events":ledger.list_events(&binding.run_id).unwrap()})
    .to_string();
    for internal in [
        BODY.trim(),
        &owner,
        &binding.native_input_id,
        &binding.native_session_id,
    ] {
        assert!(!outward.contains(internal));
    }
    let projection_count: i64 = read
        .query_row("SELECT COUNT(*) FROM projection_outbox", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(projection_count, 0);
}

#[test]
fn ack_persists_same_turn_and_rejects_conflicting_ack_or_terminal() {
    let fixture = FixtureDir::create();
    let ledger = fixture.ledger("runs.sqlite3");
    let binding = binding();
    let owner = establish(&ledger, &binding);
    let permit = sent(&ledger, &binding, &owner);
    permit.record_accepted_turn("turn-1").unwrap();
    permit.record_accepted_turn("turn-1").unwrap();
    error_is(
        permit.record_accepted_turn("another-turn"),
        "MISSION_PROPOSAL_TURN_OR_OWNERSHIP_CHANGED",
    );
    let reopened = fixture.ledger("runs.sqlite3");
    let recovered = reopened
        .mission_proposal_readback(&binding.run_id, &binding.step_id, binding.attempt)
        .unwrap()
        .unwrap();
    assert!(recovered.binding == binding);
    assert_eq!(
        recovered.observation.accepted_turn_id.as_deref(),
        Some("turn-1")
    );
    assert_eq!(recovered.observation.terminal_sha256, None);
    assert_eq!(
        only_observed(&reopened, &binding, &owner),
        recovered.observation
    );

    let digest = sha256(b"terminal");
    let mut mismatched = terminal(&binding, &digest, BODY);
    mismatched.native_turn_id = "another-turn";
    error_is(
        permit.freeze(&mismatched),
        "MISSION_PROPOSAL_FROZEN_OR_OWNERSHIP_CHANGED",
    );
    assert_eq!(
        only_observed(&reopened, &binding, &owner),
        recovered.observation
    );
}

#[test]
fn restart_readback_rejects_inconsistent_native_identity() {
    let fixture = FixtureDir::create();
    let ledger = fixture.ledger("runs.sqlite3");
    let binding = binding();
    let owner = establish(&ledger, &binding);
    let _permit = first(&ledger, &binding, &owner);
    ledger
        .connection()
        .unwrap()
        .execute(
            "UPDATE private_mission_proposals_v1 SET native_input_id='other-request'",
            [],
        )
        .unwrap();
    error_is(
        ledger.mission_proposal_readback(&binding.run_id, &binding.step_id, binding.attempt),
        "MISSION_PROPOSAL_RECEIPT_CORRUPT",
    );
    error_is(
        ledger.reserve_mission_proposal(&binding, &owner),
        "MISSION_PROPOSAL_BINDING_CONFLICT",
    );
}

#[test]
fn rejected_or_uncertain_send_has_no_second_permit() {
    let fixture = FixtureDir::create();
    for (case, expected) in [
        ("wrong-bytes", "MISSION_PROPOSAL_INPUT_MISMATCH"),
        ("uncertain", "uncertain transport"),
        ("canceled", "MISSION_PROPOSAL_ACTIVE_LEASE_REQUIRED"),
    ] {
        let ledger = fixture.ledger(&format!("runs-{case}.sqlite3"));
        let binding = binding();
        let owner = establish(&ledger, &binding);
        let permit = first(&ledger, &binding, &owner);
        if case == "canceled" {
            let mut state = run(&binding);
            state.status = LocalRunStatus::Canceled;
            state.steps[0].status = LocalStepStatus::Canceled;
            ledger.save_run(&state).unwrap();
        }
        let exact_bytes = if case == "wrong-bytes" {
            b"substitute"
        } else {
            EXACT_INPUT
        };
        let mut invoked = 0;
        error_is(
            permit.send_once(exact_bytes, |bytes| {
                invoked += 1;
                assert_eq!(bytes, EXACT_INPUT);
                Err::<(), _>("uncertain transport".into())
            }),
            expected,
        );
        assert_eq!(invoked, usize::from(case == "uncertain"));
        assert_eq!(only_observed(&ledger, &binding, &owner).target_sha256, None);
    }
}

#[test]
fn invalid_or_oversized_terminal_never_reauthorizes() {
    let fixture = FixtureDir::create();
    let terminal_hash = sha256(b"verified native stream");
    let large = "ƒ".repeat(MAX_REPLACEMENT / 2 + 1);
    for (i, field) in [
        "instance",
        "session",
        "input",
        "model",
        "path",
        "base",
        "terminal-digest",
        "too-large",
        "nul",
        "unchanged",
    ]
    .into_iter()
    .enumerate()
    {
        let ledger = fixture.ledger(&format!("runs-{i}.sqlite3"));
        let binding = binding();
        let owner = establish(&ledger, &binding);
        let permit = sent(&ledger, &binding, &owner);
        let mut invalid = terminal(&binding, &terminal_hash, BODY);
        match field {
            "instance" => invalid.instance_id = "other",
            "session" => invalid.native_session_id = "other",
            "input" => invalid.native_input_id = "other",
            "model" => invalid.model = "other",
            "path" => invalid.relative_file = "src/other.ts",
            "base" => invalid.base_sha256 = &terminal_hash,
            "terminal-digest" => invalid.terminal_sha256 = "not-a-hash",
            "too-large" => invalid.replacement = &large,
            "nul" => invalid.replacement = "invalid\0text",
            "unchanged" => invalid.replacement = "original animation body\n",
            _ => unreachable!(),
        }
        error_is(
            permit.freeze(&invalid),
            if field == "unchanged" {
                "MISSION_PROPOSAL_NO_CHANGE"
            } else {
                "MISSION_PROPOSAL_TERMINAL_INVALID"
            },
        );
        assert_eq!(
            only_observed(&ledger, &binding, &owner).target_sha256,
            None,
            "{field}"
        );
    }
}

#[test]
fn freeze_rechecks_replaced_or_expired_owner_cancel_and_uncertain_hold_event() {
    let fixture = FixtureDir::create();
    let terminal_hash = sha256(b"verified native stream");
    for case in [
        "replaced",
        "expired",
        "canceled",
        "waiting-step",
        "uncertain-event",
    ] {
        let ledger = fixture.ledger(&format!("runs-{case}.sqlite3"));
        let binding = binding();
        let owner = establish(&ledger, &binding);
        let permit = sent(&ledger, &binding, &owner);
        let expected = match case {
            "replaced" => {
                let new_owner = new_run_lease_owner();
                assert!(ledger.release_run_lease(&binding.run_id, &owner).unwrap());
                assert!(ledger
                    .acquire_run_lease(&binding.run_id, &new_owner, 300)
                    .unwrap());
                assert_eq!(
                    only_observed(&ledger, &binding, &new_owner).target_sha256,
                    None
                );
                "MISSION_PROPOSAL_ACTIVE_LEASE_REQUIRED"
            }
            "expired" => {
                ledger
                    .connection()
                    .unwrap()
                    .execute(
                        "UPDATE local_run_leases SET expires_at=0 WHERE run_id=?1",
                        params![binding.run_id],
                    )
                    .unwrap();
                "MISSION_PROPOSAL_ACTIVE_LEASE_REQUIRED"
            }
            "canceled" => {
                let mut state = run(&binding);
                state.status = LocalRunStatus::Canceled;
                state.steps[0].status = LocalStepStatus::Canceled;
                ledger.save_run(&state).unwrap();
                "MISSION_PROPOSAL_ACTIVE_LEASE_REQUIRED"
            }
            "waiting-step" => {
                let mut state = run(&binding);
                state.steps[0].status = LocalStepStatus::Waiting;
                ledger.save_run(&state).unwrap();
                "MISSION_PROPOSAL_ACTIVE_ATTEMPT_REQUIRED"
            }
            "uncertain-event" => {
                // This event is intentionally written before updating the run:
                // the recovery process could die in that transaction gap.
                event(
                    &ledger,
                    &binding,
                    RuntimeEventType::Error,
                    json!({
                       "runtime_attempt": binding.attempt, "delivery_state": "uncertain"
                    }),
                );
                "MISSION_PROPOSAL_DELIVERY_BOUNDARY_REQUIRED"
            }
            _ => unreachable!(),
        };
        error_is(
            permit.freeze(&terminal(&binding, &terminal_hash, BODY)),
            expected,
        );
        assert_eq!(
            only_observed(&ledger, &binding, &owner).target_sha256,
            None,
            "{case}"
        );
    }
}

#[test]
fn reserve_refuses_inherited_generic_ambiguous_or_finished_boundaries() {
    let fixture = FixtureDir::create();
    for case in [
        "marked",
        "generic",
        "legacy",
        "duplicate",
        "completed",
        "uncertain",
    ] {
        let ledger = fixture.ledger(&format!("runs-{case}.sqlite3"));
        let binding = binding();
        let owner = establish(&ledger, &binding);
        match case {
            "marked" => started(&ledger, &binding, &owner),
            "generic" => event(
                &ledger,
                &binding,
                RuntimeEventType::ToolStarted,
                json!({"runtime_attempt":binding.attempt}),
            ),
            "legacy" => {
                event(&ledger, &binding, RuntimeEventType::ToolStarted, json!({}));
                started(&ledger, &binding, &owner);
            }
            "duplicate" => {
                started(&ledger, &binding, &owner);
                started(&ledger, &binding, &owner);
            }
            "completed" => {
                started(&ledger, &binding, &owner);
                event(
                    &ledger,
                    &binding,
                    RuntimeEventType::ToolCompleted,
                    json!({"runtime_attempt":binding.attempt}),
                );
            }
            "uncertain" => {
                started(&ledger, &binding, &owner);
                let mut state = run(&binding);
                assert!(ledger.hold_uncertain_mission_delivery(&mut state).unwrap());
                assert!(state.awaits_delivery_reconciliation());
            }
            _ => unreachable!(),
        }
        let result = ledger.reserve_mission_proposal(&binding, &owner);
        if case == "uncertain" {
            error_is(result, "MISSION_PROPOSAL_ACTIVE_LEASE_REQUIRED");
        } else {
            error_is(result, "MISSION_PROPOSAL_DELIVERY_BOUNDARY_REQUIRED");
        }
        if case == "generic" {
            assert_eq!(ledger.observe_mission_proposal(&binding).unwrap(), None);
        } else {
            error_is(
                ledger.observe_mission_proposal(&binding),
                "MISSION_PROPOSAL_RECEIPT_MISSING_AFTER_START",
            );
        }
    }
}

#[test]
fn reservation_rolls_back_start_and_sequence_when_outbox_insert_fails() {
    let fixture = FixtureDir::create();
    let ledger = fixture.ledger("atomic-reservation.sqlite3");
    let binding = binding();
    let owner = establish(&ledger, &binding);
    let db = ledger.connection().unwrap();
    db.execute_batch(
        "CREATE TRIGGER test_reject_private_outbox
         BEFORE INSERT ON private_mission_proposals_v1
         BEGIN SELECT RAISE(ABORT,'fixture rejects outbox insert'); END;",
    )
    .unwrap();

    error_is(
        ledger.reserve_mission_proposal(&binding, &owner),
        "fixture rejects outbox insert",
    );
    let reopened = fixture.ledger("atomic-reservation.sqlite3");
    assert!(reopened.list_events(&binding.run_id).unwrap().is_empty());
    assert!(reopened
        .observe_mission_proposal(&binding)
        .unwrap()
        .is_none());
    let sequences: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM runtime_sequence_allocations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(sequences, 0);

    db.execute_batch("DROP TRIGGER test_reject_private_outbox")
        .unwrap();
    assert!(ledger.release_run_lease(&binding.run_id, &owner).unwrap());
    let new_owner = new_run_lease_owner();
    assert!(ledger
        .acquire_run_lease(&binding.run_id, &new_owner, 300)
        .unwrap());
    error_is(
        ledger.reserve_mission_proposal(&binding, &owner),
        "MISSION_PROPOSAL_ACTIVE_LEASE_REQUIRED",
    );
    let _permit = first(&ledger, &binding, &new_owner);
    let events = reopened.list_events(&binding.run_id).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, RuntimeEventType::ToolStarted);
    assert_eq!(events[0].sequence, 1);
    assert_eq!(events[0].payload["delivery_mode"], "private_proposal_v1");
    assert!(reopened
        .observe_mission_proposal(&binding)
        .unwrap()
        .is_some());
}

#[test]
fn successor_cannot_admit_inherited_dispatch_marker_before_hold() {
    let fixture = FixtureDir::create();
    let ledger = fixture.ledger("runs.sqlite3");
    let binding = binding();
    let owner = establish(&ledger, &binding);
    started(&ledger, &binding, &owner);
    assert!(ledger.release_run_lease(&binding.run_id, &owner).unwrap());
    let next_owner = new_run_lease_owner();
    assert!(ledger
        .acquire_run_lease(&binding.run_id, &next_owner, 300)
        .unwrap());
    error_is(
        ledger.reserve_mission_proposal(&binding, &next_owner),
        "MISSION_PROPOSAL_DELIVERY_BOUNDARY_REQUIRED",
    );
    // Writing another start cannot make the inherited attempt safe.
    started(&ledger, &binding, &next_owner);
    error_is(
        ledger.reserve_mission_proposal(&binding, &next_owner),
        "MISSION_PROPOSAL_DELIVERY_BOUNDARY_REQUIRED",
    );
    error_is(
        ledger.observe_mission_proposal(&binding),
        "MISSION_PROPOSAL_RECEIPT_MISSING_AFTER_START",
    );
}

#[test]
fn orphaned_private_start_has_no_unsent_projection_or_new_permit() {
    let fixture = FixtureDir::create();
    let ledger = fixture.ledger("orphan.sqlite3");
    let binding = binding();
    let owner = establish(&ledger, &binding);
    let _sent = sent(&ledger, &binding, &owner);
    ledger
        .connection()
        .unwrap()
        .execute("DELETE FROM private_mission_proposals_v1", [])
        .unwrap();
    error_is(
        ledger.mission_proposal_readback(&binding.run_id, &binding.step_id, binding.attempt),
        "MISSION_PROPOSAL_RECEIPT_MISSING_AFTER_START",
    );
    error_is(
        ledger.reserve_mission_proposal(&binding, &owner),
        "MISSION_PROPOSAL_DELIVERY_BOUNDARY_REQUIRED",
    );
    assert!(ledger
        .mission_proposal_readback(&binding.run_id, &binding.step_id, binding.attempt + 1)
        .unwrap()
        .is_none());
}

#[test]
fn legacy_binding_has_no_physical_write_authority() {
    let mut binding = binding();
    let legacy = binding.encoded().unwrap();
    assert!(!legacy.contains("pinned_scope_sha256"));
    let recovered: MissionProposalBinding = serde_json::from_str(&legacy).unwrap();
    assert_eq!(recovered.encoded().unwrap(), legacy);
    binding.pinned_scope_sha256 = Some(sha256(b"physical"));
    error_is(binding.encoded(), "MISSION_PROPOSAL_BINDING_INVALID");
}

fn sparse_fixture() -> (MissionProposalBinding, FrozenBatch) {
    let mut binding = binding();
    let scope = sha256(b"frozen scope");
    binding.relative_file.clear();
    binding.base_sha256.clear();
    binding.scope_sha256 = Some(scope.clone());
    let answer = sha256(b"native sparse final");
    let files = ["a.rs", "b.rs"].map(|name| {
        json!({
            "path":name, "base_bytes":4, "base_sha256":sha256(b"old\n"),
            "target_bytes":4, "target_sha256":sha256(b"new\n"),
            "edits":[{"start_byte":0,"end_byte":3,"replacement":"new"}]
        })
    });
    // Serialize through the types to establish field order for the canonical
    // decoder; the stored string itself is never built from unordered values.
    let batch: FrozenBatch = serde_json::from_value(json!({
        "schema":"himind.mission.sparse_edits.v1",
        "scope_sha256":scope,"answer_sha256":answer,"files":files
    }))
    .unwrap();
    assert!(batch.encode_receipt().is_some());
    (binding, batch)
}

#[test]
fn sparse_recipe_rejects_different_scope_unsealed_answer_and_legacy_writer() {
    for case in ["different_scope", "unsealed", "wrong_answer", "legacy"] {
        let fixture = FixtureDir::create();
        let ledger = fixture.ledger("runs.sqlite3");
        let (mut binding, batch) = sparse_fixture();
        if case == "different_scope" {
            binding.scope_sha256 = Some(sha256(b"another scope"));
        }
        let owner = establish(&ledger, &binding);
        let permit = sent(&ledger, &binding, &owner);
        permit.record_accepted_turn("turn-1").unwrap();
        permit
            .record_live_usage("session-1", "turn-1", token_totals(9, 4))
            .unwrap();
        if case != "unsealed" {
            permit
                .seal_live_usage("session-1", "turn-1", &sha256(b"wrong answer"))
                .unwrap();
        }
        if case == "legacy" {
            error_is(
                permit.freeze(&terminal(&binding, &sha256(b"legacy"), BODY)),
                "MISSION_PROPOSAL_TERMINAL_INVALID",
            );
        } else {
            error_is(
                permit.freeze_sparse("turn-1", &batch),
                match case {
                    "different_scope" => "MISSION_SPARSE_SCOPE_OR_TURN_MISMATCH",
                    _ => "MISSION_SPARSE_NATIVE_TERMINAL_REQUIRED",
                },
            );
        }
        assert!(only_observed(&ledger, &binding, &owner)
            .terminal_sha256
            .is_none());
    }
}

#[test]
fn corrupt_sparse_receipt_is_never_treated_as_resendable_or_recoverable() {
    for case in [
        "body",
        "rehashed_child",
        "usage",
        "missing_row",
        "missing_table",
    ] {
        let fixture = FixtureDir::create();
        let ledger = fixture.ledger("runs.sqlite3");
        let (binding, batch) = sparse_fixture();
        let owner = establish(&ledger, &binding);
        let permit = sent(&ledger, &binding, &owner);
        permit.record_accepted_turn("turn-1").unwrap();
        permit
            .record_live_usage("session-1", "turn-1", token_totals(9, 4))
            .unwrap();
        permit
            .seal_live_usage("session-1", "turn-1", batch.answer_sha256())
            .unwrap();
        permit.freeze_sparse("turn-1", &batch).unwrap();
        let conn = Connection::open(ledger.path()).unwrap();
        if case == "rehashed_child" {
            let body = batch
                .encode_receipt()
                .unwrap()
                .replace("\"replacement\":\"new\"", "\"replacement\":\"bad\"");
            assert!(FrozenBatch::decode_receipt(&body).is_some());
            conn.execute(
                "UPDATE private_mission_sparse_batches_v1 SET body_json=?1,body_sha256=?2",
                params![body, sha256(body.as_bytes())],
            )
            .unwrap();
        } else {
            let sql = match case {
                "body" => "UPDATE private_mission_sparse_batches_v1 SET body_json='{}'",
                "usage" => "UPDATE private_mission_proposal_usage_v1 SET proposal_sha256=NULL",
                "missing_row" => "DELETE FROM private_mission_sparse_batches_v1",
                "missing_table" => "DROP TABLE private_mission_sparse_batches_v1",
                _ => unreachable!(),
            };
            conn.execute(sql, []).unwrap();
        }
        assert!(ledger.observe_mission_proposal(&binding).is_err());
        assert!(ledger
            .mission_proposal_readback(&binding.run_id, &binding.step_id, 1)
            .is_err());
        assert!(ledger.reserve_mission_proposal(&binding, &owner).is_err());
        if case == "missing_table" {
            // On the first write connection in a new process, bootstrap
            // recreates the table. The old attempt must still fail closed.
            super::super::initialize_schema(&conn).unwrap();
            error_is(
                ledger.observe_mission_proposal(&binding),
                "MISSION_SPARSE_RECEIPT_CORRUPT",
            );
            error_is(
                ledger.reserve_mission_proposal(&binding, &owner),
                "MISSION_SPARSE_RECEIPT_CORRUPT",
            );
        }
    }
}

#[test]
fn failed_sparse_insert_does_not_leave_half_frozen_receipt() {
    let fixture = FixtureDir::create();
    let ledger = fixture.ledger("runs.sqlite3");
    let (binding, batch) = sparse_fixture();
    let owner = establish(&ledger, &binding);
    let permit = sent(&ledger, &binding, &owner);
    permit.record_accepted_turn("turn-1").unwrap();
    permit
        .record_live_usage("session-1", "turn-1", token_totals(9, 4))
        .unwrap();
    permit
        .seal_live_usage("session-1", "turn-1", batch.answer_sha256())
        .unwrap();
    Connection::open(ledger.path())
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER deny_sparse_insert BEFORE INSERT ON private_mission_sparse_batches_v1
             BEGIN SELECT RAISE(ABORT, 'test interrupted insert'); END;",
        )
        .unwrap();
    assert!(permit.freeze_sparse("turn-1", &batch).is_err());
    let readback = ledger
        .mission_proposal_readback(&binding.run_id, &binding.step_id, binding.attempt)
        .unwrap()
        .unwrap();
    assert!(readback.frozen_sparse.is_none());
    assert!(readback.usage.is_some());
    let observed = only_observed(&ledger, &binding, &owner);
    assert_eq!(observed.accepted_turn_id.as_deref(), Some("turn-1"));
    assert!(observed.terminal_sha256.is_none());
    assert!(observed.target_sha256.is_none());
}

#[test]
fn roundtrip_after_real_owner_process_exit_prepared_and_frozen() {
    let fixture = FixtureDir::create();
    for phase in [
        "prepared",
        "acknowledged",
        "usage_prefix",
        "usage_sealed",
        "frozen",
        "sparse_frozen",
    ] {
        let binding = if phase == "sparse_frozen" {
            sparse_fixture().0
        } else {
            binding()
        };
        let process = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                &format!(
                    "{}::receipt_child_exit",
                    module_path!().split_once("::").unwrap().1
                ),
            ])
            .env(CHILD_DIR, &fixture.0)
            .env(CHILD_PHASE, phase)
            .output()
            .unwrap();
        assert_eq!(
            process.status.code(),
            Some(37),
            "{} {}",
            String::from_utf8_lossy(&process.stdout),
            String::from_utf8_lossy(&process.stderr)
        );
        let ledger = fixture.ledger(&format!("{phase}.sqlite3"));
        let digest_only = ledger
            .observe_mission_proposal_by_attempt(&binding.run_id, &binding.step_id, 1)
            .unwrap()
            .unwrap();
        assert_eq!(
            digest_only,
            ledger.observe_mission_proposal(&binding).unwrap().unwrap()
        );
        assert_eq!(
            digest_only,
            only_observed(&ledger, &binding, &new_run_lease_owner())
        );
        let recovered = ledger
            .mission_proposal_readback(&binding.run_id, &binding.step_id, binding.attempt)
            .unwrap()
            .unwrap();
        assert!(recovered.binding == binding);
        assert_eq!(
            recovered.observation.accepted_turn_id.as_deref(),
            (phase != "prepared").then_some("turn-1")
        );
        if phase == "usage_sealed" || phase == "sparse_frozen" {
            let usage = recovered.usage.unwrap();
            assert_eq!(usage.native_turn_id, "turn-1");
            let answer = if phase == "usage_sealed" {
                sha256(b"native final")
            } else {
                let batch = recovered.frozen_sparse.as_ref().unwrap();
                assert_eq!(
                    batch.scope_sha256(),
                    binding.scope_sha256.as_deref().unwrap()
                );
                assert_eq!(
                    digest_only.target_sha256,
                    Some(sha256(batch.encode_receipt().unwrap().as_bytes()))
                );
                batch.answer_sha256().into()
            };
            assert_eq!(usage.proposal_sha256, answer);
            assert_eq!(usage.totals, token_totals(18, 8));
        } else {
            assert!(recovered.usage.is_none());
        }
        if phase == "frozen" {
            assert_eq!(digest_only.target_sha256, Some(sha256(BODY.as_bytes())));
        } else if phase != "sparse_frozen" {
            assert_eq!(digest_only.target_sha256, None);
        }
    }
}

#[test]
#[ignore = "launched only as the abrupt child in the parent restart test"]
fn receipt_child_exit() {
    let dir = std::env::var_os(CHILD_DIR).expect("test child directory");
    let phase = std::env::var(CHILD_PHASE).expect("test child phase");
    assert!(matches!(
        phase.as_str(),
        "prepared" | "acknowledged" | "usage_prefix" | "usage_sealed" | "frozen" | "sparse_frozen"
    ));
    let ledger = LocalRunLedger::new(Path::new(&dir).join(format!("{phase}.sqlite3")));
    let sparse = (phase == "sparse_frozen").then(sparse_fixture);
    let binding = sparse
        .as_ref()
        .map(|(binding, _)| binding.clone())
        .unwrap_or_else(binding);
    let owner = establish(&ledger, &binding);
    let permit = first(&ledger, &binding, &owner);
    if phase != "prepared" {
        let (permit, ()) = permit.send_once(EXACT_INPUT, |_| Ok(())).unwrap();
        permit.record_accepted_turn("turn-1").unwrap();
        if matches!(
            phase.as_str(),
            "usage_prefix" | "usage_sealed" | "sparse_frozen"
        ) {
            permit
                .record_live_usage("session-1", "turn-1", token_totals(9, 4))
                .unwrap();
            permit
                .record_live_usage("session-1", "turn-1", token_totals(18, 8))
                .unwrap();
        }
        if phase == "usage_sealed" {
            let answer = sha256(b"native final");
            permit
                .seal_live_usage("session-1", "turn-1", &answer)
                .unwrap();
            permit
                .seal_live_usage("session-1", "turn-1", &answer)
                .unwrap();
            error_is(
                permit.seal_live_usage("session-1", "turn-1", &sha256(b"other")),
                "MISSION_PROPOSAL_USAGE_MISSING_OR_CHANGED",
            );
            error_is(
                permit.record_live_usage("session-1", "turn-1", token_totals(19, 9)),
                "MISSION_PROPOSAL_USAGE_CONFLICT",
            );
        }
        if let Some((_, batch)) = sparse {
            permit
                .seal_live_usage("session-1", "turn-1", batch.answer_sha256())
                .unwrap();
            permit.freeze_sparse("turn-1", &batch).unwrap();
        } else if phase == "frozen" {
            permit
                .freeze(&terminal(
                    &binding,
                    &sha256(b"verified native stream"),
                    BODY,
                ))
                .unwrap();
        }
    }
    // No unwinding, explicit shutdown, run-owner release, or status update.
    std::process::exit(37);
}

#[test]
fn read_only_lookup_does_not_bootstrap_old_schema_but_normal_open_adds_table() {
    let fixture = FixtureDir::create();
    let ledger = fixture.ledger("runs.sqlite3");
    assert!(ledger.observe_mission_proposal(&binding()).is_err());
    assert!(!ledger.path().exists());
    let old = Connection::open(ledger.path()).unwrap();
    // Emulate a v8 ledger whose existing migration is already marked applied.
    super::super::initialize_schema(&old).unwrap();
    old.execute("DROP TABLE private_mission_sparse_batches_v1", [])
        .unwrap();
    old.execute("DROP TABLE private_mission_proposal_usage_v1", [])
        .unwrap();
    old.execute("DROP TABLE private_mission_proposals_v1", [])
        .unwrap();
    drop(old);
    assert!(ledger.observe_mission_proposal(&binding()).is_err());
    assert!(ledger.get_run("missing").unwrap().is_none());
    let binding = binding();
    let owner = establish(&ledger, &binding);
    let permit = sent(&ledger, &binding, &owner);
    permit.record_accepted_turn("turn-1").unwrap();
    permit
        .record_live_usage("session-1", "turn-1", token_totals(9, 4))
        .unwrap();
    assert!(ledger
        .mission_proposal_readback(&binding.run_id, &binding.step_id, 1)
        .unwrap()
        .unwrap()
        .usage
        .is_none());
}
