use agent_client_protocol::schema::v1::{
    CancelNotification, ContentBlock, EnvVariable, Implementation, InitializeRequest, McpServer,
    McpServerStdio, NewSessionRequest, PromptRequest, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, ResumeSessionRequest,
    SelectedPermissionOutcome, SessionConfigKind, SessionConfigOptionCategory,
    SessionConfigOptionValue, SessionConfigSelectOptions, SessionNotification,
    SetSessionConfigOptionRequest, TextContent,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::{
    Agent, Client as AcpClient, ConnectionTo, Error as AcpSdkError, Lines, UntypedMessage,
};
use futures::channel::mpsc as futures_mpsc;
use futures::{SinkExt, StreamExt};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::api::client::{
    is_task_canceled_error, task_canceled_error, update_agent_run_status, TaskCancelGuard,
};
use crate::api::types::{AgentRunClaim, RuntimeInstallationReport, Task};
use crate::runtime::process;
use crate::runtime::{execute_managed, AgentRunEnvelope};
use crate::Options;

mod catalog;
mod claude;
pub(crate) mod deepseek_chat_only;
pub(crate) mod deepseek_harness;
mod installation;
mod launch;
mod opencode_session;
pub(crate) use launch::Executable;
#[cfg(test)]
mod final_message_tests;
pub(crate) mod managed;
pub(crate) mod opencode_policy;
mod workflow_access;
pub(crate) mod workflow_events;
mod workflow_launch;
pub(crate) use catalog::{session_catalog, session_catalog_for_instance, SessionCatalog};
pub(crate) use installation::probe as probe_installation;

const ACP_PROTOCOL_VERSION: i64 = 1;
const ACP_OUTPUT_LIMIT: usize = 64 * 1024;
const ACP_SESSION_TIMEOUT_SECONDS: u64 = 2 * 60 * 60;
const ACP_PROFILE_ENVIRONMENT: &str = "HIMIND_ACP_STDIO_PROFILES_JSON";
const ACP_EXECUTABLE_ENVIRONMENT: &str = "HIMIND_ACP_STDIO_EXECUTABLE";
const ACP_ARGS_ENVIRONMENT: &str = "HIMIND_ACP_STDIO_ARGS_JSON";
const ACP_PERMISSION_ENVIRONMENT: &str = "HIMIND_ACP_STDIO_PERMISSION_POLICY";
const ACP_MESSAGE_POLL_INTERVAL: Duration = Duration::from_millis(100);
const ACP_CANCEL_GRACE_PERIOD: Duration = Duration::from_millis(250);
const ACP_TRACE_ENVIRONMENT: &str = "HIMIND_ACP_TRACE";
const ACP_TRACE_FULL_VALUE_LIMIT: usize = 16 * 1024;

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct AcpProfile {
    executable: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    version: String,
    #[serde(default)]
    permission_policy: String,
    #[serde(skip)]
    source: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PermissionPolicy {
    Deny,
    AllowOnce,
    Prompt,
}

impl PermissionPolicy {
    fn parse(value: &str) -> Result<Self, Box<dyn Error>> {
        match value.trim() {
            "" | "deny" => Ok(Self::Deny),
            "allow_once" => Ok(Self::AllowOnce),
            "prompt" => Ok(Self::Prompt),
            value => Err(format!(
                "ACP permission_policy must be deny, allow_once or prompt, got {value}"
            )
            .into()),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::AllowOnce => "allow_once",
            Self::Prompt => "prompt",
        }
    }
}

#[derive(Debug)]
pub(crate) struct AcpExecution {
    pub(crate) session_id: String,
    pub(crate) stop_reason: String,
    /// 执行器在会话配置中报告的模型；不是推理回执。未暴露时为空。
    pub(crate) model: String,
    /// Claude's confirmed native mode or OpenCode's process-local overlay mode.
    pub(crate) native_permission_mode: Option<String>,
    pub(crate) final_text: String,
    pub(crate) update_count: usize,
    pub(crate) tool_call_count: usize,
    pub(crate) permission_requests: Vec<Value>,
    pub(crate) denied_client_methods: Vec<String>,
    pub(crate) stderr: String,
    pub(crate) log_path: Option<String>,
    pub(crate) native_events: Option<Value>,
    pub(crate) usage: Option<crate::agent_core_contracts::LocalRunUsage>,
    pub(crate) installation: Value,
}

/// Stable observations after the owned transport has been finished. Dispatch
/// intent is not proof of receipt, rollback, native shutdown or business success.
#[derive(Debug)]
pub(crate) struct AcpWorkflowFailure {
    pub(crate) message: String,
    pub(crate) prompt_dispatched: bool,
    pub(crate) session_id: Option<String>,
    pub(crate) native_events: Option<Value>,
    pub(crate) usage: Option<crate::agent_core_contracts::LocalRunUsage>,
    pub(crate) installation: Option<Value>,
}

impl std::fmt::Display for AcpWorkflowFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for AcpWorkflowFailure {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcpTraceMode {
    Off,
    Summary,
    Full,
}

impl AcpTraceMode {
    /// `HIMIND_ACP_TRACE=off|summary|full`，缺省 `summary`。
    ///
    /// 默认就要留下「谁在什么时候发了什么方法」这一层，因为 ACP 出问题时
    /// 用户已经跑完一次会话了，事后没有开关可补；而 `full` 会记下完整报文，
    /// 里面可能带 prompt 正文和文件内容，所以必须是显式选择。
    fn from_environment() -> Self {
        match env::var(ACP_TRACE_ENVIRONMENT)
            .ok()
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("full") | Some("verbose") => Self::Full,
            Some("off") | Some("0") | Some("false") | Some("disabled") | Some("none") => Self::Off,
            _ => Self::Summary,
        }
    }

    fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// ACP 会话的本地留痕，落到 `<agent_home>/acp-logs/<run_id>.jsonl`。
///
/// 出站排障过去只有 `stderr`，而它只在会话正常收尾时才被汇总一次：进程崩在
/// 中途、或者 Agent 回了个我们没预期的方法，日志里什么都没有。这里把 JSON-RPC
/// 双向报文逐行落盘，`summary` 只留方法/id/更新类型，`full` 再带上脱敏后的完整
/// 报文。落盘失败一律吞掉——留痕是排障设施，不能反过来把主链路带崩。
#[derive(Clone, Debug)]
struct AcpTrace {
    mode: AcpTraceMode,
    path: PathBuf,
}

impl AcpTrace {
    fn for_run(run_id: &str) -> Self {
        Self {
            mode: AcpTraceMode::from_environment(),
            path: crate::store::paths::agent_home()
                .join("acp-logs")
                .join(format!("{}.jsonl", trace_file_name(run_id))),
        }
    }

    fn path_string(&self) -> Option<String> {
        self.mode
            .enabled()
            .then(|| self.path.to_string_lossy().into_owned())
    }

    fn record(&self, direction: &str, message: &Value) {
        if !self.mode.enabled() {
            return;
        }
        let mut entry = json!({
            "ts": unix_millis(),
            "dir": direction,
        });
        if let Some(id) = message.get("id") {
            entry["id"] = id.clone();
        }
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            entry["method"] = json!(method);
        }
        if let Some(kind) = message
            .pointer("/params/update/sessionUpdate")
            .and_then(Value::as_str)
        {
            entry["update"] = json!(kind);
        }
        if let Some(error) = message.get("error") {
            entry["error"] = json!(process::summarize_output(&error.to_string(), 2_000));
        }
        if self.mode == AcpTraceMode::Full {
            entry["payload"] = json!(process::summarize_output(
                &crate::approval::manager::redact_message(&message.to_string()),
                ACP_TRACE_FULL_VALUE_LIMIT,
            ));
        }
        self.append(entry);
    }

    /// 记一条非报文的会话事件（启动参数、结束原因、stderr 摘要）。
    fn event(&self, event: &str, detail: Value) {
        if !self.mode.enabled() {
            return;
        }
        self.append(json!({
            "ts": unix_millis(),
            "event": event,
            "detail": detail,
        }));
    }

    fn append(&self, entry: Value) {
        if let Some(parent) = self.path.parent() {
            if fs::create_dir_all(parent).is_err() {
                return;
            }
        }
        let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        else {
            return;
        };
        if let Ok(line) = serde_json::to_string(&entry) {
            let _ = writeln!(file, "{line}");
        }
    }
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

/// run id 来自远端，落到文件名前先收敛成路径安全的形式。
fn trace_file_name(run_id: &str) -> String {
    let mut name: String = run_id
        .chars()
        .filter(|value| value.is_ascii_alphanumeric() || matches!(value, '-' | '_' | '.'))
        .take(96)
        .collect();
    if name.is_empty() {
        name.push_str("acp-session");
    }
    name
}

#[derive(Clone)]
struct AcpAttribution {
    provider: String,
    run_id: String,
}

#[derive(Default)]
struct AcpSessionState {
    final_text: String,
    final_message_id: Option<String>,
    update_count: usize,
    tool_call_count: usize,
    permission_requests: Vec<Value>,
    denied_client_methods: Vec<String>,
    usage: Option<crate::agent_core_contracts::LocalRunUsage>,
}

/// ACP 会话的共享状态：连接线程（SDK 事件循环）写，等待线程读。
///
/// 取消与超时要回答的是「此刻在等哪个方法的回包」「session 协商出来没有」，
/// 所以这里用 `Mutex` + 原子标志而不是消息队列——需要的是当前状态，不是历史事件。
#[derive(Default)]
struct AcpSessionShared {
    state: Mutex<AcpSessionState>,
    /// Required durable observations are independent of optional debug tracing.
    events: Mutex<Option<workflow_events::Recorder>>,
    /// 当前在等回包的方法名：initialize / session/new / session/prompt。
    phase: Mutex<String>,
    /// Initialize observations are distinct from session/authentication facts.
    initialization: Mutex<Option<Value>>,
    launch: Mutex<Option<Value>>,
    review_invocation: Mutex<Option<Value>>,
    /// OpenCode's prepared session waits for the owner's live check before prompting.
    before_prompt: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
    /// 协商出的 session id：只有拿到它，取消时才能发 session/cancel。
    session_id: Mutex<Option<String>>,
    /// Usage is an optional wire extension. Accept it only from the prompt response.
    prompt_rpc_id: Mutex<Option<Value>>,
    prompt_sent: AtomicBool,
    /// 连接句柄。取消要从等待线程发出 session/cancel，SDK 的连接对象可跨线程克隆。
    connection: Mutex<Option<ConnectionTo<Agent>>>,
    /// 失败原因只落一次：等待线程判定的取消/超时文案优先于传输层错误。
    failure: Mutex<Option<String>>,
    /// 取消或超时后置位，权限审批与连接线程据此尽快退出。
    aborted: AtomicBool,
    /// agent 的 stdout 是否已关闭，用来把「连接断了」翻译成既有文案。
    stdout_closed: AtomicBool,
}

impl AcpSessionShared {
    fn installation_observation(&self) -> Option<Value> {
        let mut value = self.launch.lock().ok()?.clone()?;
        let initialization = self.initialization.lock().ok()?.clone();
        let version = initialization
            .as_ref()
            .and_then(|v| v["agent_version"].as_str())
            .filter(|v| !v.trim().is_empty());
        value["detected_version"] = json!(version);
        value["detected_version_source"] = json!(version.map(|_| "acp_initialize"));
        value["initialization"] = json!(initialization);
        if let Some(observation) = self.review_invocation.lock().ok()?.as_ref() {
            value["current_review_invocation"] = observation.clone();
        }
        Some(value)
    }

    fn observe_wire(&self, outgoing: bool, frame: &Value, raw: &[u8]) -> Result<(), String> {
        let mut events = self
            .events
            .lock()
            .map_err(|_| "ACP_NATIVE_EVENTS_STATE_UNAVAILABLE")?;
        if let Some(events) = events.as_mut() {
            if outgoing {
                events.outgoing(frame, raw)?;
            } else {
                events.incoming(frame, raw)?;
            }
        }
        Ok(())
    }

    fn bind_event_session(&self, session: &str) -> Result<(), String> {
        if let Some(events) = self
            .events
            .lock()
            .map_err(|_| "ACP_NATIVE_EVENTS_STATE_UNAVAILABLE")?
            .as_mut()
        {
            events.bind_session(session)?;
        }
        Ok(())
    }

    fn event_summary(&self) -> Result<Option<Value>, String> {
        Ok(self
            .events
            .lock()
            .map_err(|_| "ACP_NATIVE_EVENTS_STATE_UNAVAILABLE")?
            .as_ref()
            .map(workflow_events::Recorder::summary))
    }

    fn set_phase(&self, phase: &str) {
        if let Ok(mut current) = self.phase.lock() {
            *current = phase.to_string();
        }
    }

    fn phase(&self) -> String {
        self.phase
            .lock()
            .map(|phase| phase.clone())
            .unwrap_or_else(|_| "unknown".to_string())
    }

    fn owns_prompt_session(&self, session_id: &str) -> bool {
        !self.aborted.load(Ordering::SeqCst)
            && self
                .phase
                .lock()
                .is_ok_and(|phase| *phase == "session/prompt")
            && self
                .session_id
                .lock()
                .is_ok_and(|bound| bound.as_deref() == Some(session_id))
    }

    fn accepts_prompt_message(&self, session_id: &str) -> bool {
        self.prompt_sent.load(Ordering::Acquire) && self.owns_prompt_session(session_id)
    }

    fn record_update(&self, session_id: &str, update: &Value) -> Result<(), AcpSdkError> {
        if self.accepts_prompt_message(session_id) {
            let mut state = self.state.lock().map_err(|_| {
                AcpSdkError::internal_error().data(json!("ACP session state is unavailable"))
            })?;
            apply_session_update(update, &mut state);
        }
        Ok(())
    }

    fn note_prompt_request(&self, frame: &Value) {
        if frame.get("method").and_then(Value::as_str) != Some("session/prompt")
            || !frame
                .pointer("/params/sessionId")
                .and_then(Value::as_str)
                .is_some_and(|id| self.owns_prompt_session(id))
        {
            return;
        }
        let id = frame
            .get("id")
            .filter(|id| id.is_number() || id.is_string());
        if let (Some(id), Ok(mut slot)) = (id, self.prompt_rpc_id.lock()) {
            *slot = Some(id.clone());
            self.prompt_sent.store(true, Ordering::Release);
        }
    }

    fn take_prompt_usage(
        &self,
        frame: &Value,
    ) -> Option<crate::agent_core_contracts::LocalRunUsage> {
        if self.aborted.load(Ordering::SeqCst) || frame.get("method").is_some() {
            return None;
        }
        let id = frame.get("id")?;
        let mut slot = self.prompt_rpc_id.lock().ok()?;
        if slot.as_ref() != Some(id) {
            return None;
        }
        // Consume the reply even when usage is absent; duplicate replies must not replace it.
        slot.take();
        if frame.get("error").is_some() {
            return None;
        }
        frame.pointer("/result/usage").and_then(acp_usage)
    }

    /// 第一条失败原因说了算：等待线程判定取消/超时时先落文案，随后连接线程
    /// 因进程被终止而收到的传输层报错不会覆盖它。
    fn fail(&self, message: String) -> String {
        let Ok(mut slot) = self.failure.lock() else {
            return message;
        };
        if slot.is_none() {
            *slot = Some(message);
        }
        slot.clone().unwrap_or_default()
    }

    fn failure_text(&self) -> Option<String> {
        self.failure.lock().ok().and_then(|failure| failure.clone())
    }

    fn take_state(&self) -> AcpSessionState {
        self.state
            .lock()
            .map(|mut state| std::mem::take(&mut *state))
            .unwrap_or_default()
    }
}

/// 一次 ACP 会话的固定输入，连接线程按 initialize → session/new → [set_config_option]
/// → session/prompt 驱动。
#[derive(Clone, Copy, PartialEq, Eq)]
enum AcpSessionPurpose {
    Execute,
    Catalog,
    Installation,
}

struct AcpSessionPlan {
    runtime_instance_id: Option<String>,
    workspace: PathBuf,
    prompt: String,
    policy: PermissionPolicy,
    attribution: AcpAttribution,
    /// 要挂到外部客户端上的 HiMind MCP；`None` 表示本次不注入（例如测试替身）。
    mcp: Option<HimindMcpSpec>,
    /// 步骤声明的模型（`acp:<provider>:<model>` 里的 `<model>` 部分）。
    ///
    /// 只有声明了才去读 `session/new` 返回的 `config_options` 并下发
    /// `session/set_config_option`；未声明保持客户端自己的当前模型。
    requested_model: Option<String>,
    native_access: Option<workflow_access::Access>,
    prepared_opencode_session: Option<String>,
    purpose: AcpSessionPurpose,
    workflow_executor: Option<WorkflowExecutorLaunch>,
}

struct WorkflowExecutorLaunch {
    context: crate::workflow::WorkflowExecutorContext,
    binding: Option<crate::store::local_runs::session_executor::SessionExecutorBinding>,
}

/// 注入给外部客户端的 HiMind MCP 描述。
///
/// 与 `deepseek_harness::HimindMcpLaunch` 一一对应，但在 acp 模块里独立成型：
/// 这里需要的是「可以序列化进 `NewSessionRequest` 的形态」，不是启动器。
#[derive(Clone)]
struct HimindMcpSpec {
    name: String,
    command: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

#[derive(Clone)]
struct AcpSessionOutcome {
    session_id: String,
    stop_reason: String,
    /// 发送前确认的会话模型配置；未暴露时为空。
    model: String,
    native_permission_mode: Option<String>,
    model_choices: Vec<String>,
}

struct AcpProcess {
    child: Option<Child>,
    tree: Option<crate::runtime::owned_tree::OwnedTree>,
    /// stdin 由写线程持有，但句柄留在共享槽位：会话收尾时取走它，agent 立刻看到
    /// EOF 自行退出，而不是只能靠杀进程。
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    outgoing: Option<futures_mpsc::Sender<String>>,
    shared: Arc<AcpSessionShared>,
    outcome: Receiver<Result<AcpSessionOutcome, String>>,
    connection: Option<JoinHandle<()>>,
    stderr: Option<JoinHandle<String>>,
    /// 入站原始 `session/update` 帧数，兜住 SDK 静默丢弃的未知更新变体。
    raw_update_frames: Arc<AtomicUsize>,
    trace: AcpTrace,
    launch: Value,
}

pub(crate) fn is_provider(provider: &str) -> bool {
    provider == "acp.stdio" || provider.starts_with("acp.")
}

/// 桌面端「一键接入」在落库之前就要知道前置 CLI 在不在：预设里 Codex / Claude /
/// Copilot 都靠 `npx` 拉起适配器，OpenCode 靠自身命令。缺了前置却让用户先接入、
/// 再从列表里看到一句「不可用」，等于把排查成本丢回给用户。这里只探预设真正
/// 依赖的命令行，不做进程探测。
const ACP_PROBE_EXECUTABLES: [&str; 3] = ["npx", "node", "opencode"];

/// 一条命令行探测的结果。`source` 区分「PATH 里就有」和「只在已知安装位置找到」：
/// 只有后者才需要把绝对路径写进配置，前者必须继续留命令名，否则版本管理器换了
/// 一个 Node 版本，存档里的旧路径立刻失效。
struct ProbedProgram {
    path: PathBuf,
    version: String,
    from_install_location: bool,
}

pub(crate) fn probe_executables() -> Value {
    let mut executables = serde_json::Map::new();
    for name in ACP_PROBE_EXECUTABLES {
        let probed = resolve_probe_program(name);
        let mut entry = serde_json::Map::new();
        entry.insert("available".to_string(), json!(probed.is_some()));
        entry.insert(
            "path".to_string(),
            json!(probed
                .as_ref()
                .map(|program| program.path.to_string_lossy().to_string())
                .unwrap_or_default()),
        );
        entry.insert(
            "version".to_string(),
            json!(probed
                .as_ref()
                .map(|program| program.version.clone())
                .unwrap_or_default()),
        );
        entry.insert(
            "source".to_string(),
            json!(match probed.as_ref() {
                Some(program) if program.from_install_location => "install_location",
                _ => "path",
            }),
        );
        // 装了桌面版却没把 CLI 写进 PATH 是常态：配置目录这层旁证能让面板把
        // 「确实没装」和「装了但命令不在 PATH」分开说，不参与可用性判定。
        if let Some(directory) = program_config_directory(name) {
            entry.insert(
                "config_dir".to_string(),
                json!(directory.to_string_lossy().to_string()),
            );
        }
        executables.insert(name.to_string(), Value::Object(entry));
    }
    Value::Object(executables)
}

fn resolve_probe_program(program: &str) -> Option<ProbedProgram> {
    if let Ok(path) = resolve_executable(program) {
        return Some(ProbedProgram {
            path,
            version: String::new(),
            from_install_location: false,
        });
    }
    install_location_candidates(program)
        .into_iter()
        .find(|candidate| candidate.path.is_file())
}

/// OpenCode 的桌面安装和旧版 CLI 缓存可能不在 PATH；其他预设只查 PATH。
fn install_location_candidates(program: &str) -> Vec<ProbedProgram> {
    if program != "opencode" {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    let plain = |path: PathBuf| ProbedProgram {
        path,
        version: String::new(),
        from_install_location: true,
    };
    let local_app_data = env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    // Prefer the current desktop bundle over a CLI cached by an older installation.
    if let Some(bundle) = local_app_data.as_deref().and_then(opencode_desktop_bundle) {
        candidates.push(bundle);
    }
    if let Some(app_data) = env::var_os("APPDATA").filter(|value| !value.is_empty()) {
        candidates.extend(versioned_cli_candidates(
            PathBuf::from(app_data)
                .join("ai.opencode.desktop")
                .join("cli"),
        ));
    }
    if let Some(root) = local_app_data {
        candidates.extend(versioned_cli_candidates(
            root.join("Programs").join("@opencodedesktop").join("cli"),
        ));
        candidates.push(plain(
            root.join("Programs").join("opencode").join("opencode.exe"),
        ));
    }
    if let Some(home) = home_directory() {
        candidates.push(plain(
            home.join(".opencode").join("bin").join("opencode.exe"),
        ));
        candidates.push(plain(home.join(".opencode").join("bin").join("opencode")));
        candidates.push(plain(home.join(".local").join("bin").join("opencode")));
    }
    candidates
}

fn opencode_desktop_bundle(local_app_data: &Path) -> Option<ProbedProgram> {
    let resources = local_app_data.join("Programs/ai.opencode.desktop/resources");
    let path = resources.join("opencode-cli.exe");
    if !path.is_file() {
        return None;
    }
    // The bundle version is only a display hint; PE metadata may describe a
    // different build and the ACP handshake is authoritative for the runtime.
    let version = (|| {
        const MAX_VERSION_BYTES: u64 = 64;
        let mut value = String::new();
        fs::File::open(resources.join("opencode-cli.version"))
            .ok()?
            .take(MAX_VERSION_BYTES + 1)
            .read_to_string(&mut value)
            .ok()?;
        let release = value.trim();
        if value.len() as u64 <= MAX_VERSION_BYTES && parse_version(release).is_some() {
            Some(release.to_owned())
        } else {
            None
        }
    })()
    .unwrap_or_default();
    Some(ProbedProgram {
        path,
        version,
        from_install_location: true,
    })
}

/// `<根目录>/<版本>/opencode-cli(.exe)`：目录名就是客户端版本，顺手带出去，
/// 面板就不用给用户看一个写死的版本号。高版本优先。
fn versioned_cli_candidates(root: PathBuf) -> Vec<ProbedProgram> {
    let mut candidates = Vec::new();
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let directory_name = entry.file_name();
        let Some(parsed) = directory_name.to_str().and_then(opencode_cli_release) else {
            continue;
        };
        let version = parsed.to_string();
        let directory = entry.path();
        let Some(path) = [
            "opencode-cli.exe",
            "opencode-cli",
            "opencode.exe",
            "opencode",
        ]
        .into_iter()
        .map(|name| directory.join(name))
        .find(|candidate| candidate.is_file()) else {
            continue;
        };
        candidates.push((
            parsed,
            ProbedProgram {
                path,
                version,
                from_install_location: true,
            },
        ));
    }
    candidates.sort_by(|left, right| {
        right
            .0
            .pre
            .is_empty()
            .cmp(&left.0.pre.is_empty())
            .then_with(|| right.0.cmp(&left.0))
            .then_with(|| left.1.path.cmp(&right.1.path))
    });
    candidates.into_iter().map(|(_, program)| program).collect()
}

#[cfg(windows)]
fn opencode_desktop_cli_source(anchor: &Path) -> Option<(PathBuf, semver::Version)> {
    if !anchor.is_absolute()
        || !anchor
            .file_name()?
            .to_str()?
            .eq_ignore_ascii_case("opencode-cli.exe")
        || anchor.components().any(|part| {
            matches!(
                part,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
    {
        return None;
    }
    let directory = anchor.parent()?;
    let release = opencode_cli_release(directory.file_name()?.to_str()?)?;
    let root = directory.parent()?;
    let known = [
        env::var_os("APPDATA").map(|data| PathBuf::from(data).join("ai.opencode.desktop/cli")),
        env::var_os("LOCALAPPDATA")
            .map(|data| PathBuf::from(data).join("Programs/@opencodedesktop/cli")),
    ];
    let root = root.canonicalize().ok()?;
    if !known
        .into_iter()
        .flatten()
        .any(|path| path.canonicalize().ok().as_ref() == Some(&root))
    {
        return None;
    }

    Some((root, release))
}

#[cfg(windows)]
fn resolve_opencode_desktop_cli(anchor: &Path) -> Option<PathBuf> {
    opencode_desktop_cli_candidates(anchor).into_iter().next()
}

#[cfg(windows)]
fn opencode_desktop_cli_candidates(anchor: &Path) -> Vec<PathBuf> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    struct Observation {
        root: PathBuf,
        channel: String,
        checked: Instant,
        directory_modified: Option<std::time::SystemTime>,
        executables: Vec<PathBuf>,
    }
    static RECENT: OnceLock<Mutex<Vec<Observation>>> = OnceLock::new();

    let Some((root, release)) = opencode_desktop_cli_source(anchor) else {
        return Vec::new();
    };
    let channel = release.pre.as_str().split('.').next().unwrap_or_default();
    let modified = fs::metadata(&root)
        .and_then(|metadata| metadata.modified())
        .ok();
    let Ok(mut cache) = RECENT.get_or_init(Mutex::default).lock() else {
        return Vec::new();
    };
    if let Some(previous) = cache
        .iter()
        .find(|row| row.root == root && row.channel == channel)
    {
        if previous.checked.elapsed() < Duration::from_secs(15)
            && previous.directory_modified == modified
            && previous.executables.iter().all(|file| file.is_file())
        {
            return previous.executables.clone();
        }
    }
    let executables: Vec<_> = versioned_cli_candidates(root.clone())
        .into_iter()
        .filter(|candidate| {
            candidate
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("opencode-cli.exe"))
                && semver::Version::parse(&candidate.version)
                    .is_ok_and(|version| version.pre.as_str().split('.').next() == Some(channel))
        })
        .filter_map(|candidate| {
            let canonical = candidate.path.canonicalize().ok()?;
            let directory = canonical.parent()?;
            // A reparse point must not turn a sibling into another installation.
            if directory.parent()? != root
                || directory.file_name()? != candidate.path.parent()?.file_name()?
                || canonical.file_name()? != candidate.path.file_name()?
                || fs::metadata(&canonical).ok()?.len() == 0
            {
                return None;
            }
            Some(canonical)
        })
        .collect();
    cache.retain(|row| row.root != root || row.channel != channel);
    if cache.len() >= 8 {
        cache.remove(0);
    }
    cache.push(Observation {
        root,
        channel: channel.into(),
        checked: Instant::now(),
        directory_modified: modified,
        executables: executables.clone(),
    });
    executables
}

fn opencode_cli_release(directory: &str) -> Option<semver::Version> {
    let mut version = directory;
    if let Some((base, arch)) = directory.rsplit_once('-') {
        let target = match arch {
            "x64" | "amd64" | "x86_64" => Some("x86_64"),
            "arm64" | "aarch64" => Some("aarch64"),
            "x86" | "ia32" => Some("x86"),
            _ => None,
        };
        if let Some(target) = target {
            if target != std::env::consts::ARCH {
                return None;
            }
            version = base;
            if let Some((base, platform)) = version.rsplit_once('-') {
                let target = match platform {
                    "win32" | "windows" => Some("windows"),
                    "darwin" | "macos" => Some("macos"),
                    "linux" => Some("linux"),
                    _ => None,
                };
                if let Some(target) = target {
                    if target != std::env::consts::OS {
                        return None;
                    }
                    version = base;
                }
            }
        }
    }
    semver::Version::parse(version).ok()
}

fn parse_version(value: &str) -> Option<Vec<u64>> {
    let parts = value
        .split('.')
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    (!parts.is_empty()).then_some(parts)
}

fn program_config_directory(program: &str) -> Option<PathBuf> {
    if program != "opencode" {
        return None;
    }
    if let Some(path) = env::var_os("OPENCODE_CONFIG").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(path);
        return Some(if path.is_dir() {
            path
        } else {
            path.parent().map(Path::to_path_buf).unwrap_or(path)
        });
    }
    let directory = home_directory()?.join(".config").join("opencode");
    directory.is_dir().then_some(directory)
}

fn home_directory() -> Option<PathBuf> {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn probe_installations() -> Vec<RuntimeInstallationReport> {
    let profiles = match configured_profiles() {
        Ok(profiles) => profiles,
        Err(error) => {
            return vec![RuntimeInstallationReport {
                provider: "acp.stdio".to_string(),
                version: String::new(),
                status: "unsupported".to_string(),
                capabilities: json!({
                    "protocol_version": ACP_PROTOCOL_VERSION,
                    "error": error.to_string(),
                }),
            }]
        }
    };
    let mut reports: Vec<_> = profiles
        .into_iter()
        .filter(|(provider, _)| {
            provider != deepseek_harness::PROVIDER && provider != managed::ANTIGRAVITY_PROVIDER
        })
        .map(|(provider, profile)| installation_report(&provider, &profile))
        .collect();
    reports.push(deepseek_harness::installation_report());
    reports
}

/// Passive availability of the exact selected native configuration. No handshake,
/// authentication, model call, installation or fallback is performed here.
pub(crate) fn workflow_instance_report(
    provider: &str,
    instance: &str,
) -> Result<RuntimeInstallationReport, String> {
    crate::workflow::validate_runtime_instance(provider, Some(instance))?;
    if provider == managed::ANTIGRAVITY_PROVIDER {
        return Err("WORKFLOW_EXECUTOR_UNSUPPORTED".into());
    }
    if provider == deepseek_harness::PROVIDER {
        // The official managed distribution has no credential-bearing AcpProfile.
        // This report does not prepare a command or probe a running adapter.
        return Ok(deepseek_harness::installation_report());
    }
    let profile = if provider == managed::OPENCODE_PROVIDER {
        let backend = managed::Backend::for_provider(provider).ok_or("ACP_PROFILE_UNAVAILABLE")?;
        managed::Installation::discover_instance(backend, Some(instance))?.workflow_profile()?
    } else {
        profile_for(provider).map_err(|_| "ACP_PROFILE_UNAVAILABLE")?
    };
    let mut report = installation_report(provider, &profile);
    report.capabilities["installation"]["instance_id"] = json!(instance);
    Ok(report)
}

fn installation_report(provider: &str, profile: &AcpProfile) -> RuntimeInstallationReport {
    let policy = profile_permission_policy(profile);
    let native_opencode =
        managed::opencode_profile_candidate(Path::new(&profile.executable), &profile.args);
    let native_antigravity = provider == managed::ANTIGRAVITY_PROVIDER
        && managed::antigravity_profile_candidate(Path::new(&profile.executable), &profile.args);
    let resolved = if provider == managed::ANTIGRAVITY_PROVIDER {
        if native_antigravity {
            managed::Installation::resolve_antigravity(provider.into(), profile.clone()).map(Some)
        } else {
            Err("ANTIGRAVITY_PROFILE_INVALID".to_string())
        }
    } else if native_opencode {
        managed::Installation::resolve_opencode(provider.into(), profile.clone()).map(Some)
    } else {
        Ok(None)
    };
    let followed = resolved
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .is_some_and(managed::Installation::uses_desktop_fallback);
    let executable = match resolved {
        Ok(Some(installation)) if installation.backend() == managed::Backend::OpenCode => {
            installation
                .resolved_opencode_executable()
                .map(Path::to_path_buf)
                .ok_or_else(|| "OPENCODE_RUNTIME_UNAVAILABLE".into())
        }
        Ok(Some(installation)) if installation.backend() == managed::Backend::Antigravity => {
            installation
                .resolved_antigravity_executable()
                .map(Path::to_path_buf)
                .ok_or_else(|| "ANTIGRAVITY_RUNTIME_UNAVAILABLE".into())
        }
        Ok(Some(_)) => Err("ACP_PROFILE_INVALID".into()),
        Ok(None) => resolve_executable(&profile.executable),
        Err(error) => Err(error.into()),
    };
    let ready = executable.is_ok() && policy.is_ok();
    let permission_policy = policy.map(PermissionPolicy::as_str).unwrap_or("invalid");
    let mut observation = installation::report(
        provider,
        profile,
        executable.as_ref().ok().map(PathBuf::as_path),
        permission_policy != "invalid",
    );
    observation["followed_desktop_installation"] = json!(followed);
    RuntimeInstallationReport {
        provider: provider.to_string(),
        version: profile.version.trim().to_string(),
        status: if ready {
            "ready".to_string()
        } else {
            "unavailable".to_string()
        },
        capabilities: json!({
            "protocol_version": ACP_PROTOCOL_VERSION,
            "streaming": true,
            "cancel": true,
            "permission_policy": permission_policy,
            // 状态只说「不可用」等于没说：面板要能区分「命令没装」和「权限策略
            // 非法」，所以把判定依据一并带出去。
            "executable_available": executable.is_ok(),
            "executable_error": executable
                .as_ref()
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default(),
            "permission_policy_valid": permission_policy != "invalid",
            // Preserve the legacy routing fields, but expose the precise
            // evidence level separately. Finding node/npx is not an ACP
            // handshake, authentication receipt or measured adapter version.
            "installation": observation,
            "permission_ownership": "runtime_step_or_agent_run",
            "source": profile.source,
            "client_file_system": false,
            "client_terminal": false,
            "network_isolated": false,
            "tool_access": "provider_defined",
        }),
    }
}

pub(crate) fn execute(
    client: &Client,
    options: &Options,
    agent_id: &str,
    task: &Task,
    envelope: &AgentRunEnvelope,
) -> Result<Value, Box<dyn Error>> {
    let provider = envelope.runtime_provider.clone();
    execute_managed(
        client,
        options,
        agent_id,
        task,
        envelope,
        &provider,
        |claim| execute_claimed(client, options, agent_id, task, claim, &provider),
    )
}

fn execute_claimed(
    client: &Client,
    options: &Options,
    agent_id: &str,
    task: &Task,
    claim: &AgentRunClaim,
    provider: &str,
) -> Result<Value, Box<dyn Error>> {
    if provider == managed::ANTIGRAVITY_PROVIDER {
        return Err("ANTIGRAVITY_CONVERSATION_ONLY".into());
    }
    if !claim.ai_model.trim().is_empty() {
        return Err("ACP Runtime runs must not receive a HiMind AI model".into());
    }
    let workspace = process::canonical_workspace(&claim.workspace_path)?;
    let prompt = build_prompt(claim)?;
    let mcp = himind_mcp_spec(options, Some(&workspace));
    update_agent_run_status(
        client,
        &options.api_base(),
        agent_id,
        &claim.run.id,
        &claim.claim_token,
        "running",
        None,
        "",
        &options.agent_credential(),
    )?;
    let _renewal = process::start_run_lease_renewal(client, options, agent_id, claim);
    // 派发链路（Dashboard claim）过去把取消判据写死成「永不取消」，导致通过工作台
    // 下发的 ACP 运行无法被用户打断。这里接上与其他运行时一致的 TaskCancelGuard：
    // 轮询任务取消状态，一旦确认取消就让 ACP 侧发出 session/cancel 并终止子进程。
    let mut cancel_guard = TaskCancelGuard::new();
    let execution = {
        let mut is_canceled = || -> Result<bool, Box<dyn Error>> {
            match cancel_guard.check(client, options, agent_id, &task.id) {
                Ok(()) => Ok(false),
                Err(error) if is_task_canceled_error(&error.to_string()) => Ok(true),
                Err(error) => {
                    eprintln!(
                        "Agent Run task {} cancellation check failed while running the ACP session: {error}",
                        task.id
                    );
                    Ok(false)
                }
            }
        };
        run_session(
            provider,
            &workspace,
            &prompt,
            ACP_SESSION_TIMEOUT_SECONDS,
            &claim.run.id,
            None,
            None,
            mcp,
            &mut is_canceled,
            None,
            None,
            None,
            None,
        )
    };
    // ACP 侧只会报告「ACP <method> was canceled」，远端只认标准取消文案，
    // 因此在这里把它归一到 canceled，避免把用户取消记成失败。
    if cancel_guard.canceled() {
        return Err(task_canceled_error());
    }
    let execution = execution?;
    let attribution = AcpAttribution {
        provider: provider.to_string(),
        run_id: claim.run.id.clone(),
    };
    Ok(json!({
        "run_id": claim.run.id,
        "runtime_provider": provider,
        "completed": true,
        "session_id": execution.session_id,
        "final_message": execution.final_text,
        "billing_owner": "user",
        "acp": execution_metadata(&execution, &attribution),
    }))
}

/// Contract validation only; native adapter/version receipts are still checked
/// by the existing transport before it sends a prompt.
pub(crate) fn validate_native_workflow_access(provider: &str, mode: &str) -> Result<(), String> {
    workflow_access::Access::for_workflow(provider, Some(mode))?
        .map(|_| ())
        .ok_or_else(|| "ACP_NATIVE_PERMISSION_PROVIDER_UNSUPPORTED".into())
}

pub(crate) fn execute_workflow(
    provider: &str,
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    run_id: &str,
    requested_model: Option<&str>,
    permission_mode: &str,
    options: Option<&Options>,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<AcpExecution, Box<dyn Error>> {
    execute_workflow_observed(
        provider,
        workspace,
        prompt,
        timeout_seconds,
        run_id,
        requested_model,
        permission_mode,
        options,
        is_canceled,
        None,
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_workflow_observed(
    provider: &str,
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    run_id: &str,
    requested_model: Option<&str>,
    permission_mode: &str,
    options: Option<&Options>,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    observation: Option<workflow_events::Binding>,
    executor: Option<crate::workflow::WorkflowExecutorContext>,
    runtime_instance_id: Option<&str>,
    native_profile: Option<opencode_policy::NativeProfile>,
) -> Result<AcpExecution, Box<dyn Error>> {
    let workspace = process::canonical_workspace(workspace)?;
    // 工作流步骤必须带上 HiMind MCP：否则外部客户端能改代码却调不到项目/展项/知识
    // 这些业务能力，与「可选外部 AI 工具」的目标直接冲突。
    // Claude 原生只读会话例外：其会话策略会移除 MCP，避免给复核者写能力。
    // 没有 Agent options（理论上不会发生）时不注入，而不是让整步失败——那会让
    // 一个可用的 ACP 配置因为缺少 MCP 而完全不可用。
    let mcp = options.and_then(|options| himind_mcp_spec(options, Some(&workspace)));
    run_session(
        provider,
        &workspace,
        prompt,
        timeout_seconds,
        run_id,
        requested_model,
        (!permission_mode.trim().is_empty()).then_some(permission_mode),
        mcp,
        &mut || is_canceled(),
        observation,
        executor,
        runtime_instance_id,
        native_profile,
    )
}

/// 把 `deepseek_harness::himind_mcp_launch` 转成 ACP 会话要用的形态。
///
/// 解析失败（例如 companion 未安装）时只记日志并返回 `None`：注入 MCP 是增强，
/// 不该把原本能跑的 ACP 步骤变成失败。
fn himind_mcp_spec(options: &Options, workspace: Option<&Path>) -> Option<HimindMcpSpec> {
    match crate::runtime::deepseek_harness::himind_mcp_launch(options, workspace) {
        Ok(launch) => Some(HimindMcpSpec {
            name: deepseek_mcp_server_name(),
            command: launch.executable,
            args: launch.args,
            env: launch.env,
        }),
        Err(error) => {
            eprintln!("himind-agent: ACP session will run without HiMind MCP: {error}");
            None
        }
    }
}

/// DSH overlay 与 ACP 会话共用同一个 server name。
fn deepseek_mcp_server_name() -> String {
    crate::runtime::deepseek_harness::himind_mcp_server_name().to_string()
}

fn run_session(
    provider: &str,
    workspace: &Path,
    prompt: &str,
    timeout_seconds: u64,
    run_id: &str,
    requested_model: Option<&str>,
    requested_access: Option<&str>,
    mcp: Option<HimindMcpSpec>,
    is_canceled: &mut dyn FnMut() -> Result<bool, Box<dyn Error>>,
    observation: Option<workflow_events::Binding>,
    executor: Option<crate::workflow::WorkflowExecutorContext>,
    runtime_instance_id: Option<&str>,
    native_profile: Option<opencode_policy::NativeProfile>,
) -> Result<AcpExecution, Box<dyn Error>> {
    if prompt.trim().is_empty() {
        return Err("ACP prompt is empty".into());
    }
    let native_access = workflow_access::Access::for_workflow(provider, requested_access)?;
    let native_access = match native_profile {
        Some(profile) => Some(
            native_access
                .ok_or("ACP_OPENCODE_PROFILE_MISMATCH")?
                .pin_opencode_profile(profile)?,
        ),
        None => native_access,
    };
    crate::workflow::validate_runtime_instance(provider, runtime_instance_id)?;
    let launch = workflow_launch::Launch::for_workflow(
        provider,
        runtime_instance_id,
        workspace,
        native_access,
    )?;
    let configured_policy = launch.configured_policy()?;
    let policy = match requested_access {
        _ if matches!(native_access, Some(workflow_access::Access::Harness(_))) => {
            PermissionPolicy::Deny
        }
        Some("full_access") => PermissionPolicy::AllowOnce,
        // A verifier cannot inherit a profile's interactive/allow policy.
        Some("read_only") => PermissionPolicy::Deny,
        _ => configured_policy,
    };
    let timeout = Duration::from_secs(timeout_seconds.max(1));
    let started = Instant::now();
    let attribution = AcpAttribution {
        provider: provider.to_string(),
        run_id: run_id.to_string(),
    };
    let trace = AcpTrace::for_run(run_id);
    trace.event(
        "session_start",
        json!({
            "provider": provider,
            "workspace": workspace.to_string_lossy(),
            "executable": launch.executable(),
            "args": launch.profile_args(),
            "permission_policy": policy.as_str(),
            "requested_access": requested_access,
            "native_policy_profile": native_profile.map(|profile| profile.id()),
            "timeout_seconds": timeout_seconds,
            "requested_model": requested_model,
        }),
    );
    if observation
        .as_ref()
        .is_some_and(|binding| binding.provider != provider)
    {
        return Err("ACP_NATIVE_EVENTS_PROVIDER_MISMATCH".into());
    }
    let observed = observation.is_some();
    let mut events = observation
        .as_ref()
        .map(workflow_events::Recorder::begin)
        .transpose()?;
    let mut workflow_executor = executor.map(|context| WorkflowExecutorLaunch {
        context,
        binding: None,
    });
    let prepared_opencode_session = if let Some(workflow_access::Access::OpenCode(
        access,
        Some(opencode_policy::NativeProfile::Session242),
    )) = native_access
    {
        // Scheduled planning already holds its own durable intent and plan lock.
        let original_plan = access == managed::ExecutionAccess::ReadOnly
            && mcp.is_none()
            && run_id.ends_with(":PLAN")
            && observation
                .as_ref()
                .is_some_and(|binding| binding.identity.strip_suffix(":1") == Some(run_id));
        if runtime_instance_id.is_none() || (workflow_executor.is_none() && !original_plan) {
            return Err("OPENCODE_SESSION_WORKFLOW_BINDING_REQUIRED".into());
        }
        let events = events
            .as_mut()
            .ok_or("OPENCODE_SESSION_WORKFLOW_BINDING_REQUIRED")?;
        if let Some(executor) = workflow_executor.as_mut() {
            let binding = launch.workflow_binding(provider, workspace, runtime_instance_id)?;
            executor.context.observe(&binding, false)?;
            executor.binding = Some(binding);
        }
        let session =
            launch.prepare_opencode_session(workspace, access, started, timeout, is_canceled)?;
        events.bind_session(&session)?;
        opencode_session::require_active(is_canceled, started, timeout)?;
        Some(session)
    } else {
        None
    };
    let plan = AcpSessionPlan {
        runtime_instance_id: runtime_instance_id.map(str::to_owned),
        workspace: workspace.to_path_buf(),
        prompt: prompt.to_string(),
        policy,
        attribution,
        requested_model: requested_model
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        native_access,
        prepared_opencode_session,
        purpose: AcpSessionPurpose::Execute,
        workflow_executor,
        mcp,
    };
    let mut process = AcpProcess::spawn_prepared(launch, plan, trace.clone(), events)?;
    let transport_timeout = if native_profile == Some(opencode_policy::NativeProfile::Session242) {
        timeout.saturating_sub(started.elapsed())
    } else {
        timeout
    };
    let outcome = match process.drive(transport_timeout, is_canceled) {
        Ok(outcome) => outcome,
        Err(error) => {
            let shared = process.shared.clone();
            let message = session_failure(process, &error.to_string());
            return Err(workflow_failure(&shared, message, observed));
        }
    };
    let raw_update_frames = process.raw_update_frames();
    let shared = process.shared.clone();
    let stderr = process
        .finish()
        .map_err(|error| workflow_failure(&shared, error.to_string(), observed))?;
    let native_events = shared
        .event_summary()
        .map_err(|error| workflow_failure(&shared, error, observed))?;
    let mut state = shared.take_state();
    // Keep usage available to failure diagnostics until owned transport exit.
    state.update_count = state.update_count.max(raw_update_frames);
    let stderr = process::summarize_output(stderr.trim(), 8 * 1024);
    let session_id = outcome.session_id.clone();
    let stop_reason = outcome.stop_reason.clone();
    trace.event(
        "session_end",
        json!({
            "stop_reason": &stop_reason,
            "model": &outcome.model,
            "update_count": state.update_count,
            "tool_call_count": state.tool_call_count,
            "permission_request_count": state.permission_requests.len(),
            "denied_client_methods": &state.denied_client_methods,
            "stderr": &stderr,
        }),
    );
    Ok(AcpExecution {
        session_id,
        stop_reason,
        model: outcome.model,
        native_permission_mode: outcome.native_permission_mode,
        final_text: process::summarize_output(&state.final_text, ACP_OUTPUT_LIMIT),
        update_count: state.update_count,
        tool_call_count: state.tool_call_count,
        permission_requests: state.permission_requests,
        denied_client_methods: state.denied_client_methods,
        stderr,
        log_path: trace.path_string(),
        native_events,
        usage: state.usage,
        installation: shared
            .installation_observation()
            .ok_or("ACP launch observation unavailable")?,
    })
}

impl AcpProcess {
    fn spawn(
        profile: &AcpProfile,
        plan: AcpSessionPlan,
        trace: AcpTrace,
    ) -> Result<Self, Box<dyn Error>> {
        Self::spawn_observed(profile, plan, trace, None)
    }

    fn spawn_observed(
        profile: &AcpProfile,
        plan: AcpSessionPlan,
        trace: AcpTrace,
        events: Option<workflow_events::Recorder>,
    ) -> Result<Self, Box<dyn Error>> {
        let launch = workflow_launch::Launch::from_profile(
            profile.clone(),
            &plan.workspace,
            plan.purpose != AcpSessionPurpose::Execute,
        )?;
        Self::spawn_prepared(launch, plan, trace, events)
    }

    fn spawn_prepared(
        mut prepared: workflow_launch::Launch,
        mut plan: AcpSessionPlan,
        trace: AcpTrace,
        events: Option<workflow_events::Recorder>,
    ) -> Result<Self, Box<dyn Error>> {
        if let Some(executor) = plan.workflow_executor.as_mut() {
            let binding = prepared.workflow_binding(
                &plan.attribution.provider,
                &plan.workspace,
                plan.runtime_instance_id.as_deref(),
            )?;
            executor.context.observe(&binding, false)?;
            executor.binding = Some(binding);
        }
        prepared
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        prepared.validate_file()?;
        let (mut child, tree) = crate::runtime::owned_tree::OwnedTree::spawn(prepared.command())?;
        if let Err(error) = prepared.validate_file() {
            let _ = tree.terminate(&mut child);
            return Err(error.into());
        }
        let mut launch = prepared.observation(
            &plan.attribution.provider,
            &plan.attribution.run_id,
            child.id(),
        );
        if let Some(instance) = &plan.runtime_instance_id {
            launch["instance_id"] = json!(instance);
        }
        let stdin = child.stdin.take().ok_or("ACP agent stdin is unavailable")?;
        let stdout = child
            .stdout
            .take()
            .ok_or("ACP agent stdout is unavailable")?;
        let stderr = child.stderr.take().map(process::capture_output);

        let shared = Arc::new(AcpSessionShared {
            events: Mutex::new(events),
            launch: Mutex::new(Some(launch.clone())),
            ..Default::default()
        });
        let raw_update_frames = Arc::new(AtomicUsize::new(0));

        // 入站：stdout 逐行 → 留痕 + 原始 update 计数 → 交给 SDK 的 Stream。
        // 留痕放在这里而不是 SDK 回调里，因为 SDK 只把能反序列化的报文交给 typed
        // handler：未知方法、未知 sessionUpdate 变体都到不了回调，只有这里看得见。
        let (inbound_tx, incoming) = futures_mpsc::unbounded::<std::io::Result<String>>();
        {
            let reader_shared = shared.clone();
            let reader_trace = trace.clone();
            let reader_frames = raw_update_frames.clone();
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let line = match line {
                        Ok(line) => line,
                        Err(error) => {
                            let _ = inbound_tx.unbounded_send(Err(error));
                            break;
                        }
                    };
                    if line.trim().is_empty() {
                        continue;
                    }
                    if let Ok(value) = serde_json::from_str::<Value>(line.trim()) {
                        if let Err(message) =
                            reader_shared.observe_wire(false, &value, line.as_bytes())
                        {
                            reader_shared.fail(message.clone());
                            let _ = inbound_tx.unbounded_send(Err(std::io::Error::other(message)));
                            break;
                        }
                        if value.get("method").and_then(Value::as_str) == Some("session/update")
                            && value
                                .pointer("/params/sessionId")
                                .and_then(Value::as_str)
                                .is_some_and(|id| reader_shared.accepts_prompt_message(id))
                        {
                            reader_frames.fetch_add(1, Ordering::Relaxed);
                        }
                        reader_trace.record("in", &value);
                        if let Some(usage) = reader_shared.take_prompt_usage(&value) {
                            if let Ok(mut state) = reader_shared.state.lock() {
                                state.usage = Some(usage);
                            }
                        }
                    }
                    if inbound_tx.unbounded_send(Ok(line)).is_err() {
                        break;
                    }
                }
                reader_shared.stdout_closed.store(true, Ordering::SeqCst);
            });
        }

        // 出站：SDK 的 Sink 收报文，写线程写进 stdin。stdin 句柄留在共享槽位里，
        // 会话收尾时可以随时取走关闭，不必等 SDK 连接对象被回收。
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let (outgoing, mut outgoing_rx) = futures_mpsc::channel::<String>(64);
        // Sink 需要拿到 Sender 的所有权；struct 里留一个克隆句柄，收尾时丢掉它
        // 就等于关掉出站通道。
        let outgoing_sink = outgoing.clone();
        {
            let writer_stdin = stdin.clone();
            let writer_trace = trace.clone();
            let writer_shared = shared.clone();
            thread::spawn(move || {
                while let Some(line) = futures::executor::block_on(outgoing_rx.next()) {
                    let frame = serde_json::from_str::<Value>(&line).ok();
                    {
                        let Ok(mut guard) = writer_stdin.lock() else {
                            return;
                        };
                        let Some(stdin) = guard.as_mut() else {
                            return;
                        };
                        // Bind the ID before flushing, so a fast reply cannot race attribution.
                        if let Some(frame) = &frame {
                            if frame["method"] == "session/prompt"
                                && writer_shared.aborted.load(Ordering::SeqCst)
                            {
                                continue;
                            }
                            if let Err(message) =
                                writer_shared.observe_wire(true, frame, line.as_bytes())
                            {
                                writer_shared.fail(message);
                                return;
                            }
                            writer_shared.note_prompt_request(frame);
                        }
                        let written = stdin
                            .write_all(line.as_bytes())
                            .and_then(|()| stdin.write_all(b"\n"))
                            .and_then(|()| stdin.flush());
                        if written.is_err() {
                            return;
                        }
                    }
                    if let Some(value) = frame {
                        writer_trace.record("out", &value);
                    }
                }
            });
        }

        let permission_policy = plan.policy;
        let permission_attribution = plan.attribution.clone();
        let (outcome_tx, outcome) = mpsc::channel::<Result<AcpSessionOutcome, String>>();
        let connection = {
            let notification_shared = shared.clone();
            let permission_shared = shared.clone();
            let fallback_shared = shared.clone();
            let connection_shared = shared.clone();
            let main_shared = shared.clone();
            let main_trace = trace.clone();
            let outcome_from_main = outcome_tx.clone();
            thread::spawn(move || {
                let sink = outgoing_sink.sink_map_err(|error| {
                    std::io::Error::new(std::io::ErrorKind::BrokenPipe, error.to_string())
                });
                let result = futures::executor::block_on(
                    AcpClient
                        .builder()
                        .name("himind-agent")
                        .on_receive_notification(
                            async move |notification: SessionNotification, _cx| {
                                // 复用自研时期的更新归并：最终答复正文与工具调用计数
                                // 都按报文字段判定，避免跟着 SDK 的枚举变体改口径。
                                let update = serde_json::to_value(&notification.update)
                                    .unwrap_or(Value::Null);
                                notification_shared
                                    .record_update(notification.session_id.0.as_ref(), &update)
                            },
                            agent_client_protocol::on_receive_notification!(),
                        )
                        .on_receive_request(
                            async move |request: RequestPermissionRequest, responder, _cx| {
                                let session_id = request.session_id.0.as_ref();
                                if !permission_shared.accepts_prompt_message(session_id) {
                                    return responder.respond(RequestPermissionResponse::new(
                                        RequestPermissionOutcome::Cancelled,
                                    ));
                                }
                                let params =
                                    serde_json::to_value(&request).unwrap_or_else(|_| json!({}));
                                let mut is_aborted = || -> Result<bool, Box<dyn Error>> {
                                    Ok(!permission_shared.accepts_prompt_message(session_id))
                                };
                                let outcome = permission_outcome(
                                    &params,
                                    permission_policy,
                                    &permission_attribution,
                                    &mut is_aborted,
                                );
                                if !permission_shared.accepts_prompt_message(session_id) {
                                    return responder.respond(RequestPermissionResponse::new(
                                        RequestPermissionOutcome::Cancelled,
                                    ));
                                }
                                let outcome = match outcome {
                                    Ok(outcome) => outcome,
                                    Err(error) => {
                                        return responder.respond_with_error(
                                            AcpSdkError::internal_error()
                                                .data(json!(error.to_string())),
                                        );
                                    }
                                };
                                let Ok(mut state) = permission_shared.state.lock() else {
                                    return responder.respond_with_error(
                                        AcpSdkError::internal_error()
                                            .data(json!("ACP session state is unavailable")),
                                    );
                                };
                                state.permission_requests.push(json!({
                                    "tool_call": params
                                        .get("toolCall")
                                        .cloned()
                                        .unwrap_or(Value::Null),
                                    "options": params
                                        .get("options")
                                        .cloned()
                                        .unwrap_or_else(|| json!([])),
                                    "outcome": outcome.clone(),
                                }));
                                responder.respond(RequestPermissionResponse::new(
                                    permission_response_outcome(&outcome),
                                ))
                            },
                            agent_client_protocol::on_receive_request!(),
                        )
                        .on_receive_request(
                            // SDK 对未注册请求默认返回 Handled::No：带 sessionId 的报文
                            // 会被压进 pending 永久等待，连内置的 -32601 都等不到。
                            // 这里显式兜底，仍然回「不支持该方法」，与自研报文一致。
                            async move |request: UntypedMessage, responder, _cx| {
                                if let Ok(mut state) = fallback_shared.state.lock() {
                                    state.denied_client_methods.push(request.method.clone());
                                }
                                responder.respond_with_error(
                                    AcpSdkError::method_not_found().data(json!(request.method)),
                                )
                            },
                            agent_client_protocol::on_receive_request!(),
                        )
                        .connect_with(Lines::new(sink, incoming), {
                            move |cx: ConnectionTo<Agent>| {
                                let shared = main_shared;
                                let trace = main_trace;
                                let plan = plan;
                                async move {
                                    let Ok(mut connection_slot) = shared.connection.lock() else {
                                        let message =
                                            "ACP connection state is unavailable".to_string();
                                        shared.fail(message.clone());
                                        let _ = outcome_from_main.send(Err(message.clone()));
                                        return Err(
                                            AcpSdkError::internal_error().data(json!(message))
                                        );
                                    };
                                    *connection_slot = Some(cx.clone());
                                    // Timeout/cancel must be able to borrow this
                                    // handle while a native RPC is still pending.
                                    drop(connection_slot);
                                    let result = drive_session(&cx, &shared, &trace, &plan).await;
                                    if let Err(message) = &result {
                                        shared.fail(message.clone());
                                    }
                                    // 会话结果必须在 main_fn 里就交出去：connect_with
                                    // 要等 stdout EOF 才返回，等到那时再报结果就晚了。
                                    let _ = outcome_from_main.send(result.clone());
                                    match result {
                                        Ok(_) => Ok(()),
                                        Err(_) => Err(AcpSdkError::internal_error()),
                                    }
                                }
                            }
                        }),
                );
                if let Err(error) = result {
                    let message = connection_shared.failure_text().unwrap_or_else(|| {
                        if connection_shared.stdout_closed.load(Ordering::Relaxed) {
                            "ACP agent closed stdout before responding".to_string()
                        } else {
                            process::summarize_output(&error.to_string(), 2_000)
                        }
                    });
                    let _ = outcome_tx.send(Err(message));
                }
            })
        };
        Ok(Self {
            child: Some(child),
            tree: Some(tree),
            stdin,
            outgoing: Some(outgoing),
            shared,
            outcome,
            connection: Some(connection),
            stderr,
            raw_update_frames,
            trace,
            launch,
        })
    }

    /// 等会话出结果。SDK 没有请求级超时，取消与超时都在这里兜：超时按剩余时间
    /// 收敛成 100ms 轮询，既能及时响应取消，又不会空转。
    fn drive(
        &mut self,
        timeout: Duration,
        is_canceled: &mut dyn FnMut() -> Result<bool, Box<dyn Error>>,
    ) -> Result<AcpSessionOutcome, Box<dyn Error>> {
        let started = Instant::now();
        loop {
            if let Some(message) = self.shared.failure_text() {
                return Err(message.into());
            }
            match is_canceled() {
                Ok(false) => {}
                Ok(true) => {
                    let message = format!("ACP {} was canceled", self.shared.phase());
                    return Err(self.abort("canceled", message));
                }
                Err(error) => return Err(self.abort("authority_unavailable", error.to_string())),
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                let message = format!("ACP {} timed out", self.shared.phase());
                return Err(self.abort("timeout", message));
            }
            let before_prompt = self
                .shared
                .before_prompt
                .lock()
                .map_err(|_| "OPENCODE_SESSION_PROMPT_GATE_UNAVAILABLE")?
                .take();
            if let Some(permit) = before_prompt {
                // The gate may have appeared during the poll above.
                if let Err(error) = opencode_session::require_active(is_canceled, started, timeout)
                {
                    return Err(self.abort("before_prompt", error.to_string()));
                }
                let _ = permit.send(());
            }
            match self
                .outcome
                .recv_timeout(remaining.min(ACP_MESSAGE_POLL_INTERVAL))
            {
                Ok(Ok(outcome)) => return Ok(outcome),
                Ok(Err(message)) => {
                    self.trace.event(
                        "session_abort",
                        json!({"reason": "protocol", "method": self.shared.phase(), "error": &message}),
                    );
                    return Err(message.into());
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    let message = self
                        .shared
                        .failure_text()
                        .unwrap_or_else(|| "ACP agent closed stdout before responding".to_string());
                    self.trace.event(
                        "session_abort",
                        json!({"reason": "stdout_closed", "method": self.shared.phase(), "error": &message}),
                    );
                    return Err(message.into());
                }
            }
        }
    }

    /// 取消/超时的收尾：先让协议层知道（session/cancel），再留一点宽限期，
    /// 最后才终止进程树。文案先落进共享槽位，避免被随后的传输层报错顶掉。
    fn abort(&mut self, reason: &str, message: String) -> Box<dyn Error> {
        self.shared.fail(message.clone());
        self.shared.aborted.store(true, Ordering::SeqCst);
        let session_id = self
            .shared
            .session_id
            .lock()
            .ok()
            .and_then(|session_id| session_id.clone());
        let connection = self
            .shared
            .connection
            .lock()
            .ok()
            .and_then(|connection| connection.clone());
        if let (Some(session_id), Some(connection)) = (session_id, connection) {
            let _ = connection.send_notification(CancelNotification::new(session_id));
        }
        self.trace.event(
            "session_abort",
            json!({"reason": reason, "method": self.shared.phase()}),
        );
        thread::sleep(ACP_CANCEL_GRACE_PERIOD);
        self.terminate();
        message.into()
    }

    fn raw_update_frames(&self) -> usize {
        self.raw_update_frames.load(Ordering::Relaxed)
    }

    fn finish(mut self) -> Result<String, Box<dyn Error>> {
        self.shared.aborted.store(true, Ordering::SeqCst);
        if let Ok(mut before_prompt) = self.shared.before_prompt.lock() {
            before_prompt.take();
        }
        // 先松开 SDK 的出站通道与 stdin：连接线程要等 stdout EOF 才返回，
        // 先关掉 stdin 让对端退出，再终止进程，join 才不会挂住。
        self.outgoing.take();
        if let Ok(mut stdin) = self.stdin.lock() {
            let _ = stdin.take();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        if let Some(child) = self.child.as_mut() {
            while Instant::now() < deadline {
                if child.try_wait()?.is_some() {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
        self.terminate();
        if let Some(connection) = self.connection.take() {
            let _ = connection.join();
        }
        Ok(process::join_output(self.stderr.take()))
    }

    fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            process::terminate_process_tree(&mut child);
        }
        // Release inherited writers before joining SDK/output readers, even
        // when the root has already exited and cannot be found by PID.
        self.tree.take();
    }
}

impl Drop for AcpProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn session_failure(process: AcpProcess, message: &str) -> String {
    let stderr = process.finish().unwrap_or_else(|error| error.to_string());
    let stderr =
        crate::approval::manager::redact_message(&process::summarize_output(stderr.trim(), 2_000));
    if stderr.is_empty() {
        message.to_string()
    } else {
        format!("{message}; ACP stderr: {stderr}")
    }
}

fn workflow_failure(shared: &AcpSessionShared, message: String, observed: bool) -> Box<dyn Error> {
    if !observed {
        return message.into();
    }
    Box::new(AcpWorkflowFailure {
        message,
        prompt_dispatched: shared.prompt_sent.load(Ordering::Acquire),
        session_id: shared.session_id.lock().ok().and_then(|slot| slot.clone()),
        native_events: shared
            .event_summary()
            .unwrap_or_else(|_| Some(json!({"unavailable":true,"native_stop_proven":false}))),
        usage: shared
            .state
            .lock()
            .ok()
            .and_then(|state| state.usage.clone()),
        installation: shared.installation_observation(),
    })
}

/// 权限结果 → SDK 的类型化回包。落库沿用自研时期的形状：
/// `{"outcome":"selected","optionId":..}` 选一项，其余一律按取消处理。
fn permission_response_outcome(outcome: &Value) -> RequestPermissionOutcome {
    let selected = outcome
        .get("outcome")
        .and_then(Value::as_str)
        .filter(|kind| *kind == "selected")
        .and_then(|_| outcome.get("optionId"))
        .and_then(Value::as_str);
    match selected {
        Some(option_id) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            option_id.to_string(),
        )),
        None => RequestPermissionOutcome::Cancelled,
    }
}

/// 会话主体的三步：initialize → session/new → session/prompt。
///
/// 每一步先把「当前在等哪个方法的回包」写进共享槽位，取消与超时才能给出对的文案；
/// 回包里的协议错误统一收敛成一句话，交给等待线程按既有语义往上报。
async fn drive_session(
    cx: &ConnectionTo<Agent>,
    shared: &Arc<AcpSessionShared>,
    trace: &AcpTrace,
    plan: &AcpSessionPlan,
) -> Result<AcpSessionOutcome, String> {
    shared.set_phase("initialize");
    let initialize = cx
        .send_request(
            InitializeRequest::new(ProtocolVersion::V1)
                .client_info(Implementation::new("HiMind Agent", crate::VERSION)),
        )
        .block_task()
        .await
        .map_err(|error| process::summarize_output(&error.to_string(), 2_000))?;
    let negotiated = initialize.protocol_version.as_u16();
    *shared
        .initialization
        .lock()
        .map_err(|_| "ACP initialize observation is unavailable")? = Some(json!({
        "protocol_version": negotiated,
        "agent_name": initialize.agent_info.as_ref().map(|info| &info.name),
        "agent_version": initialize.agent_info.as_ref().map(|info| &info.version),
        "source": "acp_initialize",
        "observed_at": chrono::Utc::now().to_rfc3339(),
    }));
    if negotiated != ACP_PROTOCOL_VERSION as u16 {
        return Err(format!(
            "ACP agent negotiated unsupported protocol version {negotiated}"
        ));
    }
    trace.event("initialize", json!({"protocol_version": negotiated}));
    // An installation check must never create an agent session, request
    // authentication, select a model, attach MCP or send a user prompt.
    if plan.purpose == AcpSessionPurpose::Installation {
        shared.set_phase("installation_complete");
        return Ok(AcpSessionOutcome {
            session_id: String::new(),
            stop_reason: "installation_probe".into(),
            model: String::new(),
            native_permission_mode: None,
            model_choices: Vec::new(),
        });
    }
    let workflow_binding = if let Some(executor) = &plan.workflow_executor {
        use crate::store::local_runs::session_executor::VersionSource;
        let mut binding = executor
            .binding
            .clone()
            .ok_or("WORKFLOW_EXECUTOR_UNBOUND")?;
        // agentInfo is optional in ACP. Preserve an absent report as unknown;
        // the ledger still freezes that handshake observation explicitly.
        if let Some(info) = initialize.agent_info.as_ref() {
            binding.version.reported_name = (!info.name.is_empty()).then(|| info.name.clone());
            binding.version.reported_version =
                (!info.version.is_empty()).then(|| info.version.clone());
            binding.version.source = (binding.version.reported_name.is_some()
                || binding.version.reported_version.is_some())
            .then_some(VersionSource::AcpInitialize);
        }
        Some(executor.context.observe(&binding, true)?)
    } else {
        None
    };
    if let Some(access) = plan.native_access {
        access.validate_agent(initialize.agent_info.as_ref())?;
        if matches!(access, workflow_access::Access::Harness(_))
            && !managed::Backend::Harness.handshake_matches(
                &serde_json::to_value(&initialize).map_err(|error| error.to_string())?,
            )
        {
            return Err("DEEPSEEK_HARNESS_ACP_UNSUPPORTED".into());
        }
    }

    shared.set_phase("session/new");
    let mut new_session = NewSessionRequest::new(plan.workspace.clone());
    if let Some(mcp) = plan.mcp.as_ref() {
        new_session = new_session.mcp_servers(vec![McpServer::Stdio(mcp_server_stdio(mcp))]);
    }
    if let Some(access) = plan.native_access {
        new_session = access.prepare_session(new_session);
    }
    let (session_id, mut config_options) = if let Some(session_id) = &plan.prepared_opencode_session
    {
        shared.set_phase("session/resume");
        let workspace = opencode_session::wire_workspace(&new_session.cwd)
            .map_err(|error| error.to_string())?;
        let resumed = cx
            .send_request(
                ResumeSessionRequest::new(session_id.clone(), workspace)
                    .mcp_servers(new_session.mcp_servers),
            )
            .block_task()
            .await
            .map_err(|error| {
                format!(
                    "OPENCODE_SESSION_RESUME_UNCONFIRMED: {}",
                    process::summarize_output(&error.to_string(), 2_000)
                )
            })?;
        (session_id.clone(), resumed.config_options)
    } else {
        let session = cx
            .send_request(new_session)
            .block_task()
            .await
            .map_err(|error| process::summarize_output(&error.to_string(), 2_000))?;
        (session.session_id.0.to_string(), session.config_options)
    };
    if session_id.trim().is_empty() {
        return Err("ACP agent returned an empty session ID".into());
    }
    if plan.prepared_opencode_session.is_none() {
        shared.bind_event_session(&session_id)?;
    }
    let mut session_slot = shared
        .session_id
        .lock()
        .map_err(|_| "ACP session state is unavailable".to_string())?;
    *session_slot = Some(session_id.clone());
    drop(session_slot);

    // 步骤声明了模型：先看客户端在 session/new 里报了什么，再决定能不能切。
    // 必须在 session/prompt 之前完成——prompt 一旦发出，模型已经开始了。
    let model_config = select_model_config_option(config_options.as_deref());
    trace.event(
        "session_config",
        json!({
            "has_model_option": model_config.is_some(),
            "available_models": model_config
                .as_ref()
                .map(|option| option.choices.clone())
                .unwrap_or_default(),
            "current_model": model_config.as_ref().map(|option| option.current.clone()),
            "requested_model": plan.requested_model.clone(),
        }),
    );
    let mut effective_model = model_config
        .as_ref()
        .map(|option| option.current.clone())
        .unwrap_or_default();
    let mut model_choices = model_config
        .as_ref()
        .map(|config| config.choices.clone())
        .unwrap_or_default();
    if plan.purpose == AcpSessionPurpose::Catalog {
        if matches!(
            plan.native_access,
            Some(workflow_access::Access::Harness(_))
        ) {
            shared.set_phase("catalog/session/close");
            cx.send_request(agent_client_protocol::schema::v1::CloseSessionRequest::new(
                session_id.clone(),
            ))
            .block_task()
            .await
            .map_err(|_| "DEEPSEEK_HARNESS_CATALOG_CLOSE_UNCONFIRMED")?;
        }
        return Ok(AcpSessionOutcome {
            session_id,
            stop_reason: "catalog".into(),
            model: effective_model,
            native_permission_mode: None,
            model_choices,
        });
    }
    // 克隆一份：`plan` 是引用，而 `send_request(...).await` 要求参数不借自函数栈。
    if let Some(requested) = plan.requested_model.clone() {
        let requested = requested.as_str();
        let option = model_config.as_ref().ok_or_else(|| {
            format!(
                "ACP client {0} does not expose a model config option; cannot honor model {requested}",
                plan.attribution.provider
            )
        })?;
        if option.current != requested && !option.choices.iter().any(|choice| choice == requested) {
            let available = if option.choices.is_empty() {
                "<none>".to_string()
            } else {
                option.choices.join(", ")
            };
            return Err(format!(
                "ACP client {0} has no model {requested}; available models: {available}",
                plan.attribution.provider
            ));
        }
        if option.current != requested {
            shared.set_phase("session/set_config_option");
            let applied = cx
                .send_request(SetSessionConfigOptionRequest::new(
                    session_id.clone(),
                    option.config_id.clone(),
                    SessionConfigOptionValue::value_id(requested.to_string()),
                ))
                .block_task()
                .await
                .map_err(|error| {
                    format!(
                        "ACP_MODEL_SELECTION_UNCONFIRMED: {}",
                        process::summarize_output(&error.to_string(), 2_000)
                    )
                })?;
            // A successful RPC does not prove that this instance selected the
            // requested model. Never send the prompt on a missing or changed
            // acknowledgement, and never retry the setter to force a match.
            let confirmed = confirm_model_config(&applied.config_options, option, requested)?;
            effective_model = confirmed.current;
            model_choices = confirmed.choices;
            config_options = Some(applied.config_options);
            trace.event(
                "session_config_applied",
                json!({ "model": effective_model }),
            );
        }
    }

    // Select after model configuration, which can itself change the native mode.
    // Always require the setter receipt, even if session/new reported the target.
    let native_permission_mode =
        if let Some(workflow_access::Access::Claude(access)) = plan.native_access {
            let selected = claude::select(config_options.as_deref(), access)?;
            shared.set_phase("session/set_config_option");
            let applied = cx
                .send_request(SetSessionConfigOptionRequest::new(
                    session_id.clone(),
                    selected.config_id.clone(),
                    SessionConfigOptionValue::value_id(selected.target.clone()),
                ))
                .block_task()
                .await
                .map_err(|error| {
                    format!(
                        "ACP_CLAUDE_NATIVE_MODE_UNCONFIRMED: {}",
                        process::summarize_output(&error.to_string(), 2_000)
                    )
                })?;
            let confirmed = claude::confirm(&applied.config_options, access, &selected)?;
            config_options = Some(applied.config_options);
            trace.event("native_permission_mode_applied", json!({"mode": confirmed}));
            Some(confirmed)
        } else if let Some(workflow_access::Access::OpenCode(access, _)) = plan.native_access {
            // The configured model may reset the native agent mode. Reuse the
            // managed-session contract after model selection and before prompt.
            let config = json!({"configOptions": config_options});
            if !managed::opencode_build_mode(&config)? {
                shared.set_phase("session/set_config_option");
                let applied = cx
                    .send_request(SetSessionConfigOptionRequest::new(
                        session_id.clone(),
                        "mode",
                        SessionConfigOptionValue::value_id("build"),
                    ))
                    .block_task()
                    .await
                    .map_err(|error| {
                        format!(
                            "OPENCODE_NATIVE_MODE_UNCONFIRMED: {}",
                            process::summarize_output(&error.to_string(), 2_000)
                        )
                    })?;
                if !managed::opencode_build_mode(&json!({"configOptions": &applied.config_options}))
                    .unwrap_or(false)
                {
                    return Err("OPENCODE_NATIVE_MODE_UNCONFIRMED".into());
                }
                if let Some(requested) = plan.requested_model.as_deref() {
                    if !select_model_config_option(Some(&applied.config_options)).is_some_and(
                        |model| model.current == requested && model.current == effective_model,
                    ) {
                        return Err("OPENCODE_NATIVE_MODEL_UNCONFIRMED".into());
                    }
                }
                config_options = Some(applied.config_options);
            }
            trace.event("native_agent_mode_applied", json!({"mode":"build"}));
            // This records the independently pinned native permission rules.
            trace.event(
                if plan.prepared_opencode_session.is_some() {
                    "native_session_permissions_read_back"
                } else {
                    "native_permission_overlay_applied"
                },
                json!({"mode": access.as_str()}),
            );
            Some(access.as_str().to_owned())
        } else if let Some(workflow_access::Access::Harness(access)) = plan.native_access {
            // The managed Command pins the official launch-local sandbox,
            // approval and permission preset before initialize. This records
            // that overlay, not an ACP permission-mode setter acknowledgement.
            trace.event(
                "native_permission_overlay_applied",
                json!({"mode":access.as_str()}),
            );
            Some(access.as_str().to_owned())
        } else {
            None
        };
    // Native permission setters may change or omit model configuration. The
    // current-review observation uses their last receipt, never a stale model.
    let review_model = select_model_config_option(config_options.as_deref());
    let (review_prompt, review_invocation) =
        match (&plan.workflow_executor, workflow_binding.as_ref()) {
            (Some(executor), Some(binding)) => executor.context.review_prompt(
                &plan.prompt,
                binding,
                crate::workflow::ReviewInvocation::Acp {
                    session_id: &session_id,
                    model: review_model
                        .as_ref()
                        .map(|model| model.current.as_str())
                        .unwrap_or(""),
                    permission_policy: plan.policy.as_str(),
                    native_permission_mode: native_permission_mode.as_deref(),
                },
            )?,
            _ => (plan.prompt.clone(), None),
        };
    *shared
        .review_invocation
        .lock()
        .map_err(|_| "ACP review invocation observation unavailable")? = review_invocation;
    if plan.prepared_opencode_session.is_some() {
        shared.set_phase("before_session_prompt");
        let (permit, wait) = futures::channel::oneshot::channel();
        let mut before_prompt = shared
            .before_prompt
            .lock()
            .map_err(|_| "OPENCODE_SESSION_PROMPT_GATE_UNAVAILABLE")?;
        if shared.aborted.load(Ordering::SeqCst) {
            return Err("OPENCODE_SESSION_PROMPT_NOT_AUTHORIZED".into());
        }
        *before_prompt = Some(permit);
        drop(before_prompt);
        wait.await
            .map_err(|_| "OPENCODE_SESSION_PROMPT_NOT_AUTHORIZED")?;
        if shared.aborted.load(Ordering::SeqCst) {
            return Err("OPENCODE_SESSION_PROMPT_NOT_AUTHORIZED".into());
        }
    }
    shared.set_phase("session/prompt");
    let prompt = cx
        .send_request(PromptRequest::new(
            session_id.clone(),
            vec![ContentBlock::Text(TextContent::new(review_prompt))],
        ))
        .block_task()
        .await;
    shared.set_phase("finished");
    let prompt = prompt.map_err(|error| process::summarize_output(&error.to_string(), 2_000))?;
    let stop_reason = serde_json::to_value(prompt.stop_reason)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "end_turn".to_string());
    if stop_reason == "cancelled" {
        return Err("ACP prompt was canceled".to_string());
    }
    Ok(AcpSessionOutcome {
        session_id,
        stop_reason,
        model: effective_model,
        native_permission_mode,
        model_choices,
    })
}

fn acp_usage(value: &Value) -> Option<crate::agent_core_contracts::LocalRunUsage> {
    let input = value.get("inputTokens")?.as_u64()?;
    let output = value.get("outputTokens")?.as_u64()?;
    // ACP inputTokens excludes cached reads for some agents. Preserve the reported
    // total without counting cache fields twice when they are already included.
    let total = value
        .get("totalTokens")
        .and_then(Value::as_u64)
        .unwrap_or(input.saturating_add(output));
    if total < output || total < input {
        return None;
    }
    Some(crate::agent_core_contracts::LocalRunUsage {
        input_tokens: total - output,
        output_tokens: output,
        estimated_cost: 0.0,
        currency: String::new(),
        billing_owner: "user".into(),
    })
}

fn configured_profiles() -> Result<BTreeMap<String, AcpProfile>, Box<dyn Error>> {
    let mut profiles = BTreeMap::new();
    for profile in crate::store::acp_profiles::list()? {
        if !profile.enabled {
            continue;
        }
        profiles.insert(
            profile.provider_id,
            AcpProfile {
                executable: profile.executable,
                args: profile.args,
                env: profile.env,
                version: profile.version,
                permission_policy: profile.permission_policy,
                source: "agent".to_string(),
            },
        );
    }
    if let Ok(raw) = env::var(ACP_PROFILE_ENVIRONMENT) {
        if !raw.trim().is_empty() {
            let value: Value = serde_json::from_str(&raw)?;
            let object = value
                .as_object()
                .ok_or("ACP runtime profiles must be a JSON object")?;
            for (name, value) in object {
                let profile: AcpProfile = serde_json::from_value(value.clone())?;
                let provider = if name.starts_with("acp.") {
                    name.clone()
                } else {
                    format!("acp.{}", name.trim())
                };
                if provider == "acp." {
                    return Err("ACP runtime profile name is empty".into());
                }
                profiles.insert(provider, profile);
            }
        }
    }
    if let Ok(executable) = env::var(ACP_EXECUTABLE_ENVIRONMENT) {
        if !executable.trim().is_empty() {
            let args = env::var(ACP_ARGS_ENVIRONMENT)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|value| serde_json::from_str::<Vec<String>>(&value))
                .transpose()?
                .unwrap_or_default();
            profiles.insert(
                "acp.stdio".to_string(),
                AcpProfile {
                    executable,
                    args,
                    env: BTreeMap::new(),
                    version: String::new(),
                    permission_policy: env::var(ACP_PERMISSION_ENVIRONMENT).unwrap_or_default(),
                    source: "environment".to_string(),
                },
            );
        }
    }
    Ok(profiles)
}

pub(crate) fn conversation_opencode_directory() -> Value {
    let records = crate::store::acp_profiles::list().unwrap_or_default();
    let mut instances = configured_profiles()
        .ok()
        .into_iter()
        .flat_map(|profiles| profiles.into_iter())
        .filter(|(_, profile)| {
            managed::opencode_profile_candidate(Path::new(&profile.executable), &profile.args)
        })
        .map(|(instance, profile)| {
            let label = records
                .iter()
                .find(|record| record.provider_id == instance)
                .map(|record| record.display_name.as_str())
                .unwrap_or(&instance);
            opencode_directory_entry(&instance, label, Some(profile))
        })
        .collect::<Vec<_>>();
    instances.extend(records.iter().filter(|record| !record.enabled
        && managed::opencode_profile_candidate(Path::new(&record.executable), &record.args))
        .filter(|record| !instances.iter().any(|entry| entry["instance_id"] == record.provider_id))
        .map(|record| json!({
            "instance_id":record.provider_id, "label":record.display_name, "state":"disabled",
        })).collect::<Vec<_>>());
    if !instances
        .iter()
        .any(|entry| entry["instance_id"] == managed::OPENCODE_PROVIDER)
    {
        instances.insert(
            0,
            opencode_directory_entry(managed::OPENCODE_PROVIDER, "OpenCode", None),
        );
    }
    let mut entry = instances
        .iter()
        .find(|entry| entry["instance_id"] == managed::OPENCODE_PROVIDER)
        .cloned()
        .unwrap_or_default();
    entry["provider_id"] = json!(managed::OPENCODE_PROVIDER);
    entry["instances"] = json!(instances);
    entry
}

fn opencode_directory_entry(instance: &str, label: &str, profile: Option<AcpProfile>) -> Value {
    let profile = profile
        .map(Ok)
        .unwrap_or_else(|| opencode_native_profile(instance));
    let mut entry = json!({"instance_id":instance, "label":label});
    match profile {
        Ok(profile) => {
            entry["source"] = json!(if profile.source == "local" {
                "local"
            } else {
                "custom"
            });
            entry["configured_version"] = json!(&profile.version);
            entry["configured_executable"] = json!(&profile.executable);
            match managed::Installation::resolve_opencode(instance.into(), profile) {
                Ok(runtime) => {
                    let fallback = runtime.uses_desktop_fallback();
                    let path = runtime.resolved_opencode_executable();
                    entry["state"] = json!("installed");
                    entry["resolved_executable"] = json!(path);
                    if fallback {
                        entry["source"] = json!("desktop_update");
                        entry["version"] = json!(path
                            .and_then(Path::parent)
                            .and_then(Path::file_name)
                            .and_then(|name| name.to_str())
                            .and_then(opencode_cli_release)
                            .map(|release| release.to_string()));
                    }
                }
                Err(error) => {
                    entry["state"] = json!("repair");
                    entry["reason"] = json!(error);
                }
            }
        }
        Err(error) => {
            entry["state"] = json!(if error == "OPENCODE_RUNTIME_UNAVAILABLE" {
                "missing"
            } else {
                "repair"
            });
            entry["reason"] = json!(error);
        }
    }
    entry
}

fn opencode_native_profile(instance: &str) -> Result<AcpProfile, String> {
    if let Some(profile) = configured_profiles()
        .map_err(|_| "OPENCODE_PROFILE_INVALID")?
        .remove(instance)
    {
        return Ok(profile);
    }
    if instance != managed::OPENCODE_PROVIDER
        || crate::store::acp_profiles::list()
            .map_err(|_| "OPENCODE_PROFILE_INVALID")?
            .iter()
            .any(|record| record.provider_id == instance)
    {
        return Err("OPENCODE_PROFILE_UNAVAILABLE".into());
    }
    let program = if cfg!(windows) {
        "opencode.exe"
    } else {
        "opencode"
    };
    let executable = crate::runtime::process::resolve_local_executable(program)
        .or_else(|| {
            install_location_candidates("opencode")
                .into_iter()
                .map(|candidate| candidate.path)
                .find(|path| {
                    path.is_absolute()
                        && path.is_file()
                        && (!cfg!(windows)
                            || path
                                .extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
                })
        })
        .ok_or("OPENCODE_RUNTIME_UNAVAILABLE")?;
    Ok(AcpProfile {
        executable: executable
            .to_str()
            .ok_or("OPENCODE_PROFILE_INVALID")?
            .into(),
        args: vec!["acp".into()],
        env: BTreeMap::new(),
        version: String::new(),
        permission_policy: "deny".into(),
        source: "local".into(),
    })
}

fn antigravity_native_profile(instance: &str) -> Result<AcpProfile, String> {
    if crate::store::acp_profiles::list()
        .map_err(|_| "ANTIGRAVITY_PROFILE_INVALID")?
        .iter()
        .any(|record| record.provider_id == instance && !record.enabled)
    {
        return Err("ANTIGRAVITY_DISABLED".into());
    }
    if let Some(profile) = configured_profiles()
        .map_err(|_| "ANTIGRAVITY_PROFILE_INVALID")?
        .remove(instance)
    {
        if !managed::antigravity_profile_candidate(Path::new(&profile.executable), &profile.args) {
            return Err("ANTIGRAVITY_PROFILE_INVALID".into());
        }
        return Ok(profile);
    }

    let records = crate::store::acp_profiles::list().map_err(|_| "ANTIGRAVITY_PROFILE_INVALID")?;
    if records.iter().any(|record| record.provider_id == instance) {
        return Err("ANTIGRAVITY_DISABLED".into());
    }
    if instance != managed::ANTIGRAVITY_PROVIDER {
        return Err("ANTIGRAVITY_PROFILE_UNAVAILABLE".into());
    }

    let mut candidates = Vec::new();
    for name in if cfg!(windows) {
        vec!["agy.exe", "agy"]
    } else {
        vec!["agy"]
    } {
        if let Some(path) = crate::runtime::process::resolve_local_executable(name) {
            candidates.push(path);
        }
    }
    if cfg!(windows) {
        if let Some(root) = std::env::var_os("USERPROFILE") {
            candidates.push(PathBuf::from(root).join(".gemini/bin/agy.exe"));
        }
        if let Some(root) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(PathBuf::from(root).join("agy/bin/agy.exe"));
        }
    }
    let executable = candidates
        .into_iter()
        .find(|path| path.is_absolute() && path.is_file())
        .ok_or("ANTIGRAVITY_RUNTIME_UNAVAILABLE")?;
    Ok(AcpProfile {
        executable: executable
            .to_str()
            .ok_or("ANTIGRAVITY_PROFILE_INVALID")?
            .into(),
        args: vec!["acp".into()],
        env: BTreeMap::new(),
        version: String::new(),
        permission_policy: "deny".into(),
        source: "local".into(),
    })
}

fn profile_for(provider: &str) -> Result<AcpProfile, Box<dyn Error>> {
    if provider == managed::ANTIGRAVITY_PROVIDER {
        return antigravity_native_profile(provider).map_err(Into::into);
    }
    if let Some(profile) = configured_profiles()?.remove(provider) {
        return Ok(profile);
    }
    Err(format!("ACP runtime profile is not configured: {provider}").into())
}

fn profile_permission_policy(profile: &AcpProfile) -> Result<PermissionPolicy, Box<dyn Error>> {
    PermissionPolicy::parse(&profile.permission_policy)
}

fn resolve_executable(executable: &str) -> Result<PathBuf, Box<dyn Error>> {
    let executable = executable.trim();
    if executable.is_empty() {
        return Err("ACP runtime executable is empty".into());
    }
    // 前缀 CLI（npx / node / opencode）和 MCP 下游命令踩的是同一个坑，
    // 查找规则统一放在 process 里，避免两处 PATHEXT 行为慢慢走偏。
    crate::runtime::process::resolve_executable(executable)
        .ok_or_else(|| format!("ACP runtime executable is unavailable: {executable}").into())
}

fn build_prompt(claim: &AgentRunClaim) -> Result<String, Box<dyn Error>> {
    let mut prompt = claim.run.instruction.trim().to_string();
    if prompt.is_empty() {
        return Err("Agent Run instruction is empty".into());
    }
    if !claim.run.input.is_null()
        && claim
            .run
            .input
            .as_object()
            .is_none_or(|value| !value.is_empty())
    {
        prompt.push_str("\n\nStructured input (JSON):\n");
        prompt.push_str(&serde_json::to_string(&claim.run.input)?);
    }
    Ok(prompt)
}

/// 把 MCP 描述转成 SDK 的 stdio 传输形态。
fn mcp_server_stdio(spec: &HimindMcpSpec) -> McpServerStdio {
    McpServerStdio::new(spec.name.clone(), spec.command.clone())
        .args(spec.args.clone())
        .env(
            spec.env
                .iter()
                .map(|(name, value)| EnvVariable::new(name.clone(), value.clone()))
                .collect(),
        )
}

/// 客户端在 `session/new` 里报出来的模型选择器。
struct AcpModelConfig {
    config_id: agent_client_protocol::schema::v1::SessionConfigId,
    current: String,
    choices: Vec<String>,
}

/// 从 `config_options` 里挑出「模型选择器」。
///
/// 判定顺序：
/// 1. `category == model` —— 协议为此定义了语义分类，优先信它；
/// 2. `_meta` 里带 `model` / `isModel` 标记 —— 部分客户端还没标 category；
/// 3. `id == "model"` —— 最后的兜底，只在没有 category 标注时生效。
///
/// 只要是 `select` 类型才认：boolean 选项不可能是模型列表。
fn select_model_config_option(
    options: Option<&[agent_client_protocol::schema::v1::SessionConfigOption]>,
) -> Option<AcpModelConfig> {
    let options = options?;
    // 先只留 select 类型：boolean 选项不可能是模型列表，而 id 撞名（"model"）
    // 在真实客户端里出现过，先按 id 匹配会误命中开关。
    let selectkinds = options
        .iter()
        .filter_map(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some((option, select)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let (chosen, select) = selectkinds
        .iter()
        .find(|(option, _)| {
            matches!(
                option.category,
                Some(SessionConfigOptionCategory::Model)
                    | Some(SessionConfigOptionCategory::ModelConfig)
            )
        })
        .or_else(|| {
            selectkinds.iter().find(|(option, _)| {
                option
                    .meta
                    .as_ref()
                    .and_then(|meta| serde_json::to_value(meta).ok())
                    .is_some_and(|meta| {
                        meta.get("model").is_some() || meta.get("isModel").is_some()
                    })
            })
        })
        .or_else(|| {
            selectkinds
                .iter()
                .find(|(option, _)| option.id.0.as_ref().eq_ignore_ascii_case("model"))
        })?;
    Some(read_model_config(chosen, select))
}

fn read_model_config(
    option: &agent_client_protocol::schema::v1::SessionConfigOption,
    select: &agent_client_protocol::schema::v1::SessionConfigSelect,
) -> AcpModelConfig {
    let mut choices = Vec::new();
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(items) => {
            choices.extend(items.iter().map(|item| item.value.0.to_string()));
        }
        SessionConfigSelectOptions::Grouped(groups) => {
            for group in groups {
                choices.extend(group.options.iter().map(|item| item.value.0.to_string()));
            }
        }
        _ => {}
    }
    AcpModelConfig {
        config_id: option.id.clone(),
        current: select.current_value.0.to_string(),
        choices,
    }
}

fn confirm_model_config(
    options: &[agent_client_protocol::schema::v1::SessionConfigOption],
    previous: &AcpModelConfig,
    requested: &str,
) -> Result<AcpModelConfig, String> {
    const UNCONFIRMED: &str = "ACP_MODEL_SELECTION_UNCONFIRMED";
    let mut matching = options
        .iter()
        .filter(|option| option.id == previous.config_id);
    let option = matching.next().ok_or(UNCONFIRMED)?;
    let SessionConfigKind::Select(select) = &option.kind else {
        return Err(UNCONFIRMED.into());
    };
    if matching.next().is_some() || select.current_value.0.as_ref() != requested {
        return Err(UNCONFIRMED.into());
    }
    Ok(read_model_config(option, select))
}

fn permission_outcome(
    params: &Value,
    policy: PermissionPolicy,
    attribution: &AcpAttribution,
    is_canceled: &mut dyn FnMut() -> Result<bool, Box<dyn Error>>,
) -> Result<Value, Box<dyn Error>> {
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if policy == PermissionPolicy::Prompt {
        let tool = params.get("toolCall").cloned().unwrap_or_else(|| json!({}));
        let tool_id = tool
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let title = tool
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("ACP tool call");
        let kind = tool
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("unknown");
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let approved = crate::approval::manager::ApprovalManager::global()
            .request_capability_approval_with_cancel(
                "acp.permission",
                "R3",
                process::summarize_output(&format!("{}: {title}", attribution.provider), 300),
                process::summarize_output(
                    &format!(
                        "provider={} run_id={} session_id={} tool_call_id={} kind={kind}",
                        attribution.provider, attribution.run_id, session_id, tool_id,
                    ),
                    1_000,
                ),
                || is_canceled().map_err(|error| error.to_string()),
            )?;
        let Some(approved) = approved else {
            return Err("ACP permission request was canceled".into());
        };
        return Ok(select_permission_option(
            &options,
            if approved {
                "allow_once"
            } else {
                "reject_once"
            },
        ));
    }
    let preferred_kind = match policy {
        PermissionPolicy::AllowOnce => "allow_once",
        PermissionPolicy::Deny => "reject_once",
        PermissionPolicy::Prompt => unreachable!(),
    };
    Ok(select_permission_option(&options, preferred_kind))
}

fn select_permission_option(options: &[Value], preferred_kind: &str) -> Value {
    if let Some(option_id) = options
        .iter()
        .find(|option| option.get("kind").and_then(Value::as_str) == Some(preferred_kind))
        .and_then(|option| option.get("optionId"))
        .and_then(Value::as_str)
    {
        return json!({"outcome": "selected", "optionId": option_id});
    }
    if preferred_kind.starts_with("reject") {
        if let Some(option_id) = options
            .iter()
            .find(|option| {
                option
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| kind.starts_with("reject"))
            })
            .and_then(|option| option.get("optionId"))
            .and_then(Value::as_str)
        {
            return json!({"outcome": "selected", "optionId": option_id});
        }
    }
    json!({"outcome": "cancelled"})
}

fn apply_session_update(update: &Value, state: &mut AcpSessionState) {
    state.update_count = state.update_count.saturating_add(1);
    match update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "agent_message_chunk" => {
            // ACP messageId changes mark a new message, even for non-text content.
            // Legacy peers without IDs retain their existing streaming semantics.
            let message_id = update.get("messageId").and_then(Value::as_str);
            if message_id != state.final_message_id.as_deref() {
                state.final_text.clear();
                state.final_message_id = message_id.map(str::to_owned);
            }
            if let Some(text) = update
                .get("content")
                .filter(|content| content.get("type").and_then(Value::as_str) == Some("text"))
                .and_then(|content| content.get("text"))
                .and_then(Value::as_str)
            {
                state.final_text.push_str(text);
            }
        }
        "tool_call" | "tool_call_update" => {
            state.tool_call_count = state.tool_call_count.saturating_add(1);
        }
        _ => {}
    }
}

fn execution_metadata(execution: &AcpExecution, attribution: &AcpAttribution) -> Value {
    json!({
        "provider": attribution.provider,
        "run_id": attribution.run_id,
        "model": execution.model,
        "native_permission_mode": execution.native_permission_mode,
        "stop_reason": execution.stop_reason,
        "update_count": execution.update_count,
        "tool_call_count": execution.tool_call_count,
        "permission_requests": execution.permission_requests,
        "denied_client_methods": execution.denied_client_methods,
        "stderr": execution.stderr,
        "log_path": execution.log_path,
        "native_events": execution.native_events,
        "installation": execution.installation,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires a configured ACP executor; handshake only, no model prompt"]
    fn real_acp_catalog_probe() {
        let provider =
            std::env::var("HIMIND_ACP_SMOKE_PROVIDER").expect("explicit provider required");
        let workspace =
            std::env::var("HIMIND_ACP_SMOKE_ROOT").expect("explicit workspace required");
        let started = std::time::Instant::now();
        let result = super::session_catalog(&provider, Some(&workspace));
        eprintln!(
            "catalog provider={provider} elapsed_ms={} models={:?}",
            started.elapsed().as_millis(),
            result.as_ref().map(|catalog| catalog.models.len())
        );
        assert!(result.is_ok(), "{result:?}");
    }
    #[test]
    fn acp_usage_preserves_actual_total_and_does_not_invent_cost() {
        let usage = super::acp_usage(&serde_json::json!({"inputTokens":57058,"outputTokens":207,"totalTokens":83058,"cachedReadTokens":25728})).unwrap();
        assert_eq!(usage.input_tokens + usage.output_tokens, 83058);
        assert!(usage.currency.is_empty());
        assert!(super::acp_usage(
            &serde_json::json!({"inputTokens":100,"outputTokens":20,"totalTokens":50})
        )
        .is_none());
        assert!(super::acp_usage(&serde_json::json!({"used":100})).is_none());
    }

    #[test]
    fn prompt_activity_and_usage_require_current_wire_identities() {
        use super::AcpSessionShared;
        use std::sync::atomic::Ordering;

        let shared = AcpSessionShared::default();
        let update = json!({"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"accepted"}});
        let request =
            |session| json!({"id":7,"method":"session/prompt","params":{"sessionId":session}});
        let reply = |id| json!({"id":id,"result":{"usage":{"inputTokens":2,"outputTokens":1}}});
        *shared.session_id.lock().unwrap() = Some("current".into());
        shared.set_phase("session/set_config_option");
        shared.record_update("current", &update).unwrap();
        assert!(!shared.accepts_prompt_message("current"));
        assert!(shared.take_prompt_usage(&reply(7)).is_none());

        shared.set_phase("session/prompt");
        shared.note_prompt_request(&request("foreign"));
        assert!(!shared.accepts_prompt_message("current"));
        shared.note_prompt_request(&request("current"));
        assert!(shared.accepts_prompt_message("current"));
        assert!(!shared.accepts_prompt_message("foreign"));
        shared.record_update("foreign", &update).unwrap();
        shared.record_update("current", &update).unwrap();
        assert!(shared.take_prompt_usage(&reply(6)).is_none());
        assert_eq!(
            shared.take_prompt_usage(&reply(7)).unwrap().output_tokens,
            1
        );
        assert!(shared.take_prompt_usage(&reply(7)).is_none());

        shared.set_phase("finished");
        shared.record_update("current", &update).unwrap();
        assert!(!shared.accepts_prompt_message("current"));
        shared.set_phase("session/prompt");
        shared.aborted.store(true, Ordering::SeqCst);
        shared.record_update("current", &update).unwrap();
        assert!(!shared.accepts_prompt_message("current"));
        let state = shared.take_state();
        assert_eq!(state.update_count, 1);
        assert_eq!(state.final_text, "accepted");
    }

    /// Opt-in: real configured ACP client, native tools, MCP injection, actual usage,
    /// and a separate host-run assertion. Requires an explicit isolated directory.
    #[test]
    #[ignore = "requires installed/authenticated ACP executor and incurs model usage"]
    fn real_acp_executor_smoke() {
        let provider =
            std::env::var("HIMIND_ACP_SMOKE_PROVIDER").expect("explicit provider required");
        let model = std::env::var("HIMIND_ACP_SMOKE_MODEL").expect("explicit model required");
        let workspace =
            std::env::var("HIMIND_ACP_SMOKE_ROOT").expect("explicit isolated directory required");
        assert!(
            std::path::Path::new(&workspace)
                .join(".himind-acp-smoke")
                .is_file(),
            "isolated smoke marker required"
        );
        let catalog = super::session_catalog(&provider, Some(&workspace)).unwrap();
        assert!(catalog.models.contains(&model) || catalog.current_model == model);
        let result = super::execute_workflow(&provider, &workspace,
            "Work only in the current isolated directory. Create sum.mjs exporting sum(a,b) that adds two numbers. Create test.mjs using node:assert/strict to test sum(2,3) === 5 and sum(-3,3) === 0. Run node test.mjs in your shell. Do not use subagents. Return a short summary with the command and result.",
            180, &format!("acp-smoke-{}-{}", provider.replace('.', "-"), super::unix_millis()), Some(&model), "full_access", Some(&crate::Options::from_env()), &|| Ok(false)).unwrap();
        assert_eq!(result.model, model);
        assert!(!result.session_id.is_empty());
        assert!(result.tool_call_count > 0);
        assert!(
            result.denied_client_methods.is_empty(),
            "{:?}",
            result.denied_client_methods
        );
        assert!(result.usage.is_some(), "real usage required");
        assert!(std::process::Command::new("node")
            .arg("test.mjs")
            .current_dir(&workspace)
            .status()
            .unwrap()
            .success());
        std::fs::write(std::path::Path::new(&workspace).join("host-result.json"), serde_json::to_vec_pretty(&serde_json::json!({
            "provider":provider,"model":model,"session_id":result.session_id,"tools":result.tool_call_count,
            "permissions":result.permission_requests.len(),"usage":result.usage,"host_check":"passed","log_path":result.log_path
        })).unwrap()).unwrap();
    }
    use super::{
        mcp_server_stdio, permission_outcome, select_model_config_option, AcpAttribution, AcpTrace,
        HimindMcpSpec, PermissionPolicy, ACP_TRACE_ENVIRONMENT,
    };
    use agent_client_protocol::schema::v1::{McpServer, NewSessionRequest};
    use agent_client_protocol::schema::v1::{
        SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelect,
        SessionConfigSelectOption, SessionConfigSelectOptions, SessionConfigValueId,
    };
    use serde_json::json;
    use std::env;
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;

    fn model_option(
        current: &str,
        choices: &[&str],
        category: Option<SessionConfigOptionCategory>,
    ) -> SessionConfigOption {
        let mut option = SessionConfigOption::select(
            "model",
            "Model",
            SessionConfigValueId::new(current),
            SessionConfigSelectOptions::Ungrouped(
                choices
                    .iter()
                    .map(|value| {
                        let value = value.to_string();
                        SessionConfigSelectOption::new(
                            SessionConfigValueId::new(value.clone()),
                            value,
                        )
                    })
                    .collect(),
            ),
        );
        option.category = category;
        option
    }

    /// MCP 注入必须与 DSH overlay 同源：同一个 server name、同一个可执行文件、
    /// 同一组参数，并带会话归属环境变量。
    #[test]
    fn mcp_spec_is_serialized_into_session_new() {
        let spec = HimindMcpSpec {
            name: "himind-agent".to_string(),
            command: PathBuf::from("C:/agent/himind-agent-mcp.exe"),
            args: vec![
                "--mcp".to_string(),
                "--mode".to_string(),
                "independent".to_string(),
            ],
            env: vec![
                ("HIMIND_AI_CLIENT_ID".to_string(), "himind-ai".to_string()),
                (
                    "HIMIND_AI_WORKSPACE".to_string(),
                    "F:/WebProjects/demo".to_string(),
                ),
            ],
        };
        let request = NewSessionRequest::new(PathBuf::from("F:/WebProjects/demo"))
            .mcp_servers(vec![McpServer::Stdio(mcp_server_stdio(&spec))]);
        let payload = serde_json::to_value(&request).unwrap();
        let servers = payload["mcpServers"]
            .as_array()
            .expect("mcpServers 必须出现");
        assert_eq!(servers.len(), 1, "{payload}");
        assert_eq!(servers[0]["name"], "himind-agent");
        assert!(
            servers[0]["command"]
                .as_str()
                .unwrap_or_default()
                .ends_with("himind-agent-mcp.exe"),
            "{payload}"
        );
        assert_eq!(servers[0]["args"][0], "--mcp");
        let env = servers[0]["env"].as_array().expect("env 必须出现");
        assert!(env.iter().any(|item| item["name"] == "HIMIND_AI_WORKSPACE"));
    }

    #[test]
    fn picks_the_model_config_option_by_category() {
        let options = Some(vec![
            SessionConfigOption::boolean("always_approve", "Always approve", false),
            model_option(
                "claude-sonnet-4-5",
                &["claude-sonnet-4-5", "claude-opus-4-1"],
                Some(SessionConfigOptionCategory::Model),
            ),
        ]);
        let picked =
            select_model_config_option(options.as_deref()).expect("model option must be found");
        assert_eq!(picked.current, "claude-sonnet-4-5");
        assert_eq!(picked.choices, vec!["claude-sonnet-4-5", "claude-opus-4-1"]);
    }

    /// 客户端没标 category 时，按 id == "model" 兜底；boolean 选项不能被误认。
    #[test]
    fn falls_back_to_id_when_category_is_missing() {
        let options = Some(vec![
            SessionConfigOption::boolean("model", "Not a model", true),
            model_option("gpt-5", &["gpt-5", "gpt-5-mini"], None),
        ]);
        let picked =
            select_model_config_option(options.as_deref()).expect("model option must be found");
        assert_eq!(picked.current, "gpt-5");

        // 只有一个 id 叫 model 的 boolean 时，不能当成模型选择器。
        let boolean_only = Some(vec![SessionConfigOption::boolean("model", "Toggle", true)]);
        assert!(select_model_config_option(boolean_only.as_deref()).is_none());
    }

    #[test]
    fn handshake_without_model_option_yields_none() {
        assert!(select_model_config_option(None).is_none());
        assert!(select_model_config_option(Some(&[])).is_none());
        // 空 choices 仍然返回配置项：调用方据此报出「没有可用模型」。
        let empty = Some(vec![model_option(
            "x",
            &[],
            Some(SessionConfigOptionCategory::Model),
        )]);
        let picked = select_model_config_option(empty.as_deref()).expect("option exists");
        assert!(picked.choices.is_empty());
    }

    #[test]
    fn explicit_model_requires_matching_setter_receipt_before_prompt() {
        use super::{
            drive_session, AcpSessionPlan, AcpSessionPurpose, AcpSessionShared, AcpTraceMode,
        };
        use agent_client_protocol::{Client, Lines};
        use futures::{channel::mpsc, future::Either, SinkExt, StreamExt};
        use std::{io, sync::Arc, time::Duration};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let wanted = "opencode/beam-free";
        let original = "opencode/big-pickle";
        let options = |current| model_option(current, &[original, wanted], None);
        let mut unrelated = options(wanted);
        unrelated.id = "unrelated".into();
        let cases = [
            ("already selected", wanted, json!({}), false, true),
            (
                "confirmed",
                original,
                json!({"configOptions": [options(wanted)]}),
                true,
                true,
            ),
            ("missing", original, json!({}), true, false),
            (
                "wrong id",
                original,
                json!({"configOptions": [unrelated]}),
                true,
                false,
            ),
            (
                "wrong kind",
                original,
                json!({"configOptions": [SessionConfigOption::boolean("model", "Toggle", true)]}),
                true,
                false,
            ),
            (
                "unchanged",
                original,
                json!({"configOptions": [options(original)]}),
                true,
                false,
            ),
            (
                "duplicate id",
                original,
                json!({"configOptions": [options(wanted), options(original)]}),
                true,
                false,
            ),
        ];
        for (case, initial, reply, setter_expected, prompt_expected) in cases {
            let (sent, mut requests) = mpsc::channel::<String>(8);
            let (answers, incoming) = mpsc::unbounded::<io::Result<String>>();
            let transport = Lines::new(
                sent.sink_map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error)),
                incoming,
            );
            let shared = Arc::new(AcpSessionShared::default());
            let trace = AcpTrace {
                mode: AcpTraceMode::Off,
                path: PathBuf::new(),
            };
            let plan = AcpSessionPlan {
                runtime_instance_id: None,
                workspace: env::temp_dir(),
                prompt: "synthetic ACP test".into(),
                policy: PermissionPolicy::Deny,
                attribution: AcpAttribution {
                    provider: "acp.test".into(),
                    run_id: "model-config-receipt".into(),
                },
                mcp: None,
                requested_model: Some(wanted.into()),
                native_access: None,
                prepared_opencode_session: None,
                purpose: AcpSessionPurpose::Execute,
                workflow_executor: None,
            };
            let mut methods = Vec::new();
            let result = runtime.block_on(async {
                let client = Client.builder().connect_with(transport, async |cx| {
                    Ok(drive_session(&cx, &shared, &trace, &plan).await)
                });
                let peer = async {
                    while let Some(line) = requests.next().await {
                        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let method = request["method"].as_str().unwrap();
                        methods.push(method.to_owned());
                        let payload = match method {
                            "initialize" => json!({"protocolVersion": 1}),
                            "session/new" => json!({
                                "sessionId": "session-1",
                                "configOptions": [options(initial)],
                            }),
                            "session/set_config_option" => {
                                assert_eq!(request["params"]["sessionId"], "session-1");
                                assert_eq!(request["params"]["configId"], "model");
                                assert_eq!(request["params"]["value"], wanted);
                                reply.clone()
                            }
                            "session/prompt" => {
                                assert_eq!(request["params"]["sessionId"], "session-1");
                                json!({"stopReason": "end_turn"})
                            }
                            _ => panic!("{case}: unexpected request {method}"),
                        };
                        let frame =
                            json!({"jsonrpc": "2.0", "id": request["id"], "result": payload});
                        answers.unbounded_send(Ok(frame.to_string())).unwrap();
                    }
                };
                futures::pin_mut!(client, peer);
                match tokio::time::timeout(
                    Duration::from_secs(5),
                    futures::future::select(client, peer),
                )
                .await
                .unwrap_or_else(|_| panic!("{case}: ACP dialogue timed out"))
                {
                    Either::Left((result, _)) => result.unwrap(),
                    Either::Right(((), _)) => panic!("{case}: ACP transport ended prematurely"),
                }
            });
            let mut expected = vec!["initialize", "session/new"];
            if setter_expected {
                expected.push("session/set_config_option");
            }
            if prompt_expected {
                expected.push("session/prompt");
                assert_eq!(
                    result.unwrap_or_else(|e| panic!("{case}: {e}")).model,
                    wanted
                );
            } else {
                let Err(error) = result else {
                    panic!("{case}: unconfirmed setter was accepted");
                };
                assert!(
                    error.starts_with("ACP_MODEL_SELECTION_UNCONFIRMED"),
                    "{case}: {error}"
                );
            }
            assert_eq!(methods, expected, "{case}");
        }
    }

    #[test]
    fn permission_policy_denies_by_default() {
        let mut canceled = || Ok(false);
        let outcome = permission_outcome(
            &json!({
                "options": [
                    {"optionId":"allow","name":"Allow","kind":"allow_once"},
                    {"optionId":"deny","name":"Deny","kind":"reject_once"}
                ]
            }),
            PermissionPolicy::Deny,
            &AcpAttribution {
                provider: "acp.test".to_string(),
                run_id: "run-1".to_string(),
            },
            &mut canceled,
        )
        .unwrap();
        assert_eq!(outcome, json!({"outcome":"selected","optionId":"deny"}));
    }

    #[test]
    fn permission_policy_allows_once_only_when_explicit() {
        let mut canceled = || Ok(false);
        let outcome = permission_outcome(
            &json!({
                "options": [
                    {"optionId":"allow","name":"Allow","kind":"allow_once"},
                    {"optionId":"deny","name":"Deny","kind":"reject_once"}
                ]
            }),
            PermissionPolicy::AllowOnce,
            &AcpAttribution {
                provider: "acp.test".to_string(),
                run_id: "run-1".to_string(),
            },
            &mut canceled,
        )
        .unwrap();
        assert_eq!(outcome, json!({"outcome":"selected","optionId":"allow"}));
    }

    #[test]
    fn permission_policy_cancels_without_a_matching_option() {
        let mut canceled = || Ok(false);
        let outcome = permission_outcome(
            &json!({"options":[]}),
            PermissionPolicy::AllowOnce,
            &AcpAttribution {
                provider: "acp.test".to_string(),
                run_id: "run-1".to_string(),
            },
            &mut canceled,
        )
        .unwrap();
        assert_eq!(outcome, json!({"outcome":"cancelled"}));
    }

    /// 桌面面板按固定 key 读取前置 CLI；改了这份契约，UI 只会静默显示「不可用」。
    #[test]
    fn probe_executables_reports_preset_prerequisites() {
        let report = super::probe_executables();
        for name in super::ACP_PROBE_EXECUTABLES {
            let entry = report
                .get(name)
                .unwrap_or_else(|| panic!("missing executable report: {name}"));
            assert!(
                entry
                    .get("available")
                    .and_then(serde_json::Value::as_bool)
                    .is_some(),
                "{name} must report an availability flag"
            );
            assert!(entry.get("path").is_some(), "{name} must report a path");
            // source 决定面板要不要把绝对路径写进配置：只有「只在已知安装位置找到」
            // 才写，PATH 命中的必须继续留命令名。没探到命令时没有安装位置可言。
            let source = entry["source"].as_str().unwrap_or_default();
            assert!(
                matches!(source, "path" | "install_location"),
                "{name} must report a known source, got {source:?}"
            );
            if !entry["available"].as_bool().unwrap_or(false) {
                assert_eq!(
                    source, "path",
                    "{name} is unavailable, so it cannot come from an install location"
                );
            }
        }
    }

    /// 目录名带版本号才算安装目录；顺手把版本号带出来，面板不用显示写死的假版本。
    #[test]
    fn version_directory_is_parsed_for_release_names_only() {
        assert_eq!(super::parse_version("2.0.20"), Some(vec![2, 0, 20]));
        assert_eq!(super::parse_version("10.0.1"), Some(vec![10, 0, 1]));
        assert_eq!(super::parse_version("2.0.20-beta"), None);
        assert_eq!(super::parse_version("cli"), None);
        assert_eq!(super::parse_version(""), None);
    }

    #[test]
    fn opencode_desktop_bundle_requires_the_cli_but_not_a_valid_version_marker() {
        let root = env::temp_dir().join(format!("himind-opencode-desktop-{}", std::process::id()));
        let resources = root.join("Programs/ai.opencode.desktop/resources");
        let marker = resources.join("opencode-cli.version");
        fs::create_dir_all(&resources).unwrap();
        fs::write(&marker, "2.3.2\n").unwrap();
        assert!(super::opencode_desktop_bundle(&root).is_none());

        let cli = resources.join("opencode-cli.exe");
        fs::write(&cli, b"stub").unwrap();
        let bundle = super::opencode_desktop_bundle(&root).unwrap();
        assert_eq!(bundle.path, cli);
        assert_eq!(bundle.version, "2.3.2");
        assert!(bundle.from_install_location);

        for invalid in [
            "unsupported version".into(),
            format!("2.3.2{}", " ".repeat(64)),
        ] {
            fs::write(&marker, invalid).unwrap();
            assert!(super::opencode_desktop_bundle(&root)
                .unwrap()
                .version
                .is_empty());
        }
        fs::remove_file(marker).unwrap();
        assert!(super::opencode_desktop_bundle(&root)
            .unwrap()
            .version
            .is_empty());
        fs::remove_file(cli).unwrap();
        fs::remove_dir(resources).unwrap();
        fs::remove_dir(root.join("Programs/ai.opencode.desktop")).unwrap();
        fs::remove_dir(root.join("Programs")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    /// OpenCode 桌面版自带 CLI 只在安装目录里；探测必须能挑出版本最高的那个。
    #[test]
    fn versioned_cli_candidates_prefer_the_newest_release() {
        let root = env::temp_dir().join(format!("himind-acp-probe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for version in ["2.0.9", "2.0.20", "2.0.12", "not-a-version"] {
            let directory = root.join(version);
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join("opencode-cli.exe"), b"stub").unwrap();
        }
        let candidates = super::versioned_cli_candidates(root.clone());
        let _ = fs::remove_dir_all(&root);
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.version.as_str())
                .collect::<Vec<_>>(),
            vec!["2.0.20", "2.0.12", "2.0.9"]
        );
        assert!(candidates
            .iter()
            .all(|candidate| candidate.from_install_location));
    }

    #[test]
    fn opencode_desktop_cache_recognizes_platform_suffix_and_release_channel() {
        use super::opencode_cli_release as release;
        let suffix = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            _ => return,
        };
        let foreign = if suffix == "x64" { "arm64" } else { "x64" };
        assert_eq!(
            release(&format!("2.4.4-{suffix}")).unwrap().to_string(),
            "2.4.4"
        );
        assert_eq!(
            release(&format!("2.5.0-beta.2-{suffix}"))
                .unwrap()
                .pre
                .as_str(),
            "beta.2"
        );
        assert!(release(&format!("2.4.4-{foreign}")).is_none());
        assert!(release(&format!("2.4.4-{}-{suffix}", std::env::consts::OS)).is_some());
        assert!(release("2.4.4.tmp").is_none());
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn opencode_directory_shares_same_source_fallback_and_preserves_fixed_instances() {
        use crate::runtime::acp::managed::{Backend, Installation, OPENCODE_PROVIDER};
        use crate::store::acp_profiles::{self, AcpRuntimeProfileRecord};

        let _lock = crate::store::paths::test_env_lock();
        let home = trace_test_home("desktop-directory");
        let saved_home = env::var_os("HIMIND_AGENT_HOME");
        let saved_roaming = env::var_os("APPDATA");
        let saved_profiles = env::var_os(super::ACP_PROFILE_ENVIRONMENT);
        let roaming = home.join("Roaming");
        let cli = roaming.join("ai.opencode.desktop/cli");
        let outdated = cli.join("2.2.7-x64/opencode-cli.exe");
        let newer = cli.join("2.4.4-x64/opencode-cli.exe");
        fs::create_dir_all(newer.parent().unwrap()).unwrap();
        fs::write(&newer, "discovery fixture").unwrap();
        env::set_var("HIMIND_AGENT_HOME", home.join("agent"));
        env::set_var("APPDATA", &roaming);
        env::remove_var(super::ACP_PROFILE_ENVIRONMENT);
        let mut record = AcpRuntimeProfileRecord {
            provider_id: OPENCODE_PROVIDER.into(),
            display_name: "OpenCode".into(),
            executable: outdated.to_string_lossy().into_owned(),
            args: vec!["acp".into()],
            env: Default::default(),
            version: "2.2.7".into(),
            permission_policy: "deny".into(),
            follow_desktop_updates: None,
            enabled: true,
        };
        let mut other = record.clone();
        other.provider_id = "acp.fixed-opencode".into();
        acp_profiles::upsert(other).unwrap();
        acp_profiles::upsert(record.clone()).unwrap();
        let runtime = Installation::discover(Backend::OpenCode).unwrap();
        assert!(runtime.uses_desktop_fallback());
        let expected = newer.canonicalize().unwrap();
        assert_eq!(
            runtime.resolved_opencode_executable(),
            Some(expected.as_path())
        );
        let report = super::conversation_opencode_directory();
        assert_eq!(report["state"], "installed");
        assert_eq!(report["version"], "2.4.4");
        assert_eq!(report["source"], "desktop_update");
        assert_eq!(report["configured_version"], "2.2.7");
        assert_eq!(report["resolved_executable"], json!(expected));
        let legacy = super::probe_installations()
            .into_iter()
            .find(|report| report.provider == OPENCODE_PROVIDER)
            .unwrap();
        assert_eq!(
            legacy.capabilities["installation"]["resolved_executable"],
            json!(expected)
        );
        assert_eq!(
            legacy.capabilities["installation"]["followed_desktop_installation"],
            true
        );
        let fixed = report["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["instance_id"] == "acp.fixed-opencode")
            .unwrap();
        assert_eq!(fixed["state"], "repair");
        record.follow_desktop_updates = Some(false);
        acp_profiles::upsert(record.clone()).unwrap();
        assert_eq!(super::conversation_opencode_directory()["state"], "repair");
        record.enabled = false;
        acp_profiles::upsert(record).unwrap();
        assert_eq!(
            super::conversation_opencode_directory()["state"],
            "disabled"
        );
        restore_env(super::ACP_PROFILE_ENVIRONMENT, saved_profiles);
        restore_env("APPDATA", saved_roaming);
        restore_env("HIMIND_AGENT_HOME", saved_home);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn unavailable_acp_profiles_report_why() {
        let profiles = std::collections::BTreeMap::from([(
            "acp.missing".to_string(),
            super::AcpProfile {
                executable: "himind-agent-definitely-missing-executable".to_string(),
                args: Vec::new(),
                env: Default::default(),
                version: "1.0.0".to_string(),
                permission_policy: "deny".to_string(),
                source: "test".to_string(),
            },
        )]);
        let report = super::installation_report("acp.missing", &profiles["acp.missing"]);
        assert_eq!(report.status, "unavailable");
        assert_eq!(report.capabilities["executable_available"], json!(false));
        assert_eq!(report.capabilities["permission_policy_valid"], json!(true));
        let installation = &report.capabilities["installation"];
        assert_eq!(installation["provider_id"], "acp.missing");
        assert_eq!(installation["configured_version"], "1.0.0");
        assert!(installation["detected_version"].is_null());
        assert_eq!(
            installation["checks"]["executable"]["status"],
            "unavailable"
        );
        assert_eq!(installation["checks"]["protocol"]["status"], "not_probed");
        assert!(
            report.capabilities["executable_error"]
                .as_str()
                .is_some_and(|error| error.contains("unavailable")),
            "{}",
            report.capabilities
        );
    }

    /// 出站排障依赖 trace 文件本身，这里把「写在哪、写多少」钉住：
    /// 默认 summary 必须留下方法名与请求 id，但不能把 prompt 正文写进去。
    #[test]
    fn acp_trace_summary_keeps_methods_without_payload() {
        let home = trace_test_home("summary");
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = env::var_os("HIMIND_AGENT_HOME");
        let previous_mode = env::var_os(ACP_TRACE_ENVIRONMENT);
        env::set_var("HIMIND_AGENT_HOME", &home);
        env::remove_var(ACP_TRACE_ENVIRONMENT);

        let trace = AcpTrace::for_run("run/with:unsafe*chars");
        assert_eq!(trace.path.file_name().unwrap(), "runwithunsafechars.jsonl");
        trace.record(
            "out",
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session/prompt",
                "params": {"prompt": [{"type": "text", "text": "TOP-SECRET-PROMPT"}]}
            }),
        );
        trace.record(
            "in",
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"update": {"sessionUpdate": "agent_message_chunk"}}
            }),
        );
        assert_eq!(trace.path_string().is_some(), true);

        let body = fs::read_to_string(&trace.path).unwrap();
        assert!(body.contains("\"method\":\"session/prompt\""), "{body}");
        assert!(body.contains("\"id\":1"), "{body}");
        assert!(
            body.contains("\"update\":\"agent_message_chunk\""),
            "{body}"
        );
        assert!(!body.contains("TOP-SECRET-PROMPT"), "{body}");
        assert!(!body.contains("\"payload\""), "{body}");

        restore_env("HIMIND_AGENT_HOME", previous_home);
        restore_env(ACP_TRACE_ENVIRONMENT, previous_mode);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn acp_trace_full_mode_includes_redacted_payload() {
        let home = trace_test_home("full");
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = env::var_os("HIMIND_AGENT_HOME");
        let previous_mode = env::var_os(ACP_TRACE_ENVIRONMENT);
        env::set_var("HIMIND_AGENT_HOME", &home);
        env::set_var(ACP_TRACE_ENVIRONMENT, "full");

        let trace = AcpTrace::for_run("run-1");
        trace.record(
            "out",
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": {"cwd": "C:\\work", "headers": ["token=SUPER-SECRET"]}
            }),
        );

        let body = fs::read_to_string(&trace.path).unwrap();
        assert!(body.contains("\"payload\""), "{body}");
        assert!(body.contains("session/new"), "{body}");
        assert!(!body.contains("SUPER-SECRET"), "{body}");
        assert!(body.contains("[REDACTED]"), "{body}");

        restore_env("HIMIND_AGENT_HOME", previous_home);
        restore_env(ACP_TRACE_ENVIRONMENT, previous_mode);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn acp_trace_off_writes_no_file() {
        let home = trace_test_home("off");
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = env::var_os("HIMIND_AGENT_HOME");
        let previous_mode = env::var_os(ACP_TRACE_ENVIRONMENT);
        env::set_var("HIMIND_AGENT_HOME", &home);
        env::set_var(ACP_TRACE_ENVIRONMENT, "off");

        let trace = AcpTrace::for_run("run-1");
        trace.record("out", &json!({"id": 1, "method": "initialize"}));
        trace.event("session_start", json!({"provider": "acp.test"}));
        assert_eq!(trace.path_string(), None);
        assert!(!trace.path.exists());

        restore_env("HIMIND_AGENT_HOME", previous_home);
        restore_env(ACP_TRACE_ENVIRONMENT, previous_mode);
        let _ = fs::remove_dir_all(&home);
    }

    fn trace_test_home(label: &str) -> std::path::PathBuf {
        let home = env::temp_dir().join(format!("himind-acp-trace-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        home
    }

    fn restore_env(key: &str, value: Option<OsString>) {
        match value {
            Some(value) => env::set_var(key, value),
            None => env::remove_var(key),
        }
    }
}
