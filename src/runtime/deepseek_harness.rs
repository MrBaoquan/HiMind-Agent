//! Retired embedded DSH compatibility: history projection and shared contract types only.
//! The separately installed official Harness is implemented in runtime::acp::deepseek_harness.
#![allow(unused_variables)]
use crate::{
    api::types::{RuntimeInstallationReport, Task},
    runtime::builtin::BuiltinAIRuntimeEvent,
    runtime::{AgentRunEnvelope, PROVIDER_BUILTIN},
    Options,
};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
pub(crate) const RETIRED: &str = "BUILTIN_DSH_RETIRED";
const HIMIND_MCP_SERVER_NAME: &str = "himind-agent";
const HIMIND_MCP_CLIENT_ID: &str = "himind-ai";
const HIMIND_MCP_DEFAULT_ACTIVATED_CAPABILITIES: &str =
    "media.image.generate,workspace.registry.resolve,workspace.registry.context.get";
const DSH_HOME_ROOT_ENV: &str = "HIMIND_DSH_HOME_ROOT";
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct RuntimeCapabilityDegradation {
    pub capability: String,
    pub reason: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct DeepSeekHarnessRuntimeStatus {
    pub provider: String,
    pub status: String,
    pub version: String,
    pub cli_compatible: bool,
    pub executable_path: String,
    pub install_command: String,
    pub message: String,
    pub candidate: bool,
    pub compatible_with_agent: bool,
    pub min_agent_version: String,
    pub max_agent_version: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct DeepSeekHarnessRuntimeUpdateStatus {
    pub update_available: bool,
    pub current_version: String,
    pub available_version: String,
    pub release_notes: String,
    pub mandatory: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct InteractiveLaunch {
    pub executable: PathBuf,
    pub home: PathBuf,
    pub workspace: PathBuf,
    pub user_id: String,
    pub api_key: String,
    pub api_key_env: Option<String>,
    pub base_url: String,
    pub agent_patch: PathBuf,
    pub default_model: String,
    pub models: Vec<String>,
    pub credential_fingerprint: String,
    pub catalog_fingerprint: String,
    pub permission_mode: &'static str,
    /// 这次运行实际用到的 AI 服务来源：`managed`（平台托管）/ `custom`（本机自定义服务）/ `native`（Runtime 自身配置）。
    pub service_source: &'static str,
    /// 非空表示本次会话是「降级启动」：AI 工作台本该提供模型凭据，但当前
    /// 拿不到，于是按本机 Runtime 配置启动。面板据此说清真实原因，而不是
    /// 把「工作台登录态缺失」说成「HiMind AI 不可用」。
    pub control_plane_notice: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct InteractiveToolContextSummary {
    pub skills: usize,
    pub mcp_services: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct WorkflowRuntimeOutcome {
    pub text: String,
    pub model: String,
    /// `managed` / `custom` / `native`
    pub service_source: &'static str,
    /// 只保留 scheme://host，避免把凭据或路径带进运行记录。
    pub endpoint: String,
    /// Aggregate usage read from this run-scoped DSH home. It contains totals
    /// only, never transcript content. `None` means the Runtime did not expose a
    /// measurement and callers that enforce token/cost limits must fail closed.
    pub usage: Option<crate::agent_core_contracts::LocalRunUsage>,
}

#[derive(Debug)]
pub(crate) struct WorkflowRuntimeFailure {
    pub provenance: Option<Value>,
    pub message: String,
    pub usage: Option<crate::agent_core_contracts::LocalRunUsage>,
    /// A nonzero CLI exit can carry a completed negative review. Retain it as
    /// evidence without converting the failed process into a successful run.
    pub report: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkflowAccess {
    /// 只读：模型可以读、搜索，不能改文件。
    Read,
    /// 可写：模型可以在工作区内改文件。
    Write,
    /// 用户选择保留文件操作，禁用 Shell 和可间接执行命令的工具。
    FilesOnly,
    /// User-authorized command execution with the current OS user's access.
    Full,
}
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InteractiveSessionProjection {
    current_turn: String,
    next_sequence: i64,
    tool_labels: HashMap<String, String>,
}

#[derive(Debug, Default)]
pub(crate) struct InteractiveEventProjector {
    sessions: HashMap<String, InteractiveSessionProjection>,
}

impl InteractiveEventProjector {
    pub(crate) fn current_turn(&self, session_id: &str) -> &str {
        self.sessions
            .get(session_id)
            .map_or("", |state| state.current_turn.as_str())
    }

    pub(crate) fn checkpoint(&self, session_id: &str) -> Result<Value, String> {
        let empty = InteractiveSessionProjection::default();
        let state = self.sessions.get(session_id).unwrap_or(&empty);
        let value = serde_json::to_value(state).map_err(|_| "SESSION_PROJECTION_INVALID")?;
        Self::validate_checkpoint(&value)?;
        Ok(value)
    }

    fn validate_checkpoint(value: &Value) -> Result<InteractiveSessionProjection, String> {
        if serde_json::to_vec(value)
            .map_err(|_| "SESSION_PROJECTION_INVALID")?
            .len()
            > 65_536
        {
            return Err("SESSION_PROJECTION_INVALID".into());
        }
        let state: InteractiveSessionProjection =
            serde_json::from_value(value.clone()).map_err(|_| "SESSION_PROJECTION_INVALID")?;
        if state.current_turn.len() > 512
            || state.current_turn.chars().any(char::is_control)
            || state.next_sequence < 0
            || state.tool_labels.len() > 512
            || state.tool_labels.iter().any(|(id, label)| {
                id.is_empty()
                    || id.len() > 512
                    || id.chars().any(char::is_control)
                    || label.chars().count() > 240
            })
        {
            return Err("SESSION_PROJECTION_INVALID".into());
        }
        Ok(state)
    }

    pub(crate) fn restore(&mut self, session_id: &str, value: &Value) -> Result<(), String> {
        let state = Self::validate_checkpoint(value)?;
        self.sessions.insert(session_id.to_string(), state);
        Ok(())
    }

    pub(crate) fn project(&mut self, message: &Value) -> Option<BuiltinAIRuntimeEvent> {
        let frame = message.get("payload").unwrap_or(message);
        let frame_type = frame.get("type")?.as_str()?;
        let session_id = bounded_text(frame.get("sessionId")?.as_str()?, 240);
        if session_id.is_empty() {
            return None;
        }
        let state = self.sessions.entry(session_id.clone()).or_default();
        if frame_type == "session/event" {
            return project_session_event(&session_id, state, frame.get("event")?);
        }

        let rpc_id = message
            .get("rpcId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (event_type, identity, label, outcome, request_rpc_id, approval_id, question_payload) =
            match frame_type {
                "approval/requested" => (
                    "approval.requested",
                    frame.get("approvalId")?.as_str()?,
                    bounded_text(
                        frame
                            .get("toolName")
                            .and_then(Value::as_str)
                            .unwrap_or("需要确认的操作"),
                        240,
                    ),
                    String::new(),
                    rpc_id.to_string(),
                    frame.get("approvalId")?.as_str()?.to_string(),
                    None,
                ),
                "approval/resolved" => (
                    "approval.resolved",
                    frame.get("approvalId")?.as_str()?,
                    String::new(),
                    bounded_text(frame.get("outcome")?.as_str()?, 80),
                    String::new(),
                    frame.get("approvalId")?.as_str()?.to_string(),
                    None,
                ),
                "question/requested" => (
                    "question.requested",
                    rpc_id,
                    "需要你的回复".to_string(),
                    String::new(),
                    rpc_id.to_string(),
                    String::new(),
                    sanitize_question_payload(frame),
                ),
                "question/resolved" => (
                    "question.resolved",
                    frame
                        .get("questionRpcId")
                        .and_then(Value::as_str)
                        .unwrap_or(rpc_id),
                    String::new(),
                    bounded_text(frame.get("outcome")?.as_str()?, 80),
                    frame
                        .get("questionRpcId")
                        .and_then(Value::as_str)
                        .unwrap_or(rpc_id)
                        .to_string(),
                    String::new(),
                    None,
                ),
                _ => return None,
            };
        if identity.trim().is_empty() {
            return None;
        }
        let sequence = next_projection_sequence(state, None);
        Some(BuiltinAIRuntimeEvent {
            schema_version: 1,
            session_id: session_id.clone(),
            event_id: stable_event_id(&session_id, frame_type, identity),
            sequence,
            turn_id: state.current_turn.clone(),
            event_type: event_type.to_string(),
            content: String::new(),
            label,
            outcome,
            activity_id: String::new(),
            request_rpc_id,
            approval_id,
            question_payload,
            occurred_at_ms: unix_time_millis(),
        })
    }
}

fn sanitize_question_payload(frame: &Value) -> Option<Value> {
    let questions = frame.get("questions")?.as_array()?;
    if questions.is_empty() {
        return None;
    }
    let mut safe_questions = Vec::with_capacity(questions.len());
    for question in questions {
        let object = question.as_object()?;
        let id = object.get("id")?.as_str()?;
        let text = object.get("question")?.as_str()?;
        let mut safe = json!({"id": id, "question": text});
        for key in ["detail", "header"] {
            if let Some(value) = object.get(key).and_then(Value::as_str) {
                if !value.trim().is_empty() {
                    safe[key] = json!(bounded_text(value, 2000));
                }
            }
        }
        if let Some(multi_select) = object.get("multiSelect").and_then(Value::as_bool) {
            safe["multiSelect"] = json!(multi_select);
        }
        if let Some(options) = object.get("options").and_then(Value::as_array) {
            let mut safe_options = Vec::with_capacity(options.len());
            for option in options {
                let Some(option_object) = option.as_object() else {
                    continue;
                };
                let Some(label) = option_object.get("label").and_then(Value::as_str) else {
                    continue;
                };
                let mut safe_option = json!({"label": bounded_text(label, 500)});
                if let Some(description) = option_object.get("description").and_then(Value::as_str)
                {
                    if !description.trim().is_empty() {
                        safe_option["description"] = json!(bounded_text(description, 1000));
                    }
                }
                safe_options.push(safe_option);
            }
            safe["options"] = json!(safe_options);
        }
        safe_questions.push(safe);
    }
    Some(json!({"questions": safe_questions}))
}

fn project_session_event(
    session_id: &str,
    state: &mut InteractiveSessionProjection,
    event: &Value,
) -> Option<BuiltinAIRuntimeEvent> {
    let source_type = event.get("type")?.as_str()?;
    let source_sequence = event.get("seq")?.as_i64()?;
    let occurred_at_ms = event
        .get("time")
        .and_then(Value::as_i64)
        .unwrap_or_else(unix_time_millis);
    let data = event.get("data")?;
    let mut content = String::new();
    let mut label = String::new();
    let mut outcome = String::new();
    let mut activity_id = String::new();
    let mut turn_id = data
        .get("turn")
        .and_then(Value::as_i64)
        .map(|turn| format!("turn-{turn}"))
        .unwrap_or_else(|| state.current_turn.clone());
    let event_type = match source_type {
        "turn/start" => {
            if turn_id.is_empty() {
                return None;
            }
            state.current_turn = turn_id.clone();
            "turn.started"
        }
        "user/message" => {
            if data
                .get("source")
                .and_then(|source| source.get("kind"))
                .and_then(Value::as_str)
                != Some("user")
            {
                return None;
            }
            content = message_text(data);
            if content.is_empty() {
                return None;
            }
            turn_id = state.current_turn.clone();
            "message.user"
        }
        "assistant/message" => {
            content = message_text(data.get("message")?);
            if content.is_empty() {
                return None;
            }
            "message.assistant"
        }
        "tool/call" => {
            let call_id = data.get("callId")?.as_str()?;
            label = bounded_text(data.get("name")?.as_str()?, 240);
            if let Some(id) = crate::session_service::runtime::events::native_item_id(call_id) {
                activity_id = id.to_string();
                if state.tool_labels.len() < 512 {
                    state.tool_labels.insert(id.to_string(), label.clone());
                }
            }
            "tool.started"
        }
        "tool/result" => {
            let message = &data["message"];
            let block = message
                .get("content")
                .and_then(Value::as_array)
                .and_then(|blocks| blocks.first());
            let legacy_call_id = block
                .and_then(|block| block.get("toolCallId"))
                .and_then(Value::as_str);
            let call_id = message
                .get("toolCallId")
                .and_then(Value::as_str)
                .or(legacy_call_id);
            if let Some(id) =
                call_id.and_then(crate::session_service::runtime::events::native_item_id)
            {
                activity_id = id.to_string();
                let tool_label = state.tool_labels.remove(id).unwrap_or_default();
                // Keep the legacy label projection for stable replay. The
                // current wire shape pairs directly with its start by ID.
                if legacy_call_id == Some(id) {
                    label = tool_label;
                }
            }
            let failed = data.get("error").is_some_and(|value| !value.is_null())
                || block
                    .and_then(|value| value.get("isError"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            outcome = if failed { "failed" } else { "succeeded" }.to_string();
            "tool.completed"
        }
        "turn/end" => {
            let kind = data
                .get("reason")
                .and_then(|reason| reason.get("kind"))
                .and_then(Value::as_str)?;
            outcome = match kind {
                "completed" => "succeeded",
                "aborted" => "canceled",
                "blocked" | "error" | "max-tokens" | "interrupted" => "failed",
                _ => return None,
            }
            .to_string();
            state.current_turn.clear();
            state.tool_labels.clear();
            match outcome.as_str() {
                "succeeded" => "turn.completed",
                "canceled" => "turn.canceled",
                _ => "turn.failed",
            }
        }
        _ => return None,
    };
    let sequence = next_projection_sequence(state, Some(source_sequence));
    Some(BuiltinAIRuntimeEvent {
        schema_version: 1,
        session_id: session_id.to_string(),
        event_id: stable_event_id(session_id, source_type, &source_sequence.to_string()),
        sequence,
        turn_id,
        event_type: event_type.to_string(),
        content,
        label,
        outcome,
        activity_id,
        request_rpc_id: String::new(),
        approval_id: String::new(),
        question_payload: None,
        occurred_at_ms,
    })
}

fn next_projection_sequence(
    state: &mut InteractiveSessionProjection,
    source_sequence: Option<i64>,
) -> i64 {
    let candidate = source_sequence
        .unwrap_or(state.next_sequence)
        .saturating_add(1);
    let sequence = candidate.max(state.next_sequence.saturating_add(1));
    state.next_sequence = sequence;
    sequence
}

fn message_text(message: &Value) -> String {
    let text = message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    bounded_text(text.trim(), 64 * 1024)
}

fn bounded_text(value: &str, max_chars: usize) -> String {
    let value = value.trim();
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    value.chars().take(max_chars).collect()
}

fn stable_event_id(session_id: &str, event_type: &str, identity: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(session_id.as_bytes());
    digest.update([0]);
    digest.update(event_type.as_bytes());
    digest.update([0]);
    digest.update(identity.as_bytes());
    format!("{:x}", digest.finalize())
}

fn unix_time_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

fn himind_mcp_arguments(options: &Options) -> Vec<String> {
    let mut arguments = vec!["--mcp".to_string()];
    if crate::app::control_plane_provider::available(options) {
        arguments.extend(["--api".to_string(), options.api_base().clone()]);
    }
    arguments.extend([
        "--mode".to_string(),
        options.mode().as_str().to_string(),
        "--state".to_string(),
        options.state_path.to_string_lossy().to_string(),
    ]);
    arguments
}

pub(crate) fn himind_mcp_server_name() -> &'static str {
    HIMIND_MCP_SERVER_NAME
}

pub(crate) struct HimindMcpLaunch {
    pub executable: std::path::PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub(crate) fn himind_mcp_launch(
    options: &Options,
    workspace: Option<&std::path::Path>,
) -> Result<HimindMcpLaunch, Box<dyn Error>> {
    let executable = himind_mcp_executable()?;
    let mut env = vec![
        (
            "HIMIND_AI_CLIENT_ID".to_string(),
            HIMIND_MCP_CLIENT_ID.to_string(),
        ),
        (
            "HIMIND_AGENT_PROFILE".to_string(),
            crate::store::paths::profile_name(),
        ),
        (
            "HIMIND_MCP_DEFAULT_ACTIVATE".to_string(),
            HIMIND_MCP_DEFAULT_ACTIVATED_CAPABILITIES.to_string(),
        ),
    ];
    if let Some(workspace) = workspace {
        env.push((
            "HIMIND_AI_WORKSPACE".to_string(),
            workspace.to_string_lossy().to_string(),
        ));
    }
    Ok(HimindMcpLaunch {
        executable,
        args: himind_mcp_arguments(options),
        env,
    })
}

fn himind_mcp_executable() -> Result<std::path::PathBuf, Box<dyn Error>> {
    // 显式覆盖：用于开发态验收（例如 release companion 正被其它会话占用时，
    // 指向同一份代码构建出的 `himind-agent.exe --mcp`），也让排障不必改代码。
    if let Some(explicit) =
        env::var_os("HIMIND_AGENT_MCP_EXECUTABLE").filter(|value| !value.is_empty())
    {
        let path = std::path::PathBuf::from(explicit);
        if !path.is_file() {
            return Err(format!(
                "HIMIND_AGENT_MCP_EXECUTABLE 指向的文件不存在: {}",
                path.display()
            )
            .into());
        }
        return Ok(path);
    }
    let current = env::current_exe()?;
    let mut candidates = Vec::new();
    if let Some(parent) = current.parent() {
        candidates.push(crate::install_layout::companion_mcp_path(&current));
        // `cargo test` runs from target/{debug,release}/deps while the binary
        // companion is emitted one directory above the test harness.
        if let Some(target_profile) = parent.parent() {
            candidates.push(target_profile.join(crate::install_layout::MCP_FILE));
        }
        if let Ok(root) =
            crate::install_layout::installation_root_from_executable(&current).canonicalize()
        {
            if let Ok(path) = crate::install_layout::resolve_mcp_path(&root) {
                candidates.push(path);
            }
        }
    }
    candidates.dedup();
    if let Some(path) = candidates.into_iter().find(|path| path.is_file()) {
        return Ok(path);
    }
    // Unit tests do not need to spawn MCP and may run without a companion.
    // Production/debug application launches fail clearly instead of silently
    // selecting the GUI-subsystem Agent.
    if cfg!(debug_assertions) {
        return Ok(current);
    }
    Err("HiMind Agent MCP console companion is missing; rebuild or reinstall the same Agent version".into())
}

fn runtime_data_root() -> PathBuf {
    crate::store::paths::agent_home()
        .join("runtimes")
        .join("deepseek-harness")
}

fn recent_workspace_in(home: &Path) -> Option<PathBuf> {
    let source = fs::read_to_string(home.join("storages").join("workspace.json")).ok()?;
    let document = serde_json::from_str::<Value>(&source).ok()?;
    let workspaces = document.get("tables")?.get("workspaces")?.as_object()?;
    let mut latest: Option<(String, PathBuf)> = None;
    for entry in workspaces.values() {
        let Some(path) = entry.get("path").and_then(Value::as_str) else {
            continue;
        };
        let path = PathBuf::from(path);
        if !path.is_dir() {
            continue;
        }
        let updated = entry
            .get("updatedAt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let newer = match latest.as_ref() {
            Some((current, _)) => updated > *current,
            None => true,
        };
        if newer {
            latest = Some((updated, path));
        }
    }
    latest.map(|(_, path)| path)
}

fn safe_segment(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
    {
        return Err("Runtime 版本号不适合作为目录名。".to_string());
    }
    Ok(value.to_string())
}

fn safe_run_segment(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("Runtime run id 不能为空。".to_string());
    }
    // Preserve already-safe ids so a run home keeps its stable path across
    // resumes. Scheduler ids contain ":"; hash only the ids that cannot be a
    // Windows directory name, keeping distinct ids collision-resistant.
    if safe_segment(value).is_ok() {
        return Ok(value.to_string());
    }
    let digest = format!("{:x}", Sha256::digest(value.as_bytes()));
    Ok(format!("run-{}", &digest[..16]))
}

pub(crate) fn recorded_workflow_usage(
    run_id: &str,
) -> Result<Option<crate::agent_core_contracts::LocalRunUsage>, Box<dyn Error>> {
    let root = dsh_runs_root()?;
    if !root.is_dir() {
        return Ok(None);
    }
    let segment = safe_run_segment(run_id)?;
    let mut total: Option<crate::agent_core_contracts::LocalRunUsage> = None;
    for version in fs::read_dir(root)?.take(32) {
        let version = version?;
        if !version.file_type()?.is_dir() {
            continue;
        }
        if let Some(usage) = crate::mission::read_projection_usage(&version.path().join(&segment))?
        {
            if let Some(total) = &mut total {
                total.input_tokens = total.input_tokens.saturating_add(usage.input_tokens);
                total.output_tokens = total.output_tokens.saturating_add(usage.output_tokens);
            } else {
                total = Some(usage);
            }
        }
    }
    Ok(total)
}

fn dsh_runs_root() -> Result<PathBuf, String> {
    Ok(env::var_os(DSH_HOME_ROOT_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| runtime_data_root().join("homes"))
        .join("runs"))
}
impl std::fmt::Display for WorkflowRuntimeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl Error for WorkflowRuntimeFailure {}
pub(crate) fn probe() -> RuntimeInstallationReport {
    RuntimeInstallationReport {
        provider: PROVIDER_BUILTIN.into(),
        version: String::new(),
        status: "retired".into(),
        capabilities: json!({"retired":true,"managed_conversation":false,"workflow_supported":false,"agent_run_supported":false}),
    }
}
pub(crate) fn status() -> DeepSeekHarnessRuntimeStatus {
    DeepSeekHarnessRuntimeStatus {
        provider: PROVIDER_BUILTIN.into(),
        status: "retired".into(),
        version: String::new(),
        cli_compatible: false,
        executable_path: String::new(),
        install_command: String::new(),
        message: RETIRED.into(),
        candidate: false,
        compatible_with_agent: false,
        min_agent_version: String::new(),
        max_agent_version: String::new(),
        capabilities: vec![],
    }
}
pub(crate) fn ensure_installed_runtime_matches(_options: &Options) -> Option<String> {
    Some(RETIRED.into())
}
pub(crate) fn interactive_home_path() -> Result<PathBuf, String> {
    Ok(env::var_os(DSH_HOME_ROOT_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| runtime_data_root().join("homes"))
        .join("interactive"))
}
pub(crate) fn interactive_executable() -> Result<PathBuf, String> {
    Err(RETIRED.into())
}
pub(crate) fn recent_interactive_workspace() -> Option<PathBuf> {
    recent_workspace_in(&interactive_home_path().ok()?)
}
pub(crate) fn configure_runtime_environment(_command: &mut Command, _executable: &Path) {}
#[cfg(test)]
pub(crate) fn executor_installed_runtime_only() -> Result<PathBuf, Box<dyn Error>> {
    Err(RETIRED.into())
}

pub(crate) fn check_update(
    options: &Options,
    client_instance_id: &str,
) -> Result<DeepSeekHarnessRuntimeUpdateStatus, String> {
    Err(RETIRED.into())
}

pub(crate) fn install(
    options: &Options,
    client_instance_id: &str,
) -> Result<DeepSeekHarnessRuntimeStatus, String> {
    Err(RETIRED.into())
}

pub(crate) fn install_with_report(
    options: &Options,
    client_instance_id: &str,
    report_progress: &mut dyn FnMut(&str, u8, &str),
) -> Result<
    (
        DeepSeekHarnessRuntimeStatus,
        Vec<RuntimeCapabilityDegradation>,
    ),
    String,
> {
    Err(RETIRED.into())
}

pub(crate) fn install_with_progress(
    options: &Options,
    client_instance_id: &str,
    report_progress: &mut dyn FnMut(&str, u8, &str),
) -> Result<DeepSeekHarnessRuntimeStatus, String> {
    Err(RETIRED.into())
}

pub(crate) fn update_with_progress(
    options: &Options,
    client_instance_id: &str,
    report_progress: &mut dyn FnMut(&str, u8, &str),
) -> Result<DeepSeekHarnessRuntimeStatus, String> {
    Err(RETIRED.into())
}

pub(crate) fn uninstall_with_progress(
    report_progress: &mut dyn FnMut(&str, u8, &str),
) -> Result<DeepSeekHarnessRuntimeStatus, String> {
    Err(RETIRED.into())
}

pub(crate) fn prepare_interactive_launch(
    options: &Options,
    workspace: Option<&Path>,
) -> Result<InteractiveLaunch, String> {
    Err(RETIRED.into())
}

pub(crate) fn prepare_interactive_launch_allow_degraded(
    options: &Options,
    workspace: Option<&Path>,
) -> Result<InteractiveLaunch, String> {
    Err(RETIRED.into())
}

pub(crate) fn interactive_tool_context_summary(
    options: &Options,
) -> Result<InteractiveToolContextSummary, String> {
    Err(RETIRED.into())
}

pub(crate) fn execute(
    client: &Client,
    options: &Options,
    agent_id: &str,
    task: &Task,
    envelope: &AgentRunEnvelope,
) -> Result<Value, Box<dyn Error>> {
    Err(RETIRED.into())
}

pub(crate) fn execute_workflow(
    options: &Options,
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    disable_tools: bool,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<WorkflowRuntimeOutcome, Box<dyn Error>> {
    Err(RETIRED.into())
}

pub(crate) fn execute_workflow_in_run_home(
    options: &Options,
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    disable_tools: bool,
    run_id: &str,
    step_id: &str,
    model_alias: Option<&str>,
    access: WorkflowAccess,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<WorkflowRuntimeOutcome, Box<dyn Error>> {
    Err(RETIRED.into())
}

pub(crate) fn execute_workflow_in_run_home_with_resources(
    options: &Options,
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    disable_tools: bool,
    run_id: &str,
    step_id: &str,
    model_alias: Option<&str>,
    access: WorkflowAccess,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    resources: Option<&crate::mission::CheckRuntimeResources>,
) -> Result<WorkflowRuntimeOutcome, Box<dyn Error>> {
    Err(RETIRED.into())
}

pub(crate) fn execute_workflow_allow_degraded(
    options: &Options,
    workspace: &str,
    prompt: &str,
    timeout_seconds: u64,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<WorkflowRuntimeOutcome, Box<dyn Error>> {
    Err(RETIRED.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interactive_events_are_projected_without_engine_payloads() {
        let mut projector = InteractiveEventProjector::default();
        let started = projector
            .project(&json!({
                "type":"server-request",
                "rpcId":"rpc-start",
                "payload":{
                    "type":"session/event",
                    "sessionId":"session-1",
                    "event":{"type":"turn/start","seq":3,"time":1000,"data":{"turn":2}}
                }
            }))
            .unwrap();
        assert_eq!(started.event_type, "turn.started");
        assert_eq!(started.turn_id, "turn-2");

        let user = projector
            .project(&json!({
                "payload":{
                    "type":"session/event",
                    "sessionId":"session-1",
                    "event":{"type":"user/message","seq":4,"time":1001,"data":{
                        "id":"message-1","role":"user","source":{"kind":"user"},
                        "content":[{"type":"text","text":"请检查项目"},{"type":"image","attachment":{"id":"private"}}]
                    }}
                }
            }))
            .unwrap();
        assert_eq!(user.event_type, "message.user");
        assert_eq!(user.content, "请检查项目");
        assert!(!serde_json::to_string(&user).unwrap().contains("private"));

        let assistant = projector
            .project(&json!({
                "payload":{
                    "type":"session/event",
                    "sessionId":"session-1",
                    "event":{"type":"assistant/message","seq":5,"time":1002,"data":{
                        "turn":2,"step":1,"message":{"content":[
                            {"type":"reasoning","text":"internal reasoning"},
                            {"type":"text","text":"已经完成"},
                            {"type":"tool-call","name":"secret","arguments":"{\"token\":\"private\"}"}
                        ]}
                    }}
                }
            }))
            .unwrap();
        assert_eq!(assistant.content, "已经完成");
        let serialized = serde_json::to_string(&assistant).unwrap();
        assert!(!serialized.contains("reasoning"));
        assert!(!serialized.contains("private"));
    }

    #[test]
    fn interactive_tool_and_approval_events_only_expose_safe_labels() {
        let mut projector = InteractiveEventProjector::default();
        let _ = projector.project(&json!({"payload":{"type":"session/event","sessionId":"s","event":{"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}}}));
        let tool = projector
            .project(&json!({"payload":{"type":"session/event","sessionId":"s","event":{
                "type":"tool/call","seq":1,"time":2,"data":{"turn":1,"step":1,"callId":"c1","name":"Read","arguments":"{\"path\":\"C:/secret\"}"}
            }}}))
            .unwrap();
        assert_eq!(tool.event_type, "tool.started");
        assert_eq!(tool.label, "Read");
        assert!(!serde_json::to_string(&tool).unwrap().contains("C:/secret"));

        let approval = projector
            .project(&json!({"type":"server-request","rpcId":"rpc-1","payload":{
                "type":"approval/requested","sessionId":"s","approvalId":"approval-1",
                "toolName":"Write","reason":"contains private arguments"
            }}))
            .unwrap();
        assert_eq!(approval.event_type, "approval.requested");
        assert_eq!(approval.label, "Write");
        assert_eq!(approval.request_rpc_id, "rpc-1");
        assert_eq!(approval.approval_id, "approval-1");
        assert!(!serde_json::to_string(&approval)
            .unwrap()
            .contains("private arguments"));
    }
    #[test]
    fn embedded_runtime_is_retired_without_resolving_an_executable() {
        assert_eq!(probe().status, "retired");
        assert_eq!(interactive_executable().unwrap_err(), RETIRED);
        assert_eq!(status().capabilities.len(), 0);
    }
}
