//! Owned Node children with synthetic public RPC, never real model/accounts.
use super::*;
use crate::session_service::runtime::control::SessionRuntimeReference;
use std::{ffi::OsString, path::PathBuf};

struct Fixture {
    root: PathBuf,
    executable: PathBuf,
    workspace: String,
    saved: Vec<(&'static str, Option<OsString>)>,
}
impl Fixture {
    fn new(copy_node: bool) -> Self {
        let root = std::env::temp_dir().join(format!(
            "codex-session-binding-{} 目录",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut executable = crate::runtime::process::resolve_executable("node").unwrap();
        if copy_node {
            let path = root.join("pinned node.exe");
            std::fs::copy(executable, &path).unwrap();
            executable = path;
        }
        std::fs::write(root.join("peer.cjs"), PEER).unwrap();
        std::fs::write(root.join("identity.txt"), "codex-synthetic-v1").unwrap();
        let registry = root.join("registry.json");
        std::fs::write(
            &registry,
            serde_json::to_vec(&crate::workspace_registry::Registry::default()).unwrap(),
        )
        .unwrap();
        let saved = ["HIMIND_AGENT_HOME", "HIMIND_WORKSPACE_REGISTRY_FILE"]
            .into_iter()
            .map(|key| (key, std::env::var_os(key)))
            .collect();
        std::env::set_var("HIMIND_AGENT_HOME", root.join("home"));
        std::env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", registry);
        let workspace = crate::workspace_registry::normalize_path(root.to_str().unwrap()).unwrap();
        Self {
            root,
            executable,
            workspace,
            saved,
        }
    }
    fn command(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command
            .arg(self.root.join("peer.cjs"))
            .current_dir(&self.workspace);
        command
    }
    fn ledger(&self) -> LocalRunLedger {
        LocalRunLedger::new(self.root.join("ledger.sqlite3"))
    }
    fn start(
        &self,
        expected: Option<&SessionExecutorBinding>,
    ) -> Result<(CodexProcess, Arc<Launch>, controller::Handler), String> {
        let (mut command, mut launch) = Launch::prepare(&self.command(), expected)?;
        let live = Arc::new(Mutex::new(LiveNotifications::default()));
        let observer_live = live.clone();
        let ledger = self.ledger();
        let scope = self.workspace.clone();
        let observer = Arc::new(move |message| {
            observer_live
                .lock()
                .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                .observe(&ledger, &scope, &message, None)
        });
        let process = CodexProcess::start(&mut command, observer)?;
        launch.initialized(&process, expected)?;
        let launch = Arc::new(launch);
        live.lock().unwrap().launch = Some(launch.clone());
        let execute = handler(
            process.rpc.clone(),
            self.ledger(),
            self.workspace.clone(),
            launch.clone(),
            live.lock().unwrap().write_leases.clone(),
        );
        Ok((process, launch, execute))
    }
    fn created(
        &self,
        execute: &controller::Handler,
    ) -> (SessionRuntimeReference, SessionExecutorBinding) {
        self.create_with_access(execute, "read_only")
    }
    fn create_with_access(
        &self,
        execute: &controller::Handler,
        access: &str,
    ) -> (SessionRuntimeReference, SessionExecutorBinding) {
        let value = execute(json!({"operation":"create","execution_access":access})).unwrap();
        let executor: SessionExecutorBinding =
            serde_json::from_value(value["executor_binding"].clone()).unwrap();
        let session = crate::session_service::register_managed_session_with_executor(
            &self.ledger(),
            PROVIDER,
            &self.workspace,
            None,
            value["provider_session_id"].as_str().unwrap(),
            Access::parse(Some(access)).unwrap().persisted_value(),
            Some(&executor),
        )
        .unwrap();
        (session, executor)
    }
    fn methods(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["method"]
                    .as_str()
                    .unwrap()
                    .into()
            })
            .collect()
    }
    fn send(
        &self,
        execute: &controller::Handler,
        session: &SessionRuntimeReference,
        request: &str,
    ) -> Result<Value, String> {
        execute(
            json!({"operation":"send","session_id":session.session_id,"content":"synthetic RPC input","request_id":request}),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        retry_fixture_sharing(
            || std::fs::remove_dir_all(&self.root),
            || std::thread::sleep(Duration::from_millis(20)),
        )
        .unwrap();
    }
}

#[test]
fn failed_text_turn_allows_new_request_on_same_thread() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(false);
    let (_process, _launch, execute) = fixture.start(None).unwrap();
    let (session, _) = fixture.create_with_access(&execute, "text_suggestions");

    std::fs::write(fixture.root.join("fail-next-turn"), "").unwrap();
    fixture
        .send(&execute, &session, "first-failed-turn")
        .unwrap();
    execute(json!({"operation":"snapshot","session_id":session.session_id})).unwrap();
    std::fs::remove_file(fixture.root.join("fail-next-turn")).unwrap();

    fixture
        .send(&execute, &session, "fresh-retry-turn")
        .unwrap();
    execute(json!({"operation":"snapshot","session_id":session.session_id})).unwrap();
    let events = fixture
        .ledger()
        .list_session_events(&session.session_id, 0, 20)
        .unwrap()
        .0;
    let terminal: Vec<_> = events
        .iter()
        .filter(|row| {
            matches!(
                row.event.event_type.as_str(),
                "turn.failed" | "turn.completed"
            )
        })
        .map(|row| (row.event.event_type.as_str(), row.event.turn_id.as_deref()))
        .collect();
    assert_eq!(
        terminal,
        [
            ("turn.failed", Some("first-failed-turn")),
            ("turn.completed", Some("fresh-retry-turn")),
        ]
    );
    let calls = fixture.methods();
    assert_eq!(
        calls
            .iter()
            .filter(|method| *method == "turn/start")
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|method| *method == "thread/start")
            .count(),
        1
    );
    assert!(!calls.iter().any(|method| method == "thread/resume"));
}

#[test]
fn system_error_recovers_same_thread_after_model_rejection_in_full_access() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(false);
    let (_process, _launch, execute) = fixture.start(None).unwrap();
    let (session, _) = fixture.create_with_access(&execute, "full_access");
    let send = |id, model| {
        execute(json!({
            "operation":"send","session_id":session.session_id,"content":"synthetic RPC input",
            "request_id":id,"model_id":model
        }))
    };
    let first = send("first-failed-turn", "gpt-6-luna").unwrap();
    assert_eq!(first["result"]["value"]["turn_id"], "first-failed-turn");
    execute(json!({"operation":"snapshot","session_id":session.session_id})).unwrap();
    let ledger = crate::store::local_runs::LocalRunLedger::new(fixture.ledger().path().to_owned());
    let failed = ledger.session_turn_state(&session.session_id).unwrap();
    assert_eq!(failed["outcome"], "turn.failed");
    assert_eq!(
        failed["failure"],
        json!({"kind":"model_unavailable","http_status":404,"model":"gpt-6-luna"})
    );
    assert!(!failed.to_string().contains("fixture-secret"));
    let second = send("fresh-retry-turn", "gpt-6.2-sol").unwrap();
    assert_eq!(second["result"]["value"]["turn_id"], "fresh-retry-turn");
    execute(json!({"operation":"snapshot","session_id":session.session_id})).unwrap();
    assert_eq!(
        ledger.session_turn_state(&session.session_id).unwrap()["outcome"],
        "turn.completed"
    );
    let calls = std::fs::read_to_string(fixture.root.join("calls.jsonl")).unwrap();
    let turns: Vec<_> = calls
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|call| call["method"] == "turn/start")
        .collect();
    assert_eq!(turns.len(), 2);
    assert_eq!(
        turns[0]["params"]["threadId"],
        turns[1]["params"]["threadId"]
    );
    assert_eq!(
        turns[0]["params"]["sandboxPolicy"],
        turns[1]["params"]["sandboxPolicy"]
    );
    assert_eq!(
        turns[0]["params"]["approvalPolicy"],
        turns[1]["params"]["approvalPolicy"]
    );
    assert_eq!(turns[1]["params"]["model"], "gpt-6.2-sol");
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|method| *method == "turn/start")
            .count(),
        2
    );
}

#[test]
fn system_error_does_not_start_a_new_text_turn_while_the_ledger_is_active() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(false);
    let (_process, _launch, execute) = fixture.start(None).unwrap();
    let (session, _) = fixture.create_with_access(&execute, "text_suggestions");

    std::fs::write(fixture.root.join("hold"), "").unwrap();
    fixture
        .send(&execute, &session, "still-active-turn")
        .unwrap();
    execute(json!({"operation":"snapshot","session_id":session.session_id})).unwrap();
    assert_eq!(
        fixture
            .send(&execute, &session, "must-not-join-the-active-turn")
            .unwrap_err(),
        "SESSION_BUSY"
    );
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|method| *method == "turn/start")
            .count(),
        1
    );
}

// Windows may retain a short-lived sharing handle after the owned child exits
// or its copied image is rewritten. Never retry a binding decision or another
// I/O error, and keep a permanent lock an explicit fixture failure.
fn retry_fixture_sharing<T>(
    mut operation: impl FnMut() -> std::io::Result<T>,
    mut wait: impl FnMut(),
) -> std::io::Result<T> {
    for attempt in 0..=250 {
        match operation() {
            Err(error)
                if cfg!(windows)
                    && matches!(error.raw_os_error(), Some(32) | Some(33))
                    && attempt < 250 =>
            {
                wait();
            }
            result => return result,
        }
    }
    unreachable!()
}

#[cfg(windows)]
#[test]
fn fixture_sharing_retry_observes_release_rejects_permanent_lock_and_other_errors() {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(false);
    let source = fixture.root.join("owned sharing fixture.bin");
    let moved = fixture.root.join("moved sharing fixture.bin");
    std::fs::write(&source, b"original owned fixture").unwrap();
    let open = |path: &std::path::Path| {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 2) // Read/write sharing, intentionally deny delete/rename.
            .open(path)
            .unwrap()
    };
    let mut held = Some(open(&source));
    let mut waits = 0;
    retry_fixture_sharing(
        || std::fs::rename(&source, &moved),
        || {
            waits += 1;
            drop(held.take());
        },
    )
    .unwrap();
    assert_eq!(waits, 1, "the real denied rename must wait for release");
    assert!(!source.exists());
    assert_eq!(std::fs::read(&moved).unwrap(), b"original owned fixture");

    let held = open(&moved);
    waits = 0;
    let error =
        retry_fixture_sharing(|| std::fs::rename(&moved, &source), || waits += 1).unwrap_err();
    assert!(matches!(error.raw_os_error(), Some(32) | Some(33)));
    assert_eq!(waits, 250, "a permanent sharing denial must remain bounded");
    assert!(moved.exists() && !source.exists());
    drop(held);

    waits = 0;
    let error =
        retry_fixture_sharing(|| std::fs::rename(&source, &moved), || waits += 1).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(waits, 0, "other I/O errors must not be retried");
}

#[test]
fn actual_app_server_binding_reopens_and_resumes_the_same_native_session() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(false);
    let first_user_agent = "codex-synthetic-v1 (himind-agent; 0.3.93)";
    let next_user_agent = "codex-synthetic-v1 (himind-agent; 0.3.94)";
    std::fs::write(fixture.root.join("identity.txt"), first_user_agent).unwrap();
    let (process, launch, execute) = fixture.start(None).unwrap();
    let first_pid = process.id();
    let (session, executor) = fixture.created(&execute);
    assert_eq!(
        executor.instance.execution_type,
        crate::store::local_runs::session_executor::ExecutionType::AppServer
    );
    assert_eq!(
        executor.version.reported_name.as_deref(),
        Some(first_user_agent)
    );
    assert!(executor
        .version
        .reported_version
        .as_ref()
        .unwrap()
        .starts_with('v'));
    assert_eq!(executor.version.configured, None);
    fixture.send(&execute, &session, "binding-first").unwrap();
    drop(execute);
    drop(launch);
    drop(process);
    std::fs::write(fixture.root.join("identity.txt"), next_user_agent).unwrap();
    let (process, _launch, execute) = fixture.start(Some(&executor)).unwrap();
    assert_ne!(process.id(), first_pid);
    assert_eq!(
        fixture
            .ledger()
            .session_executor_binding(&session.session_id)
            .unwrap(),
        Some(executor.clone())
    );
    fixture
        .send(&execute, &session, "binding-reopened")
        .unwrap();
    let page = fixture
        .ledger()
        .session_event_window(&session.session_id, 0, "after", 30)
        .unwrap();
    let events = page["events"].as_array().unwrap();
    let starts: Vec<_> = events
        .iter()
        .filter(|r| r["event"]["event_type"] == "turn.started")
        .collect();
    assert_eq!(starts.len(), 2);
    for (row, (pid, user_agent)) in starts.iter().zip([
        (first_pid, first_user_agent),
        (process.id(), next_user_agent),
    ]) {
        let observed: SessionExecutorBinding =
            serde_json::from_value(row["event"]["payload"]["executor_binding"].clone()).unwrap();
        executor.ensure_matches(&observed).unwrap();
        assert_eq!(observed.version.reported_name.as_deref(), Some(user_agent));
        assert_eq!(row["event"]["payload"]["executor_launch"]["pid"], pid);
    }
    assert!(fixture.methods().contains(&"thread/resume".to_string()));
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|v| v.as_str() == "thread/start")
            .count(),
        1
    );
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|v| v.as_str() == "turn/start")
            .count(),
        2
    );
}

#[test]
fn changed_app_server_peer_is_reaped_before_account_or_thread_operations() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(false);
    std::fs::write(
        fixture.root.join("identity.txt"),
        "codex-synthetic-v1 (himind-agent; 0.3.93)",
    )
    .unwrap();
    let (process, _launch, execute) = fixture.start(None).unwrap();
    let (_session, executor) = fixture.created(&execute);
    drop(execute);
    drop(process);
    for user_agent in [
        "codex-synthetic-v2 (himind-agent; 0.3.94)",
        "codex-synthetic-v1 (himind-agent; invalid)",
    ] {
        let before = fixture.methods().len();
        std::fs::write(fixture.root.join("identity.txt"), user_agent).unwrap();
        assert_eq!(
            fixture.start(Some(&executor)).err().unwrap(),
            "SESSION_EXECUTOR_BINDING_CONFLICT"
        );
        assert!(fixture.methods()[before..]
            .iter()
            .all(|m| m == "initialize" || m == "initialized"));
        let pid: u32 = std::fs::read_to_string(fixture.root.join("peer.pid"))
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            !crate::mcp_ipc::process_is_alive(pid),
            "rejected initialized peer was not reaped"
        );
    }
}

#[test]
fn app_server_file_path_and_command_drift_never_fall_back_to_discovery() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(true);
    let (process, _launch, execute) = fixture.start(None).unwrap();
    let owned_pid = process.id();
    let (_session, executor) = fixture.created(&execute);
    drop(execute);
    drop(process);
    assert!(!crate::mcp_ipc::process_is_alive(owned_pid));
    let before = fixture.methods();
    let bytes = std::fs::read(&fixture.executable).unwrap();
    let mut changed = bytes.clone();
    let last = changed.len() - 1;
    changed[last] ^= 1;
    std::fs::write(&fixture.executable, changed).unwrap();
    assert_eq!(
        fixture.start(Some(&executor)).err().unwrap(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    std::fs::write(&fixture.executable, bytes).unwrap();
    let mut command = fixture.command();
    command.env("SYNTHETIC_CONFIG_CHANGE", "changed");
    assert_eq!(
        Launch::prepare(&command, Some(&executor)).err().unwrap(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    let moved = fixture.root.join("other node.exe");
    retry_fixture_sharing(
        || std::fs::rename(&fixture.executable, &moved),
        || std::thread::sleep(Duration::from_millis(20)),
    )
    .unwrap();
    assert_eq!(
        fixture.start(Some(&executor)).err().unwrap(),
        "SESSION_EXECUTOR_EXECUTABLE_UNAVAILABLE"
    );
    let mut alternative = Command::new(moved);
    alternative
        .arg(fixture.root.join("peer.cjs"))
        .current_dir(&fixture.workspace);
    assert_eq!(
        Launch::prepare(&alternative, Some(&executor))
            .err()
            .unwrap(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    assert_eq!(fixture.methods(), before);
}

#[test]
fn unbound_history_stays_unbound_and_cannot_issue_native_reads_or_sends() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(false);
    let (_process, _launch, execute) = fixture.start(None).unwrap();
    let reference = SessionRuntimeReference::new_managed(
        PROVIDER,
        "legacy-unbound",
        Some(fixture.workspace.clone()),
        None,
    )
    .unwrap();
    fixture
        .ledger()
        .register_session_binding(&reference)
        .unwrap();
    let before = fixture.methods();
    for operation in ["send", "settings", "snapshot", "reconcile"] {
        assert_eq!(execute(json!({"operation":operation,"session_id":reference.session_id,"content":"synthetic","request_id":"legacy-guard"})).unwrap_err(),"SESSION_EXECUTOR_UNBOUND");
    }
    execute(json!({"operation":"preview","session_id":reference.session_id})).unwrap();
    assert!(fixture
        .ledger()
        .session_executor_binding(&reference.session_id)
        .unwrap()
        .is_none());
    assert_eq!(fixture.methods(), before);
    let default = LocalRunLedger::open_default_best_effort().unwrap();
    default.register_session_binding(&reference).unwrap();
    assert_eq!(
        call(
            &fixture.workspace,
            Request {
                operation: "send".into(),
                session_id: Some(reference.session_id.clone()),
                content: Some("synthetic cold guard".into()),
                request_id: Some("unbound-cold-start".into()),
                expected_turn_id: None,
                image_data: None,
                model_id: None,
                reasoning_effort: None,
                execution_access: None,
                skill_references: None,
                service_route: None,
                expected_executor: None,
            }
        )
        .unwrap_err(),
        "SESSION_EXECUTOR_UNBOUND"
    );
    assert_eq!(fixture.methods(), before);
}

#[test]
fn changed_launcher_does_not_block_interrupting_the_original_owned_turn() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(true);
    let (_process, _launch, execute) = fixture.start(None).unwrap();
    let (session, executor) = fixture.created(&execute);
    std::fs::write(fixture.root.join("hold"), "synthetic active turn").unwrap();
    let response = fixture.send(&execute, &session, "binding-stop").unwrap();
    let turn = &response["result"]["value"]["turn_id"];
    // Rename models installation replacement while the original executable is
    // still mapped (Windows forbids overwriting a running image).
    let moved = fixture.root.join("running node.exe");
    std::fs::rename(&fixture.executable, &moved).unwrap();
    assert_eq!(
        fixture
            .send(&execute, &session, "binding-denied")
            .unwrap_err(),
        "SESSION_EXECUTOR_EXECUTABLE_CHANGED"
    );
    let receipt = execute(
        json!({"operation":"interrupt","session_id":session.session_id,"expected_turn_id":turn}),
    )
    .unwrap();
    assert_eq!(receipt["result"]["value"]["turn_id"], *turn);
    assert_eq!(
        fixture
            .ledger()
            .session_executor_binding(&session.session_id)
            .unwrap(),
        Some(executor)
    );
    assert!(fixture.methods().contains(&"turn/interrupt".to_string()));
}

#[test]
fn app_server_host_binding_recovers_existing_outbox_without_another_thread_start() {
    use sha2::{Digest, Sha256};
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(false);
    let (_process, _launch, execute) = fixture.start(None).unwrap();
    let created = execute(json!({"operation":"create","execution_access":"read_only"})).unwrap();
    let request = "codex-host-binding-receipt";
    let intent = json!({"workspace_ref":fixture.workspace,"project_id":null,"runtime_provider":PROVIDER,"execution_access":"read_only"});
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&intent).unwrap()));
    let ledger = fixture.ledger();
    ledger
        .reserve_session_request(request, "create", &fingerprint, &intent)
        .unwrap();
    let mut payload = intent;
    payload["provider_session_id"] = created["provider_session_id"].clone();
    payload["executor_binding"] = created["executor_binding"].clone();
    ledger
        .update_session_request(request, "prepared", "external_created", &payload)
        .unwrap();
    let reopened = fixture.ledger();
    let receipt = crate::session_service::requests::reconcile(&reopened, request).unwrap();
    assert_eq!(
        crate::session_service::requests::reconcile(&reopened, request).unwrap(),
        receipt
    );
    let session = receipt["session"]["session_id"].as_str().unwrap();
    assert_eq!(
        serde_json::to_value(reopened.session_executor_binding(session).unwrap().unwrap()).unwrap(),
        created["executor_binding"]
    );
    assert_eq!(
        reopened
            .session_execution_access(session)
            .unwrap()
            .as_deref(),
        Some("read_only")
    );
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|m| m.as_str() == "thread/start")
            .count(),
        1
    );
    assert!(!fixture.methods().iter().any(|m| m == "turn/start"));
}

#[test]
fn history_replay_preserves_original_launch_and_rejects_conflicting_provenance() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new(false);
    let (_process, launch, execute) = fixture.start(None).unwrap();
    let (session, _) = fixture.created(&execute);
    fixture.send(&execute, &session, "replay-original").unwrap();
    let ledger = fixture.ledger();
    let deadline = Instant::now() + Duration::from_secs(5);
    let before = loop {
        let records = ledger
            .list_session_events(&session.session_id, 0, 30)
            .unwrap()
            .0;
        if records
            .iter()
            .any(|r| r.event.event_type == "turn.completed")
        {
            break records;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    for operation in ["snapshot", "reconcile", "snapshot"] {
        execute(json!({"operation":operation,"session_id":session.session_id})).unwrap();
    }
    let reopened = fixture.ledger();
    let after = reopened
        .list_session_events(&session.session_id, 0, 30)
        .unwrap()
        .0;
    assert_eq!(
        serde_json::to_value(&after).unwrap(),
        serde_json::to_value(&before).unwrap()
    );
    let stored = &before
        .iter()
        .find(|r| r.event.event_type == "turn.started")
        .unwrap()
        .event;
    for field in ["pid", "observed_at"] {
        let mut changed = stored.clone();
        changed.payload["executor_launch"][field] = if field == "pid" {
            json!(_process.id() as u64 + 1)
        } else {
            json!("2001-01-01T00:00:00Z")
        };
        assert!(reopened
            .append_session_event(&changed)
            .unwrap_err()
            .to_string()
            .contains("SESSION_EVENT_ID_CONFLICT"));
    }
    let mut changed = stored.clone();
    changed.payload["executor_binding"]["instance"]["executable_sha256"] = json!("0".repeat(64));
    assert!(reopened.append_session_event(&changed).is_err());
    let plain = codex_events::project(&json!({"method":"turn/started","params":{"threadId":session.provider_session_id,"turn":{"id":"historical-unobserved"}}})).unwrap().unwrap();
    reopened.append_session_event(&plain).unwrap();
    let mut observed = plain.clone();
    launch.annotate(&mut observed);
    assert_eq!(
        reopened
            .append_session_event(&observed)
            .unwrap()
            .unwrap()
            .event,
        plain
    );
    for malformed in [
        "missing_binding",
        "missing_launch",
        "invalid_binding",
        "invalid_pid",
        "invalid_time",
        "extra_launch_field",
        "changed_source",
    ] {
        let mut changed = observed.clone();
        match malformed {
            "missing_binding" => {
                changed
                    .payload
                    .as_object_mut()
                    .unwrap()
                    .remove("executor_binding");
            }
            "missing_launch" => {
                changed
                    .payload
                    .as_object_mut()
                    .unwrap()
                    .remove("executor_launch");
            }
            "invalid_binding" => {
                changed.payload["executor_binding"]["instance"]["executable_sha256"] =
                    json!("invalid")
            }
            "invalid_pid" => changed.payload["executor_launch"]["pid"] = json!(0),
            "invalid_time" => {
                changed.payload["executor_launch"]["observed_at"] = json!("not-a-time")
            }
            "extra_launch_field" => changed.payload["executor_launch"]["untrusted"] = json!(true),
            _ => changed.payload["different_source"] = json!(true),
        }
        assert!(
            reopened
                .append_session_event(&changed)
                .unwrap_err()
                .to_string()
                .contains("SESSION_EVENT_ID_CONFLICT"),
            "{malformed}"
        );
    }
}

#[test]
fn managed_codex_create_distinguishes_preflight_disconnect_from_submitted_create() {
    let fixture = Fixture::new(false);
    let fail_preflight = fixture.root.join("disconnect-before-create");
    std::fs::write(&fail_preflight, "").unwrap();
    let (process, _, call) = fixture.start(None).unwrap();
    let create = json!({"operation":"create","execution_access":"read_only"});
    assert_eq!(
        call(create.clone()).unwrap_err(),
        "CODEX_CREATE_PREFLIGHT_FAILED"
    );
    assert!(!fixture
        .methods()
        .iter()
        .any(|method| method == "thread/start"));
    drop(call);
    drop(process);
    std::fs::remove_file(fail_preflight).unwrap();

    std::fs::write(fixture.root.join("disconnect-after-create"), "").unwrap();
    let (_process, _, call) = fixture.start(None).unwrap();
    assert_eq!(call(create).unwrap_err(), "CODEX_RPC_DISCONNECTED");
    let methods = fixture.methods();
    assert_eq!(
        methods
            .iter()
            .filter(|method| *method == "thread/start")
            .count(),
        1
    );
    assert!(!methods.iter().any(|method| method == "turn/start"));
    assert!(fixture.root.join("native-created").is_file());
}

const PEER: &str = r#"
const fs=require('node:fs'),path=require('node:path'),readline=require('node:readline');
const root=__dirname,log=m=>fs.appendFileSync(path.join(root,'calls.jsonl'),JSON.stringify(m)+'\n');
fs.writeFileSync(path.join(root,'peer.pid'),String(process.pid));
const emit=m=>process.stdout.write(JSON.stringify(m)+'\n'),reply=(id,result)=>emit({id,result});
const meta={id:'binding-native',cwd:process.cwd(),status:{type:'notLoaded'}};let turns=[];
readline.createInterface({input:process.stdin}).on('line',line=>{const m=JSON.parse(line);log(m);
switch(m.method){
case 'initialize':return reply(m.id,{userAgent:fs.readFileSync(path.join(root,'identity.txt'),'utf8')});
case 'initialized':return;
case 'account/gatewayOAuth/read':if(fs.existsSync(path.join(root,'disconnect-before-create')))return process.exit(2);return reply(m.id,{required:false});
case 'mcpServerStatus/list':return reply(m.id,{data:[],nextCursor:null});
case 'thread/start':meta.status={type:'idle'};fs.writeFileSync(path.join(root,'native-created'),'1');if(fs.existsSync(path.join(root,'disconnect-after-create')))return process.exit(3);return reply(m.id,{thread:meta});
case 'thread/read':return reply(m.id,{thread:{...meta,turns}});
case 'thread/resume':meta.status={type:'idle'};return reply(m.id,{thread:meta});
case 'turn/start':{
 if(m.params.threadId!==meta.id)throw Error('wrong native thread');
 const badModel=m.params.model==='gpt-6-luna';
 const failed=badModel||fs.existsSync(path.join(root,'fail-next-turn'));
 const turn={id:m.params.clientUserMessageId,status:'inProgress',items:[]};turns.push(turn);
 emit({method:'turn/started',params:{threadId:meta.id,turn}});reply(m.id,{turn});
 if(!fs.existsSync(path.join(root,'hold'))){
   meta.status={type:failed?'systemError':'idle'};
   turn.status=failed?'failed':'completed';
   if(badModel)turn.error={message:'unexpected status 404 Not Found: Model "gpt-6-luna" is not supported by any configured account in this group. url: https://fixture.invalid/responses?token=fixture-secret',additionalDetails:'fixture-secret'};
   emit({method:'turn/completed',params:{threadId:meta.id,turn}});
 }else{meta.status={type:'systemError'};}return;}
case 'turn/interrupt':return reply(m.id,{});
default:throw Error('unexpected RPC '+m.method);
}}).on('close',()=>fs.writeFileSync(path.join(root,'peer-exited'),'1'));
"#;
