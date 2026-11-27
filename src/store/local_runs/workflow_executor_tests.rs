use super::session_executor::*;
use super::*;
use serde_json::json;

struct Fixture {
    ledger: LocalRunLedger,
    owner: String,
    plan: crate::agent_core_contracts::LocalRunExecutionPlan,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "workflow-executor-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let ledger = LocalRunLedger::new(root.join("ledger.sqlite3"));
        let run: LocalRun = serde_json::from_value(json!({
            "schema_version":crate::agent_core_contracts::LOCAL_RUN_SCHEMA_VERSION,
            "run_id":"run", "interaction_id":"interaction", "source":"workflow", "transport":"local",
            "status":"running", "runtime_provider":"personal.codex", "current_step_id":"STEP",
            "steps":[{"step_id":"STEP","title":"ACP","status":"running","runtime_provider":"acp.custom","attempt":1}],
            "execution_plan":{"workflow_id":"synthetic.workflow","execution_policy":"strict","entrypoint":"full","exitpoint":"full","entry_step_id":"STEP","exit_step_id":"STEP","active_step_ids":["STEP"],"plan_digest":"a".repeat(64)},
            "created_at":"2026-11-26T00:00:00Z","updated_at":"2026-11-26T00:00:00Z"
        })).unwrap();
        ledger.save_run(&run).unwrap();
        let owner = new_run_lease_owner();
        assert!(ledger.acquire_run_lease("run", &owner, 300).unwrap());
        Self {
            ledger,
            owner,
            plan: run.execution_plan.unwrap(),
        }
    }
    fn observe(
        &self,
        binding: &SessionExecutorBinding,
        initialized: bool,
    ) -> Result<SessionExecutorBinding, Box<dyn Error>> {
        let run = self.ledger.get_run("run").unwrap().unwrap();
        self.ledger.observe_workflow_executor(
            "run",
            "STEP",
            run.steps[0].attempt,
            &self.owner,
            binding,
            initialized,
            &self.plan,
        )
    }
    fn binding(&self) -> SessionExecutorBinding {
        SessionExecutorBinding {
            schema_version: BindingSchema::V1,
            instance: ExecutorInstance {
                provider_id: "acp.custom".into(),
                instance_id: "acp.custom".into(),
                execution_type: ExecutionType::Acp,
                configuration_source: "synthetic_profile".into(),
                configuration_sha256: "a".repeat(64),
                executable: self.ledger.path().parent().unwrap().join("launcher.exe"),
                executable_sha256: "b".repeat(64),
                executable_hash_scope: ExecutableHashScope::LauncherFileOnly,
            },
            version: ExecutorVersion {
                configured: Some("configured-only".into()),
                reported_name: None,
                reported_version: None,
                source: None,
            },
            observed_at: "2026-11-26T00:00:00Z".into(),
        }
    }
    fn initialized(&self) -> SessionExecutorBinding {
        let mut value = self.binding();
        value.version.reported_name = Some("Synthetic ACP".into());
        value.version.reported_version = Some("peer-one".into());
        value.version.source = Some(VersionSource::AcpInitialize);
        value
    }
    fn change_run(&self, change: impl FnOnce(&mut LocalRun)) {
        let mut run = self.ledger.get_run("run").unwrap().unwrap();
        change(&mut run);
        self.ledger.save_run(&run).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.ledger.path().parent().unwrap());
    }
}

fn codex_cli(f: &Fixture) -> SessionExecutorBinding {
    f.change_run(|run| run.steps[0].runtime_provider = "personal.codex".into());
    let mut value = f.binding();
    value.instance.provider_id = "personal.codex".into();
    value.instance.instance_id = "personal.codex".into();
    value.instance.execution_type = ExecutionType::Cli;
    value.version = ExecutorVersion {
        configured: None,
        reported_name: Some("Codex CLI".into()),
        reported_version: Some("codex-cli 0.167.0".into()),
        source: Some(VersionSource::CliVersion),
    };
    value
}

#[test]
fn codex_cli_original_observation_reopens_without_claiming_protocol_initialize() {
    let f = Fixture::new();
    let original = codex_cli(&f);
    assert_eq!(f.observe(&original, false).unwrap(), original);
    f.change_run(|run| run.steps[0].attempt = 2);
    let mut repeated = original.clone();
    repeated.observed_at = "2026-11-26T00:02:00Z".into();
    assert_eq!(f.observe(&repeated, false).unwrap(), original);
    let reopened = LocalRunLedger::new(f.ledger.path());
    assert_eq!(
        reopened.workflow_executor_binding("run", "STEP").unwrap(),
        Some(original)
    );
    let run = reopened.get_run("run").unwrap().unwrap();
    let records = serde_json::to_value(reopened.workflow_executor_records(&run)).unwrap();
    assert_eq!(records["STEP"]["state"], "bound");
    assert_eq!(records["STEP"]["protocol_initialized"], false);
    assert_eq!(
        records["STEP"]["binding"]["version"]["source"],
        "cli_version"
    );
}

#[test]
fn codex_cli_drift_cannot_replace_original_program_configuration_or_version() {
    let f = Fixture::new();
    let original = codex_cli(&f);
    f.observe(&original, false).unwrap();
    for field in [
        "path",
        "launcher",
        "configuration",
        "version",
        "name",
        "source",
    ] {
        let mut changed = original.clone();
        match field {
            "path" => {
                changed.instance.executable =
                    changed.instance.executable.with_file_name("other.exe")
            }
            "launcher" => changed.instance.executable_sha256 = "c".repeat(64),
            "configuration" => changed.instance.configuration_sha256 = "d".repeat(64),
            "version" => changed.version.reported_version = Some("codex-cli 0.168.0".into()),
            "name" => changed.version.reported_name = Some("Other CLI".into()),
            _ => changed.instance.configuration_source = "other".into(),
        }
        assert_eq!(
            f.observe(&changed, false).unwrap_err().to_string(),
            "WORKFLOW_EXECUTOR_BINDING_CONFLICT",
            "{field}"
        );
        assert_eq!(
            f.ledger.workflow_executor_binding("run", "STEP").unwrap(),
            Some(original.clone())
        );
    }
}

#[test]
fn codex_cli_only_exact_singleton_and_measured_version_are_accepted_on_first_attempt() {
    let f = Fixture::new();
    let original = codex_cli(&f);
    assert!(f.observe(&original, true).is_err());
    for mode in ["instance", "provider", "version", "app-server"] {
        let mut invalid = original.clone();
        match mode {
            "instance" => invalid.instance.instance_id = "codex.other".into(),
            "provider" => {
                invalid.instance.provider_id = "personal.other".into();
                invalid.instance.instance_id = "personal.other".into();
            }
            "version" => {
                invalid.version.source = None;
                invalid.version.reported_name = None;
                invalid.version.reported_version = None;
            }
            _ => invalid.instance.execution_type = ExecutionType::AppServer,
        }
        assert!(f.observe(&invalid, false).is_err(), "{mode}");
    }
    f.change_run(|run| run.steps[0].attempt = 2);
    assert_eq!(
        f.observe(&original, false).unwrap_err().to_string(),
        "WORKFLOW_EXECUTOR_UNBOUND"
    );
    assert!(f
        .ledger
        .workflow_executor_binding("run", "STEP")
        .unwrap()
        .is_none());
}

#[test]
fn first_launch_and_handshake_survive_reopen_without_rebinding_or_version_downgrade() {
    let f = Fixture::new();
    let launch = f.binding();
    assert!(f
        .ledger
        .workflow_executor_binding("run", "STEP")
        .unwrap()
        .is_none());
    assert_eq!(f.observe(&launch, false).unwrap(), launch);
    let peer = f.initialized();
    assert_eq!(f.observe(&peer, true).unwrap(), peer);
    let reopened = LocalRunLedger::new(f.ledger.path());
    assert_eq!(
        reopened.workflow_executor_binding("run", "STEP").unwrap(),
        Some(peer.clone())
    );
    f.change_run(|run| run.steps[0].attempt = 2);
    let mut later = launch;
    later.observed_at = "2026-11-26T00:01:00Z".into();
    assert_eq!(f.observe(&later, false).unwrap(), peer);
    assert_eq!(f.observe(&f.initialized(), true).unwrap(), peer);
    let raw: String = reopened
        .connection()
        .unwrap()
        .query_row(
            "SELECT binding_json FROM workflow_step_executors",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!raw.contains("args"));
    assert!(!raw.contains("env"));
}

#[test]
fn configuration_instance_path_launcher_and_reported_peer_drift_never_replace_original() {
    let f = Fixture::new();
    let original = f.initialized();
    f.observe(&f.binding(), false).unwrap();
    f.observe(&original, true).unwrap();
    for field in [
        "instance",
        "source",
        "configuration",
        "path",
        "launcher",
        "configured-version",
        "peer-name",
        "peer-version",
    ] {
        let mut changed = original.clone();
        match field {
            "instance" => changed.instance.instance_id = "acp.other".into(),
            "source" => changed.instance.configuration_source = "other".into(),
            "configuration" => changed.instance.configuration_sha256 = "c".repeat(64),
            "path" => {
                changed.instance.executable =
                    changed.instance.executable.with_file_name("other.exe")
            }
            "launcher" => changed.instance.executable_sha256 = "d".repeat(64),
            "configured-version" => changed.version.configured = Some("two".into()),
            "peer-name" => changed.version.reported_name = Some("Other".into()),
            _ => changed.version.reported_version = Some("two".into()),
        }
        assert_eq!(
            f.observe(&changed, true).unwrap_err().to_string(),
            "WORKFLOW_EXECUTOR_BINDING_CONFLICT",
            "{field}"
        );
        assert_eq!(
            f.ledger.workflow_executor_binding("run", "STEP").unwrap(),
            Some(original.clone())
        );
    }
}

#[test]
fn legacy_retry_without_original_binding_stays_unbound_and_reading_is_passive() {
    let f = Fixture::new();
    f.change_run(|run| run.steps[0].attempt = 2);
    assert_eq!(
        f.observe(&f.binding(), false).unwrap_err().to_string(),
        "WORKFLOW_EXECUTOR_UNBOUND"
    );
    assert_eq!(
        f.observe(&f.initialized(), true).unwrap_err().to_string(),
        "WORKFLOW_EXECUTOR_UNBOUND"
    );
    assert!(f
        .ledger
        .workflow_executor_binding("run", "STEP")
        .unwrap()
        .is_none());
    assert!(f
        .ledger
        .workflow_executor_binding("foreign", "STEP")
        .unwrap()
        .is_none());
}

#[test]
fn wrong_expired_canceled_paused_or_replaced_attempt_cannot_capture_or_enrich() {
    for field in [
        "owner", "expiry", "cancel", "pause", "step", "attempt", "provider", "plan",
    ] {
        let f = Fixture::new();
        let original = f.binding();
        f.observe(&original, false).unwrap();
        let mut owner = f.owner.clone();
        let mut attempt = 1;
        match field {
            "owner" => owner = "foreign-owner".into(),
            "expiry" => {
                f.ledger
                    .connection()
                    .unwrap()
                    .execute("UPDATE local_run_leases SET expires_at=0", [])
                    .unwrap();
            }
            "cancel" => f.change_run(|r| r.status = LocalRunStatus::Canceled),
            "pause" => f.change_run(|r| r.pause_kind = RunPauseKind::External),
            "step" => f.change_run(|r| {
                let mut other = r.steps[0].clone();
                other.step_id = "OTHER".into();
                r.steps.push(other);
                r.current_step_id = "OTHER".into();
            }),
            "plan" => {
                f.change_run(|r| r.execution_plan.as_mut().unwrap().plan_digest = "b".repeat(64))
            }
            "attempt" => attempt = 2,
            _ => f.change_run(|r| r.steps[0].runtime_provider = "acp.other".into()),
        }
        assert_eq!(
            f.ledger
                .observe_workflow_executor(
                    "run",
                    "STEP",
                    attempt,
                    &owner,
                    &f.initialized(),
                    true,
                    &f.plan
                )
                .unwrap_err()
                .to_string(),
            "WORKFLOW_EXECUTOR_LIVE_ATTEMPT_REQUIRED",
            "{field}"
        );
        assert_eq!(
            f.ledger.workflow_executor_binding("run", "STEP").unwrap(),
            Some(original)
        );
    }
}

#[test]
fn absent_optional_agent_info_is_frozen_as_unknown_not_invented_or_later_substituted() {
    let f = Fixture::new();
    let unknown = f.binding();
    f.observe(&unknown, false).unwrap();
    f.observe(&unknown, true).unwrap();
    assert_eq!(
        f.observe(&f.initialized(), true).unwrap_err().to_string(),
        "WORKFLOW_EXECUTOR_BINDING_CONFLICT"
    );
    assert_eq!(f.observe(&unknown, false).unwrap(), unknown);
}

#[test]
fn corrupt_or_failed_storage_never_overwrites_or_leaves_partial_provenance() {
    let f = Fixture::new();
    let connection = f.ledger.connection().unwrap();
    connection.execute_batch("CREATE TRIGGER reject_workflow_executor BEFORE INSERT ON workflow_step_executors BEGIN SELECT RAISE(ABORT,'synthetic storage failure'); END;").unwrap();
    assert!(f.observe(&f.binding(), false).is_err());
    assert!(f
        .ledger
        .workflow_executor_binding("run", "STEP")
        .unwrap()
        .is_none());
    connection
        .execute_batch("DROP TRIGGER reject_workflow_executor")
        .unwrap();
    f.observe(&f.binding(), false).unwrap();
    connection
        .execute("UPDATE workflow_step_executors SET binding_json='{}'", [])
        .unwrap();
    assert!(f.ledger.workflow_executor_binding("run", "STEP").is_err());
    assert!(f.observe(&f.binding(), false).is_err());
    let raw: String = connection
        .query_row(
            "SELECT binding_json FROM workflow_step_executors",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, "{}");
    let g = Fixture::new();
    g.ledger.connection().unwrap().execute("INSERT INTO workflow_step_executors(run_id,step_id,binding_json,initialized) VALUES ('run','STEP',?1,0)",params![serde_json::to_string(&g.initialized()).unwrap()]).unwrap();
    assert!(g.ledger.workflow_executor_binding("run", "STEP").is_err());
    assert!(g.observe(&g.binding(), false).is_err());
}

#[test]
fn existing_schema_eight_gets_additive_empty_table_without_rewriting_runs() {
    let root = std::env::temp_dir().join(format!(
        "workflow-executor-migration-{}",
        rand::random::<u64>()
    ));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("ledger.sqlite3");
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE local_schema_migrations(version INTEGER PRIMARY KEY);
         INSERT INTO local_schema_migrations VALUES(8);
         CREATE TABLE local_runs(
            run_id TEXT PRIMARY KEY,interaction_id TEXT NOT NULL,
            parent_run_id TEXT NOT NULL DEFAULT '',status TEXT NOT NULL,
            runtime_provider TEXT NOT NULL DEFAULT '',workspace_ref TEXT NOT NULL DEFAULT '',
            current_step_id TEXT NOT NULL DEFAULT '',payload_json TEXT NOT NULL,
            created_at TEXT NOT NULL,updated_at TEXT NOT NULL);",
        )
        .unwrap();
    let original: LocalRun = serde_json::from_value(json!({
        "schema_version":crate::agent_core_contracts::LOCAL_RUN_SCHEMA_VERSION,
        "run_id":"legacy", "interaction_id":"legacy-interaction",
        "source":"workflow", "transport":"local", "status":"succeeded",
        "runtime_provider":"personal.codex", "steps":[{
            "step_id":"STEP", "title":"Original completed work", "status":"succeeded",
            "runtime_provider":"personal.codex", "attempt":1}],
        "created_at":"created-original", "updated_at":"updated-original"
    }))
    .unwrap();
    original.validate().unwrap();
    let payload = serde_json::to_string(&original).unwrap();
    connection.execute(
        "INSERT INTO local_runs VALUES('legacy','legacy-interaction','','succeeded','personal.codex','','',?1,'created-original','updated-original')",
        params![payload]
    ).unwrap();
    drop(connection);
    for _ in 0..2 {
        let ledger = LocalRunLedger::new(&path);
        assert!(ledger
            .workflow_executor_binding("legacy", "STEP")
            .unwrap()
            .is_none());
        assert_eq!(ledger.get_run("legacy").unwrap(), Some(original.clone()));
        let connection = ledger.connection().unwrap();
        assert_eq!(connection.query_row(
            "SELECT payload_json,created_at,updated_at FROM local_runs WHERE run_id='legacy'",
            [], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?))
        ).unwrap(), (payload.clone(), "created-original".into(), "updated-original".into()));
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM workflow_step_executors", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
        let versions: Vec<i64> = connection
            .prepare("SELECT version FROM local_schema_migrations ORDER BY version")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(versions, vec![8, SCHEMA_VERSION]);
    }
    fs::remove_dir_all(root).unwrap();
}

fn projected(f: &Fixture) -> Value {
    let run = f.ledger.get_run("run").unwrap().unwrap();
    serde_json::to_value(f.ledger.workflow_executor_records(&run)).unwrap()
}

#[test]
fn observation_projection_distinguishes_unrecorded_resolved_and_initialized_without_probing() {
    let f = Fixture::new();
    let original_run = f.ledger.get_run("run").unwrap().unwrap();
    assert_eq!(projected(&f), json!({"STEP":{"state":"unbound"}}));
    let binding = f.binding();
    assert!(!binding.instance.executable.exists());
    f.observe(&binding, false).unwrap();
    assert_eq!(
        projected(&f),
        json!({"STEP":{"state":"bound","binding":binding,"protocol_initialized":false}})
    );
    let initialized = f.initialized();
    f.observe(&initialized, true).unwrap();
    assert_eq!(
        projected(&f),
        json!({"STEP":{"state":"bound","binding":initialized,"protocol_initialized":true}})
    );
    assert_eq!(f.ledger.get_run("run").unwrap().unwrap(), original_run);
    assert!(!binding.instance.executable.exists());
    let reopened = LocalRunLedger::new(f.ledger.path());
    assert_eq!(
        serde_json::to_value(reopened.workflow_executor_records(&original_run)).unwrap(),
        projected(&f)
    );
    assert_eq!(f.ledger.list_events("run").unwrap().len(), 0);
}

#[test]
fn observation_projection_never_borrows_another_run_step_or_provider() {
    let f = Fixture::new();
    f.observe(&f.binding(), false).unwrap();
    let mut snapshot = f.ledger.get_run("run").unwrap().unwrap();
    snapshot.run_id = "different-run".into();
    assert_eq!(
        serde_json::to_value(f.ledger.workflow_executor_records(&snapshot)).unwrap(),
        json!({"STEP":{"state":"unbound"}})
    );
    snapshot.run_id = "run".into();
    snapshot.steps[0].step_id = "OTHER".into();
    assert_eq!(
        serde_json::to_value(f.ledger.workflow_executor_records(&snapshot)).unwrap(),
        json!({"OTHER":{"state":"unbound"}})
    );
    snapshot.steps[0].step_id = "STEP".into();
    snapshot.steps[0].runtime_provider = "acp.other".into();
    assert_eq!(
        serde_json::to_value(f.ledger.workflow_executor_records(&snapshot)).unwrap(),
        json!({"STEP":{"state":"unavailable"}})
    );
    assert_eq!(
        f.ledger.workflow_executor_binding("run", "STEP").unwrap(),
        Some(f.binding())
    );
}

#[test]
fn observation_projection_separates_corrupt_binding_from_absent_history() {
    let f = Fixture::new();
    f.observe(&f.binding(), false).unwrap();
    f.change_run(|run| {
        let mut other = run.steps[0].clone();
        other.step_id = "LEGACY".into();
        run.steps.push(other);
    });
    let connection = f.ledger.connection().unwrap();
    connection
        .execute("UPDATE workflow_step_executors SET binding_json='{}'", [])
        .unwrap();
    assert_eq!(
        projected(&f),
        json!({"STEP":{"state":"unavailable"},"LEGACY":{"state":"unbound"}})
    );
    let raw: String = connection
        .query_row(
            "SELECT binding_json FROM workflow_step_executors",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(raw, "{}");
    connection
        .execute_batch("DROP TABLE workflow_step_executors")
        .unwrap();
    assert_eq!(
        projected(&f),
        json!({"STEP":{"state":"unavailable"},"LEGACY":{"state":"unavailable"}})
    );
}

#[test]
fn observation_projection_preserves_unknown_reported_version_and_terminal_run() {
    let f = Fixture::new();
    let binding = f.binding();
    f.observe(&binding, false).unwrap();
    f.observe(&binding, true).unwrap();
    f.change_run(|run| {
        run.status = LocalRunStatus::Succeeded;
        run.steps[0].status = LocalStepStatus::Succeeded;
    });
    let value = projected(&f);
    assert_eq!(value["STEP"]["protocol_initialized"], true);
    assert_eq!(value["STEP"]["binding"]["version"]["source"], Value::Null);
    assert_eq!(
        value["STEP"]["binding"]["version"]["reported_version"],
        Value::Null
    );
    assert_eq!(
        f.ledger.get_run("run").unwrap().unwrap().status,
        LocalRunStatus::Succeeded
    );
}

#[test]
fn observation_projection_ignores_executor_claims_in_event_evidence() {
    let f = Fixture::new();
    let before = projected(&f);
    let event = RuntimeEvent {
        schema_version: crate::agent_core_contracts::RUNTIME_EVENT_SCHEMA_VERSION.into(),
        event_id: "synthetic-forged-observation".into(),
        run_id: "run".into(),
        step_id: "STEP".into(),
        capability_id: String::new(),
        sequence: 1,
        occurred_at: "2026-11-26T00:00:01Z".into(),
        provider: "acp.custom".into(),
        event_type: RuntimeEventType::ToolCompleted,
        payload: json!({"evidence":{"step_executors":{"STEP":{"state":"bound","binding":f.initialized(),"protocol_initialized":true}}}}),
    };
    assert!(f.ledger.append_event(&event).unwrap());
    assert_eq!(f.ledger.list_events("run").unwrap().len(), 1);
    assert_eq!(projected(&f), before);
    assert!(f
        .ledger
        .workflow_executor_binding("run", "STEP")
        .unwrap()
        .is_none());
}
