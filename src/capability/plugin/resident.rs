//! Explicit, broker-free read-only resident runtime. The existing MCP session
//! model supplies the lifecycle pattern: handshake, correlated ID, discard on
//! failure. Plugin permissions and cancellation remain per invocation.
use super::*;
use crate::runtime::owned_tree::OwnedTree;
use std::sync::{
    mpsc::{Receiver, SyncSender},
    Arc, Mutex, OnceLock,
};

const PROTOCOL: &str = "himind.plugin-runtime.v1";
const IDLE: Duration = Duration::from_secs(30);
struct Call {
    request: Value,
    control: Option<scheduler::Control>,
    deadline: Instant,
    reply: SyncSender<Result<Vec<u8>, String>>,
}
struct Worker {
    identity: String,
    send: SyncSender<Call>,
    alive: Arc<std::sync::atomic::AtomicBool>,
}
static WORKERS: OnceLock<Mutex<HashMap<String, Worker>>> = OnceLock::new();

pub(super) fn eligible(
    plugin: &PluginRegistryItem,
    capability: &PluginCapabilityManifest,
) -> Result<bool, Box<dyn Error>> {
    if env::var("HIMIND_PLUGIN_RESIDENT").ok().as_deref() == Some("0") {
        return Ok(false);
    }
    let raw: Value =
        serde_json::from_slice(&fs::read(plugin_execution_dir(plugin).join("plugin.json"))?)?;
    let options = &raw["runtime_options"];
    let enabled = options["protocol"] == PROTOCOL
        && options["mode"] == "resident-read-only"
        && options["capabilities"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == &capability.id));
    if enabled
        && (capability.risk_level != "read_only"
            || !plugin.credentials.is_empty()
            || !plugin.capability_dependencies.is_empty()
            || plugin
                .permissions
                .iter()
                .any(|permission| permission.contains("broker")))
    {
        return Err("resident-read-only requires broker-free read-only capabilities".into());
    }
    Ok(enabled)
}

pub(super) fn invoke(
    mut command: std::process::Command,
    plugin: &PluginRegistryItem,
    request: Value,
    timeout: Duration,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let identity = identity(plugin, &request)?;
    let (reply, receive) = mpsc::sync_channel(1);
    let call = Call {
        request,
        control: scheduler::current_control(),
        deadline: Instant::now() + scheduler::remaining(timeout)?,
        reply,
    };
    let workers = WORKERS.get_or_init(Mutex::default);
    let mut pool = workers.lock().map_err(|_| "resident registry poisoned")?;
    pool.retain(|_, worker| worker.alive.load(Ordering::Acquire));
    if pool
        .get(&plugin.id)
        .is_some_and(|worker| worker.identity != identity)
    {
        pool.remove(&plugin.id);
    }
    if !pool.contains_key(&plugin.id) {
        if pool.len() >= 8 {
            return Err(PluginInvocationError::Capability {
                capability: "runtime".into(),
                message: "resident runtime pool is full; retry read later".into(),
            }
            .into());
        }
        // Never inherit a per-call token from the Agent's own environment.
        for name in [
            crate::capability::credential_broker::BROKER_URL_ENV,
            crate::capability::credential_broker::BROKER_TOKEN_ENV,
            crate::capability::capability_broker::BROKER_URL_ENV,
            crate::capability::capability_broker::BROKER_TOKEN_ENV,
            "HIMIND_VERIFIED_BINDING",
            "HIMIND_MEDIA_STREAM_SECRET",
            "HIMIND_MEDIA_STREAM_BASE",
        ] {
            command.env_remove(name);
        }
        command.env("HIMIND_PLUGIN_RUNTIME_PROTOCOL", PROTOCOL);
        let (send, requests) = mpsc::sync_channel(4);
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let live = alive.clone();
        let item = plugin.clone();
        let frozen = identity.clone();
        thread::Builder::new()
            .name(format!("plugin-resident-{}", plugin.id))
            .spawn(move || {
                run(command, requests, item, frozen);
                live.store(false, Ordering::Release);
            })?;
        pool.insert(
            plugin.id.clone(),
            Worker {
                identity,
                send,
                alive,
            },
        );
    }
    let send = pool[&plugin.id].send.clone();
    drop(pool);
    send.try_send(call)
        .map_err(|_| PluginInvocationError::Capability {
            capability: "runtime".into(),
            message: "resident runtime backpressure; retry read later".into(),
        })?;
    wait_plugin_io(&receive, Instant::now() + scheduler::remaining(timeout)?)?.map_err(Into::into)
}

struct Session {
    child: std::process::Child,
    tree: OwnedTree,
    stdin: Option<std::process::ChildStdin>,
    responses: Receiver<Result<Vec<u8>, String>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.tree.terminate(&mut self.child);
    }
}
impl Session {
    fn start(command: &mut std::process::Command) -> Result<Self, String> {
        let mut trace = performance::Trace::new("plugin.resident.start", "", "");
        let (mut child, tree) = OwnedTree::spawn(command).map_err(|error| error.to_string())?;
        trace.mark("spawn");
        trace.value("child_pid", child.id());
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or("resident stdout unavailable")?;
        let stderr = child.stderr.take().ok_or("resident stderr unavailable")?;
        thread::spawn(move || drain_plugin_stderr(stderr));
        let (send, responses) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut bytes = Vec::new();
                let result = reader
                    .by_ref()
                    .take((max_plugin_response_bytes() + 1) as u64)
                    .read_until(b'\n', &mut bytes);
                if result.is_err() || bytes.is_empty() {
                    let _ = send.send(Err("resident process closed output".into()));
                    break;
                }
                if bytes.len() > max_plugin_response_bytes() {
                    let _ = send.send(Err("resident response exceeds limit".into()));
                    break;
                }
                if send.send(Ok(bytes)).is_err() {
                    break;
                }
            }
        });
        let mut session = Self {
            child,
            tree,
            stdin,
            responses,
        };
        let id = json!(next_request_id());
        let response=session.exchange(json!({"jsonrpc":"2.0","id":id,"method":"__himind.runtime.negotiate","params":{"protocol":PROTOCOL,"max_inflight":1}}),Instant::now()+Duration::from_secs(5))?;
        let value: Value =
            serde_json::from_slice(&response).map_err(|_| "resident handshake invalid")?;
        if value["result"]["protocol"] != PROTOCOL || value["result"]["max_inflight"] != 1 {
            return Err("resident protocol negotiation rejected".into());
        }
        trace.mark("handshake");
        trace.outcome("ok");
        Ok(session)
    }
    fn exchange(&mut self, request: Value, deadline: Instant) -> Result<Vec<u8>, String> {
        let mut trace = performance::Trace::new(
            "plugin.resident.call",
            "",
            request["method"].as_str().unwrap_or_default(),
        );
        trace.value("child_pid", self.child.id());
        trace.value("rpc_request_id", request["id"].clone());
        let mut stdin = self.stdin.take().ok_or("resident stdin unavailable")?;
        let mut bytes = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_PLUGIN_REQUEST_BYTES {
            return Err("resident request exceeds limit".into());
        }
        bytes.push(b'\n');
        trace.value("request_bytes", bytes.len());
        let (write, done) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let result = stdin.write_all(&bytes);
            let _ = write.send((stdin, result));
        });
        let (stdin, result) = wait_plugin_io(&done, deadline).map_err(|e| e.to_string())?;
        self.stdin = Some(stdin);
        result.map_err(|e| e.to_string())?;
        trace.mark("write");
        let response = wait_plugin_io(&self.responses, deadline).map_err(|e| e.to_string())??;
        trace.mark("read");
        trace.value("response_bytes", response.len());
        let value: Value =
            serde_json::from_slice(&response).map_err(|_| "resident JSON response invalid")?;
        // Resident streams never accept uncorrelated legacy responses.
        if value["jsonrpc"] != "2.0" || value["id"] != request["id"] {
            return Err("resident response identity mismatch".into());
        }
        validate_plugin_response(&value, &request["id"]).map_err(|e| e.to_string())?;
        trace.outcome("ok");
        Ok(response)
    }
}
fn identity(plugin: &PluginRegistryItem, request: &Value) -> Result<String, Box<dyn Error>> {
    let mut hash = Sha256::new();
    hash.update(
        crate::store::paths::agent_home()
            .to_string_lossy()
            .as_bytes(),
    );
    hash.update(storage::storage_identity_for_request(plugin, request)?);
    hash.update(serde_json::to_vec(plugin)?);
    hash.update(fs::read(plugin_execution_dir(plugin).join("plugin.json"))?);
    let metadata = fs::metadata(plugin_manifest_entry(plugin)?)?;
    hash.update(metadata.len().to_le_bytes());
    hash.update(
        metadata
            .modified()?
            .duration_since(UNIX_EPOCH)?
            .as_nanos()
            .to_le_bytes(),
    );
    Ok(format!("{:x}", hash.finalize()))
}
fn run(
    mut command: std::process::Command,
    calls: Receiver<Call>,
    plugin: PluginRegistryItem,
    frozen: String,
) {
    let mut session: Option<Session> = None;
    while let Ok(call) = calls.recv_timeout(IDLE) {
        let _scope = scheduler::InvocationScope::enter(
            "resident-actor",
            scheduler::Priority::Background,
            call.control,
        );
        let result = (|| {
            scheduler::check_cancelled().map_err(|e| e.to_string())?;
            let snapshot = registry_snapshot().map_err(|e| e.to_string())?;
            let current = snapshot
                .plugin(&plugin.id)
                .filter(|item| item.enabled)
                .ok_or("resident plugin unavailable")?;
            if identity(current, &call.request).map_err(|e| e.to_string())? != frozen {
                return Err("resident plugin changed; retry authorization".into());
            }
            if Instant::now() >= call.deadline {
                return Err("resident call expired in queue".into());
            }
            if session.is_none() {
                session = Some(Session::start(&mut command)?);
            }
            session
                .as_mut()
                .unwrap()
                .exchange(call.request, call.deadline)
        })();
        // No implicit retry: even a read may have effects in a legacy implementation.
        if result.is_err() {
            session = None;
        }
        let _ = call.reply.send(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    fn protocol_fixture(response: &str) -> std::process::Command {
        let script = format!(
            "$null=[Console]::ReadLine();[Console]::WriteLine('{}')",
            response.replace('\'', "''")
        );
        let mut command = crate::runtime::process::hidden_command("pwsh");
        command
            .args(["-NoProfile", "-Command", &script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
    #[test]
    #[cfg(windows)]
    fn resident_rejects_wrong_version_uncorrelated_id_and_unsolicited_line() {
        let mut wrong = protocol_fixture(
            r#"{"jsonrpc":"2.0","id":"wrong","result":{"protocol":"himind.plugin-runtime.v1","max_inflight":1}}"#,
        );
        assert!(Session::start(&mut wrong)
            .err()
            .unwrap()
            .contains("identity mismatch"));
        let mut command = crate::runtime::process::hidden_command("pwsh");
        command.args(["-NoProfile","-Command",r#"$q=ConvertFrom-Json ([Console]::ReadLine());[Console]::WriteLine((@{jsonrpc='2.0';id=$q.id;result=@{protocol='future.v2';max_inflight=1}}|ConvertTo-Json -Compress))"#]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        assert!(Session::start(&mut command)
            .err()
            .unwrap()
            .contains("negotiation rejected"));
        let mut command = crate::runtime::process::hidden_command("pwsh");
        command.args(["-NoProfile","-Command",r#"$q=ConvertFrom-Json ([Console]::ReadLine());[Console]::WriteLine((@{jsonrpc='2.0';id=$q.id;result=@{protocol='himind.plugin-runtime.v1';max_inflight=1}}|ConvertTo-Json -Compress));[Console]::WriteLine('{"jsonrpc":"2.0","id":"unsolicited","result":{}}');$null=[Console]::ReadLine()"#]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut session = Session::start(&mut command).unwrap();
        assert!(session
            .exchange(
                json!({"jsonrpc":"2.0","id":"next","method":"test.read","params":{}}),
                Instant::now() + Duration::from_secs(3)
            )
            .unwrap_err()
            .contains("identity mismatch"));
    }
    #[test]
    #[cfg(windows)]
    #[ignore = "explicit real resident 30-second idle lifecycle; requires built studio"]
    fn real_studio_pool_reclaims_idle_process_and_restarts() {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, WAIT_OBJECT_0},
            System::Threading::{OpenProcess, WaitForSingleObject},
        };
        let _guard = crate::store::paths::test_env_lock();
        let studio = env::var("HIMIND_PLUGIN_BENCH_STUDIO").expect("built studio required");
        let root = env::temp_dir().join(format!("resident-idle-{}", rand::random::<u64>()));
        fs::create_dir_all(&root).unwrap();
        let previous = [
            ("HIMIND_AGENT_HOME", env::var_os("HIMIND_AGENT_HOME")),
            (
                "HIMIND_PLUGIN_PERF_TRACE",
                env::var_os("HIMIND_PLUGIN_PERF_TRACE"),
            ),
        ];
        env::set_var("HIMIND_AGENT_HOME", root.join("agent-home"));
        let trace = root.join("trace.jsonl");
        env::set_var("HIMIND_PLUGIN_PERF_TRACE", &trace);
        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (key, value) in &self.0 {
                    match value {
                        Some(value) => env::set_var(key, value),
                        None => env::remove_var(key),
                    }
                }
            }
        }
        let _restore = Restore(previous.into());
        register_development_plugin(std::path::Path::new(&studio)).unwrap();
        let invoke = || {
            invoke_plugin_capability_for_plugin(
                "com.himind.media-workbench",
                "media.workbench.style.list",
                json!({}),
                None,
                &[],
            )
            .unwrap()
        };
        invoke();
        let pid = || {
            fs::read_to_string(&trace)
                .unwrap()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|row| row["scope"] == "plugin.resident.start")
                .last()
                .unwrap()["values"]["child_pid"]
                .as_u64()
                .unwrap() as u32
        };
        let first = pid();
        let handle = unsafe { OpenProcess(0x00100000, 0, first) };
        assert!(!handle.is_null());
        let started = Instant::now();
        let exited = unsafe {
            WaitForSingleObject(handle, (IDLE + Duration::from_secs(3)).as_millis() as u32)
        };
        unsafe { CloseHandle(handle) };
        assert_eq!(exited, WAIT_OBJECT_0, "resident did not reclaim after idle");
        assert!(started.elapsed() >= Duration::from_secs(25));
        invoke();
        let second = pid();
        assert_ne!(first, second);
        WORKERS
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .remove("com.himind.media-workbench");
        println!("real resident idle reaped pid {first} after {:?}; next invocation negotiated fresh pid {second}; trace {}",started.elapsed(),trace.display());
    }
    #[test]
    #[ignore = "explicit real studio process lifecycle experiment; requires built local checkout"]
    fn real_studio_resident_identity_crash_restart_and_cancel() {
        let root = env::var("HIMIND_PLUGIN_BENCH_STUDIO").expect("studio checkout required");
        let mut command = crate::runtime::process::hidden_command(
            PathBuf::from(&root).join("bin/media-workbench.exe"),
        );
        command
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut session = Session::start(&mut command).unwrap();
        let pid = session.child.id();
        for _ in 0..30 {
            let id = json!(next_request_id());
            let response=session.exchange(json!({"jsonrpc":"2.0","id":id,"method":"media.workbench.style.list","params":{}}),Instant::now()+Duration::from_secs(5)).unwrap();
            let value: Value = serde_json::from_slice(&response).unwrap();
            assert_eq!(value["id"], id);
            assert_eq!(session.child.id(), pid);
        }
        session.tree.terminate(&mut session.child).unwrap();
        assert!(session.exchange(json!({"jsonrpc":"2.0","id":"after-crash","method":"media.workbench.style.list","params":{}}),Instant::now()+Duration::from_secs(1)).is_err());
        drop(session);
        let mut session = Session::start(&mut command).unwrap();
        assert_ne!(pid, session.child.id());
        let control = scheduler::Control::new(scheduler::Priority::Interactive);
        let _scope = scheduler::InvocationScope::enter(
            "cancel-resident",
            scheduler::Priority::Interactive,
            Some(control.clone()),
        );
        control.cancel();
        assert!(session.exchange(json!({"jsonrpc":"2.0","id":"cancelled","method":"media.workbench.style.list","params":{}}),Instant::now()+Duration::from_secs(5)).is_err());
        println!("real studio: 30 correlated calls same pid; crash detected; fresh handshake restarted; cancellation returned; owned tree drop reaps process");
    }
}
