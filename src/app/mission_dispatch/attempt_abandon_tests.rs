//! Synthetic native observations only; no CLI, model, fault or old run replay.
use super::*;
use crate::agent_core_contracts::{LocalRun, LocalRunStatus, LocalStepStatus, RunPauseKind};
use crate::capability::types::{InvocationContext, InvocationSource};
use crate::mission::{MissionAttemptAbandon, MissionStatus};
use crate::runtime::codex_native_events::{
    ContentDigest, EventKind, ItemKind, ItemStatus, Journal, Observation,
};
use crate::runtime::process::codex_test_support::Environment;
use crate::store::local_runs::LocalRunLedger;
use rusqlite::{params, types::ValueRef, Connection};

struct Fixture {
    store: MissionStore,
    request: MissionAttemptAbandon,
    ledger: LocalRunLedger,
    journal: Journal,
}

fn with_fixture(test: impl FnOnce(Fixture)) {
    with_fixture_kind(false, test)
}

fn with_fixture_kind(takeover: bool, test: impl FnOnce(Fixture)) {
    let _lock = crate::store::paths::test_env_lock();
    let env = Environment::new();
    let (store, mission, task, package) = super::tests::cli_mission_with_mode(&env.root, true);
    let ledger = LocalRunLedger::open_default().unwrap();
    let runner = WorkflowRunner::with_ledger(ledger.clone());
    let mut run = runner
        .start(
            "fixture",
            &package,
            "unknown-native",
            &json!({"workspace_root":env.root}),
        )
        .unwrap();
    store
        .begin_task_attempt(&mission.mission_id, &task.id, &run.run_id)
        .unwrap();
    run.status = LocalRunStatus::Waiting;
    run.pause_kind = RunPauseKind::External;
    run.error = LocalRun::DELIVERY_UNCERTAIN.into();
    run.runtime_provider = crate::runtime::PROVIDER_CODEX.into();
    run.workspace_ref = env.root.to_string_lossy().into();
    run.current_step_id = task.id.clone();
    run.steps[0].attempt = 1;
    run.steps[0].status = LocalStepStatus::Waiting;
    run.steps[0].runtime_provider = run.runtime_provider.clone();
    ledger.save_run(&run).unwrap();
    let identity = format!("{}:{}:1", run.run_id, task.id);
    let mut journal = Journal::begin(
        &crate::runtime::codex_usage::default_root(),
        &identity,
        "thread-unknown",
    )
    .unwrap();
    journal
        .append(Observation {
            event_kind: EventKind::ItemStarted,
            item_kind: Some(ItemKind::CommandExecution),
            status: Some(ItemStatus::InProgress),
            native_thread_id: Some("thread-unknown".into()),
            native_turn_id: None,
            native_item_id: Some("item_4".into()),
            exit_code: None,
            command: Some(ContentDigest::of(b"synthetic command never executed")),
            record: ContentDigest::of(b"synthetic record"),
        })
        .unwrap();
    let request = MissionAttemptAbandon {
        schema_version: if takeover {
            "mission.attempt.takeover.v2"
        } else {
            "mission.attempt.abandon.v1"
        }
        .into(),
        mission_id: mission.mission_id,
        request_id: "operator-disposition-1".into(),
        expected_plan_revision: mission.plan_revision,
        expected_plan_sha256: mission.plan_sha256,
        task_id: task.id.clone(),
        run_id: run.run_id,
        step_id: task.id,
        attempt: 1,
        expected_native_thread_id: "thread-unknown".into(),
        expected_observed_through_sequence: 1,
        acknowledge_delivery_unknown: true,
        acknowledge_native_stop_unproven: true,
        acknowledge_no_automatic_retry: true,
        acknowledge_workspace_claim_retained: true,
        reason: "End orchestration while retaining native uncertainty".into(),
    };
    test(Fixture {
        store,
        request,
        ledger,
        journal,
    });
}

fn actor() -> InvocationContext {
    InvocationContext::new(InvocationSource::Mcp, "abandonment-fixture")
}

fn db(name: &str) -> Connection {
    Connection::open(crate::store::paths::agent_home().join(name)).unwrap()
}

fn snapshot_db(name: &str) -> Value {
    let connection = db(name);
    let names = connection.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap().query_map([],|row|row.get::<_,String>(0)).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
    let mut tables = serde_json::Map::new();
    for name in names {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM \"{}\"", name.replace('"', "\"\"")))
            .unwrap();
        let columns = statement.column_count();
        let mut rows = statement
            .query_map([], |row| {
                Ok(Value::Array(
                    (0..columns)
                        .map(|index| match row.get_ref(index).unwrap() {
                            ValueRef::Null => Value::Null,
                            ValueRef::Integer(v) => json!(v),
                            ValueRef::Real(v) => json!(v),
                            ValueRef::Text(v) => json!(String::from_utf8_lossy(v)),
                            ValueRef::Blob(v) => json!(v),
                        })
                        .collect(),
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows.sort_by_key(Value::to_string);
        tables.insert(name, json!(rows));
    }
    json!(tables)
}

fn snapshot() -> Value {
    json!([
        snapshot_db("mission-runs.sqlite3"),
        snapshot_db("local-runs.sqlite3")
    ])
}

impl Fixture {
    fn invoke(&self, request: &MissionAttemptAbandon) -> Result<Value, Box<dyn Error>> {
        if request.schema_version == "mission.attempt.takeover.v2" {
            Ok(
                json!({"mission": crate::mission::MissionAttemptTakeoverInput::Native(request.clone()).record(&self.store, &actor())?}),
            )
        } else {
            self.store.abandon_native_attempt(request, &actor())
        }
    }
    fn rejected_unchanged(&self, request: &MissionAttemptAbandon) {
        let before = snapshot();
        assert!(self.invoke(request).is_err());
        assert_eq!(snapshot(), before);
    }
    fn terminal(&mut self) {
        self.journal
            .append(Observation {
                event_kind: EventKind::TurnCompleted,
                item_kind: None,
                status: None,
                native_thread_id: Some("thread-unknown".into()),
                native_turn_id: None,
                native_item_id: None,
                exit_code: None,
                command: None,
                record: ContentDigest::of(b"late synthetic terminal"),
            })
            .unwrap();
    }
}

#[test]
fn native_abandonment_cancels_only_orchestration_and_replays_original_receipt() {
    with_fixture(|mut f| {
        let before_cancel = snapshot();
        assert!(super::control_mission(&f.request.mission_id, "cancel").is_err());
        assert!(f.store.control(&f.request.mission_id, "cancel").is_err());
        assert_eq!(snapshot(), before_cancel);
        let identity = format!(
            "{}:{}:{}",
            f.request.run_id, f.request.step_id, f.request.attempt
        );
        let native_before = json!(crate::runtime::codex_native_events::read_after(
            &crate::runtime::codex_usage::default_root(),
            &identity,
            0,
            500
        )
        .unwrap());
        let original_ledger = snapshot_db("local-runs.sqlite3");
        let original_claim = f
            .store
            .workspace_claim(&f.store.get(&f.request.mission_id).unwrap().workspace.root)
            .unwrap();
        let first = f.invoke(&f.request).unwrap();
        assert_eq!(first["mission"]["status"], "canceled");
        assert_eq!(first["mission"]["tasks"][0]["status"], "canceled");
        for (key, value) in [
            ("delivery_state", json!("unknown")),
            ("native_stop_proven", json!(false)),
            ("automatic_retry_allowed", json!(false)),
            ("business_completion_proven", json!(false)),
            ("workspace_claim_retained", json!(true)),
        ] {
            assert_eq!(first["disposition"]["payload"][key], value);
        }
        assert_eq!(
            first["disposition"]["payload"]["actor"]["principal"],
            "abandonment-fixture"
        );
        assert_eq!(snapshot_db("local-runs.sqlite3"), original_ledger);
        assert_eq!(
            native_before,
            json!(crate::runtime::codex_native_events::read_after(
                &crate::runtime::codex_usage::default_root(),
                &identity,
                0,
                500
            )
            .unwrap())
        );
        let settled = snapshot();
        f.terminal(); // Late evidence cannot reopen orchestration or alter the decision.
        let reopened = MissionStore::open_default().unwrap();
        let replay = reopened
            .abandon_native_attempt(&f.request, &actor())
            .unwrap();
        assert_eq!(replay["disposition"], first["disposition"]);
        assert_eq!(replay["replayed"], true);
        assert_eq!(snapshot(), settled);
        super::control_mission(&f.request.mission_id, "cancel").unwrap();
        reopened
            .release_canceled_claims(&f.request.mission_id)
            .unwrap();
        assert!(super::control_mission(&f.request.mission_id, "resume").is_err());
        assert!(reopened
            .begin_task_attempt(&f.request.mission_id, &f.request.task_id, "replacement-run")
            .is_err());
        assert!(reopened
            .complete_task_attempt(
                &f.request.mission_id,
                &f.request.task_id,
                &f.request.run_id,
                false,
                &[],
                "late result"
            )
            .is_err());
        assert_eq!(snapshot(), settled);
        assert_eq!(
            original_claim,
            reopened
                .workspace_claim(&reopened.get(&f.request.mission_id).unwrap().workspace.root)
                .unwrap()
        );
        assert!(f
            .ledger
            .get_run(&f.request.run_id)
            .unwrap()
            .unwrap()
            .awaits_delivery_reconciliation());
        let events = reopened.snapshot(&f.request.mission_id, 0).unwrap().events;
        assert_eq!(
            events
                .iter()
                .filter(|event| event.event_type == "mission_attempt_abandoned")
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.event_type == "mission_cancel")
                .count(),
            1
        );
        let mut other = f.request.clone();
        other.request_id = "operator-disposition-2".into();
        f.rejected_unchanged(&other);
        other = f.request.clone();
        other.reason = "changed reason".into();
        f.rejected_unchanged(&other);
    });
}

#[test]
fn native_abandonment_rejects_stale_and_cross_bound_identities_without_writes() {
    with_fixture(|f| {
        for (field, value) in [
            ("mission_id", json!("different-mission")),
            ("task_id", json!("other")),
            ("run_id", json!("different-run")),
            ("step_id", json!("VERIFY")),
            ("attempt", json!(2)),
            ("expected_plan_revision", json!(2)),
            ("expected_plan_sha256", json!("b".repeat(64))),
            ("expected_native_thread_id", json!("other-thread")),
            ("expected_observed_through_sequence", json!(2)),
        ] {
            let mut request = json!(&f.request);
            request[field] = value;
            f.rejected_unchanged(&serde_json::from_value(request).unwrap());
        }
    });
}

#[test]
fn native_abandonment_refuses_dispatch_lock_and_even_expired_owner_reservation() {
    with_fixture(|f| {
        let root = crate::store::paths::agent_home().join("mission-dispatch-locks");
        std::fs::create_dir_all(&root).unwrap();
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(format!("{}.lock", f.request.mission_id)))
            .unwrap();
        fs4::fs_std::FileExt::lock_exclusive(&lock).unwrap();
        f.rejected_unchanged(&f.request);
        drop(lock);
        db("local-runs.sqlite3").execute("INSERT INTO local_run_leases(run_id,owner,expires_at,heartbeat_at) VALUES(?1,'dead-owner',1,1)",params![f.request.run_id]).unwrap();
        f.rejected_unchanged(&f.request);
    });
}

#[test]
fn native_abandonment_refuses_changed_native_terminal_and_wrong_local_run() {
    with_fixture(|mut f| {
        for source in ["succeeded", "canceled", "running", "queued"] {
            let mut current = f.ledger.get_run(&f.request.run_id).unwrap().unwrap();
            let original = current.clone();
            current.status = serde_json::from_value(json!(source)).unwrap();
            // Fixture-only SQL permits restoring a terminal variant; production never does.
            db("local-runs.sqlite3")
                .execute(
                    "UPDATE local_runs SET status=?2,payload_json=?3 WHERE run_id=?1",
                    params![
                        f.request.run_id,
                        source,
                        serde_json::to_string(&current).unwrap()
                    ],
                )
                .unwrap();
            f.rejected_unchanged(&f.request);
            db("local-runs.sqlite3")
                .execute(
                    "UPDATE local_runs SET status='waiting',payload_json=?2 WHERE run_id=?1",
                    params![f.request.run_id, serde_json::to_string(&original).unwrap()],
                )
                .unwrap();
        }
        f.terminal();
        f.rejected_unchanged(&f.request);
    });
}

#[test]
fn native_abandonment_missing_claim_and_event_failure_leave_original_state() {
    with_fixture(|f| {
        let connection = db("mission-runs.sqlite3");
        connection
            .execute(
                "UPDATE mission_workspace_claims SET execution_root='C:/different' WHERE run_id=?1",
                params![f.request.run_id],
            )
            .unwrap();
        f.rejected_unchanged(&f.request);
        let root = f.store.get(&f.request.mission_id).unwrap().workspace.root;
        connection
            .execute(
                "UPDATE mission_workspace_claims SET execution_root=?2 WHERE run_id=?1",
                params![f.request.run_id, root],
            )
            .unwrap();
        connection.execute_batch("CREATE TRIGGER reject_cancel BEFORE INSERT ON mission_events WHEN NEW.event_type='mission_cancel' BEGIN SELECT RAISE(ABORT,'fixture cancel event failure'); END;").unwrap();
        f.rejected_unchanged(&f.request);
        assert_eq!(
            f.store.get(&f.request.mission_id).unwrap().status,
            MissionStatus::Active
        );
    });
}

#[test]
fn native_abandonment_rejects_claim_source_drift_and_other_inflight_task() {
    with_fixture(|f| {
        let c = db("mission-runs.sqlite3");
        let source: String = c
            .query_row(
                "SELECT source_key FROM mission_workspace_claims WHERE run_id=?1",
                params![f.request.run_id],
                |row| row.get(0),
            )
            .unwrap();
        c.execute(
            "UPDATE mission_workspace_claims SET source_key='wrong-source' WHERE run_id=?1",
            params![f.request.run_id],
        )
        .unwrap();
        f.rejected_unchanged(&f.request);
        c.execute(
            "UPDATE mission_workspace_claims SET source_key=?2 WHERE run_id=?1",
            params![f.request.run_id, source],
        )
        .unwrap();
        let workspace: String = c
            .query_row(
                "SELECT workspace_json FROM mission_runs WHERE mission_id=?1",
                params![f.request.mission_id],
                |row| row.get(0),
            )
            .unwrap();
        let mut nonnative: Value = serde_json::from_str(&workspace).unwrap();
        nonnative["execution_mode"] = json!("sparse_edits");
        c.execute(
            "UPDATE mission_runs SET workspace_json=?2 WHERE mission_id=?1",
            params![f.request.mission_id, nonnative.to_string()],
        )
        .unwrap();
        f.rejected_unchanged(&f.request);
        c.execute(
            "UPDATE mission_runs SET workspace_json=?2 WHERE mission_id=?1",
            params![f.request.mission_id, workspace],
        )
        .unwrap();
        c.execute(
            "UPDATE mission_tasks SET verification_run_id='verifier' WHERE mission_id=?1",
            params![f.request.mission_id],
        )
        .unwrap();
        f.rejected_unchanged(&f.request);
        c.execute(
            "UPDATE mission_tasks SET verification_run_id='' WHERE mission_id=?1",
            params![f.request.mission_id],
        )
        .unwrap();
        c.execute("INSERT INTO mission_tasks(mission_id,task_id,position,status,spec_json,attempt_run_id,verification_run_id,verification_passed,evidence_json,updated_at)
            SELECT mission_id,'peer',position+1,'running',json_set(spec_json,'$.id','peer'),'peer-run','',NULL,'[]',updated_at
            FROM mission_tasks WHERE mission_id=?1 AND task_id=?2",params![f.request.mission_id,f.request.task_id]).unwrap();
        f.rejected_unchanged(&f.request);
    });
}

#[test]
fn native_takeover_holds_original_attempt_and_replays_without_native_reobservation() {
    with_fixture_kind(true, |mut f| {
        let ledger_before = snapshot_db("local-runs.sqlite3");
        let claim_before = f
            .store
            .workspace_claim(&f.store.get(&f.request.mission_id).unwrap().workspace.root)
            .unwrap();
        let identity = format!(
            "{}:{}:{}",
            f.request.run_id, f.request.step_id, f.request.attempt
        );
        let native_before = json!(crate::runtime::codex_native_events::read_after(
            &crate::runtime::codex_usage::default_root(),
            &identity,
            0,
            500
        )
        .unwrap());
        let first = f.invoke(&f.request).unwrap();
        assert_eq!(first["mission"]["status"], "active");
        assert_eq!(first["mission"]["tasks"][0]["status"], "running");
        assert_eq!(
            first["mission"]["effective_wait"]["reason"],
            "manual_takeover_required"
        );
        assert_eq!(first["mission"]["effective_wait"]["can_resume"], false);
        let resolution = &first["mission"]["tasks"][0]["attempt_resolution"];
        assert_eq!(resolution["run_id"], f.request.run_id);
        assert_eq!(resolution["native_thread_id"], "thread-unknown");
        assert_eq!(resolution["observed_through_sequence"], 1);
        assert_eq!(resolution["proposal_binding_sha256"], "");
        assert_eq!(resolution["delivery_state"], "unknown");
        assert_eq!(resolution["automatic_retry_allowed"], false);
        assert_eq!(snapshot_db("local-runs.sqlite3"), ledger_before);
        assert_eq!(
            json!(crate::runtime::codex_native_events::read_after(
                &crate::runtime::codex_usage::default_root(),
                &identity,
                0,
                500
            )
            .unwrap()),
            native_before
        );
        let events = f.store.snapshot(&f.request.mission_id, 0).unwrap().events;
        let receipts: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == "mission_attempt_takeover_recorded")
            .collect();
        assert_eq!(receipts.len(), 1);
        for key in [
            "native_stop_proven",
            "business_completion_proven",
            "automatic_retry_allowed",
        ] {
            assert_eq!(receipts[0].payload[key], false);
        }
        assert_eq!(receipts[0].payload["workspace_claim_retained"], true);
        assert!(!events.iter().any(|e| matches!(
            e.event_type.as_str(),
            "mission_cancel" | "mission_attempt_abandoned"
        )));
        assert_eq!(
            f.store
                .native_attempt_disposition_receipt(&f.request.mission_id)
                .unwrap()
                .unwrap(),
            *receipts[0]
        );
        let settled = snapshot();
        f.terminal();
        assert_eq!(f.invoke(&f.request).unwrap(), first);
        let reopened = MissionStore::open_default().unwrap();
        crate::mission::MissionAttemptTakeoverInput::Native(f.request.clone())
            .record(&reopened, &actor())
            .unwrap();
        assert!(super::control_mission(&f.request.mission_id, "resume").is_err());
        assert!(reopened
            .begin_task_attempt(&f.request.mission_id, &f.request.task_id, "replacement-run")
            .is_err());
        assert!(reopened
            .complete_task_attempt(
                &f.request.mission_id,
                &f.request.task_id,
                &f.request.run_id,
                false,
                &[],
                "late result"
            )
            .is_err());
        let mut other = f.request.clone();
        other.request_id = "new-takeover-id".into();
        f.rejected_unchanged(&other);
        other = f.request.clone();
        other.reason = "changed reason".into();
        f.rejected_unchanged(&other);
        other = f.request.clone();
        other.schema_version = "mission.attempt.abandon.v1".into();
        f.rejected_unchanged(&other);
        assert_eq!(snapshot(), settled);
        assert_eq!(
            f.store
                .workspace_claim(&f.store.get(&f.request.mission_id).unwrap().workspace.root)
                .unwrap(),
            claim_before
        );
    });
}

#[test]
fn native_takeover_rejects_stale_exact_identity_and_risk_acknowledgements() {
    with_fixture_kind(true, |f| {
        for (field, value) in [
            ("mission_id", json!("other-mission")),
            ("task_id", json!("other")),
            ("run_id", json!("other-run")),
            ("step_id", json!("VERIFY")),
            ("attempt", json!(2)),
            ("expected_plan_revision", json!(2)),
            ("expected_plan_sha256", json!("b".repeat(64))),
            ("expected_native_thread_id", json!("other-thread")),
            ("expected_observed_through_sequence", json!(2)),
            ("acknowledge_delivery_unknown", json!(false)),
            ("acknowledge_native_stop_unproven", json!(false)),
            ("acknowledge_no_automatic_retry", json!(false)),
            ("acknowledge_workspace_claim_retained", json!(false)),
        ] {
            let mut request = json!(f.request);
            request[field] = value;
            f.rejected_unchanged(&serde_json::from_value(request).unwrap());
        }
    });
}

#[test]
fn native_takeover_refuses_owner_lock_claim_and_late_terminal() {
    with_fixture_kind(true, |mut f| {
        let root = crate::store::paths::agent_home().join("mission-dispatch-locks");
        std::fs::create_dir_all(&root).unwrap();
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(format!("{}.lock", f.request.mission_id)))
            .unwrap();
        fs4::fs_std::FileExt::lock_exclusive(&lock).unwrap();
        f.rejected_unchanged(&f.request);
        drop(lock);
        db("local-runs.sqlite3").execute("INSERT INTO local_run_leases(run_id,owner,expires_at,heartbeat_at) VALUES(?1,'old-owner',1,1)",params![f.request.run_id]).unwrap();
        f.rejected_unchanged(&f.request);
        db("local-runs.sqlite3")
            .execute(
                "DELETE FROM local_run_leases WHERE run_id=?1",
                params![f.request.run_id],
            )
            .unwrap();
        let c = db("mission-runs.sqlite3");
        let source: String = c
            .query_row(
                "SELECT source_key FROM mission_workspace_claims WHERE run_id=?1",
                params![f.request.run_id],
                |row| row.get(0),
            )
            .unwrap();
        c.execute(
            "UPDATE mission_workspace_claims SET source_key='wrong-source' WHERE run_id=?1",
            params![f.request.run_id],
        )
        .unwrap();
        f.rejected_unchanged(&f.request);
        c.execute(
            "UPDATE mission_workspace_claims SET source_key=?2 WHERE run_id=?1",
            params![f.request.run_id, source],
        )
        .unwrap();
        f.terminal();
        f.rejected_unchanged(&f.request);
    });
}

#[test]
fn native_takeover_event_failure_rolls_back_and_abandonment_blocks_takeover() {
    with_fixture_kind(true, |f| {
        let c = db("mission-runs.sqlite3");
        c.execute_batch("CREATE TRIGGER reject_takeover BEFORE INSERT ON mission_events WHEN NEW.event_type='mission_attempt_takeover_recorded' BEGIN SELECT RAISE(ABORT,'fixture takeover failure'); END;").unwrap();
        f.rejected_unchanged(&f.request);
        c.execute_batch("DROP TRIGGER reject_takeover").unwrap();
        let mut abandon = f.request.clone();
        abandon.schema_version = "mission.attempt.abandon.v1".into();
        f.invoke(&abandon).unwrap();
        f.rejected_unchanged(&f.request);
    });
}
