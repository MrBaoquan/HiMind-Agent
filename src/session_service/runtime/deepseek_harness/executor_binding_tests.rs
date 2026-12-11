//! Real owned subprocesses with synthetic ACP replies; no model or credentials.
use super::*;
use std::path::PathBuf;

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) workspace: String,
    pub(super) installation: Installation,
    log: PathBuf,
    version: PathBuf,
}

impl Fixture {
    pub(super) fn new(backend: Backend, copy_node: bool) -> Self {
        let root = std::env::temp_dir().join(format!(
            "managed-acp-binding-{}-{} 目录",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut command = std::process::Command::new("node");
        command.args(["-p", "process.execPath"]);
        crate::runtime::process::configure_hidden_process(&mut command);
        let output = command
            .output()
            .expect("Node is required for real ACP subprocess regressions");
        assert!(output.status.success());
        let mut executable = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
        if copy_node {
            let copy = root.join("pinned node.exe");
            std::fs::copy(&executable, &copy).unwrap();
            executable = copy;
        }
        let script = root.join("peer.cjs");
        let log = root.join("calls.jsonl");
        let version = root.join("version.txt");
        std::fs::write(&version, "fixture-v1").unwrap();
        std::fs::write(&script,r#"const fs=require('node:fs'),rl=require('node:readline');
const [backend,log,version]=process.argv.slice(2);
const config={sessionId:process.env.ACP_TEST_NATIVE_ID||'native-fixture',configOptions:[{id:'mode',currentValue:'build',options:[{value:'build'}]}]};
if(backend==='antigravity')config.configOptions.push({id:'model',category:'model',type:'select',currentValue:fs.existsSync(log+'.model')?fs.readFileSync(log+'.model','utf8'):'gemini-fixture-a',options:[{value:'gemini-fixture-a',name:'Fixture A'},{value:'gemini-fixture-b',name:'Fixture B'}]});
let pendingPrompt;
function reply(id,result){process.stdout.write(JSON.stringify({jsonrpc:'2.0',id,result})+'\n');}
function chunk(text){process.stdout.write(JSON.stringify({jsonrpc:'2.0',method:'session/update',params:{sessionId:config.sessionId,update:{sessionUpdate:'agent_message_chunk',messageId:'fixture-reply',content:{type:'text',text}}}})+'\n');}
function catalog(sessionId,availableCommands) {
 process.stdout.write(JSON.stringify({jsonrpc:'2.0',method:'session/update',params:{sessionId,update:{sessionUpdate:'available_commands_update',availableCommands}}})+'\n');
}
rl.createInterface({input:process.stdin}).on('line',line=>{
 const request=JSON.parse(line);fs.appendFileSync(log,JSON.stringify({method:request.method,pid:process.pid,prompt:request.params?.prompt,params:request.params,result:request.result})+'\n');
 if(backend==='antigravity'&&request.method==='session/cancel'){reply(pendingPrompt,{stopReason:'cancelled'});return;}
 if(backend==='antigravity'&&request.id==='fixture-permission'){
  if(request.result?.outcome?.outcome!=='selected')throw Error('Expected bound allow-once');
  chunk('Native streamed reply');reply(pendingPrompt,{stopReason:'end_turn'});return;
 }
 if(request.id===undefined)return;
 let result={};
 if(request.method==='initialize')result={protocolVersion:1,agentInfo:{name:backend==='antigravity'?'Antigravity ACP Server':backend==='opencode'?'OpenCode':'deepseek-harness-acp',version:fs.readFileSync(version,'utf8')},agentCapabilities:{sessionCapabilities:{resume:{},close:{}}}};
 else if(['session/new','session/resume'].includes(request.method))result=config;
 else if(backend==='antigravity'&&request.method==='session/set_config_option'){
  if(request.params.value==='gemini-fixture-b'&&fs.existsSync(log+'.model-refusal')){config.configOptions[1].currentValue='gemini-fixture-a';reply(request.id,config);return;}
  config.configOptions.find(row=>row.id===request.params.configId).currentValue=request.params.value;
  fs.writeFileSync(log+'.model',request.params.value);result=config;
 }
 else if(request.method==='session/prompt'){
  if(backend==='antigravity'){
   if(config.configOptions[1].currentValue!=='gemini-fixture-b')throw Error('Selected model not applied on dispatch');
   pendingPrompt=request.id;chunk('Native ');
   if(fs.existsSync(log+'.hold'))return;
   process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:'fixture-permission',method:'session/request_permission',params:{sessionId:config.sessionId,options:[{kind:'allow_once',optionId:'one'}]}})+'\n');return;
  }
  if(fs.existsSync(log+'.disconnect')){
   const chunk={jsonrpc:'2.0',method:'session/update',params:{sessionId:request.params.sessionId,update:{sessionUpdate:'agent_message_chunk',messageId:'partial',content:{type:'text',text:'Partial native reply'}}}};
   process.stdout.write(JSON.stringify(chunk)+'\n',()=>process.exit(2));return;
  }
  result={stopReason:'end_turn'};
 }
 if(request.method==='session/close'&&fs.existsSync(log+'.close-disconnect')){process.exit(3);return;}
 if(request.method==='session/resume'){
  catalog(config.sessionId,[{name:'summarize',description:'Summarize',input:{hint:'topic'}}]);
  catalog('other-native',[{name:'foreign',description:'Wrong session'}]);
 }
 process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:request.id,result})+'\n');
 if(request.method==='session/resume'&&fs.existsSync(log+'.withdraw'))catalog(config.sessionId,[]);
});"#).unwrap();
        let workspace = crate::workspace_registry::normalize_path(&root.to_string_lossy()).unwrap();
        let installation = Installation::protocol_fixture(
            backend,
            executable,
            vec![
                script.to_string_lossy().into_owned(),
                backend.namespace().into(),
                log.to_string_lossy().into_owned(),
                version.to_string_lossy().into_owned(),
            ],
        );
        Self {
            root,
            workspace,
            installation,
            log,
            version,
        }
    }
    fn owner(&self) -> Arc<Owner> {
        Arc::new(Owner {
            installation: self.installation.clone(),
            workspace: self.workspace.clone(),
            ledger: LocalRunLedger::new(self.root.join("ledger.sqlite3")),
            active: Mutex::default(),
        })
    }
    fn connect(&self, expected: Option<&SessionExecutorBinding>) -> Result<Process, String> {
        Process::connect_with_deadline(
            &self.installation,
            Path::new(&self.workspace),
            None,
            ExecutionAccess::ReadOnly,
            None,
            expected,
        )
    }
    pub(super) fn calls(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn antigravity_managed_lifecycle_confirms_model_stream_receipt_cancel_and_reopen() {
    let fixture = Fixture::new(Backend::Antigravity, false);
    let owner = fixture.owner();
    for access in [None, Some("read_only"), Some("workspace_write")] {
        assert!(creation_access_for(Backend::Antigravity, access).is_err());
    }
    let created = owner
        .dispatch(json!({"operation":"create","execution_access":"full_access"}))
        .unwrap();
    let executor: SessionExecutorBinding =
        serde_json::from_value(created["executor_binding"].clone()).unwrap();
    assert_eq!(
        executor.version.reported_name.as_deref(),
        Some("Antigravity ACP Server")
    );
    let session = crate::session_service::register_managed_session_with_executor(
        &owner.ledger,
        Backend::Antigravity.provider(),
        &fixture.workspace,
        None,
        created["provider_session_id"].as_str().unwrap(),
        Some("full_access"),
        Some(&executor),
    )
    .unwrap();
    drop(owner);
    let owner = fixture.owner();
    assert_eq!(owner.access(&session).unwrap(), ExecutionAccess::FullAccess);
    let settings=owner.dispatch(json!({"operation":"set_model","session_id":session.session_id,"model_id":"gemini-fixture-b"})).unwrap();
    assert_eq!(settings["current_model_id"], "gemini-fixture-b");
    assert_eq!(settings["available_models"].as_array().unwrap().len(), 2);
    let send = |request: &str| {
        owner.dispatch(json!({"operation":"send","session_id":session.session_id,"content":"synthetic text only","model_id":"gemini-fixture-b","request_id":request}))
    };
    let wait_idle = || {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !owner.active.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "Antigravity fixture did not settle"
            );
            thread::sleep(Duration::from_millis(10));
        }
    };
    send("agy-complete").unwrap();
    wait_idle();
    let events = owner
        .ledger
        .session_event_window(&session.session_id, 0, "after", 100)
        .unwrap();
    assert!(events.to_string().contains("Native Native streamed reply"));
    assert!(owner
        .ledger
        .session_request_observation(&session, "agy-complete", None)
        .unwrap()
        .is_some());
    assert!(fixture
        .calls()
        .iter()
        .any(|row| row["result"]["outcome"]["optionId"] == "one"));
    assert_eq!(
        owner
            .ledger
            .session_executor_binding(&session.session_id)
            .unwrap(),
        Some(executor)
    );
    // Refused model confirmation must never offer a prompt.
    std::fs::write(fixture.log.with_extension("jsonl.model-refusal"), "").unwrap();
    let prompts = || {
        fixture
            .calls()
            .iter()
            .filter(|row| row["method"] == "session/prompt")
            .count()
    };
    let before = prompts();
    let refusal = send("agy-refused").unwrap_err();
    assert!(refusal.contains("MODEL_UNCONFIRMED"), "{refusal}");
    wait_idle();
    assert_eq!(prompts(), before);
    std::fs::remove_file(fixture.log.with_extension("jsonl.model-refusal")).unwrap();
    std::fs::write(fixture.log.with_extension("jsonl.hold"), "").unwrap();
    let response = send("agy-cancel").unwrap();
    let turn = response["result"]["value"]["turn_id"].as_str().unwrap();
    owner.dispatch(json!({"operation":"interrupt","session_id":session.session_id,"expected_turn_id":turn})).unwrap();
    wait_idle();
    assert!(fixture
        .calls()
        .iter()
        .any(|row| row["method"] == "session/cancel"));
    let events = owner
        .ledger
        .session_event_window(&session.session_id, 0, "after", 100)
        .unwrap();
    assert!(events.to_string().contains("turn.canceled"));
    assert!(owner
        .ledger
        .session_request_observation(&session, "agy-cancel", None)
        .unwrap()
        .is_none());
    assert_eq!(prompts(), 2);
}

#[test]
fn managed_acp_real_create_reopen_and_resume_keep_exact_binding_and_original_turn() {
    for backend in [Backend::Harness, Backend::OpenCode] {
        let fixture = Fixture::new(backend, false);
        let owner = fixture.owner();
        let created = owner
            .dispatch(json!({"operation":"create","execution_access":"read_only"}))
            .unwrap();
        let executor: SessionExecutorBinding =
            serde_json::from_value(created["executor_binding"].clone()).unwrap();
        assert_eq!(executor.instance.provider_id, backend.provider());
        assert_eq!(
            executor.version.reported_version.as_deref(),
            Some("fixture-v1")
        );
        assert!(executor.version.configured.is_none());
        assert_eq!(
            executor.instance.executable_hash_scope,
            crate::store::local_runs::session_executor::ExecutableHashScope::LauncherFileOnly
        );
        let session = crate::session_service::register_managed_session_with_executor(
            &owner.ledger,
            backend.provider(),
            &fixture.workspace,
            None,
            created["provider_session_id"].as_str().unwrap(),
            Some("read_only"),
            Some(&executor),
        )
        .unwrap();
        drop(owner);
        let reopened = fixture.owner();
        let response=reopened.dispatch(json!({"operation":"send","session_id":session.session_id,"content":"synthetic protocol turn","request_id":"binding-request"})).unwrap();
        assert_eq!(response["result"]["value"]["accepted"], true);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !reopened.active.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "owned fixture did not finish");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            reopened
                .ledger
                .get_session_binding(&session.session_id)
                .unwrap(),
            Some(session.clone())
        );
        assert_eq!(
            reopened
                .ledger
                .session_executor_binding(&session.session_id)
                .unwrap(),
            Some(executor)
        );
        let events = reopened
            .ledger
            .session_event_window(&session.session_id, 0, "after", 50)
            .unwrap();
        let encoded = events.to_string();
        assert!(encoded.contains("executor_launch"));
        assert!(encoded.contains("launcher_file_only"));
        assert!(encoded.contains("fixture-v1"));
        assert_eq!(
            fixture
                .calls()
                .iter()
                .filter(|call| call["method"] == "session/prompt")
                .count(),
            1
        );
        assert_eq!(
            fixture
                .calls()
                .iter()
                .filter(|call| call["method"] == "session/resume")
                .count(),
            1
        );
        assert_eq!(
            fixture
                .calls()
                .iter()
                .filter(|call| call["method"] == "session/new")
                .count(),
            1
        );
    }
}

#[test]
fn managed_harness_reconnect_preserves_partial_reply_without_resending() {
    let fixture = Fixture::new(Backend::Harness, false);
    let owner = fixture.owner();
    let created = owner
        .dispatch(json!({"operation":"create","execution_access":"read_only"}))
        .unwrap();
    let executor = serde_json::from_value(created["executor_binding"].clone()).unwrap();
    let session = crate::session_service::register_managed_session_with_executor(
        &owner.ledger,
        Backend::Harness.provider(),
        &fixture.workspace,
        None,
        created["provider_session_id"].as_str().unwrap(),
        Some("read_only"),
        Some(&executor),
    )
    .unwrap();
    let marker = fixture.log.with_extension("jsonl.disconnect");
    std::fs::write(&marker, "").unwrap();
    let send = |id| {
        owner
            .dispatch(json!({
                "operation":"send","session_id":session.session_id,
                "content":"synthetic protocol turn","request_id":id
            }))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !owner.active.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "ACP fixture did not finish");
            thread::sleep(Duration::from_millis(10));
        }
    };
    let read_events = || {
        owner
            .ledger
            .session_event_window(&session.session_id, 0, "after", 50)
            .unwrap()["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["event"].clone())
            .collect::<Vec<_>>()
    };
    send("disconnect-fixture-request");
    let events = read_events();
    assert!(events.iter().any(|event| {
        event["event_type"] == "message.assistant"
            && event["payload"]["content"] == "Partial native reply"
    }));
    assert_eq!(
        events.last().unwrap()["payload"]["native_outcome"],
        "unknown"
    );
    std::fs::remove_file(marker).unwrap();
    let reconnected = owner
        .dispatch(json!({"operation":"reconnect","session_id":session.session_id}))
        .unwrap();
    assert_eq!(reconnected["native_session_verified"], true);
    assert_eq!(read_events(), events);
    let calls = fixture.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|row| row["method"] == "session/new")
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|row| row["method"] == "session/prompt")
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|row| row["method"] == "session/resume")
            .count(),
        2
    );

    std::fs::write(fixture.log.with_extension("jsonl.close-disconnect"), "").unwrap();
    send("close-disconnect-fixture-request");
    assert_eq!(
        read_events().last().unwrap()["event_type"],
        "turn.completed"
    );
}

#[test]
fn managed_acp_command_checks_session_catalog_again_before_sending_native_prompt() {
    for backend in [Backend::Harness, Backend::OpenCode] {
        let fixture = Fixture::new(backend, false);
        let owner = fixture.owner();
        let created = owner
            .dispatch(json!({"operation":"create","execution_access":"read_only"}))
            .unwrap();
        let executor = serde_json::from_value(created["executor_binding"].clone()).unwrap();
        let session = crate::session_service::register_managed_session_with_executor(
            &owner.ledger,
            backend.provider(),
            &fixture.workspace,
            None,
            created["provider_session_id"].as_str().unwrap(),
            Some("read_only"),
            Some(&executor),
        )
        .unwrap();
        let list = || {
            owner
                .dispatch(json!({"operation":"commands","session_id":session.session_id}))
                .unwrap()
        };
        let catalog = list();
        assert_eq!(catalog.as_array().unwrap().len(), 1);
        assert_eq!(catalog[0]["name"], "summarize");
        let revision = catalog[0]["revision"].as_str().unwrap();
        let command = |request_id: &str| {
            owner.dispatch(json!({"operation":"command",
            "session_id":session.session_id,"content":"/summarize work","request_id":request_id,
            "catalog_revision":revision}))
        };
        let wait_for_idle = || {
            let until = Instant::now() + Duration::from_secs(5);
            while !owner.active.lock().unwrap().is_empty() {
                assert!(Instant::now() < until, "ACP fixture turn did not settle");
                thread::sleep(Duration::from_millis(10));
            }
        };
        command("fixture-native-command").unwrap();
        wait_for_idle();
        let withdrawal = fixture.log.with_extension("jsonl.withdraw");
        std::fs::write(withdrawal, "").unwrap();
        assert_eq!(list(), json!([]));
        assert_eq!(
            command("fixture-withdrawn-command").unwrap_err(),
            "SESSION_COMMAND_STALE"
        );
        wait_for_idle();
        owner
            .dispatch(json!({"operation":"send", "session_id":session.session_id,
            "content":"/summarize work","request_id":"fixture-literal-command"}))
            .unwrap();
        wait_for_idle();
        let prompts: Vec<_> = fixture
            .calls()
            .into_iter()
            .filter_map(|call| call["prompt"][0]["text"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(
            prompts,
            ["/summarize work", "User message:\n/summarize work"]
        );
    }
}

#[test]
fn managed_opencode_242_rejects_unverified_old_session_before_dispatch() {
    let fixture = Fixture::new(Backend::OpenCode, false);
    std::fs::write(&fixture.version, "2.4.2").unwrap();
    let owner = fixture.owner();
    let process = fixture.connect(None).unwrap();
    let binding = process.executor.clone().unwrap();
    drop(process);
    let session = crate::session_service::register_managed_session_with_executor(
        &owner.ledger,
        Backend::OpenCode.provider(),
        &fixture.workspace,
        None,
        "legacy-id-without-native-policy-record",
        Some("read_only"),
        Some(&binding),
    )
    .unwrap();
    let (delivered, receipt) = mpsc::channel();
    let (_cancel, controls) = mpsc::channel();
    assert_eq!(
        owner.run(
            &session,
            "opencode-unverified",
            "request-unverified",
            "synthetic prompt must stay local",
            None,
            None,
            &Mutex::new(approvals::Approvals::default()),
            controls,
            &delivered,
            ExecutionAccess::ReadOnly,
            None,
            &PromptDispatch(Mutex::new(PromptPhase::Connect)),
        ),
        Err("OPENCODE_SESSION_BINDING_UNCONFIRMED".into())
    );
    assert!(receipt.try_recv().is_err());
    assert_eq!(
        owner.turn_state(&session.session_id).unwrap()["as_of_sequence"],
        0
    );
    assert_eq!(
        fixture
            .calls()
            .iter()
            .map(|row| row["method"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["initialize", "initialize"]
    );
}

#[test]
fn changed_configuration_is_rejected_before_any_replacement_peer_is_started() {
    let fixture = Fixture::new(Backend::OpenCode, false);
    let original = fixture.connect(None).unwrap();
    let binding = original.executor.clone().unwrap();
    drop(original);
    let before = fixture.calls();
    let changed = Installation::protocol_fixture(
        Backend::OpenCode,
        binding.instance.executable.clone(),
        vec![
            fixture.root.join("peer.cjs").to_string_lossy().into_owned(),
            "opencode".into(),
            fixture.log.to_string_lossy().into_owned(),
            fixture.version.to_string_lossy().into_owned(),
            "different-configuration".into(),
        ],
    );
    let result = Process::connect_with_deadline(
        &changed,
        Path::new(&fixture.workspace),
        None,
        ExecutionAccess::ReadOnly,
        None,
        Some(&binding),
    );
    assert!(matches!(result,Err(error) if error=="SESSION_EXECUTOR_BINDING_CONFLICT"));
    assert_eq!(fixture.calls(), before);
}

#[test]
fn changed_initialize_identity_is_rejected_and_reaped_before_native_resume_or_prompt() {
    let fixture = Fixture::new(Backend::Harness, false);
    let original = fixture.connect(None).unwrap();
    let binding = original.executor.clone().unwrap();
    drop(original);
    std::fs::write(&fixture.version, "fixture-v2").unwrap();
    assert!(
        matches!(fixture.connect(Some(&binding)),Err(error) if error=="SESSION_EXECUTOR_BINDING_CONFLICT")
    );
    let calls = fixture.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call["method"] == "initialize"));
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{OpenProcess, WaitForSingleObject},
        };
        let pid = calls.last().unwrap()["pid"].as_u64().unwrap() as u32;
        let handle = unsafe { OpenProcess(0x0010_0000, 0, pid) };
        if !handle.is_null() {
            assert_eq!(
                unsafe { WaitForSingleObject(handle, 0) },
                0,
                "mismatched owned peer is still running"
            );
            unsafe { CloseHandle(handle) };
        }
    }
}

#[test]
fn same_path_content_change_and_missing_launcher_never_fall_back_to_path_discovery() {
    use crate::session_service::runtime::retry_fixture_sharing;
    use std::io::{Seek, SeekFrom};
    let fixture = Fixture::new(Backend::OpenCode, true);
    let process = fixture.connect(None).unwrap();
    let expected = process.executor.clone().unwrap();
    drop(process);
    let launch = Launch::prepare(
        &fixture.installation,
        Path::new(&fixture.workspace),
        ExecutionAccess::ReadOnly,
    )
    .unwrap();
    let file = expected.instance.executable.clone();
    let wait_for_image = || std::thread::sleep(Duration::from_millis(20));
    let mut opened = retry_fixture_sharing(
        || {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&file)
        },
        wait_for_image,
    )
    .unwrap();
    opened.seek(SeekFrom::End(-1)).unwrap();
    let mut byte = [0];
    opened.read_exact(&mut byte).unwrap();
    opened.seek(SeekFrom::End(-1)).unwrap();
    opened.write_all(&[byte[0] ^ 1]).unwrap();
    drop(opened);
    assert_eq!(
        launch.validate_file().unwrap_err(),
        "SESSION_EXECUTOR_EXECUTABLE_CHANGED"
    );
    assert!(
        matches!(fixture.connect(Some(&expected)),Err(error) if error=="SESSION_EXECUTOR_BINDING_CONFLICT")
    );
    drop(launch);
    retry_fixture_sharing(|| std::fs::remove_file(&file), wait_for_image).unwrap();
    assert!(
        matches!(fixture.connect(Some(&expected)),Err(error) if error=="SESSION_EXECUTOR_EXECUTABLE_UNAVAILABLE")
    );
    assert_eq!(fixture.calls().len(), 1);
}

#[test]
fn legacy_unbound_sessions_keep_history_but_cannot_launch_model_operations_or_send() {
    let fixture = Fixture::new(Backend::Harness, false);
    let owner = fixture.owner();
    let session = SessionRuntimeReference::new_managed(
        PROVIDER,
        "legacy-native",
        Some(fixture.workspace.clone()),
        None,
    )
    .unwrap();
    owner
        .ledger
        .register_session_binding_with_access(&session, Some("read_only"))
        .unwrap();
    for operation in ["send", "settings", "set_model"] {
        assert_eq!(owner.dispatch(json!({"operation":operation,"session_id":session.session_id,"content":"must not be sent","request_id":"legacy-request","model_id":"new"})).unwrap_err(),"SESSION_EXECUTOR_UNBOUND");
    }
    owner
        .dispatch(json!({"operation":"preview","session_id":session.session_id}))
        .unwrap();
    owner
        .dispatch(json!({"operation":"reconcile","session_id":session.session_id}))
        .unwrap();
    assert!(fixture.calls().is_empty());
    assert!(owner.active.lock().unwrap().is_empty());
    assert_eq!(
        owner
            .ledger
            .session_executor_binding(&session.session_id)
            .unwrap(),
        None
    );
    assert_eq!(
        owner
            .ledger
            .get_session_binding(&session.session_id)
            .unwrap(),
        Some(session)
    );
}
