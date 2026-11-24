//! Public Codex app-server JSONL protocol over an owned local process.
//! This transport does not read personal config or auth files.
use serde_json::{json, Value};
use std::collections::HashMap;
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
pub(super) type Observer = Arc<dyn Fn(Value) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub(super) struct Rpc {
    writer: mpsc::SyncSender<Value>,
    pending: Pending,
    sequence: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
}

fn fail_pending(pending: &Pending) {
    if let Ok(mut pending) = pending.lock() {
        for (_, sender) in pending.drain() {
            let _ = sender.send(Err("CODEX_RPC_DISCONNECTED".into()));
        }
    }
}

impl Rpc {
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

    pub(super) fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.sequence.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        {
            let mut pending = self.pending.lock().map_err(|_| "CODEX_RPC_LOCK_FAILED")?;
            if pending.len() >= 64 {
                return Err("CODEX_RPC_OVERLOADED".into());
            }
            pending.insert(id, sender);
        }
        if let Err(error) = self.notify(json!({"id":id,"method":method,"params":params})) {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&id);
            }
            return Err(error);
        }
        match receiver.recv_timeout(timeout) {
            Ok(response) => response,
            Err(_) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                // An uncertain call is not retried. Stop this transport so the
                // owner can terminate the process and reconcile native state.
                self.shutdown.store(true, Ordering::Release);
                fail_pending(&self.pending);
                Err("CODEX_RPC_OUTCOME_UNCERTAIN".into())
            }
        }
    }
}

pub(super) struct CodexProcess {
    child: Child,
    tree: Option<crate::runtime::owned_tree::OwnedTree>,
    pub rpc: Rpc,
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
        };
        let writer_shutdown = shutdown.clone();
        let writer_pending = pending.clone();
        let writer_thread = thread::spawn(move || {
            let mut input = input;
            while !writer_shutdown.load(Ordering::Acquire) {
                match receiver.recv_timeout(Duration::from_millis(100)) {
                    Ok(message) => {
                        let Ok(frame) = serde_json::to_vec(&message) else {
                            break;
                        };
                        if frame.len() > MAX_FRAME
                            || input
                                .write_all(&frame)
                                .and_then(|_| input.write_all(b"\n"))
                                .and_then(|_| input.flush())
                                .is_err()
                        {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => break,
                }
            }
            writer_shutdown.store(true, Ordering::Release);
            fail_pending(&writer_pending);
        });
        let reader_rpc = rpc.clone();
        let reader_thread = thread::spawn(move || {
            let mut output = BufReader::new(output);
            loop {
                let mut line = Vec::new();
                let read = std::io::Read::take(&mut output, (MAX_FRAME + 1) as u64)
                    .read_until(b'\n', &mut line);
                if read.is_err() || line.is_empty() || line.len() > MAX_FRAME {
                    break;
                }
                let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                    break;
                };
                if !message.is_object() {
                    break;
                }
                if message.get("method").is_some() {
                    if let Some(id) = message.get("id") {
                        // Unimplemented approval/question requests fail closed.
                        if reader_rpc.notify(json!({"id":id,"error":{"code":-32601,"message":"This integration does not support interactive requests"}})).is_err(){break;}
                    } else {
                        let observed =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                observer(message)
                            }));
                        if !matches!(observed, Ok(Ok(()))) {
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
                    break;
                }
            }
            reader_rpc.shutdown.store(true, Ordering::Release);
            fail_pending(&reader_rpc.pending);
        });
        let stderr_thread = thread::spawn(move || {
            let _ = std::io::copy(&mut BufReader::new(stderr), &mut std::io::sink());
        });
        let process = Self {
            child,
            tree: Some(tree),
            rpc,
            readers: vec![writer_thread, reader_thread, stderr_thread],
        };
        let response=process.rpc.call_with_timeout("initialize",json!({"clientInfo":{"name":"himind-agent","title":"HiMind Agent","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":false,"explicitGatewayOauth":true}}), initialize_timeout)?;
        if response
            .get("userAgent")
            .and_then(Value::as_str)
            .is_none_or(|s| s.is_empty())
        {
            return Err("CODEX_RPC_INITIALIZE_INVALID".into());
        }
        process
            .rpc
            .notify(json!({"method":"initialized","params":{}}))?;
        Ok(process)
    }

    pub(super) fn is_alive(&mut self) -> bool {
        !self.rpc.shutdown.load(Ordering::Acquire) && matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for CodexProcess {
    fn drop(&mut self) {
        self.rpc.shutdown.store(true, Ordering::Release);
        fail_pending(&self.rpc.pending);
        if let Some(tree) = self.tree.take() {
            let _ = tree.terminate(&mut self.child);
            drop(tree);
        }
        let _ = self.child.wait();
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
const rl=require('readline').createInterface({input:process.stdin});
rl.on('line',line=>{const m=JSON.parse(line);if(m.method==='initialized')return;
if(m.id===900){process.stdout.write(JSON.stringify({method:'approval/declined',params:{}})+'\n');return;}
if(m.method==='initialize'){process.stdout.write(JSON.stringify({id:m.id,result:{userAgent:'codex-fixture'}})+'\n');return;}
if(m.method==='hang')return;
if(m.method==='reject'){process.stdout.write(JSON.stringify({id:m.id,error:{code:9,message:'PRIVATE_NATIVE_ERROR'}})+'\n');return;}
if(m.method==='approval'){process.stdout.write(JSON.stringify({id:900,method:'item/commandExecution/requestApproval',params:{}})+'\n');}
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
