//! Real native executable/Node children speaking synthetic CLI frames only.
use super::*;
use crate::session_service::runtime::retry_fixture_sharing;
use crate::store::local_runs::session_executor::SessionExecutorBinding;
use std::{ffi::OsString, sync::LazyLock};

struct Fixture {
    root: PathBuf,
    executable: PathBuf,
    workspace: String,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl Fixture {
    fn new() -> Self {
        static EXECUTABLE: LazyLock<PathBuf> = LazyLock::new(|| {
            let root = std::env::temp_dir()
                .join(format!("claude-binding-build-{}", rand::random::<u64>()));
            std::fs::create_dir_all(&root).unwrap();
            let node = crate::runtime::process::resolve_executable("node").unwrap();
            let source = root.join("launcher.rs");
            std::fs::write(
                &source,
                LAUNCHER.replace("NODE_EXECUTABLE", &format!("{node:?}")),
            )
            .unwrap();
            let exe = root.join("synthetic-claude.exe");
            let output = crate::runtime::process::hidden_command("rustc")
                .arg(source)
                .args(["--edition=2021", "-C", "debuginfo=0", "-o"])
                .arg(&exe)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            exe
        });
        let root =
            std::env::temp_dir().join(format!("claude-binding-{} 目录", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let executable = root.join("synthetic claude.exe");
        std::fs::copy(&*EXECUTABLE, &executable).unwrap();
        // A harmless PE overlay permits a valid same-length file drift fixture.
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&executable)
            .unwrap()
            .write_all(b"A")
            .unwrap();
        std::fs::write(root.join("version.txt"), "fixture-v1 (Claude Code)").unwrap();
        std::fs::write(root.join("peer.cjs"), PEER).unwrap();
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
        std::env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", &registry);
        let workspace = crate::workspace_registry::normalize_path(root.to_str().unwrap()).unwrap();
        Self {
            root,
            executable,
            workspace,
            saved,
        }
    }

    fn owner(&self) -> Arc<Owner> {
        Arc::new(Owner {
            executable: self.executable.clone(),
            workspace: self.workspace.clone(),
            personal: None,
            ledger: LocalRunLedger::new(self.root.join("ledger.sqlite3")),
            active: Mutex::default(),
        })
    }

    fn created(&self, access: Option<&str>) -> (SessionRuntimeReference, SessionExecutorBinding) {
        let owner = self.owner();
        let created = owner
            .dispatch(json!({"operation":"create","execution_access":access}))
            .unwrap();
        let executor: SessionExecutorBinding =
            serde_json::from_value(created["executor_binding"].clone()).unwrap();
        let session = crate::session_service::register_managed_session_with_executor(
            &owner.ledger,
            PROVIDER,
            &self.workspace,
            None,
            created["provider_session_id"].as_str().unwrap(),
            access,
            Some(&executor),
        )
        .unwrap();
        (session, executor)
    }

    fn calls(&self) -> Vec<Value> {
        std::fs::read_to_string(self.root.join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn versions(&self) -> usize {
        std::fs::read_to_string(self.root.join("versions.log"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn send(
        &self,
        owner: &Arc<Owner>,
        session: &SessionRuntimeReference,
        request: &str,
    ) -> Result<Value, String> {
        owner.dispatch(json!({"operation":"send","session_id":session.session_id,
            "content":"synthetic protocol input","request_id":request}))
    }

    fn wait(&self, owner: &Arc<Owner>, session: &SessionRuntimeReference) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while owner
            .active
            .lock()
            .unwrap()
            .contains_key(&session.session_id)
        {
            assert!(Instant::now() < deadline, "synthetic CLI did not finish");
            thread::sleep(Duration::from_millis(20));
        }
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
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn native_cli_binding_survives_reopen_and_preserves_original_permission_and_turn() {
    let _lock = crate::store::paths::test_env_lock();
    for mode in [None, Some("read_only"), Some("full_access")] {
        let fixture = Fixture::new();
        let (session, executor) = fixture.created(mode);
        assert_eq!(
            executor.instance.executable,
            fixture.executable.canonicalize().unwrap()
        );
        assert_eq!(
            executor.version.reported_version.as_deref(),
            Some("fixture-v1")
        );
        assert_eq!(
            executor.version.source,
            Some(crate::store::local_runs::session_executor::VersionSource::CliVersion)
        );
        assert_eq!(executor.version.configured, None);
        assert!(
            fixture.calls().is_empty(),
            "create may run --version but never a native prompt"
        );
        for (index, request) in ["binding-first", "binding-resumed"].into_iter().enumerate() {
            let owner = fixture.owner();
            assert_eq!(
                owner
                    .ledger
                    .session_executor_binding(&session.session_id)
                    .unwrap(),
                Some(executor.clone())
            );
            let receipt = fixture.send(&owner, &session, request).unwrap();
            let turn = wire::request_uuid(request);
            assert_eq!(receipt["result"]["value"]["turn_id"], turn);
            fixture.wait(&owner, &session);
            assert_eq!(
                owner
                    .ledger
                    .session_turn_state(&session.session_id)
                    .unwrap()["outcome"],
                "turn.completed"
            );
            let events = owner
                .ledger
                .session_event_window(&session.session_id, 0, "after", 30)
                .unwrap();
            let started = events["events"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| {
                    row["event"]["event_type"] == "turn.started" && row["event"]["turn_id"] == turn
                })
                .unwrap();
            let observed: SessionExecutorBinding =
                serde_json::from_value(started["event"]["payload"]["executor_binding"].clone())
                    .unwrap();
            executor.ensure_matches(&observed).unwrap();
            assert!(
                started["event"]["payload"]["executor_launch"]["pid"]
                    .as_u64()
                    .unwrap()
                    > 0
            );
            let calls = fixture.calls();
            let call = &calls[index];
            assert_eq!(call["native"], session.provider_session_id);
            assert_eq!(call["uuid"], turn);
            assert_eq!(call["resume"], index > 0);
            let args = call["args"].as_array().unwrap();
            let arg = |key: &str| {
                args.iter()
                    .position(|v| v == key)
                    .map(|i| args[i + 1].as_str().unwrap())
            };
            let access = Access::parse(mode).unwrap();
            assert_eq!(arg("--permission-mode"), Some(access.permission_mode()));
            assert_eq!(arg("--tools"), Some(access.tools()));
            assert_eq!(
                arg("--setting-sources"),
                Some(if mode == Some("full_access") {
                    "user,project,local"
                } else {
                    "user"
                })
            );
            assert_eq!(
                owner
                    .ledger
                    .session_executor_binding(&session.session_id)
                    .unwrap(),
                Some(executor.clone())
            );
        }
    }
}

#[test]
fn changed_file_path_and_configuration_are_rejected_before_even_version_execution() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new();
    let (session, _) = fixture.created(Some("read_only"));
    let owner = fixture.owner();
    let versions = fixture.versions();
    let original = std::fs::read(&fixture.executable).unwrap();
    let mut changed = original.clone();
    *changed.last_mut().unwrap() = b'B';
    let wait_for_image = || std::thread::sleep(Duration::from_millis(20));
    retry_fixture_sharing(
        || std::fs::write(&fixture.executable, &changed),
        wait_for_image,
    )
    .unwrap();
    assert_eq!(
        fixture
            .send(&owner, &session, "binding-file-change")
            .unwrap_err(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    assert_eq!(fixture.versions(), versions);
    retry_fixture_sharing(
        || std::fs::write(&fixture.executable, &original),
        wait_for_image,
    )
    .unwrap();
    let moved = fixture.root.join("alternative.exe");
    retry_fixture_sharing(
        || std::fs::rename(&fixture.executable, &moved),
        wait_for_image,
    )
    .unwrap();
    assert_eq!(
        fixture
            .send(&owner, &session, "binding-file-missing")
            .unwrap_err(),
        "SESSION_EXECUTOR_EXECUTABLE_UNAVAILABLE"
    );
    let other = Arc::new(Owner {
        executable: moved.clone(),
        workspace: fixture.workspace.clone(),
        personal: None,
        ledger: LocalRunLedger::new(owner.ledger.path()),
        active: Mutex::default(),
    });
    assert_eq!(
        fixture
            .send(&other, &session, "binding-path-change")
            .unwrap_err(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    retry_fixture_sharing(
        || std::fs::rename(&moved, &fixture.executable),
        wait_for_image,
    )
    .unwrap();
    let expected = owner
        .ledger
        .session_executor_binding(&session.session_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        Launch::capture(
            &fixture.executable,
            Path::new(&fixture.workspace),
            Access::Full,
            Some(&expected)
        )
        .err()
        .unwrap(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    assert_eq!(fixture.versions(), versions);
    assert!(fixture.calls().is_empty());
    assert!(owner.active.lock().unwrap().is_empty());
    assert_eq!(
        owner
            .ledger
            .session_turn_state(&session.session_id)
            .unwrap()["as_of_sequence"],
        0
    );
}

#[test]
fn changed_reported_version_is_not_authentication_and_never_sends_input() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new();
    let (session, executor) = fixture.created(Some("read_only"));
    let owner = fixture.owner();
    std::fs::write(fixture.root.join("version.txt"), "fixture-v2 (Claude Code)").unwrap();
    assert_eq!(
        fixture
            .send(&owner, &session, "binding-version-change")
            .unwrap_err(),
        "SESSION_EXECUTOR_BINDING_CONFLICT"
    );
    assert_eq!(fixture.versions(), 2);
    assert!(fixture.calls().is_empty());
    assert_eq!(
        owner
            .ledger
            .session_executor_binding(&session.session_id)
            .unwrap(),
        Some(executor)
    );
    assert_eq!(
        owner
            .ledger
            .session_turn_state(&session.session_id)
            .unwrap()["as_of_sequence"],
        0
    );
}

#[test]
fn legacy_unbound_history_and_reconcile_never_create_a_binding_or_execute_a_program() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new();
    let owner = fixture.owner();
    let session = SessionRuntimeReference::new_managed(
        PROVIDER,
        &new_native_id().unwrap(),
        Some(fixture.workspace.clone()),
        None,
    )
    .unwrap();
    owner.ledger.register_session_binding(&session).unwrap();
    assert_eq!(
        fixture
            .send(&owner, &session, "binding-unbound")
            .unwrap_err(),
        "SESSION_EXECUTOR_UNBOUND"
    );
    assert_eq!(
        owner
            .dispatch(json!({"operation":"reconcile","session_id":session.session_id}))
            .unwrap()["live"],
        false
    );
    owner
        .dispatch(json!({"operation":"preview","session_id":session.session_id}))
        .unwrap();
    assert!(owner
        .ledger
        .session_executor_binding(&session.session_id)
        .unwrap()
        .is_none());
    assert_eq!(fixture.versions(), 0);
    assert!(fixture.calls().is_empty());
    assert!(owner
        .dispatch(
            json!({"operation":"create","execution_access":"read_only","executor_binding":{}})
        )
        .is_err());
    assert_eq!(fixture.versions(), 0);
}

#[test]
fn host_created_cli_binding_recovers_through_existing_outbox_without_a_second_create() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new();
    let owner = fixture.owner();
    let created = owner
        .dispatch(json!({"operation":"create","execution_access":"read_only"}))
        .unwrap();
    let request = "binding-cli-receipt";
    let intent = json!({"workspace_ref":fixture.workspace,"project_id":null,"runtime_provider":PROVIDER,"execution_access":"read_only"});
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&intent).unwrap()));
    owner
        .ledger
        .reserve_session_request(request, "create", &fingerprint, &intent)
        .unwrap();
    let mut payload = intent;
    payload["provider_session_id"] = created["provider_session_id"].clone();
    payload["executor_binding"] = created["executor_binding"].clone();
    owner
        .ledger
        .update_session_request(request, "prepared", "external_created", &payload)
        .unwrap();
    drop(owner);
    let reopened = fixture.owner();
    let result = crate::session_service::requests::reconcile(&reopened.ledger, request).unwrap();
    assert_eq!(
        crate::session_service::requests::reconcile(&reopened.ledger, request).unwrap(),
        result
    );
    let session: SessionRuntimeReference =
        serde_json::from_value(result["session"].clone()).unwrap();
    let stored = reopened
        .ledger
        .session_executor_binding(&session.session_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(stored).unwrap(),
        created["executor_binding"]
    );
    assert_eq!(fixture.versions(), 1);
    assert!(fixture.calls().is_empty());
    fixture
        .send(&reopened, &session, "binding-after-receipt")
        .unwrap();
    fixture.wait(&reopened, &session);
    assert_eq!(fixture.calls().len(), 1);
    assert_eq!(reopened.ledger.list_session_bindings(10, 0).unwrap().1, 1);
}

#[test]
fn bound_cli_stop_and_resume_keep_original_owner_and_binding() {
    let _lock = crate::store::paths::test_env_lock();
    let fixture = Fixture::new();
    let (session, executor) = fixture.created(Some("read_only"));
    let owner = fixture.owner();
    std::fs::write(fixture.root.join("hold"), "synthetic in-flight turn").unwrap();
    fixture.send(&owner, &session, "binding-stopped").unwrap();
    let turn = wire::request_uuid("binding-stopped");
    let receipt=owner.dispatch(json!({"operation":"interrupt","session_id":session.session_id,"expected_turn_id":turn})).unwrap();
    assert_eq!(receipt["result"]["value"]["turn_id"], turn);
    fixture.wait(&owner, &session);
    assert_eq!(
        owner
            .ledger
            .session_turn_state(&session.session_id)
            .unwrap()["outcome"],
        "turn.canceled"
    );
    std::fs::remove_file(fixture.root.join("hold")).unwrap();
    fixture
        .send(&owner, &session, "binding-after-stop")
        .unwrap();
    fixture.wait(&owner, &session);
    assert_eq!(
        owner
            .ledger
            .session_turn_state(&session.session_id)
            .unwrap()["outcome"],
        "turn.completed"
    );
    assert_eq!(fixture.calls().len(), 2);
    assert_eq!(fixture.calls()[1]["resume"], true);
    assert_eq!(
        owner
            .ledger
            .session_executor_binding(&session.session_id)
            .unwrap(),
        Some(executor)
    );
}

const LAUNCHER: &str = r#"
use std::{fs,io::Write,process::{Command,Stdio}};
fn main(){
 let home=std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
 let args:Vec<String>=std::env::args().skip(1).collect();
 if args==["--version"] {
  writeln!(fs::OpenOptions::new().create(true).append(true).open(home.join("versions.log")).unwrap(),"version").unwrap();
  println!("{}",fs::read_to_string(home.join("version.txt")).unwrap());return;
 }
 let status=Command::new(NODE_EXECUTABLE).arg(home.join("peer.cjs")).args(args)
  .stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit()).status().unwrap();
 std::process::exit(status.code().unwrap_or(1));
}
"#;

const PEER: &str = r#"
const fs=require('node:fs'),readline=require('node:readline'),path=require('node:path');
const args=process.argv.slice(2),arg=k=>args[args.indexOf(k)+1],resume=args.includes('--resume');
const native=arg(resume?'--resume':'--session-id'),full=arg('--permission-mode')==='bypassPermissions';
const tools=full?['Read','Write','Edit','Bash']:arg('--tools')?['Read','Glob','Grep']:[];
const emit=v=>process.stdout.write(JSON.stringify({session_id:native,...v})+'\n');
readline.createInterface({input:process.stdin}).on('line',line=>{
 const row=JSON.parse(line);
 if(row.type==='control_request'&&row.request.subtype==='interrupt'){
  emit({type:'control_response',response:{subtype:'success',request_id:row.request_id}});
  emit({type:'result',subtype:'error_during_execution',is_error:true});return;
 }
 if(row.type!=='user')process.exit(42);
 fs.appendFileSync(path.join(__dirname,'calls.jsonl'),JSON.stringify({args,native,resume,uuid:row.uuid,pid:process.pid})+'\n');
 emit({type:'system',subtype:'init',tools,mcp_servers:[],permissionMode:arg('--permission-mode')});
 emit({...row,isReplay:true});
 if(fs.existsSync(path.join(__dirname,'hold')))return;
 emit({type:'assistant',uuid:'fixture-response',message:{content:[{type:'text',text:'synthetic reply'}]}});
 emit({type:'result',subtype:'success',is_error:false});
});
"#;
