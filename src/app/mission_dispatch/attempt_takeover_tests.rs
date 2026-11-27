//! Isolated exact-attempt takeover regressions. The shared send fixture never
//! starts a model: one reserved callback is canceled before its ACK arrives.
use super::*;
use crate::agent_core_contracts::{LocalRun, LocalRunStatus};
use crate::capability::types::{InvocationContext, InvocationSource};
use crate::mission::{MissionAttemptTakeover, MissionStore, MissionTaskSpec, MissionView};
use crate::runtime::process::codex_test_support::Environment;
use crate::store::local_runs::mission_proposals::{self, MissionProposalAdmission};
use crate::store::local_runs::LocalRunLedger;
use rusqlite::{params, types::ValueRef, Connection};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::path::PathBuf;

const HOLD: &str = "MISSION_ATTEMPT_MANUAL_TAKEOVER_REQUIRED";
const EVENT: &str = "mission_attempt_takeover_recorded";

pub(super) struct CanceledAfterSend {
    ledger: LocalRunLedger,
    pub(super) calls: Cell<usize>,
    plan_sha256: String,
}

impl WorkflowStepExecutor for CanceledAfterSend {
    fn uses_private_mission_delivery(&self) -> bool {
        true
    }

    fn execute(
        &self,
        _: &WorkflowPackage,
        _: &WorkflowStep,
        _: &Value,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        panic!("private fixture must enter with an exact runner lease");
    }

    fn execute_attempt(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
        attempt: &WorkflowStepAttempt<'_>,
    ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
        let run = attempt.require_active(&self.ledger, package, step, input)?;
        let exact = b"fixture native message";
        let mut binding = mission_proposals::tests::binding();
        binding.run_id = run.run_id.clone();
        binding.step_id = step.id.clone();
        binding.mission_id = package
            .id
            .strip_prefix("com.himind.mission.")
            .unwrap()
            .into();
        binding.mission_plan_sha256 = self.plan_sha256.clone();
        binding.workspace_ref = run.workspace_ref.clone();
        binding.workflow_plan_digest = run.execution_plan.as_ref().unwrap().plan_digest.clone();
        binding.provider = run.runtime_provider.clone();
        binding.input_sha256 = format!("{:x}", Sha256::digest(exact));
        let MissionProposalAdmission::First(permit) =
            attempt.reserve_private_mission_proposal(&binding)?
        else {
            panic!("the fixture must reserve once");
        };
        let _: (_, ()) = permit.send_once(exact, |_| {
            self.calls.set(self.calls.get() + 1);
            WorkflowRunner::with_ledger(self.ledger.clone()).cancel(run, "operator stop")?;
            Err("fixture did not receive an ACK".into())
        })?;
        unreachable!()
    }
}

pub(super) struct CanceledPrivateSend {
    pub(super) store: MissionStore,
    pub(super) mission: MissionView,
    pub(super) task: MissionTaskSpec,
    pub(super) package: WorkflowPackage,
    pub(super) ledger: LocalRunLedger,
    pub(super) runner: WorkflowRunner,
    pub(super) queued: LocalRun,
    pub(super) input: Value,
    pub(super) first: Value,
    pub(super) executor: CanceledAfterSend,
    root: PathBuf,
}

pub(super) fn with_canceled_private_send(test: impl FnOnce(CanceledPrivateSend)) {
    let _lock = crate::store::paths::test_env_lock();
    let env = Environment::new();
    let (store, mission, task, package) = super::tests::cli_mission(&env.root);
    let ledger = LocalRunLedger::open_default().unwrap();
    let runner = WorkflowRunner::with_ledger(ledger.clone());
    let executor = CanceledAfterSend {
        ledger: ledger.clone(),
        calls: Cell::new(0),
        plan_sha256: mission.plan_sha256.clone(),
    };
    let input = json!({"workspace_root":env.root});
    let queued = runner
        .start("fixture", &package, "private-cancel-after-send", &input)
        .unwrap();
    store
        .begin_task_attempt(&mission.mission_id, &task.id, &queued.run_id)
        .unwrap();
    let first = super::execute_implementation_attempt_with_executor(
        &store,
        &mission,
        &task,
        &package,
        &input,
        &runner,
        queued.clone(),
        &executor,
    )
    .unwrap();
    test(CanceledPrivateSend {
        store,
        mission,
        task,
        package,
        ledger,
        runner,
        queued,
        input,
        first,
        executor,
        root: env.root.clone(),
    });
}

impl CanceledPrivateSend {
    fn mission_db(&self) -> Connection {
        Connection::open(crate::store::paths::agent_home().join("mission-runs.sqlite3")).unwrap()
    }

    fn ledger_db(&self) -> Connection {
        Connection::open(crate::store::paths::agent_home().join("local-runs.sqlite3")).unwrap()
    }

    fn request(&self) -> MissionAttemptTakeover {
        let receipt = self
            .ledger
            .mission_proposal_readback(&self.queued.run_id, &self.task.id, 1)
            .unwrap()
            .unwrap();
        MissionAttemptTakeover {
            schema_version: "mission.attempt.takeover.v1".into(),
            mission_id: self.mission.mission_id.clone(),
            request_id: "takeover-fixture-request".into(),
            expected_plan_revision: self.mission.plan_revision,
            expected_plan_sha256: self.mission.plan_sha256.clone(),
            task_id: self.task.id.clone(),
            run_id: self.queued.run_id.clone(),
            step_id: self.task.id.clone(),
            attempt: 1,
            expected_proposal_binding_sha256: receipt.observation.binding_sha256,
            reason: "Keep the exact unknown delivery for manual takeover".into(),
        }
    }

    fn actor(&self) -> InvocationContext {
        InvocationContext::new(InvocationSource::Mcp, "takeover-fixture")
    }

    fn receipt_count(&self) -> usize {
        self.mission_db()
            .query_row(
                "SELECT COUNT(*) FROM mission_events WHERE mission_id=?1 AND event_type=?2",
                params![self.mission.mission_id, EVENT],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn snapshot(&self, include_decisions: bool) -> Value {
        fn tables(db: &Connection, include_decisions: bool) -> Value {
            let names: Vec<String> = db.prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
            ).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
            let mut out = serde_json::Map::new();
            for name in names {
                if !include_decisions && matches!(name.as_str(), "mission_events" | "mission_meta")
                {
                    continue;
                }
                let mut statement = db
                    .prepare(&format!("SELECT * FROM \"{}\"", name.replace('"', "\"\"")))
                    .unwrap();
                let columns = statement.column_count();
                let mut rows: Vec<Value> = statement
                    .query_map([], |row| {
                        Ok(Value::Array(
                            (0..columns)
                                .map(|index| match row.get_ref(index).unwrap() {
                                    ValueRef::Null => Value::Null,
                                    ValueRef::Integer(value) => json!(value),
                                    ValueRef::Real(value) => json!(value),
                                    ValueRef::Text(value) => json!(String::from_utf8_lossy(value)),
                                    ValueRef::Blob(value) => json!(value),
                                })
                                .collect(),
                        ))
                    })
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                rows.sort_by_cached_key(Value::to_string);
                out.insert(name, json!(rows));
            }
            Value::Object(out)
        }
        json!({"mission":tables(&self.mission_db(), include_decisions),
            "ledger":tables(&self.ledger_db(), true),
            "workspace":std::fs::read(self.root.join("read.txt")).unwrap(),
            "sends":self.executor.calls.get()})
    }

    fn assert_rejected_unchanged(&self, request: &MissionAttemptTakeover) -> String {
        let before = self.snapshot(true);
        let error = self
            .store
            .record_attempt_takeover(request, &self.actor())
            .unwrap_err()
            .to_string();
        assert_eq!(
            self.snapshot(true),
            before,
            "rejected takeover partially wrote: {error}"
        );
        assert_eq!(self.executor.calls.get(), 1);
        error
    }

    fn seed_pending_result(&self) {
        let db = Connection::open(
            crate::scheduler::store_path().with_file_name("schedule-occurrences.sqlite3"),
        )
        .unwrap();
        db.execute_batch("CREATE TABLE scheduled_mission(id TEXT PRIMARY KEY,schedule_id TEXT,mission_id TEXT,status TEXT,frozen_target TEXT,result_json TEXT)").unwrap();
        db.execute("INSERT INTO scheduled_mission VALUES('takeover-occurrence','takeover-schedule',?1,'running',?2,'{}')",
            params![self.mission.mission_id, json!({"workspace_id":"takeover-workspace","input":{"project_id":"takeover-project"}}).to_string()]).unwrap();
    }

    fn assert_result_pending(&self) {
        let result =
            crate::scheduler::result_refs::resolve(&json!({"project_id":"takeover-project",
            "mission_id":self.mission.mission_id,"occurrence_id":"takeover-occurrence"}))
            .unwrap();
        assert_eq!(result["result_state"], "publication_pending");
        assert!(result.get("artifacts").is_none());
        assert!(result.get("checkpoint").is_none());
    }
}

#[test]
fn takeover_exact_replay_restart_and_conflicting_keys_preserve_original_facts() {
    with_canceled_private_send(|fixture| {
        fixture.seed_pending_result();
        fixture.assert_result_pending();
        let request = fixture.request();
        let before = fixture.snapshot(false);
        let original_events = fixture.snapshot(true)["mission"]["mission_events"]
            .as_array()
            .unwrap()
            .clone();
        let recorded = fixture
            .store
            .record_attempt_takeover(&request, &fixture.actor())
            .unwrap();
        assert_eq!(fixture.receipt_count(), 1);
        let after = fixture.snapshot(true);
        let recorded_events = after["mission"]["mission_events"].as_array().unwrap();
        assert_eq!(recorded_events.len(), original_events.len() + 1);
        for event in original_events {
            assert!(
                recorded_events.contains(&event),
                "an original event was overwritten"
            );
        }
        assert_eq!(
            fixture.snapshot(false),
            before,
            "acknowledgement must only append its decision"
        );
        let task = recorded
            .tasks
            .iter()
            .find(|task| task.spec.id == fixture.task.id)
            .unwrap();
        let resolution = task
            .attempt_resolution
            .as_ref()
            .expect("persistent exact attempt projection");
        assert_eq!(resolution.state, "manual_takeover_required");
        assert_eq!(resolution.delivery_state, "unknown");
        assert!(!resolution.automatic_retry_allowed);
        assert_eq!(resolution.run_id, fixture.queued.run_id);
        let event_id = resolution.event_id.clone();
        let after_first = fixture.snapshot(true);
        for _ in 0..2 {
            let reopened = MissionStore::open_default().unwrap();
            let replay = reopened
                .record_attempt_takeover(&request, &fixture.actor())
                .unwrap();
            assert_eq!(
                replay.tasks[0]
                    .attempt_resolution
                    .as_ref()
                    .unwrap()
                    .event_id,
                event_id
            );
            assert_eq!(fixture.snapshot(true), after_first);
        }
        let mut changed = request.clone();
        changed.reason.push_str(" changed");
        assert!(fixture
            .assert_rejected_unchanged(&changed)
            .contains("different values"));
        changed = request.clone();
        changed.request_id = "takeover-second-key".into();
        assert!(fixture
            .assert_rejected_unchanged(&changed)
            .contains("already exists"));
        assert_eq!(fixture.receipt_count(), 1);
        assert_eq!(
            fixture
                .ledger
                .get_run(&request.run_id)
                .unwrap()
                .unwrap()
                .status,
            LocalRunStatus::Canceled
        );
        assert_eq!(fixture.executor.calls.get(), 1);
        fixture.assert_result_pending();
    });
}

#[test]
fn takeover_stale_plan_revision_task_run_step_attempt_and_digest_refuse_without_writes() {
    with_canceled_private_send(|fixture| {
        for case in [
            "plan", "revision", "task", "run", "step", "attempt", "digest",
        ] {
            let mut request = fixture.request();
            match case {
                "plan" => request.expected_plan_sha256 = "0".repeat(64),
                "revision" => request.expected_plan_revision += 1,
                "task" => request.task_id = "another-task".into(),
                "run" => request.run_id = "another-run".into(),
                "step" => request.step_id = "another-step".into(),
                "attempt" => request.attempt += 1,
                "digest" => request.expected_proposal_binding_sha256 = "0".repeat(64),
                _ => unreachable!(),
            }
            let error = fixture.assert_rejected_unchanged(&request);
            assert!(!error.is_empty(), "case {case}");
            assert_eq!(fixture.receipt_count(), 0, "case {case}");
        }
    });
}

#[test]
fn takeover_provider_digest_and_canceled_index_payload_conflicts_refuse_without_writes() {
    for case in ["provider", "plan-digest", "payload-status", "index-status"] {
        with_canceled_private_send(|fixture| {
            let request = fixture.request();
            let db = fixture.ledger_db();
            match case {
                "provider" => db.execute("UPDATE local_runs SET payload_json=json_set(payload_json,'$.runtime_provider','personal.claude') WHERE run_id=?1", [&request.run_id]),
                "plan-digest" => db.execute("UPDATE local_runs SET payload_json=json_set(payload_json,'$.execution_plan.plan_digest',?2) WHERE run_id=?1", params![request.run_id,format!("sha256:{}", "0".repeat(64))]),
                "payload-status" => db.execute("UPDATE local_runs SET payload_json=json_set(payload_json,'$.status','failed') WHERE run_id=?1", [&request.run_id]),
                "index-status" => db.execute("UPDATE local_runs SET status='failed' WHERE run_id=?1", [&request.run_id]),
                _ => unreachable!(),
            }.unwrap();
            fixture.assert_rejected_unchanged(&request);
            assert_eq!(fixture.receipt_count(), 0, "case {case}");
        });
    }
}

#[test]
fn takeover_active_and_expired_owner_reservations_are_not_evicted() {
    for expires_at in [0_i64, i64::MAX] {
        with_canceled_private_send(|fixture| {
            let request = fixture.request();
            fixture.ledger_db().execute("INSERT INTO local_run_leases(run_id,owner,expires_at,heartbeat_at) VALUES(?1,'takeover-other-owner',?2,1)", params![request.run_id,expires_at]).unwrap();
            assert!(fixture
                .assert_rejected_unchanged(&request)
                .contains("owner reservation"));
            assert_eq!(fixture.receipt_count(), 0);
        });
    }
}

#[test]
fn takeover_conflicting_workspace_claim_is_not_rewritten() {
    for column in [
        "task_id",
        "run_id",
        "source_key",
        "execution_root",
        "missing",
    ] {
        with_canceled_private_send(|fixture| {
            let request = fixture.request();
            let sql = if column == "missing" {
                "DELETE FROM mission_workspace_claims WHERE mission_id=?1".into()
            } else {
                format!(
                    "UPDATE mission_workspace_claims SET {column}='takeover-conflict' WHERE mission_id=?1"
                )
            };
            let changed = fixture
                .mission_db()
                .execute(&sql, [&request.mission_id])
                .unwrap();
            assert_eq!(changed, 1, "fixture must retain original claim");
            fixture.assert_rejected_unchanged(&request);
            assert_eq!(fixture.receipt_count(), 0, "case {column}");
        });
    }
}

fn follow_up(
    fixture: &CanceledPrivateSend,
    parent: &str,
) -> crate::mission::follow_up::MissionFollowUpAdd {
    serde_json::from_value(json!({"schema_version":"mission.follow_up.add.v1",
        "mission_id":fixture.mission.mission_id,"expected_plan_sha256":fixture.mission.plan_sha256,
        "reason":"A failed ancestor must not bypass the exact native delivery hold",
        "tasks":[{"id":"takeover-repair","title":"Repair","objective":"Verify the existing request",
            "repair_of":parent,"depends_on":[],"read_paths":["read.txt"],"write_paths":[],
            "acceptance_criteria":["correct"],"required_checks":["node --test"]}]}))
    .unwrap()
}

#[test]
fn takeover_hold_survives_task_projection_faults_and_blocks_failed_ancestor_bypass() {
    for status in ["running", "failed", "canceled"] {
        with_canceled_private_send(|fixture| {
            let request = fixture.request();
            fixture
                .store
                .record_attempt_takeover(&request, &fixture.actor())
                .unwrap();
            let db = fixture.mission_db();
            let mut ancestor = fixture.task.clone();
            ancestor.id = "failed-ancestor".into();
            db.execute("INSERT INTO mission_tasks(mission_id,task_id,position,status,spec_json,attempt_run_id,updated_at) VALUES(?1,?2,2,'failed',?3,'older-failed-run','fixture')",
                params![request.mission_id, ancestor.id, serde_json::to_string(&ancestor).unwrap()]).unwrap();
            let mut work = fixture.task.clone();
            work.repair_of = ancestor.id.clone();
            db.execute(
                "UPDATE mission_tasks SET status=?2,spec_json=?3 WHERE mission_id=?1 AND task_id='work'",
                params![request.mission_id, status, serde_json::to_string(&work).unwrap()],
            )
            .unwrap();
            let before = fixture.snapshot(true);
            assert!(fixture
                .store
                .begin_task_attempt(&request.mission_id, &request.task_id, &request.run_id)
                .unwrap_err()
                .to_string()
                .contains(HOLD));
            assert!(fixture
                .store
                .add_follow_up_tasks_for_mcp(&follow_up(&fixture, &ancestor.id))
                .unwrap_err()
                .to_string()
                .contains(HOLD));
            assert!(fixture
                .store
                .add_follow_up_tasks(
                    &request.mission_id,
                    &[ancestor.clone()],
                    "must not bypass hold"
                )
                .unwrap_err()
                .to_string()
                .contains(HOLD));
            assert!(fixture
                .store
                .control(&request.mission_id, "resume")
                .unwrap_err()
                .to_string()
                .contains(HOLD));
            let current = fixture.store.get(&request.mission_id).unwrap();
            let pending = current
                .tasks
                .iter()
                .find(|task| task.spec.id == "work")
                .unwrap();
            let report = super::resume_or_reconcile_attempt(
                &fixture.store,
                &crate::Options::from_env(),
                &current,
                pending,
            )
            .unwrap();
            assert_eq!(report["reason"], "manual_takeover_required");
            assert_eq!(report["delivery_state"], "unknown");
            assert_eq!(report["automatic_retry_allowed"], false);
            assert_eq!(report["dispatched"], false);
            assert_eq!(
                fixture.snapshot(true),
                before,
                "hold bypass wrote for {status}"
            );
            assert_eq!(fixture.executor.calls.get(), 1);
        });
    }
}

#[test]
fn takeover_dispatch_lock_refuses_without_writes_and_release_allows_recording() {
    use fs4::fs_std::FileExt;
    with_canceled_private_send(|fixture| {
        let request = fixture.request();
        let lock_root = crate::store::paths::agent_home().join("mission-dispatch-locks");
        std::fs::create_dir_all(&lock_root).unwrap();
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_root.join(format!("{}.lock", request.mission_id)))
            .unwrap();
        assert!(lock.try_lock_exclusive().unwrap());
        assert!(fixture
            .assert_rejected_unchanged(&request)
            .contains("still draining"));
        assert_eq!(fixture.receipt_count(), 0);
        FileExt::unlock(&lock).unwrap();
        drop(lock);
        let before = fixture.snapshot(false);
        fixture
            .store
            .record_attempt_takeover(&request, &fixture.actor())
            .unwrap();
        assert_eq!(fixture.receipt_count(), 1);
        assert_eq!(fixture.snapshot(false), before);
        assert_eq!(fixture.executor.calls.get(), 1);
    });
}

#[test]
fn takeover_missing_or_corrupt_private_proposal_is_not_reconstructed() {
    for case in ["missing", "corrupt-json", "corrupt-hash"] {
        with_canceled_private_send(|fixture| {
            let request = fixture.request();
            let sql = match case {
                "missing" => "DELETE FROM private_mission_proposals_v1 WHERE run_id=?1",
                "corrupt-json" => {
                    "UPDATE private_mission_proposals_v1 SET binding_json='{broken' WHERE run_id=?1"
                }
                "corrupt-hash" => {
                    "UPDATE private_mission_proposals_v1 SET binding_sha256=printf('%064d',0) WHERE run_id=?1"
                }
                _ => unreachable!(),
            };
            assert_eq!(
                fixture.ledger_db().execute(sql, [&request.run_id]).unwrap(),
                1
            );
            fixture.assert_rejected_unchanged(&request);
            assert_eq!(fixture.receipt_count(), 0, "case {case}");
        });
    }
}

#[test]
fn takeover_valid_readonly_receipt_cannot_acknowledge_an_implementation_attempt() {
    with_canceled_private_send(|fixture| {
        let mut request = fixture.request();
        let mut binding = fixture
            .ledger
            .mission_proposal_readback(&request.run_id, &request.step_id, request.attempt)
            .unwrap()
            .unwrap()
            .binding;
        // Fault-inject a coherent, independently readable review receipt. The
        // implementation acknowledgement must reject its purpose, rather than
        // accidentally relying on a malformed hash or missing reservation.
        binding.step_id = "VERIFY".into();
        binding.purpose = Some(mission_proposals::MissionProposalPurpose::ReadonlyVerifyV1);
        binding.readonly_review_packet_sha256 = Some("a".repeat(64));
        binding.host_descriptor_sha256 = Some("b".repeat(64));
        binding.relative_file.clear();
        binding.base_sha256.clear();
        binding.scope_sha256 = None;
        binding.pinned_scope_sha256 = None;
        binding.require_readonly_review().unwrap();
        let encoded = serde_json::to_string(&binding).unwrap();
        let digest = format!("{:x}", Sha256::digest(encoded.as_bytes()));
        fixture.ledger_db().execute(
            "UPDATE private_mission_proposals_v1 SET step_id='VERIFY',binding_json=?2,binding_sha256=?3 WHERE run_id=?1",
            params![request.run_id,encoded,digest],
        ).unwrap();
        let mut run = fixture.ledger.get_run(&request.run_id).unwrap().unwrap();
        run.steps[0].step_id = "VERIFY".into();
        fixture
            .ledger_db()
            .execute(
                "UPDATE local_runs SET payload_json=?2 WHERE run_id=?1",
                params![request.run_id, serde_json::to_string(&run).unwrap()],
            )
            .unwrap();
        let mut task = fixture.task.clone();
        task.id = "VERIFY".into();
        fixture.mission_db().execute(
            "UPDATE mission_tasks SET task_id='VERIFY',spec_json=?2 WHERE mission_id=?1 AND task_id='work'",
            params![request.mission_id,serde_json::to_string(&task).unwrap()],
        ).unwrap();
        fixture
            .mission_db()
            .execute(
                "UPDATE mission_workspace_claims SET task_id='VERIFY' WHERE mission_id=?1",
                [&request.mission_id],
            )
            .unwrap();
        request.task_id = "VERIFY".into();
        request.step_id = "VERIFY".into();
        request.expected_proposal_binding_sha256 = digest;
        assert!(fixture
            .ledger
            .mission_proposal_readback(&request.run_id, "VERIFY", request.attempt)
            .unwrap()
            .unwrap()
            .binding
            .is_readonly_review());
        assert!(fixture
            .assert_rejected_unchanged(&request)
            .contains("MISSION_PROPOSAL_READONLY_WRITE_FORBIDDEN"));
        assert_eq!(fixture.receipt_count(), 0);
    });
}

#[test]
fn takeover_older_receipt_cannot_hide_a_newer_matching_step_attempt() {
    with_canceled_private_send(|fixture| {
        let request = fixture.request();
        let mut run = fixture.ledger.get_run(&request.run_id).unwrap().unwrap();
        let mut newer = run.steps[0].clone();
        newer.attempt = request.attempt + 1;
        run.steps.push(newer);
        fixture
            .ledger_db()
            .execute(
                "UPDATE local_runs SET payload_json=?2 WHERE run_id=?1",
                params![request.run_id, serde_json::to_string(&run).unwrap()],
            )
            .unwrap();
        assert!(fixture
            .assert_rejected_unchanged(&request)
            .contains("exact Canceled LocalRun and attempt"));
        assert_eq!(fixture.receipt_count(), 0);
    });
}

mod history {
    use super::*;
    use crate::mission::{CheckRuntimeResources, MissionAttemptHistoryRequest};
    use std::path::Path;

    // The original cancellation fixture uses env.root as its workspace. A
    // history allocation must be outside that workspace, so keep the same
    // private send fixture with sibling workspace/home roots for these tests.
    fn with_history_resources(mode: &str, test: impl FnOnce(CanceledPrivateSend)) {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let workspace = env.root.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let (store, mission, task, package) = super::super::tests::cli_mission(&workspace);
        let ledger = LocalRunLedger::open_default().unwrap();
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let executor = CanceledAfterSend {
            ledger: ledger.clone(),
            calls: Cell::new(0),
            plan_sha256: mission.plan_sha256.clone(),
        };
        let input = json!({"workspace_root":workspace});
        let queued = runner
            .start(
                "fixture",
                &package,
                "history-private-cancel-after-send",
                &input,
            )
            .unwrap();
        store
            .begin_task_attempt(&mission.mission_id, &task.id, &queued.run_id)
            .unwrap();
        let first = super::super::execute_implementation_attempt_with_executor(
            &store,
            &mission,
            &task,
            &package,
            &input,
            &runner,
            queued.clone(),
            &executor,
        )
        .unwrap();
        let fixture = CanceledPrivateSend {
            store,
            mission,
            task,
            package,
            ledger,
            runner,
            queued,
            input,
            first,
            executor,
            root: workspace,
        };
        fixture.rewrite_history_binding(|binding| {
            binding.host_descriptor_sha256 = Some("d".repeat(64));
        });
        if mode != "none" {
            let resources = CheckRuntimeResources::prepare(
                &fixture.root,
                &fixture.mission.mission_id,
                &fixture.task.id,
            )
            .unwrap();
            if mode == "attempt" {
                let directory = resources
                    .native_attempt_directory(&fixture.queued.run_id, &fixture.task.id, 1, false)
                    .unwrap();
                drop(directory);
            } else {
                assert_eq!(mode, "allocation");
            }
            drop(resources);
        }
        assert_eq!(fixture.executor.calls.get(), 1);
        test(fixture);
    }

    fn with_history(test: impl FnOnce(CanceledPrivateSend)) {
        with_history_resources("attempt", test);
    }

    fn tree(root: &Path) -> Value {
        if !root.exists() {
            return Value::Null;
        }
        let mut pending = vec![root.to_path_buf()];
        let mut entries = Vec::new();
        while let Some(path) = pending.pop() {
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            assert!(!metadata.file_type().is_symlink());
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .to_string();
            if metadata.is_dir() {
                entries.push(json!({"path":relative,"kind":"directory"}));
                for child in std::fs::read_dir(path).unwrap() {
                    pending.push(child.unwrap().path());
                }
            } else {
                entries.push(json!({"path":relative,"kind":"file",
                    "bytes":std::fs::read(path).unwrap()}));
            }
        }
        entries.sort_by_cached_key(Value::to_string);
        json!(entries)
    }

    impl CanceledPrivateSend {
        fn history_request(&self) -> MissionAttemptHistoryRequest {
            let original = self.request();
            MissionAttemptHistoryRequest {
                schema_version: "mission.attempt.history.v1".into(),
                mission_id: original.mission_id,
                expected_plan_revision: original.expected_plan_revision,
                expected_plan_sha256: original.expected_plan_sha256,
                task_id: original.task_id,
                run_id: original.run_id,
                step_id: original.step_id,
                attempt: original.attempt,
                expected_proposal_binding_sha256: original.expected_proposal_binding_sha256,
            }
        }

        fn history_snapshot(&self) -> Value {
            json!({"all_db_and_send":self.snapshot(true),
                "workspace_tree":tree(&self.root),
                "resource_tree":tree(&crate::store::paths::agent_home().join("cache/mission-checks"))})
        }

        fn rewrite_history_binding(
            &self,
            update: impl FnOnce(&mut mission_proposals::MissionProposalBinding),
        ) {
            let mut binding = self
                .ledger
                .mission_proposal_readback(&self.queued.run_id, &self.task.id, 1)
                .unwrap()
                .unwrap()
                .binding;
            update(&mut binding);
            let encoded = serde_json::to_string(&binding).unwrap();
            let digest = format!("{:x}", Sha256::digest(encoded.as_bytes()));
            assert_eq!(self.ledger_db().execute(
                "UPDATE private_mission_proposals_v1 SET binding_json=?2,binding_sha256=?3 WHERE run_id=?1",
                params![self.queued.run_id,encoded,digest],
            ).unwrap(), 1);
        }

        fn raw_history_run(&self) -> LocalRun {
            let raw: String = self
                .ledger_db()
                .query_row(
                    "SELECT payload_json FROM local_runs WHERE run_id=?1",
                    [&self.queued.run_id],
                    |row| row.get(0),
                )
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        }

        fn write_history_run(&self, run: &LocalRun) {
            assert_eq!(
                self.ledger_db()
                    .execute(
                        "UPDATE local_runs SET payload_json=?2 WHERE run_id=?1",
                        params![self.queued.run_id, serde_json::to_string(run).unwrap()],
                    )
                    .unwrap(),
                1
            );
        }

        fn history_rejected_unchanged(&self, request: &MissionAttemptHistoryRequest) -> String {
            let before = self.history_snapshot();
            let error = self
                .store
                .prepare_attempt_history(request)
                .err()
                .expect("the exact invalid observation must be rejected")
                .to_string();
            assert_eq!(
                self.history_snapshot(),
                before,
                "history rejection changed storage or workspace: {error}"
            );
            assert_eq!(self.executor.calls.get(), 1);
            error
        }
    }

    #[test]
    fn mission_attempt_history_reads_expired_paused_and_held_attempts_without_mutation() {
        for state in [
            "active",
            "manual-pause",
            "expired",
            "takeover-hold",
            "expired-paused-hold",
        ] {
            with_history(|fixture| {
                if matches!(state, "manual-pause" | "expired" | "expired-paused-hold") {
                    fixture
                        .store
                        .control(&fixture.mission.mission_id, "pause")
                        .unwrap();
                }
                if matches!(state, "expired" | "expired-paused-hold") {
                    fixture.mission_db().execute(
                        "UPDATE mission_runs SET confirmation_json=json_set(confirmation_json,'$.confirmed_at','2000-01-01T00:00:00Z') WHERE mission_id=?1",
                        [&fixture.mission.mission_id],
                    ).unwrap();
                }
                if matches!(state, "takeover-hold" | "expired-paused-hold") {
                    fixture
                        .store
                        .record_attempt_takeover(&fixture.request(), &fixture.actor())
                        .unwrap();
                }
                let request = fixture.history_request();
                assert!(fixture.raw_history_run().steps[0].model.is_empty());
                let before = fixture.history_snapshot();
                let retained = fixture.store.prepare_attempt_history(&request).unwrap();
                assert_eq!(
                    retained.identity(),
                    (request.run_id.as_str(), request.step_id.as_str(), 1)
                );
                assert_eq!(
                    retained.mission_task(),
                    (request.mission_id.as_str(), request.task_id.as_str())
                );
                assert!(crate::workspace_registry::paths_equal(
                    retained.workspace(),
                    fixture.root.to_str().unwrap()
                ));
                assert_eq!(
                    retained.model(),
                    "model-1",
                    "the retained binding owns model identity"
                );
                assert_eq!(retained.basis_sha256().len(), 64);
                let directory = retained.directory().unwrap();
                assert!(directory.path().is_dir());
                drop(directory);
                fixture
                    .store
                    .verify_attempt_history_unchanged(&request, &retained)
                    .unwrap();
                let reopened = MissionStore::existing_for_attempt_history();
                let observed_again = reopened.prepare_attempt_history(&request).unwrap();
                assert_eq!(retained.basis_sha256(), observed_again.basis_sha256());
                reopened
                    .verify_attempt_history_unchanged(&request, &retained)
                    .unwrap();
                assert_eq!(fixture.history_snapshot(), before, "state {state}");
                assert_eq!(fixture.executor.calls.get(), 1);
                assert_eq!(
                    fixture.receipt_count(),
                    usize::from(matches!(state, "takeover-hold" | "expired-paused-hold"))
                );
            });
        }
    }

    #[test]
    fn mission_attempt_history_rejects_wrong_plan_binding_step_and_attempt_without_writes() {
        with_history(|fixture| {
            for case in [
                "plan", "revision", "binding", "task", "run", "step", "attempt",
            ] {
                let mut request = fixture.history_request();
                match case {
                    "plan" => request.expected_plan_sha256 = "0".repeat(64),
                    "revision" => request.expected_plan_revision += 1,
                    "binding" => request.expected_proposal_binding_sha256 = "0".repeat(64),
                    "task" => request.task_id = "another-task".into(),
                    "run" => request.run_id = "another-run".into(),
                    "step" => request.step_id = "another-step".into(),
                    "attempt" => request.attempt += 1,
                    _ => unreachable!(),
                }
                assert!(
                    !fixture.history_rejected_unchanged(&request).is_empty(),
                    "{case}"
                );
            }
        });
    }

    #[test]
    fn mission_attempt_history_rejects_provider_plan_step_and_newer_run_attempt_conflicts() {
        for case in [
            "run-provider",
            "binding-provider",
            "workflow-plan",
            "step-provider",
            "latest",
            "missing-descriptor",
        ] {
            with_history(|fixture| {
                if case == "binding-provider" {
                    fixture.rewrite_history_binding(|b| b.provider = "personal.claude".into());
                } else if case == "missing-descriptor" {
                    fixture.rewrite_history_binding(|b| b.host_descriptor_sha256 = None);
                } else {
                    let mut run = fixture.raw_history_run();
                    match case {
                        "run-provider" => run.runtime_provider = "personal.claude".into(),
                        "workflow-plan" => {
                            run.execution_plan.as_mut().unwrap().plan_digest =
                                format!("sha256:{}", "0".repeat(64))
                        }
                        "step-provider" => run.steps[0].runtime_provider = "personal.claude".into(),
                        "latest" => {
                            let mut newer = run.steps[0].clone();
                            newer.attempt += 1;
                            run.steps.push(newer);
                        }
                        _ => unreachable!(),
                    }
                    fixture.write_history_run(&run);
                }
                let request = fixture.history_request();
                fixture.history_rejected_unchanged(&request);
                assert_eq!(fixture.receipt_count(), 0, "{case}");
            });
        }
    }

    #[test]
    fn mission_attempt_history_preserves_conflicting_or_missing_workspace_claims() {
        for column in [
            "task_id",
            "run_id",
            "source_key",
            "execution_root",
            "missing",
        ] {
            with_history(|fixture| {
                let request = fixture.history_request();
                let sql = if column == "missing" {
                    "DELETE FROM mission_workspace_claims WHERE mission_id=?1".to_string()
                } else {
                    format!(
                        "UPDATE mission_workspace_claims SET {column}='history-conflict' WHERE mission_id=?1"
                    )
                };
                assert_eq!(
                    fixture
                        .mission_db()
                        .execute(&sql, [&request.mission_id])
                        .unwrap(),
                    1
                );
                assert!(fixture
                    .history_rejected_unchanged(&request)
                    .contains("workspace claim"));
            });
        }
    }

    #[test]
    fn mission_attempt_history_does_not_evict_even_expired_owner_reservations() {
        for expires_at in [0_i64, i64::MAX] {
            with_history(|fixture| {
                let request = fixture.history_request();
                fixture.ledger_db().execute(
                    "INSERT INTO local_run_leases(run_id,owner,expires_at,heartbeat_at) VALUES(?1,'history-other-owner',?2,1)",
                    params![request.run_id,expires_at],
                ).unwrap();
                assert!(fixture
                    .history_rejected_unchanged(&request)
                    .contains("owner reservation"));
            });
        }
    }

    #[test]
    fn mission_attempt_history_missing_allocation_or_attempt_is_not_created_or_repaired() {
        for mode in ["none", "allocation"] {
            with_history_resources(mode, |fixture| {
                let request = fixture.history_request();
                let before = fixture.history_snapshot();
                let error = fixture.history_rejected_unchanged(&request);
                assert!(!error.is_empty(), "{mode}");
                assert_eq!(fixture.history_snapshot(), before, "{mode}");
                if mode == "none" {
                    assert!(!crate::store::paths::agent_home()
                        .join("cache/mission-checks")
                        .exists());
                } else {
                    let resources = CheckRuntimeResources::open_existing(
                        &fixture.root,
                        &request.mission_id,
                        &request.task_id,
                    )
                    .unwrap();
                    assert!(resources
                        .native_attempt_directory(
                            &request.run_id,
                            &request.step_id,
                            request.attempt,
                            true
                        )
                        .is_err());
                    assert!(!resources.input()["root"]
                        .as_str()
                        .map(Path::new)
                        .unwrap()
                        .join("native-proposals-v1")
                        .exists());
                }
            });
        }
    }

    #[test]
    fn mission_attempt_history_recheck_rejects_changed_basis_and_never_clears_the_hold() {
        for case in [
            "mission-timestamp",
            "event-cursor",
            "run-payload",
            "proposal-observation",
        ] {
            with_history(|fixture| {
                fixture
                    .store
                    .record_attempt_takeover(&fixture.request(), &fixture.actor())
                    .unwrap();
                let request = fixture.history_request();
                let retained = fixture.store.prepare_attempt_history(&request).unwrap();
                match case {
                    "mission-timestamp" => {
                        fixture.mission_db().execute(
                            "UPDATE mission_runs SET updated_at='2001-01-01T00:00:00Z' WHERE mission_id=?1",
                            [&request.mission_id],
                        ).unwrap();
                    }
                    "event-cursor" => {
                        fixture
                            .store
                            .append_event(
                                &request.mission_id,
                                "history_fixture_changed",
                                &request.task_id,
                                "a separate actor changed the observed control snapshot",
                                json!({}),
                            )
                            .unwrap();
                    }
                    "run-payload" => {
                        let mut run = fixture.raw_history_run();
                        run.error = "a separate actor changed the retained error".into();
                        fixture.write_history_run(&run);
                    }
                    "proposal-observation" => {
                        fixture.ledger_db().execute(
                            "UPDATE private_mission_proposals_v1 SET accepted_turn_id='later-observed-turn' WHERE run_id=?1",
                            [&request.run_id],
                        ).unwrap();
                    }
                    _ => unreachable!(),
                }
                let changed = fixture.store.prepare_attempt_history(&request).unwrap();
                assert_ne!(retained.basis_sha256(), changed.basis_sha256(), "{case}");
                let before_recheck = fixture.history_snapshot();
                assert!(fixture
                    .store
                    .verify_attempt_history_unchanged(&request, &retained)
                    .unwrap_err()
                    .to_string()
                    .contains("changed during"));
                assert_eq!(fixture.history_snapshot(), before_recheck, "{case}");
                assert_eq!(fixture.receipt_count(), 1);
                assert_eq!(fixture.executor.calls.get(), 1);
            });
        }
    }

    #[test]
    fn mission_attempt_history_uses_binding_model_and_checks_only_explicit_task_model() {
        for model in ["cli:codex:model-1", "cli:codex:another-model", "model-1"] {
            with_history(|fixture| {
                let mut task = fixture.task.clone();
                task.execution.model = model.into();
                fixture.mission_db().execute(
                    "UPDATE mission_tasks SET spec_json=?2 WHERE mission_id=?1 AND task_id='work'",
                    params![fixture.mission.mission_id,serde_json::to_string(&task).unwrap()],
                ).unwrap();
                let request = fixture.history_request();
                assert!(fixture.raw_history_run().steps[0].model.is_empty());
                if model == "cli:codex:model-1" {
                    let before = fixture.history_snapshot();
                    let retained = fixture.store.prepare_attempt_history(&request).unwrap();
                    assert_eq!(retained.model(), "model-1");
                    fixture
                        .store
                        .verify_attempt_history_unchanged(&request, &retained)
                        .unwrap();
                    assert_eq!(fixture.history_snapshot(), before);
                } else {
                    assert!(fixture
                        .history_rejected_unchanged(&request)
                        .contains("binding differs"));
                }
            });
        }
    }

    #[test]
    fn mission_attempt_history_path_only_missing_home_and_database_are_not_created() {
        let _lock = crate::store::paths::test_env_lock();
        let _env = Environment::new();
        let home = crate::store::paths::agent_home();
        assert!(!home.exists());
        let request = MissionAttemptHistoryRequest {
            schema_version: "mission.attempt.history.v1".into(),
            mission_id: "missing-history-mission".into(),
            expected_plan_revision: 1,
            expected_plan_sha256: "a".repeat(64),
            task_id: "work".into(),
            run_id: "missing-history-run".into(),
            step_id: "work".into(),
            attempt: 1,
            expected_proposal_binding_sha256: "b".repeat(64),
        };
        let store = MissionStore::existing_for_attempt_history();
        assert!(!home.exists(), "path selection must not create AgentHome");
        assert!(store.prepare_attempt_history(&request).is_err());
        assert!(
            !home.exists(),
            "read-only opening must not create AgentHome"
        );
        std::fs::create_dir(&home).unwrap();
        let before = tree(&home);
        let reopened = MissionStore::existing_for_attempt_history();
        assert!(reopened.prepare_attempt_history(&request).is_err());
        assert_eq!(
            tree(&home),
            before,
            "missing Mission storage must not be initialized"
        );
    }
}
