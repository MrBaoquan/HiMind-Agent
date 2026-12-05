//! Public Codex app-server JSONL protocol over an owned local process.
//! This transport does not read personal config or auth files.
use super::codex_questions::Questions;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc, Arc, Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAX_FRAME: usize = 4 * 1024 * 1024;
type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>>;
pub(crate) type Observer = Arc<dyn Fn(Value) -> Result<(), String> + Send + Sync>;
type QuestionScope = Arc<dyn Fn(&str, bool, bool) -> Option<String> + Send + Sync>;
type DynamicTool = Arc<dyn Fn(&Value) -> Value + Send + Sync>;

#[derive(Default)]
struct BrowserCalls {
    attempted: HashMap<(String, String), HashSet<String>>,
}

impl BrowserCalls {
    fn reserve(&mut self, params: &Value) -> Result<(), &'static str> {
        if params["tool"] != "himind_browser"
            || !matches!(
                params["arguments"]["action"].as_str(),
                Some("navigate" | "click" | "type")
            )
        {
            return Ok(());
        }
        let id = |field: &str| {
            params[field]
                .as_str()
                .and_then(super::events::native_item_id)
                .ok_or("WORKBENCH_BROWSER_CALL_ID")
        };
        let key = (id("threadId")?.to_owned(), id("turnId")?.to_owned());
        let call = id("callId")?;
        if self.attempted.len() >= 64 && !self.attempted.contains_key(&key) {
            return Err("WORKBENCH_BROWSER_CALL_LIMIT");
        }
        let attempted = self.attempted.entry(key).or_default();
        if attempted.contains(call) {
            return Err("WORKBENCH_BROWSER_CALL_ALREADY_ATTEMPTED");
        }
        if attempted.len() >= 256 {
            return Err("WORKBENCH_BROWSER_CALL_LIMIT");
        }
        attempted.insert(call.to_owned());
        Ok(())
    }

    fn finish(&mut self, params: &Value) {
        if let (Some(thread), Some(turn)) =
            (params["threadId"].as_str(), params["turn"]["id"].as_str())
        {
            self.attempted.remove(&(thread.to_owned(), turn.to_owned()));
        }
    }
}

#[derive(Clone)]
pub(crate) struct Rpc {
    writer: mpsc::SyncSender<Value>,
    pending: Pending,
    sequence: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    pub(super) questions: Arc<Mutex<Questions>>,
}

fn fail_pending(pending: &Pending) {
    if let Ok(mut pending) = pending.lock() {
        for (_, sender) in pending.drain() {
            let _ = sender.send(Err("CODEX_RPC_DISCONNECTED".into()));
        }
    }
}

impl Rpc {
    pub(super) fn connected(&self) -> bool {
        !self.shutdown.load(Ordering::Acquire)
    }

    pub(super) fn notify(&self, message: Value) -> Result<(), String> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err("CODEX_RPC_DISCONNECTED".into());
        }
        if serde_json::to_vec(&message)
            .map_err(|_| "CODEX_RPC_FRAME_INVALID")?
            .len()
            > MAX_FRAME
        {
            return Err("CODEX_RPC_FRAME_TOO_LARGE".into());
        }
        self.writer
            .try_send(message)
            .map_err(|_| "CODEX_RPC_WRITER_UNAVAILABLE".into())
    }

    pub(super) fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.call_with_timeout(method, params, Duration::from_secs(30))
    }

    pub(crate) fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.submit_guarded(method, params, || Ok(()))?
            .wait(timeout)
    }

    pub(super) fn submit_guarded<G>(
        &self,
        method: &str,
        params: Value,
        authorize_enqueue: impl FnOnce() -> Result<G, String>,
    ) -> Result<SubmittedCall<'_>, String> {
        let id = self.sequence.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        {
            let mut pending = self.pending.lock().map_err(|_| "CODEX_RPC_LOCK_FAILED")?;
            if pending.len() >= 64 {
                return Err("CODEX_RPC_OVERLOADED".into());
            }
            pending.insert(id, sender);
        }
        let frame = json!({"id":id,"method":method,"params":params});
        let submitted = authorize_enqueue().and_then(|_authorization| self.notify(frame));
        if let Err(error) = submitted {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&id);
            }
            return Err(error);
        }
        Ok(SubmittedCall {
            rpc: self,
            id,
            receiver,
        })
    }
}

pub(super) struct SubmittedCall<'a> {
    rpc: &'a Rpc,
    id: u64,
    receiver: mpsc::Receiver<Result<Value, String>>,
}

impl SubmittedCall<'_> {
    pub(super) fn wait(self, timeout: Duration) -> Result<Value, String> {
        self.wait_inner(timeout, true)
    }

    pub(super) fn wait_preserving_connection(self, timeout: Duration) -> Result<Value, String> {
        self.wait_inner(timeout, false)
    }

    fn wait_inner(self, timeout: Duration, disconnect: bool) -> Result<Value, String> {
        match self.receiver.recv_timeout(timeout) {
            Ok(response) => response,
            Err(_) => {
                if let Ok(mut pending) = self.rpc.pending.lock() {
                    pending.remove(&self.id);
                }
                if disconnect {
                    // Do not retry an uncertain submission. The owner reconciles it.
                    self.rpc.shutdown.store(true, Ordering::Release);
                    fail_pending(&self.rpc.pending);
                }
                Err("CODEX_RPC_OUTCOME_UNCERTAIN".into())
            }
        }
    }
}

pub(crate) struct CodexProcess {
    child: Child,
    tree: Option<crate::runtime::owned_tree::OwnedTree>,
    drained: Arc<AtomicBool>,
    pub rpc: Rpc,
    pub(super) initialized_user_agent: String,
    readers: Vec<JoinHandle<()>>,
}

impl CodexProcess {
    pub(super) fn start(command: &mut Command, observer: Observer) -> Result<Self, String> {
        Self::start_with_timeout(command, observer, Duration::from_secs(30))
    }

    pub(super) fn start_with_timeout(
        command: &mut Command,
        observer: Observer,
        initialize_timeout: Duration,
    ) -> Result<Self, String> {
        Self::start_inner(
            command,
            observer,
            initialize_timeout,
            false,
            false,
            None,
            None,
        )
    }

    pub(super) fn start_managed(
        command: &mut Command,
        observer: Observer,
        question_scope: QuestionScope,
        dynamic_tool: DynamicTool,
    ) -> Result<Self, String> {
        Self::start_inner(
            command,
            observer,
            Duration::from_secs(30),
            false,
            true,
            Some(question_scope),
            Some(dynamic_tool),
        )
    }

    /// A private host operation cannot ask a person for input or accept a
    /// server request. Shut down the transport if it crosses that boundary.
    #[allow(dead_code)]
    pub(crate) fn start_strict(
        command: &mut Command,
        observer: Observer,
        initialize_timeout: Duration,
    ) -> Result<Self, String> {
        Self::start_inner(
            command,
            observer,
            initialize_timeout,
            true,
            false,
            None,
            None,
        )
    }

    /// Only the proposal adapter needs the official experimental empty-
    /// environment fields. This changes API availability, never permission;
    /// the caller must request and verify an empty execution environment.
    pub(crate) fn start_proposal(
        command: &mut Command,
        observer: Observer,
        initialize_timeout: Duration,
    ) -> Result<Self, String> {
        Self::start_inner(
            command,
            observer,
            initialize_timeout,
            true,
            true,
            None,
            None,
        )
    }

    fn start_inner(
        command: &mut Command,
        observer: Observer,
        initialize_timeout: Duration,
        strict_server_requests: bool,
        experimental_api: bool,
        question_scope: Option<QuestionScope>,
        dynamic_tool: Option<DynamicTool>,
    ) -> Result<Self, String> {
        let question_scope_enabled = question_scope.is_some();
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, tree) = crate::runtime::owned_tree::OwnedTree::spawn(command)
            .map_err(|_| "CODEX_RPC_LAUNCH_FAILED")?;
        let input = child.stdin.take().ok_or("CODEX_RPC_PIPE_UNAVAILABLE")?;
        let output = child.stdout.take().ok_or("CODEX_RPC_PIPE_UNAVAILABLE")?;
        let stderr = child.stderr.take().ok_or("CODEX_RPC_PIPE_UNAVAILABLE")?;
        let (writer, receiver) = mpsc::sync_channel::<Value>(64);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let rpc = Rpc {
            writer,
            pending: pending.clone(),
            sequence: Arc::new(AtomicU64::new(1)),
            shutdown: shutdown.clone(),
            questions: Arc::default(),
        };
        let writer_shutdown = shutdown.clone();
        let writer_pending = pending.clone();
        let writer_thread = thread::spawn(move || {
            let mut input = input;
            while !writer_shutdown.load(Ordering::Acquire) {
                match receiver.recv_timeout(Duration::from_millis(100)) {
                    Ok(message) => {
                        let Ok(frame) = serde_json::to_vec(&message) else {
                            #[cfg(test)]
                            eprintln!("codex_rpc_writer_exit=invalid_frame");
                            break;
                        };
                        if frame.len() > MAX_FRAME
                            || input
                                .write_all(&frame)
                                .and_then(|_| input.write_all(b"\n"))
                                .and_then(|_| input.flush())
                                .is_err()
                        {
                            #[cfg(test)]
                            eprintln!("codex_rpc_writer_exit=frame_limit_or_io_error");
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => {
                        #[cfg(test)]
                        eprintln!("codex_rpc_writer_exit=queue_disconnected");
                        break;
                    }
                }
            }
            writer_shutdown.store(true, Ordering::Release);
            fail_pending(&writer_pending);
        });
        let reader_rpc = rpc.clone();
        let reader_thread = thread::spawn(move || {
            let mut output = BufReader::new(output);
            let mut browser_calls = BrowserCalls::default();
            loop {
                let mut line = Vec::new();
                let read = std::io::Read::take(&mut output, (MAX_FRAME + 1) as u64)
                    .read_until(b'\n', &mut line);
                if read.is_err() || line.is_empty() || line.len() > MAX_FRAME {
                    #[cfg(test)]
                    eprintln!(
                        "codex_rpc_reader_exit={}",
                        json!({"io_error":read.is_err(),"eof":line.is_empty(),"frame_too_large":line.len()>MAX_FRAME})
                    );
                    break;
                }
                let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                    #[cfg(test)]
                    eprintln!("codex_rpc_reader_exit=invalid_json");
                    break;
                };
                if !message.is_object() {
                    #[cfg(test)]
                    eprintln!("codex_rpc_reader_exit=non_object");
                    break;
                }
                if message.get("method").is_some() {
                    if let Some(id) = message.get("id") {
                        if strict_server_requests {
                            #[cfg(test)]
                            eprintln!("codex_rpc_reader_exit=strict_server_request");
                            break;
                        }
                        if message["method"] == "item/tool/call" {
                            if let Some(tool) = &dynamic_tool {
                                let params = &message["params"];
                                let result = match browser_calls.reserve(params) {
                                    Ok(()) => tool(params),
                                    Err(error) => json!({
                                        "success":false,
                                        "contentItems":[{"type":"inputText","text":error}]
                                    }),
                                };
                                if reader_rpc.notify(json!({"id":id,"result":result})).is_err() {
                                    break;
                                }
                                continue;
                            }
                        }
                        if matches!(
                            message["method"].as_str(),
                            Some(
                                "item/tool/requestUserInput"
                                    | "item/commandExecution/requestApproval"
                                    | "mcpServer/elicitation/request"
                            )
                        ) {
                            let approval = message["method"] != "item/tool/requestUserInput";
                            let secret = message["params"]["questions"].as_array().is_some_and(
                                |questions| questions.iter().any(|item| item["isSecret"] == true),
                            );
                            let session =
                                message["params"]["threadId"].as_str().and_then(|thread| {
                                    question_scope
                                        .as_ref()
                                        .and_then(|scope| scope(thread, approval, secret))
                                });
                            if let Some(session) = session {
                                if reader_rpc
                                    .questions
                                    .lock()
                                    .is_ok_and(|mut questions| questions.receive(&message).is_ok())
                                {
                                    crate::session_service::changes::notify(&session);
                                    continue;
                                }
                            }
                        }
                        // Unsupported and unbound requests fail closed.
                        if reader_rpc.notify(json!({"id":id,"error":{"code":-32601,"message":"This integration does not support interactive requests"}})).is_err(){
                            #[cfg(test)]
                            eprintln!("codex_rpc_reader_exit=decline_unavailable");
                            break;
                        }
                    } else {
                        if message["method"] == "turn/completed" {
                            browser_calls.finish(&message["params"]);
                        }
                        if let Ok(mut questions) = reader_rpc.questions.lock() {
                            questions.observe(&message);
                        }
                        if message["method"] == "serverRequest/resolved" {
                            if let Some(session) =
                                message["params"]["threadId"].as_str().and_then(|thread| {
                                    question_scope
                                        .as_ref()
                                        .and_then(|scope| scope(thread, false, false))
                                })
                            {
                                crate::session_service::changes::notify(&session);
                            }
                        }
                        let observed =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                observer(message)
                            }));
                        if !matches!(observed, Ok(Ok(()))) {
                            #[cfg(test)]
                            eprintln!(
                                "codex_rpc_reader_exit={}",
                                json!({"observer_panic":observed.is_err(),"observer_rejected":matches!(observed,Ok(Err(_)))})
                            );
                            break;
                        }
                    }
                } else if let Some(id) = message.get("id").and_then(Value::as_u64) {
                    let sender = reader_rpc
                        .pending
                        .lock()
                        .ok()
                        .and_then(|mut pending| pending.remove(&id));
                    if let Some(sender) = sender {
                        let response = if message.get("error").is_some() {
                            Err("CODEX_RPC_REJECTED".into())
                        } else {
                            message
                                .get("result")
                                .cloned()
                                .ok_or_else(|| "CODEX_RPC_RESPONSE_INVALID".into())
                        };
                        let _ = sender.send(response);
                    }
                } else {
                    #[cfg(test)]
                    eprintln!("codex_rpc_reader_exit=invalid_envelope");
                    break;
                }
            }
            reader_rpc.shutdown.store(true, Ordering::Release);
            fail_pending(&reader_rpc.pending);
        });
        let stderr_thread = thread::spawn(move || {
            let _ = std::io::copy(&mut BufReader::new(stderr), &mut std::io::sink());
        });
        let mut process = Self {
            child,
            tree: Some(tree),
            drained: Arc::new(AtomicBool::new(false)),
            rpc,
            initialized_user_agent: String::new(),
            readers: vec![writer_thread, reader_thread, stderr_thread],
        };
        let mut capabilities =
            json!({"experimentalApi":experimental_api,"explicitGatewayOauth":true});
        if question_scope_enabled {
            // Request usage without receiving raw message, tool or image bodies.
            capabilities["optOutNotificationMethods"] = json!(["rawResponseItem/completed"]);
        }
        let response = process.rpc.call_with_timeout(
            "initialize",
            json!({"clientInfo":{"name":"himind-agent","title":"HiMind Agent","version":env!("CARGO_PKG_VERSION")},"capabilities":capabilities}),
            initialize_timeout,
        )?;
        if response
            .get("userAgent")
            .and_then(Value::as_str)
            .is_none_or(|s| s.is_empty())
        {
            return Err("CODEX_RPC_INITIALIZE_INVALID".into());
        }
        process.initialized_user_agent = response["userAgent"].as_str().unwrap().to_owned();
        process
            .rpc
            .notify(json!({"method":"initialized","params":{}}))?;
        Ok(process)
    }

    pub(crate) fn is_alive(&mut self) -> bool {
        !self.rpc.shutdown.load(Ordering::Acquire) && matches!(self.child.try_wait(), Ok(None))
    }

    pub(super) fn id(&self) -> u32 {
        self.child.id()
    }

    pub(super) fn drain_signal(&self) -> Arc<AtomicBool> {
        self.drained.clone()
    }

    #[cfg(test)]
    pub(crate) fn diagnostic_state(&mut self) -> Value {
        json!({
            "rpc_shutdown":self.rpc.shutdown.load(Ordering::Acquire),
            "child_state":match self.child.try_wait(){
                Ok(None)=>"alive",
                Ok(Some(_))=>"exited",
                Err(_)=>"query_failed",
            }
        })
    }
}

impl Drop for CodexProcess {
    fn drop(&mut self) {
        self.rpc.shutdown.store(true, Ordering::Release);
        fail_pending(&self.rpc.pending);
        let tree = self.tree.take();
        let stopped = tree
            .as_ref()
            .is_some_and(|tree| tree.terminate(&mut self.child).is_ok());
        let root_exited = self.child.wait().is_ok();
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        let tree_drained = loop {
            match tree.as_ref().map(|tree| tree.has_active_processes()) {
                Some(Ok(false)) => break true,
                Some(Ok(true)) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => break false,
            }
        };
        drop(tree);
        self.drained
            .store(stopped && root_exited && tree_drained, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_mutations_reserve_native_call_before_dispatch() {
        let mut calls = BrowserCalls::default();
        let mut params = json!({
            "threadId":"thread","turnId":"turn","callId":"call","tool":"himind_browser",
            "arguments":{"action":"click"}
        });
        assert_eq!(calls.reserve(&params), Ok(()));
        params["arguments"]["action"] = json!("type");
        assert_eq!(
            calls.reserve(&params),
            Err("WORKBENCH_BROWSER_CALL_ALREADY_ATTEMPTED")
        );
        params["callId"] = Value::Null;
        assert_eq!(calls.reserve(&params), Err("WORKBENCH_BROWSER_CALL_ID"));
        params["arguments"]["action"] = json!("view");
        assert_eq!(calls.reserve(&params), Ok(()));
        calls.finish(&json!({"threadId":"thread","turn":{"id":"turn"}}));
        assert!(calls.attempted.is_empty());
    }

    const FIXTURE: &str = r#"
const rl=require('readline').createInterface({input:process.stdin});
rl.on('line',line=>{const m=JSON.parse(line);if(m.method==='initialized')return;
if(m.id===900||m.id===901){if(!m.error||m.error.code!==-32601)throw Error('interactive request was not rejected');process.stdout.write(JSON.stringify({method:m.id===900?'approval/declined':'question/declined',params:{}})+'\n');return;}
if(m.method==='initialize'){process.stdout.write(JSON.stringify({id:m.id,result:{userAgent:'codex-fixture'}})+'\n');return;}
if(m.method==='hang')return;
if(m.method==='reject'){process.stdout.write(JSON.stringify({id:m.id,error:{code:9,message:'PRIVATE_NATIVE_ERROR'}})+'\n');return;}
if(m.method==='approval'){process.stdout.write(JSON.stringify({id:900,method:'item/commandExecution/requestApproval',params:{}})+'\n');}
if(m.method==='question'){process.stdout.write(JSON.stringify({id:901,method:'item/tool/requestUserInput',params:{}})+'\n');}
process.stdout.write(JSON.stringify({method:'turn/started',params:{threadId:'thread-1',turn:{id:'turn-1'}}})+'\n');
process.stdout.write(JSON.stringify({id:m.id,result:{echo:m.params}})+'\n');});
"#;

    fn command() -> Command {
        let node = crate::runtime::process::resolve_executable("node")
            .expect("Node is part of the build prerequisites");
        let mut command = Command::new(node);
        command.args(["-e", FIXTURE]);
        command
    }

    #[test]
    fn transport_shutdown_is_not_a_process_tree_drain_receipt() {
        let process = CodexProcess::start(&mut command(), Arc::new(|_| Ok(()))).unwrap();
        let drained = process.drain_signal();
        assert!(!drained.load(Ordering::Acquire));
        process.rpc.shutdown.store(true, Ordering::Release);
        assert!(!drained.load(Ordering::Acquire));
        drop(process);
        assert!(drained.load(Ordering::Acquire));
    }

    #[test]
    fn proposal_api_opt_in_does_not_change_other_codex_connections() {
        for proposal in [false, true] {
            let node = crate::runtime::process::resolve_executable("node").unwrap();
            let mut command = Command::new(node);
            command.args([
                "-e",
                r#"
const rl=require('readline').createInterface({input:process.stdin});let experimental;
rl.on('line',line=>{const m=JSON.parse(line);
if(m.method==='initialized')return;
if(m.method==='initialize'){experimental=m.params.capabilities.experimentalApi;
process.stdout.write(JSON.stringify({id:m.id,result:{userAgent:'fixture'}})+'\n');return;}
process.stdout.write(JSON.stringify({id:m.id,result:{experimental}})+'\n');});
"#,
            ]);
            let observer: Observer = Arc::new(|_| Ok(()));
            let process = if proposal {
                CodexProcess::start_proposal(&mut command, observer, Duration::from_secs(5))
            } else {
                CodexProcess::start_strict(&mut command, observer, Duration::from_secs(5))
            }
            .unwrap();
            assert_eq!(
                process.rpc.call("inspect", json!({})).unwrap()["experimental"],
                proposal
            );
        }
    }

    #[test]
    fn stdio_rpc_routes_interleaved_notifications_replies_and_declines_unsupported_approval() {
        let notifications = Arc::new(Mutex::new(Vec::new()));
        let observed = notifications.clone();
        let mut process = CodexProcess::start(
            &mut command(),
            Arc::new(move |message| {
                observed.lock().unwrap().push(message);
                Ok(())
            }),
        )
        .unwrap();
        let rpc = process.rpc.clone();
        let calls: Vec<_> = (0..4)
            .map(|i| {
                let rpc = rpc.clone();
                thread::spawn(move || {
                    assert_eq!(
                        rpc.call("echo", json!({"index":i})).unwrap()["echo"]["index"],
                        i
                    )
                })
            })
            .collect();
        for call in calls {
            call.join().unwrap();
        }
        assert!(process.is_alive());
        process.rpc.call("approval", json!({})).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !notifications
            .lock()
            .unwrap()
            .iter()
            .any(|v| v["method"] == "approval/declined")
        {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            process.rpc.call("reject", json!({})).unwrap_err(),
            "CODEX_RPC_REJECTED"
        );
    }

    #[test]
    fn background_query_timeout_preserves_other_native_requests() {
        let mut process = CodexProcess::start(&mut command(), Arc::new(|_| Ok(()))).unwrap();
        let rpc = process.rpc.clone();
        assert_eq!(
            rpc.submit_guarded("hang", json!({}), || Ok(()))
                .unwrap()
                .wait_preserving_connection(Duration::from_millis(50))
                .unwrap_err(),
            "CODEX_RPC_OUTCOME_UNCERTAIN"
        );
        assert!(process.is_alive());
        assert_eq!(
            rpc.call("echo", json!({"value":1})).unwrap()["echo"]["value"],
            1
        );
    }

    #[test]
    fn stdio_timeout_closes_pending_calls_and_owned_process() {
        let mut process = CodexProcess::start(&mut command(), Arc::new(|_| Ok(()))).unwrap();
        assert_eq!(
            process
                .rpc
                .call_with_timeout("hang", json!({}), Duration::from_millis(150))
                .unwrap_err(),
            "CODEX_RPC_OUTCOME_UNCERTAIN"
        );
        assert!(!process.is_alive());
        let rpc = process.rpc.clone();
        drop(process);
        assert_eq!(
            rpc.call("echo", json!({})).unwrap_err(),
            "CODEX_RPC_DISCONNECTED"
        );
    }

    #[test]
    fn native_full_access_does_not_imply_interactive_question_support() {
        let notifications = Arc::new(Mutex::new(Vec::new()));
        let observed = notifications.clone();
        let process = CodexProcess::start(
            &mut command(),
            Arc::new(move |message| {
                observed.lock().unwrap().push(message);
                Ok(())
            }),
        )
        .unwrap();
        process.rpc.call("question", json!({})).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !notifications
            .lock()
            .unwrap()
            .iter()
            .any(|event| event["method"] == "question/declined")
        {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn strict_host_transport_closes_on_server_request_even_if_reply_follows() {
        let mut process = CodexProcess::start_strict(
            &mut command(),
            Arc::new(|_| Ok(())),
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(
            process.rpc.call("echo", json!({"before":true})).unwrap()["echo"]["before"],
            true
        );
        assert_eq!(
            process.rpc.call("approval", json!({})).unwrap_err(),
            "CODEX_RPC_DISCONNECTED"
        );
        assert!(!process.is_alive());
        assert_eq!(
            process.rpc.call("echo", json!({})).unwrap_err(),
            "CODEX_RPC_DISCONNECTED"
        );
    }

    #[test]
    #[ignore = "manual installed Codex initialization smoke; no thread or model call"]
    fn installed_codex_initializes_owned_stdio_without_inference() {
        let executable = std::env::var_os("HIMIND_CODEX_RPC_SMOKE_EXE")
            .expect("set the validated executable path");
        let mut command = Command::new(executable);
        command.args(["app-server", "--stdio"]);
        let mut process = CodexProcess::start(&mut command, Arc::new(|_| Ok(()))).unwrap();
        assert!(process.is_alive());
        let id = process.child.id();
        drop(process);
        assert!(!crate::mcp_ipc::process_is_alive(id));
        println!("installed Codex initialize/initialized and owned process cleanup verified; no thread/start or turn/start sent");
    }
}
