use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::error::Error;
use std::io::{self, BufRead, BufReader, Write};
use std::sync::mpsc::Receiver;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::capability::service::CapabilityGateway;
use crate::capability::types::{InvocationContext, InvocationSource};
use crate::store::types::LocalWorkerStatus;
use crate::{Options, VERSION};

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const TOOL_PAGE_SIZE: usize = 128;
const REGISTRY_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_MCP_REQUEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_MCP_RESPONSE_BYTES: usize = 12 * 1024 * 1024;
const MAX_MCP_INLINE_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MCP_INPUT_QUEUE_CAPACITY: usize = 128;
const MAX_ACTIVATED_CAPABILITIES: usize = 128;
const MAX_ACTIVATED_SCHEMA_BYTES: usize = 512 * 1024;
const MCP_INSTRUCTIONS: &str = "HiMind Agent MCP companion 使用 stdio 传输，仅启动本地能力网关，不启动本地 HTTP 服务或 Dashboard Worker。因而 system.health 中 local_service_expected=false、local_service_online=false、dashboard_worker_state=not_applicable、dashboard_worker_expected=false、dashboard_worker_online=false、dashboard_worker_reason_code=stdio_companion_gateway_only 在 stdio 下是正常状态，不代表 MCP 或业务接口故障。只有 Connected 模式的本地 Agent 应用服务才托管 Dashboard Worker；判断 Worker 是否异常时先看 dashboard_worker_expected，再看 dashboard_worker_state 和 dashboard_worker_reason_code，不要只看旧版 dashboard_worker_online。Connected 模式下，只有 Dashboard 控制面能力需要 Dashboard 授权；本地插件、Skill、MCP 管理和扩展开发能力仍由 Agent 直接提供。短视频能力 short.video.* 是本地插件能力，创建项目、预览、反馈、Remotion/HyperFrames 渲染和产物导出在 Independent 模式完整可用，不依赖 Dashboard；其中写入和渲染仍遵循 Agent 本机审批策略。原生 Mission 由 HiMind Agent 核心持有计划、权限、写租约和持久状态。执行器按分派的工作区和原生权限开发与测试。客户端使用 mission.get、mission.events.list 和 mission.result.resolve 核对同一 Mission 的状态、原生事件和正式发布结果。使用工程 Workflow 开发和交付时，先用 engineering.project.resolve 解析工程、目标和环境，再按所选 Workflow 的能力契约处理写租约和检查点。实际审批请求由用户在全局审批中心处理。Workflow 生命周期统一使用 workflow.catalog.list、workflow.catalog.describe、workflow.run.start、workflow.run.get、workflow.run.feedback 和 workflow.run.cancel。默认 tools/list 只暴露通用 Bootstrap 能力；可通过环境变量 HIMIND_MCP_DEFAULT_ACTIVATE 预激活业务能力（逗号分隔 capability ID，MCP 启动即投影，且不受目录 generation 变化影响）；其余能力先使用 system.capability.search 搜索目录，再用 system.capability.describe 获取具体 Schema，最后调用 system.capability.activate 激活当前工作流需要的工具。客户端不支持动态工具刷新时，可继续使用 system.capability.invoke 调用已激活能力。调用项目/展项业务能力时，先调用 workbench.business.project.list、workbench.business.exhibit.list 或 workbench.context.resolve，再使用返回的稳定 pid；EX-xxxx 是展示编号，不是路由 ID。组织业务能力是可选 Provider，不是 Agent Core 的运行依赖。";

/// 市场使用引导单独成段：它回答的是"缺能力时怎么办"，与上面的 stdio/授权说明
/// 不是同一件事，拆开也方便单独演进。
const MCP_MARKET_INSTRUCTIONS: &str = "缺能力时不要直接说做不到：先看 market.installed 盘点本机已有什么，再用 market.search 在市场里按关键字找技能、插件或工作流，然后用 market.install.plan 看清版本、来源、依赖和安装落点，最后才用 market.install 安装。market.install 会写入本机，属于需要用户确认的操作，模型不得代替用户批准；安装完成后能力才会出现在后续 tools/list 里。技能可装到全局或指定项目目录，并可指定投放到哪些 AI 客户端。";

/// MCP initialize 返回的引导语：stdio/授权说明 + 市场使用引导。
fn mcp_instructions() -> String {
    format!("{MCP_INSTRUCTIONS}{MCP_MARKET_INSTRUCTIONS}")
}

const BOOTSTRAP_TOOL_IDS: &[&str] = &[
    "system.capability.search",
    "system.capability.describe",
    "system.capability.activate",
    "system.capability.invoke",
    "market.search",
    "market.installed",
    "market.install.plan",
    "market.install",
    "system.health",
];

#[derive(Default)]
struct McpSessionState {
    runtime_lease: Option<(String, String)>,
    activated_capabilities: BTreeSet<String>,
    /// Capability IDs pre-activated at MCP startup (from
    /// HIMIND_MCP_DEFAULT_ACTIVATE). Unlike dynamic activations they survive
    /// registry generation changes, so clients that cannot reliably call
    /// system.capability.activate (e.g. some VS Code Copilot sessions) still
    /// see the configured business tools on the first tools/list projection.
    default_activated: BTreeSet<String>,
    activation_generation: Option<String>,
    projection_changed: bool,
    /// Internal callers historically received the complete tool list. Keep
    /// that behavior in the direct helper while stdio uses the bounded view.
    legacy_compatibility: bool,
    /// Stable, non-secret attribution captured from the MCP initialize
    /// handshake or HIMIND_AI_CLIENT_ID.
    ai_client_id: String,
    device_id: String,
}

impl McpSessionState {
    fn is_exposed(&self, capability_id: &str) -> bool {
        self.legacy_compatibility
            || BOOTSTRAP_TOOL_IDS.contains(&capability_id)
            || self.activated_capabilities.contains(capability_id)
            || self.default_activated.contains(capability_id)
    }

    fn take_projection_changed(&mut self) -> bool {
        std::mem::take(&mut self.projection_changed)
    }

    fn synchronize_generation(&mut self, generation: &str) {
        if self.legacy_compatibility {
            return;
        }
        if self
            .activation_generation
            .as_deref()
            .is_some_and(|bound| bound != generation)
        {
            self.activated_capabilities.clear();
            self.projection_changed = true;
        }
        self.activation_generation = Some(generation.to_string());
    }
}

/// Parse the `HIMIND_MCP_DEFAULT_ACTIVATE` environment variable into a set of
/// capability IDs to project from the very first `tools/list`. Values may be
/// comma, semicolon or whitespace separated; unknown IDs are ignored so a
/// stale config never breaks MCP startup.
fn default_activation_ids(gateway: &CapabilityGateway) -> BTreeSet<String> {
    let known = gateway
        .list_capabilities(&mcp_invocation_context())
        .map(|caps| caps.into_iter().map(|cap| cap.id).collect::<BTreeSet<_>>())
        .unwrap_or_default();
    let mut activated = std::env::var("HIMIND_MCP_DEFAULT_ACTIVATE")
        .ok()
        .map(|raw| parse_default_activation_ids(&raw, &known))
        .unwrap_or_default();
    activated.extend(active_development_plugin_capabilities(gateway));
    activated
}

fn active_development_plugin_capabilities(gateway: &CapabilityGateway) -> BTreeSet<String> {
    let path = std::env::var_os("HIMIND_EXTENSION_ACTIVATION_STORE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            crate::store::paths::agent_home()
                .join("data")
                .join("extension-activations.json")
        });
    let store = crate::app::extension_activation::ActivationStore::new(path);
    let Ok(receipts) = store.load() else {
        return BTreeSet::new();
    };
    let profile = crate::store::paths::profile_name();
    let plugin_ids = receipts
        .values()
        .filter(|receipt| {
            receipt.kind == crate::app::extension_activation::ActivationKind::Plugin
                && receipt.status == crate::app::extension_activation::ActivationStatus::Active
                && receipt.target.profile == profile
        })
        .map(|receipt| format!("plugin:{}", receipt.extension_id))
        .collect::<BTreeSet<_>>();
    if plugin_ids.is_empty() {
        return BTreeSet::new();
    }
    gateway
        .list_capabilities(&mcp_invocation_context())
        .unwrap_or_default()
        .into_iter()
        .filter(|capability| plugin_ids.contains(&capability.source))
        .map(|capability| capability.id)
        .collect()
}

fn parse_default_activation_ids(raw: &str, known: &BTreeSet<String>) -> BTreeSet<String> {
    if raw.trim().is_empty() {
        return BTreeSet::new();
    }
    raw.split([',', ';', ' '])
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .filter(|id| known.contains(*id))
        .map(str::to_string)
        .collect()
}

pub(crate) fn run(options: Options) -> Result<(), Box<dyn Error>> {
    let device_id = crate::agent_core_service::current_device_id(&options.state_path);
    let worker_status = Arc::new(Mutex::new(LocalWorkerStatus {
        dashboard_worker_online: false,
        dashboard_agent_id: String::new(),
        dashboard_worker_error: "MCP stdio mode".to_string(),
        dashboard_worker_state: "not_applicable".to_string(),
        dashboard_worker_reason_code: "stdio_companion_gateway_only".to_string(),
        worker_transport: "stdio".to_string(),
        local_service_online: false,
        local_service_error: String::new(),
        distribution_update_available: false,
        distribution_update_version: String::new(),
        distribution_update_url: String::new(),
        distribution_update_sha256: String::new(),
        distribution_update_signature: String::new(),
        distribution_update_signature_key_id: String::new(),
        distribution_update_signature_algorithm: String::new(),
    }));
    let gateway = CapabilityGateway::new(options, worker_status);
    let _conversation_worker = crate::app::conversation_worker::start(gateway.clone(), false)?;
    let (line_tx, line_rx) = mpsc::sync_channel::<io::Result<String>>(MCP_INPUT_QUEUE_CAPACITY);
    thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        loop {
            match read_bounded_line(&mut reader, MAX_MCP_REQUEST_BYTES) {
                Ok(Some(line)) => {
                    if line_tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    let _ = line_tx.send(Err(error));
                    if discard_until_newline(&mut reader).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut stdout = io::stdout().lock();
    let mut server = McpServer::new(gateway, device_id);

    loop {
        for notification in server.poll_registry_notifications()? {
            write_message(&mut stdout, &notification)?;
        }
        let line = match line_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(Ok(line)) => line,
            Ok(Err(error)) => {
                write_message(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32600, "message": error.to_string() }
                    }),
                )?;
                continue;
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match server.process_line(&line)? {
            McpServerAction::None => {}
            McpServerAction::Respond {
                response,
                notifications,
            } => {
                write_message(&mut stdout, &response)?;
                for notification in notifications {
                    write_message(&mut stdout, &notification)?;
                }
            }
            McpServerAction::Exit => break,
        }
    }
    Ok(())
}

/// Transport-independent MCP protocol engine.
///
/// This type owns one MCP session and the gateway reference, but performs no
/// stdio I/O. The stdio companion above and the future local daemon can both
/// feed it JSON-RPC frames and write the returned frames to their own transport.
pub(crate) struct McpServer {
    gateway: CapabilityGateway,
    session: McpSessionState,
    initialized: bool,
    last_generation: Option<String>,
    registry_updates: Option<Receiver<String>>,
}

#[derive(Debug)]
pub(crate) enum McpServerAction {
    None,
    Respond {
        response: Value,
        notifications: Vec<Value>,
    },
    Exit,
}

impl McpServer {
    pub(crate) fn inherit_runtime_lease(&mut self, client: &Value) -> Result<(), Box<dyn Error>> {
        if let Some(lease) = client.get("runtime_lease") {
            let id = lease
                .get("lease_id")
                .and_then(Value::as_str)
                .ok_or("runtime lease id is required")?;
            let workspace = lease
                .get("workspace_root")
                .and_then(Value::as_str)
                .ok_or("runtime lease workspace is required")?;
            crate::workspace_lease::validate_active(id, std::path::Path::new(workspace), "write")?;
            self.session.runtime_lease = Some((id.into(), workspace.into()));
        }
        Ok(())
    }
    pub(crate) fn new(gateway: CapabilityGateway, device_id: String) -> Self {
        Self::new_with_registry_updates(gateway, device_id, None)
    }

    pub(crate) fn new_with_registry_updates(
        gateway: CapabilityGateway,
        device_id: String,
        registry_updates: Option<Receiver<String>>,
    ) -> Self {
        let default_activated = default_activation_ids(&gateway);
        Self {
            gateway,
            session: McpSessionState {
                default_activated,
                device_id,
                ..McpSessionState::default()
            },
            initialized: false,
            last_generation: None,
            registry_updates,
        }
    }

    pub(crate) fn process_line(&mut self, line: &str) -> Result<McpServerAction, Box<dyn Error>> {
        if line.trim().is_empty() {
            return Ok(McpServerAction::None);
        }
        let request: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                return Ok(McpServerAction::Respond {
                    response: json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32700, "message": error.to_string() }
                    }),
                    notifications: Vec::new(),
                })
            }
        };
        // MCP lifecycle uses a shutdown request followed by an `exit`
        // notification. The notification has no response, but it must end the
        // transport loop so clients can cleanly restart or upgrade it.
        if request.get("method").and_then(Value::as_str) == Some("exit")
            && request.get("id").is_none()
        {
            return Ok(McpServerAction::Exit);
        }
        let request_id = request.get("id").cloned();
        if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            if let Some(id) = request_id {
                return Ok(McpServerAction::Respond {
                    response: json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32600, "message": "invalid JSON-RPC request" }
                    }),
                    notifications: Vec::new(),
                });
            }
            return Ok(McpServerAction::None);
        }
        if request_id.is_none() {
            if request.get("method").and_then(Value::as_str) == Some("notifications/initialized") {
                self.initialized = true;
                if self.registry_updates.is_none() {
                    self.registry_updates = Some(spawn_registry_watcher(self.gateway.clone()));
                }
            }
            return Ok(McpServerAction::None);
        }
        let Some(id) = request_id else {
            return Ok(McpServerAction::None);
        };
        let Some(method) = request.get("method").and_then(Value::as_str) else {
            return Ok(McpServerAction::Respond {
                response: json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32600, "message": "MCP method is required" }
                }),
                notifications: Vec::new(),
            });
        };
        let params = request
            .get("params")
            .filter(|value| !value.is_null())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let response =
            match handle_request_with_session(&self.gateway, method, params, &mut self.session) {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err(error) => {
                    let message = error.to_string();
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": mcp_error_code(method, &message),
                            "message": message
                        }
                    })
                }
            };
        let response = enforce_mcp_response_budget(response)?;
        let mut notifications = Vec::new();
        if self.session.take_projection_changed() {
            notifications.push(json!({
                "jsonrpc": "2.0",
                "method": "notifications/tools/list_changed",
                "params": { "registryGeneration": mcp_registry_generation(&self.gateway)? }
            }));
        }
        if method == "initialize" && response.get("error").is_none() {
            self.last_generation = response
                .pointer("/result/_meta/himind/registryGeneration")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        Ok(McpServerAction::Respond {
            response,
            notifications,
        })
    }

    pub(crate) fn poll_registry_notifications(&mut self) -> Result<Vec<Value>, Box<dyn Error>> {
        if !self.initialized {
            return Ok(Vec::new());
        }
        let Some(updates) = self.registry_updates.as_ref() else {
            return Ok(Vec::new());
        };
        let mut generation = None;
        while let Ok(next) = updates.try_recv() {
            generation = Some(next);
        }
        let Some(generation) = generation else {
            return Ok(Vec::new());
        };
        if self.last_generation.as_deref() == Some(generation.as_str()) {
            return Ok(Vec::new());
        }
        let notifications = [
            "notifications/tools/list_changed",
            "notifications/prompts/list_changed",
            "notifications/resources/list_changed",
        ]
        .into_iter()
        .map(|method| {
            json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": { "registryGeneration": generation }
            })
        })
        .collect();
        self.last_generation = Some(generation);
        Ok(notifications)
    }
}

pub(crate) fn spawn_registry_watcher(gateway: CapabilityGateway) -> Receiver<String> {
    spawn_registry_watcher_with_interval(gateway, REGISTRY_POLL_INTERVAL)
}

fn spawn_registry_watcher_with_interval(
    gateway: CapabilityGateway,
    poll_interval: Duration,
) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        // The initial registry probe can be slow while the Dashboard catalog or
        // local stores are warming up. It must never run on the service startup
        // thread: serve_with_gateway creates the named-pipe instance immediately
        // after this function returns, and a synchronous probe leaves MCP
        // bridges staring at a dead endpoint until their connect window expires.
        let mut last_generation = mcp_registry_generation(&gateway).ok();
        loop {
            thread::sleep(poll_interval);
            let Ok(generation) = mcp_registry_generation(&gateway) else {
                continue;
            };
            if last_generation.as_deref() == Some(generation.as_str()) {
                continue;
            }
            if tx.send(generation.clone()).is_err() {
                break;
            }
            last_generation = Some(generation);
        }
    });
    rx
}

fn mcp_error_code(method: &str, message: &str) -> i64 {
    let normalized = message.to_ascii_lowercase();
    if normalized.starts_with("unsupported mcp method:") {
        -32601
    } else if (method == "tools/list" && normalized.contains("cursor"))
        || (method == "tools/call" && normalized == "mcp tool name is required")
        || ((method == "resources/read" || method == "prompts/get")
            && normalized.contains("is required"))
    {
        -32602
    } else {
        -32000
    }
}

fn handle_request(
    gateway: &CapabilityGateway,
    method: &str,
    params: Value,
) -> Result<Value, Box<dyn Error>> {
    // Preserve the old in-process helper contract for HTTP/Tauri and tests.
    // The real stdio loop uses a session-scoped projection below.
    let mut session = McpSessionState {
        runtime_lease: None,
        activated_capabilities: gateway
            .list_capabilities(&mcp_invocation_context())
            .map_err(|error| format!("list MCP capabilities for legacy session: {error}"))?
            .into_iter()
            .map(|capability| capability.id)
            .collect(),
        default_activated: BTreeSet::new(),
        activation_generation: None,
        projection_changed: false,
        legacy_compatibility: true,
        ai_client_id: mcp_configured_client_id(),
        device_id: String::new(),
    };
    handle_request_with_session(gateway, method, params, &mut session)
}

fn handle_request_with_session(
    gateway: &CapabilityGateway,
    method: &str,
    params: Value,
    session: &mut McpSessionState,
) -> Result<Value, Box<dyn Error>> {
    match method {
        "initialize" => {
            session.ai_client_id = mcp_client_id_from_initialize(&params);
            Ok(json!({
                "protocolVersion": negotiate_protocol_version(&params),
                "instructions": mcp_instructions(),
                "capabilities": {
                    "tools": { "listChanged": true },
                    "prompts": { "listChanged": true },
                    "resources": { "listChanged": true }
                },
                "serverInfo": { "name": "himind-agent", "version": VERSION },
                "_meta": { "himind": {
                    "registryGeneration": mcp_registry_generation(gateway)?,
                    "runtime": gateway.mcp_runtime_metadata()
                } }
            }))
        }
        "ping" => Ok(json!({})),
        "shutdown" => Ok(Value::Null),
        "resources/list" => {
            let facts = mcp_capability_facts(gateway)?;
            let mut result = crate::skill::mcp_resources_json(VERSION, &facts)?;
            // 把近期运行作为可读资源暴露出去：AI 客户端跨会话找不到任务，
            // 是因为它们没有 run_id；有了资源 URI 就能先列再读。
            if let Some(items) = result.get_mut("resources").and_then(Value::as_array_mut) {
                for run in recent_run_resources(12) {
                    items.push(run);
                }
                items.push(audit_ledger_resource());
            }
            result["_meta"] =
                json!({ "himind": { "registryGeneration": mcp_registry_generation(gateway)? } });
            Ok(result)
        }
        // Some clients probe resource templates immediately after
        // initialization even when the server does not expose resources.
        // Returning the empty, well-formed result keeps discovery compatible
        // without pretending that Agent-owned files are MCP resources.
        "resources/templates/list" => Ok(json!({
            "resourceTemplates": [
                {
                    "uriTemplate": "himind://skill/{skill_id}/{path}",
                    "name": "Skill 附属资料",
                    "description": "读取已就绪 Skill Manifest 声明的附属资料。",
                    "mimeType": "text/plain"
                },
                {
                    "uriTemplate": "himind://run/{run_id}",
                    "name": "Workflow 运行详情",
                    "description": "读取一条运行的状态、步骤、事件与结构化证据。",
                    "mimeType": "application/json"
                },
                {
                    "uriTemplate": "himind://ui-audit-ledger",
                    "name": "界面审查台账",
                    "description": "跨运行的界面问题清单：id、状态、复现位置。",
                    "mimeType": "application/json"
                }
            ]
        })),
        "resources/read" => {
            let uri = params
                .get("uri")
                .and_then(Value::as_str)
                .ok_or("MCP resource URI is required")?;
            // 运行资源走自己的读取路径，不混进 Skill 资料那套校验。
            if let Some(run_id) = uri.strip_prefix("himind://run/") {
                return read_run_resource(run_id);
            }
            if uri.trim() == "himind://ui-audit-ledger" {
                let summary = crate::ui_audit_ledger::summary()?;
                return Ok(json!({
                    "contents": [{
                        "uri": "himind://ui-audit-ledger",
                        "mimeType": "application/json",
                        "text": serde_json::to_string(&summary)?,
                    }]
                }));
            }
            let facts = mcp_capability_facts(gateway)?;
            crate::skill::mcp_resource_read(uri, VERSION, &facts)
        }
        "prompts/list" => {
            let facts = mcp_capability_facts(gateway)?;
            let mut result = crate::skill::mcp_prompts_json(VERSION, &facts)?;
            if let Some(items) = result.get_mut("prompts").and_then(Value::as_array_mut) {
                items.extend(crate::help::mcp_prompts(
                    &gateway.list_capabilities(&mcp_invocation_context_for_session(session))?,
                )?);
                if let Some(experts) = crate::expert::mcp_prompts_json()?
                    .get("prompts")
                    .and_then(Value::as_array)
                {
                    items.extend(experts.iter().cloned());
                }
            }
            result["_meta"] =
                json!({ "himind": { "registryGeneration": mcp_registry_generation(gateway)? } });
            Ok(result)
        }
        "prompts/get" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or("MCP prompt name is required")?;
            let facts = mcp_capability_facts(gateway)?;
            if name.starts_with("help:") {
                return crate::help::mcp_prompt_get(
                    &gateway.list_capabilities(&mcp_invocation_context_for_session(session))?,
                    name,
                    params.get("arguments").unwrap_or(&json!({})),
                );
            }
            if name.starts_with("expert.") {
                return crate::expert::mcp_prompt_get(name);
            }
            crate::skill::mcp_prompt_get(name, VERSION, &facts)
        }
        "tools/list" => {
            let context = mcp_invocation_context_for_session(session);
            let generation = mcp_registry_generation(gateway)?;
            session.synchronize_generation(&generation);
            let mut all_tools = gateway
                .list_capabilities(&context)?
                .into_iter()
                .filter(|capability| session.is_exposed(&capability.id))
                .map(|capability| {
                    json!({
                        "name": capability.id,
                        "title": capability.name,
                        "description": capability.description,
                        "inputSchema": capability.input_schema,
                        "annotations": mcp_annotations(&capability)
                    })
                })
                .collect::<Vec<_>>();
            // This is a session tool rather than a Gateway capability. It
            // keeps old MCP clients usable after activation without requiring
            // them to understand listChanged notifications.
            if !all_tools
                .iter()
                .any(|tool| tool["name"] == "system.capability.invoke")
            {
                all_tools.insert(2.min(all_tools.len()), catalog_invoke_tool());
            }
            if !all_tools
                .iter()
                .any(|tool| tool["name"] == "system.capability.activate")
            {
                all_tools.insert(1.min(all_tools.len()), catalog_activation_tool());
            }
            let offset = parse_tool_cursor(&params)?;
            let offset = validate_tool_cursor(&params, &generation, offset)?;
            if offset > all_tools.len() {
                return Err("invalid tools/list cursor".into());
            }
            let page_size = if session.legacy_compatibility {
                all_tools.len().max(TOOL_PAGE_SIZE)
            } else {
                TOOL_PAGE_SIZE
            };
            let end = offset.saturating_add(page_size).min(all_tools.len());
            let mut result = json!({
                "tools": all_tools[offset..end].to_vec(),
                "_meta": { "himind": { "registryGeneration": generation } }
            });
            if end < all_tools.len() {
                result["nextCursor"] = json!(format_tool_cursor(
                    result["_meta"]["himind"]["registryGeneration"]
                        .as_str()
                        .unwrap_or_default(),
                    end
                ));
            }
            Ok(result)
        }
        "tools/call" => {
            let generation = mcp_registry_generation(gateway)?;
            session.synchronize_generation(&generation);
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or("MCP tool name is required")?;
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if name == "system.capability.activate" {
                return match activate_capabilities(gateway, arguments, session) {
                    Ok(result) => mcp_tool_call_result(result),
                    Err(error) => Ok(mcp_tool_call_error(error.as_ref())),
                };
            }
            if name == "system.capability.invoke" {
                return match invoke_activated_capability(gateway, arguments, session) {
                    Ok(result) => mcp_tool_call_result(result),
                    Err(error) => Ok(mcp_tool_call_error(error.as_ref())),
                };
            }
            if !session.is_exposed(name) {
                return Ok(mcp_tool_call_error(&io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("capability is not active in this MCP session: {name}"),
                )));
            }
            let context = mcp_invocation_context_for_session(session);
            if let Some(result) = crate::workspace_lease::inherited_call(
                name,
                &arguments,
                session.runtime_lease.as_ref(),
            ) {
                return match result {
                    Ok(value) => mcp_tool_call_result(value),
                    Err(error) => Ok(mcp_tool_call_error(error.as_ref())),
                };
            }
            match gateway.invoke(&context, name, arguments) {
                Ok(result) => Ok(mcp_tool_call_result(result)?),
                Err(error) => Ok(mcp_tool_call_error(error.as_ref())),
            }
        }
        _ => Err(format!("unsupported MCP method: {method}").into()),
    }
}

fn activate_capabilities(
    gateway: &CapabilityGateway,
    params: Value,
    session: &mut McpSessionState,
) -> Result<Value, Box<dyn Error>> {
    let has_selector = params.get("ids").is_some()
        || params.get("group").is_some()
        || params.get("surface").is_some()
        || params.get("query").is_some();
    if !has_selector {
        return Err("capability activation requires ids, group, surface, or query".into());
    }
    let ids = params
        .get("ids")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    let group = params
        .get("group")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);
    let surface = params
        .get("surface")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);
    let query = params
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);
    let replace = params
        .get("replace")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let available = gateway.list_capabilities(&mcp_invocation_context_for_session(session))?;
    let generation = mcp_registry_generation(gateway)?;
    session.synchronize_generation(&generation);
    let mut matched = available
        .iter()
        .filter(|capability| !BOOTSTRAP_TOOL_IDS.contains(&capability.id.as_str()))
        .filter(|capability| ids.is_empty() || ids.contains(&capability.id))
        .filter(|capability| {
            group
                .as_deref()
                .map_or(true, |value| capability.discovery_group() == value)
        })
        .filter(|capability| {
            surface
                .as_deref()
                .map_or(true, |value| capability.discovery_surface() == value)
        })
        .filter(|capability| {
            query.as_deref().map_or(true, |value| {
                [
                    capability.id.as_str(),
                    capability.name.as_str(),
                    capability.description.as_str(),
                ]
                .iter()
                .any(|field| field.to_ascii_lowercase().contains(value))
            })
        })
        .map(|capability| capability.id.clone())
        .collect::<Vec<_>>();
    matched.sort();
    matched.dedup();
    if matched.is_empty() {
        return Err("capability activation matched no visible capabilities".into());
    }

    let visible_ids = available
        .iter()
        .map(|capability| capability.id.as_str())
        .collect::<BTreeSet<_>>();
    let previous = session.activated_capabilities.clone();
    let mut next = if replace {
        BTreeSet::new()
    } else {
        previous
            .iter()
            .filter(|capability_id| visible_ids.contains(capability_id.as_str()))
            .cloned()
            .collect::<BTreeSet<_>>()
    };
    next.extend(matched.iter().cloned());
    if next.len() > MAX_ACTIVATED_CAPABILITIES {
        return Err(format!(
            "capability activation exceeds the session limit of {MAX_ACTIVATED_CAPABILITIES}"
        )
        .into());
    }
    let activated_schema_bytes = next.iter().try_fold(0usize, |total, capability_id| {
        let capability = available
            .iter()
            .find(|candidate| candidate.id == *capability_id)
            .ok_or_else(|| format!("capability is no longer visible: {capability_id}"))?;
        let schema_bytes = serde_json::to_vec(&capability.input_schema)
            .map_err(|error| error.to_string())?
            .len();
        total
            .checked_add(schema_bytes)
            .ok_or_else(|| "capability activation schema budget overflow".to_string())
    })?;
    if activated_schema_bytes > MAX_ACTIVATED_SCHEMA_BYTES {
        return Err(format!(
            "capability activation exceeds the schema budget of {MAX_ACTIVATED_SCHEMA_BYTES} bytes"
        )
        .into());
    }

    session.activated_capabilities = next;
    session.projection_changed |= previous != session.activated_capabilities;
    Ok(json!({
        "activated": matched,
        "activatedCount": session.activated_capabilities.len(),
        "limit": MAX_ACTIVATED_CAPABILITIES,
        "activatedSchemaBytes": activated_schema_bytes,
        "schemaByteLimit": MAX_ACTIVATED_SCHEMA_BYTES,
        "registryGeneration": mcp_registry_generation(gateway)?
    }))
}

fn catalog_activation_tool() -> Value {
    json!({
        "name": "system.capability.activate",
        "title": "激活能力",
        "description": "按能力 ID、分组、surface 或关键字将能力加入当前 MCP 会话的工具列表。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_ACTIVATED_CAPABILITIES
                },
                "group": { "type": "string" },
                "surface": { "type": "string" },
                "query": { "type": "string" },
                "replace": { "type": "boolean", "default": false }
            },
            "additionalProperties": false
        },
        "annotations": {
            "title": "激活能力",
            "readOnlyHint": false,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false,
            "availability": "local",
            "riskLevel": "read_only",
            "source": "mcp-session",
            "executionMode": "sync",
            "approvalRequired": false,
            "discoveryGroup": "core",
            "discoverySurface": "primary",
            "discoveryRank": 1
        }
    })
}

fn catalog_invoke_tool() -> Value {
    json!({
        "name": "system.capability.invoke",
        "title": "调用已激活能力",
        "description": "调用当前 MCP 会话已经激活的能力；适用于不支持动态工具列表刷新的客户端。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "id": { "type": "string", "minLength": 1 },
                "arguments": {
                    "type": "object",
                    "description": "能力的 JSON 参数对象；无参数时省略或传入空对象。"
                }
            },
            "required": ["id"],
            "additionalProperties": false
        },
        "annotations": {
            "title": "调用已激活能力",
            "readOnlyHint": false,
            "destructiveHint": false,
            "idempotentHint": false,
            "openWorldHint": true,
            "availability": "local",
            "riskLevel": "provider_defined",
            "source": "mcp-session",
            "executionMode": "provider_defined",
            "approvalRequired": true,
            "discoveryGroup": "core",
            "discoverySurface": "primary",
            "discoveryRank": 2
        }
    })
}

fn invoke_activated_capability(
    gateway: &CapabilityGateway,
    params: Value,
    session: &McpSessionState,
) -> Result<Value, Box<dyn Error>> {
    let capability_id = params
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("system.capability.invoke requires a non-empty id")?;
    if !session.is_exposed(capability_id) {
        return Err(
            format!("capability is not active in this MCP session: {capability_id}").into(),
        );
    }
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(result) = crate::workspace_lease::inherited_call(
        capability_id,
        &arguments,
        session.runtime_lease.as_ref(),
    ) {
        return result;
    }
    gateway.invoke(
        &mcp_invocation_context_for_session(session),
        capability_id,
        arguments,
    )
}

fn mcp_tool_call_error(error: &dyn Error) -> Value {
    let text = error.to_string();
    // Authoring operations expose a JSON diagnostic envelope so external AI
    // clients can branch on stable blocker codes. Legacy errors remain plain
    // text while still using the standard MCP error shape.
    if let Ok(payload) = serde_json::from_str::<serde_json::Map<String, Value>>(&text) {
        return json!({
            "content": [{ "type": "text", "text": text }],
            "structuredContent": payload,
            "isError": true
        });
    }
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": true
    })
}

fn mcp_tool_call_result(result: Value) -> Result<Value, Box<dyn Error>> {
    // A projected downstream MCP result may already contain standard
    // `content`, `structuredContent`, and `isError` fields. Preserve those
    // fields instead of stringifying the entire result a second time. Small
    // built-in results get a JSON text representation, while large structured
    // results use a short text summary to avoid duplicating their payload.
    // MCP requires structuredContent to be an object, so wrap other JSON
    // values without changing the capability's own response contract.
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let structured = result
        .get("structuredContent")
        .cloned()
        .unwrap_or_else(|| result.clone());
    let structured = if structured.is_object() {
        structured
    } else {
        json!({ "result": structured })
    };
    let structured_bytes = serde_json::to_vec(&structured)?;
    if structured_bytes.len() > MAX_MCP_RESPONSE_BYTES {
        return Err(format!(
            "MCP structured result size {} bytes exceeds response limit {MAX_MCP_RESPONSE_BYTES} bytes",
            structured_bytes.len()
        )
        .into());
    }
    let content = result
        .get("content")
        .filter(|value| value.is_array())
        .cloned()
        .unwrap_or_else(|| {
            let text = if structured_bytes.len() > MAX_MCP_INLINE_TEXT_BYTES {
                "Large structured result is available in structuredContent.".to_string()
            } else {
                serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string())
            };
            json!([{"type": "text", "text": text}])
        });
    let projected = json!({
        "content": &content,
        "structuredContent": &structured,
        "isError": is_error
    });
    Ok(projected)
}

fn enforce_mcp_response_budget(response: Value) -> Result<Value, Box<dyn Error>> {
    let response_bytes = serde_json::to_vec(&response)?.len().saturating_add(1);
    if response_bytes <= MAX_MCP_RESPONSE_BYTES {
        return Ok(response);
    }

    let id = response.get("id").cloned().unwrap_or(Value::Null);
    Ok(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32000,
            "message": format!(
                "MCP response size {response_bytes} bytes exceeds limit {MAX_MCP_RESPONSE_BYTES} bytes"
            )
        }
    }))
}

pub(crate) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    limit: usize,
) -> io::Result<Option<String>> {
    let mut bytes = Vec::with_capacity(8192.min(limit));
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return if bytes.is_empty() {
                Ok(None)
            } else {
                String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
            };
        }
        let take = buffer
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|index| index + 1)
            .unwrap_or(buffer.len());
        if bytes.len().saturating_add(take) > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("MCP request exceeds {limit} bytes"),
            ));
        }
        bytes.extend_from_slice(&buffer[..take]);
        reader.consume(take);
        if bytes.last() == Some(&b'\n') {
            return String::from_utf8(bytes)
                .map(Some)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
        }
    }
}

fn discard_until_newline<R: BufRead>(reader: &mut R) -> io::Result<()> {
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(());
        }
        if let Some(index) = buffer.iter().position(|byte| *byte == b'\n') {
            reader.consume(index + 1);
            return Ok(());
        }
        let length = buffer.len();
        reader.consume(length);
    }
}

fn mcp_capability_facts(
    gateway: &CapabilityGateway,
) -> Result<Vec<crate::skill::resolver::CapabilityFact>, Box<dyn Error>> {
    Ok(gateway
        .list_capabilities(&mcp_invocation_context())?
        .into_iter()
        .map(|descriptor| crate::skill::resolver::CapabilityFact {
            id: descriptor.id,
            version: descriptor.version,
            source: descriptor.source,
        })
        .collect())
}

fn mcp_registry_generation(gateway: &CapabilityGateway) -> Result<String, Box<dyn Error>> {
    let context = mcp_invocation_context();
    let capabilities = gateway
        .list_capabilities(&context)
        .map_err(|error| format!("list capabilities for MCP registry generation: {error}"))?;
    let mut hasher = Sha256::new();
    hasher.update(crate::help::catalog(&capabilities)?.generation.as_bytes());
    for capability in &capabilities {
        // Hash the contract fields individually. This preserves changes to
        // a Schema while avoiding construction of one large registry JSON
        // value on every watcher tick.
        let schema = serde_json::to_vec(&capability.input_schema)?;
        for field in [
            capability.id.as_bytes(),
            capability.version.as_bytes(),
            capability.name.as_bytes(),
            capability.description.as_bytes(),
            capability.risk_level.as_bytes(),
            capability.source.as_bytes(),
            capability.contract_source.as_bytes(),
            capability
                .contract_generation
                .as_deref()
                .unwrap_or_default()
                .as_bytes(),
            capability.execution_mode.as_bytes(),
            capability.idempotency.as_bytes(),
            capability.retry_policy.as_bytes(),
            capability.concurrency.as_bytes(),
            capability
                .required_scope
                .as_deref()
                .unwrap_or_default()
                .as_bytes(),
            capability
                .dashboard_route
                .as_deref()
                .unwrap_or_default()
                .as_bytes(),
            schema.as_slice(),
        ] {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field);
        }
        hasher.update([capability.supports_progress as u8]);
        hasher.update([capability.supports_cancel as u8]);
        hasher.update([capability.approval_required as u8]);
        hasher.update([capability.dashboard_provider as u8]);
        hasher.update(capability.availability.as_str().as_bytes());
    }
    let facts = capabilities
        .iter()
        .map(|descriptor| crate::skill::resolver::CapabilityFact {
            id: descriptor.id.clone(),
            version: descriptor.version.clone(),
            source: descriptor.source.clone(),
        })
        .collect::<Vec<_>>();
    let prompts = crate::skill::mcp_prompts_json(VERSION, &facts)
        .map_err(|error| format!("build MCP prompt catalog: {error}"))?;
    let resources = crate::skill::mcp_resources_json(VERSION, &facts)
        .map_err(|error| format!("build MCP resource catalog: {error}"))?;
    hasher.update(serde_json::to_vec(&prompts)?);
    hasher.update(serde_json::to_vec(&resources)?);
    let expert_prompts = crate::expert::mcp_prompts_json()
        .map_err(|error| format!("build MCP expert prompt catalog: {error}"))?;
    hasher.update(serde_json::to_vec(&expert_prompts)?);
    Ok(format!("sha256:{:x}", hasher.finalize()))
}

fn parse_tool_cursor(params: &Value) -> Result<usize, Box<dyn Error>> {
    let Some(cursor) = params.get("cursor") else {
        return Ok(0);
    };
    let cursor = cursor
        .as_str()
        .ok_or("tools/list cursor must be a string")?;
    let offset = cursor
        .strip_prefix("offset:")
        .map(str::to_string)
        .or_else(|| {
            cursor
                .strip_prefix("generation:")
                .and_then(|value| value.rsplit_once("|offset:"))
                .map(|(_, offset)| offset.to_string())
        })
        .ok_or("invalid tools/list cursor")?
        .parse::<usize>()
        .map_err(|_| "invalid tools/list cursor")?;
    Ok(offset)
}

fn format_tool_cursor(generation: &str, offset: usize) -> String {
    format!("generation:{generation}|offset:{offset}")
}

fn validate_tool_cursor(
    params: &Value,
    generation: &str,
    legacy_offset: usize,
) -> Result<usize, Box<dyn Error>> {
    let Some(cursor) = params.get("cursor").and_then(Value::as_str) else {
        return Ok(legacy_offset);
    };
    if let Some((cursor_generation, offset)) = cursor
        .strip_prefix("generation:")
        .and_then(|value| value.rsplit_once("|offset:"))
    {
        if cursor_generation != generation {
            return Err("tools/list cursor is stale; request the first page again".into());
        }
        return offset
            .parse::<usize>()
            .map_err(|_| "invalid tools/list cursor".into());
    }
    // Accept old offset cursors for one compatibility cycle.
    Ok(legacy_offset)
}

fn mcp_annotations(capability: &crate::capability::types::CapabilityDescriptor) -> Value {
    let id = capability.id.to_ascii_lowercase();
    let destructive = ["delete", "remove", "cancel", "detach", "revoke", "disable"]
        .iter()
        .any(|marker| id.contains(marker));
    let idempotent = matches!(capability.idempotency.as_str(), "safe" | "conditional");
    json!({
        // Standard MCP ToolAnnotations used by clients for confirmation and
        // retry UX. HiMind-specific fields remain alongside them so clients
        // can render mode/source/version without another discovery request.
        "title": capability.name,
        "readOnlyHint": capability.risk_level == "read_only",
        "destructiveHint": destructive,
        "idempotentHint": idempotent,
        "openWorldHint": capability.availability != crate::capability::types::CapabilityAvailability::Local,
        "version": capability.version,
        "availability": capability.availability,
        "riskLevel": capability.risk_level,
        "source": capability.source,
        "contractSource": capability.contract_source,
        "contractGeneration": capability.contract_generation,
        "executionMode": capability.execution_mode,
        "supportsProgress": capability.supports_progress,
        "supportsCancel": capability.supports_cancel,
        "idempotency": capability.idempotency,
        "retryPolicy": capability.retry_policy,
        "concurrency": capability.concurrency,
        "approvalRequired": capability.approval_required,
        "requiredScope": capability.required_scope,
        "dashboardRoute": capability.dashboard_route
    })
}

fn negotiate_protocol_version(params: &Value) -> &'static str {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or_default();
    SUPPORTED_PROTOCOL_VERSIONS
        .iter()
        .copied()
        .find(|version| *version == requested)
        .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0])
}

fn mcp_invocation_context() -> InvocationContext {
    mcp_invocation_context_for_client(mcp_configured_client_id(), "")
}

fn mcp_invocation_context_for_session(session: &McpSessionState) -> InvocationContext {
    let client_id = if session.ai_client_id.trim().is_empty() {
        mcp_configured_client_id()
    } else {
        session.ai_client_id.clone()
    };
    mcp_invocation_context_for_client(client_id, &session.device_id)
}

fn mcp_invocation_context_for_client(client_id: String, device_id: &str) -> InvocationContext {
    let principal_client_id = client_id
        .strip_prefix("mcp:")
        .unwrap_or(client_id.as_str())
        .to_string();
    InvocationContext::new(
        InvocationSource::Mcp,
        format!("ai-client:{principal_client_id}"),
    )
    .with_ai_client_id(if client_id.starts_with("mcp:") {
        client_id
    } else {
        format!("mcp:{client_id}")
    })
    .with_device_id(device_id.to_string())
    .with_trusted_workspace(
        std::env::var("HIMIND_AI_WORKSPACE")
            .ok()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default()
            }),
    )
}

fn mcp_configured_client_id() -> String {
    std::env::var("HIMIND_AI_CLIENT_ID")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| {
            crate::agent_core_contracts::external_ai_client_id("mcp", &value, "")
                .strip_prefix("mcp:")
                .unwrap_or("mcp-client")
                .to_string()
        })
        .unwrap_or_else(|| "mcp-client".to_string())
}

fn mcp_client_id_from_initialize(params: &Value) -> String {
    let configured = mcp_configured_client_id();
    if configured != "mcp-client" {
        return configured;
    }
    mcp_client_id_from_client_info(params)
}

fn mcp_client_id_from_client_info(params: &Value) -> String {
    let client_info = params.get("clientInfo").unwrap_or(&Value::Null);
    let name = client_info
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let version = client_info
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = crate::agent_core_contracts::external_ai_client_id("mcp", name, version);
    if id.is_empty() {
        "mcp-client".to_string()
    } else {
        id.strip_prefix("mcp:").unwrap_or(&id).to_string()
    }
}

fn write_message(writer: &mut impl Write, value: &Value) -> Result<(), Box<dyn Error>> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        enforce_mcp_response_budget, handle_request, handle_request_with_session,
        mcp_client_id_from_client_info, mcp_error_code, mcp_invocation_context_for_session,
        mcp_registry_generation, mcp_tool_call_error, mcp_tool_call_result,
        negotiate_protocol_version, parse_default_activation_ids, parse_tool_cursor,
        spawn_registry_watcher_with_interval, McpServer, McpServerAction, McpSessionState,
        MAX_MCP_RESPONSE_BYTES, MCP_INSTRUCTIONS, MCP_MARKET_INSTRUCTIONS,
    };
    use crate::api::oauth::AgentAccessToken;
    use crate::business_integration::{BusinessCapabilityContract, BusinessCatalogSnapshot};
    use crate::capability::service::CapabilityGateway;
    use crate::store::types::LocalWorkerStatus;
    use crate::Options;
    use serde_json::{json, Value};
    use std::collections::BTreeSet;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    struct EnvironmentRestore {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvironmentRestore {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }

        fn remove(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, previous }
        }
    }

    impl Drop for EnvironmentRestore {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn copy_directory(source: &Path, destination: &Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(destination)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            let target = destination.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_directory(&entry.path(), &target)?;
            } else {
                std::fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }

    fn git(workspace: &Path, args: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
        let mut command = Command::new("git");
        #[cfg(windows)]
        command.args(["-c", "core.longpaths=true"]);
        let output = command.args(args).current_dir(workspace).output()?;
        if !output.status.success() {
            return Err(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(())
    }

    fn initialize_client(gateway: &CapabilityGateway, name: &str) -> McpSessionState {
        let mut session = McpSessionState::default();
        let initialized = handle_request_with_session(
            gateway,
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "clientInfo": {"name": name, "version": "1.0.0"}
            }),
            &mut session,
        )
        .unwrap();
        assert_eq!(initialized["serverInfo"]["name"], "himind-agent");
        session
    }

    fn activate_for_client(
        gateway: &CapabilityGateway,
        session: &mut McpSessionState,
        query: &str,
    ) {
        let activated = handle_request_with_session(
            gateway,
            "tools/call",
            json!({
                "name": "system.capability.activate",
                "arguments": {"query": query}
            }),
            session,
        )
        .unwrap();
        assert_eq!(activated["isError"], false, "{activated}");
    }

    fn call_tool(
        gateway: &CapabilityGateway,
        session: &mut McpSessionState,
        name: &str,
        arguments: Value,
    ) -> Value {
        handle_request_with_session(
            gateway,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
            session,
        )
        .unwrap()
    }

    fn call_tool_with_user_approval(
        gateway: &CapabilityGateway,
        approval_manager: Arc<crate::approval::manager::ApprovalManager>,
        session: &mut McpSessionState,
        name: &str,
        arguments: Value,
    ) -> Value {
        let control_name = name.to_string();
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watcher_finished = Arc::clone(&finished);
        let watcher = thread::spawn(move || {
            while !watcher_finished.load(Ordering::Relaxed) {
                for request in approval_manager.list_pending() {
                    if request.request_type == control_name {
                        let _ = approval_manager.respond(&request.id, true);
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        let result = call_tool(gateway, session, name, arguments);
        finished.store(true, Ordering::Relaxed);
        watcher.join().unwrap();
        result
    }

    fn cross_client_mission_e2e_body() {
        let _env_lock = crate::store::paths::test_env_lock();
        let target_root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
        let root = target_root.join("test-fixtures").join(format!(
            "himind-mission-cross-client-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = root.join("home");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();

        let _home = EnvironmentRestore::set("HIMIND_AGENT_HOME", &home);
        let _profile = EnvironmentRestore::set("HIMIND_AGENT_PROFILE", "development");
        let _fixture = EnvironmentRestore::set("HIMIND_WORKFLOW_RUNTIME_FIXTURE", "1");
        let _client_id = EnvironmentRestore::remove("HIMIND_AI_CLIENT_ID");
        let _default_activate = EnvironmentRestore::remove("HIMIND_MCP_DEFAULT_ACTIVATE");
        crate::expert::save(crate::expert::ExpertDraftInput {
            id: "com.himind.expert.fixture-auditor".to_string(),
            name: "Fixture auditor".to_string(),
            author: "HiMind test".to_string(),
            categories: vec!["verification".to_string()],
            version: "1.0.0".to_string(),
            description: "Deterministic Expert used by the cross-client Mission test".to_string(),
            supported_clients: vec!["codex".to_string(), "claude-code".to_string()],
            skill_refs: Vec::new(),
            workflow_refs: Vec::new(),
            capability_refs: Vec::new(),
            instructions: "执行确定性验证，保留宿主证据，不自行扩大任务范围。".to_string(),
            output_contract: Default::default(),
            harness: Default::default(),
        })
        .unwrap();

        git(&workspace, &["init"]).unwrap();
        std::fs::write(
            workspace.join("README.md"),
            "cross-client mission e2e
",
        )
        .unwrap();
        git(&workspace, &["add", "README.md"]).unwrap();
        git(
            &workspace,
            &[
                "-c",
                "user.name=HiMind Test",
                "-c",
                "user.email=test@himind.local",
                "commit",
                "-m",
                "initial",
            ],
        )
        .unwrap();

        let package_source = root.join("fixture-workflow");
        copy_directory(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/workflows/ui-craft-team"),
            &package_source,
        )
        .unwrap();
        let workflow_json_path = package_source.join("workflow.json");
        let mut workflow_json: Value =
            serde_json::from_slice(&std::fs::read(&workflow_json_path).unwrap()).unwrap();
        workflow_json["supported_runtimes"]
            .as_array_mut()
            .unwrap()
            .push(json!("himind.fixture"));
        std::fs::write(
            &workflow_json_path,
            serde_json::to_vec_pretty(&workflow_json).unwrap(),
        )
        .unwrap();
        let workflow_store = crate::workflow::WorkflowStore::new(home.join("workflows"));
        let installed = workflow_store
            .install_from_directory(&package_source)
            .unwrap();
        let digest = crate::workflow::package_digest(&installed.package.source_root).unwrap();

        let mut options = Options::from_env();
        options.set_api_base("http://127.0.0.1:9");
        options.set_mode(crate::app::runtime_mode::AgentMode::Connected);
        options.state_path = home.join("data").join("agent-state.json");
        let approval_manager = Arc::new(crate::approval::manager::ApprovalManager::new());
        let gateway = CapabilityGateway::new_with_approval_manager(
            options,
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
            Arc::clone(&approval_manager),
        );

        let plan = json!({
            "summary": "cross-client deterministic verification",
            "tasks": [{
                "id": "smoke",
                "title": "Fixture implementation",
                "objective": "Use the enabled deterministic fixture runtime",
                "depends_on": [],
                "read_paths": ["."],
                "write_paths": [".himind-workflow-fixture"],
                "acceptance_criteria": ["fixture writes its state file"],
                "required_checks": ["git diff --check"],
                "execution": {
                    "executor": "himind.builtin",
                    "model": "",
                    "role_id": "ui.auditor",
                    "service_id": ""
                },
                "repair_of": ""
            }],
            "required_acceptance": ["fixture writes its state file"],
            "budget": {"max_rounds": 4, "max_minutes": 10, "max_repair_attempts": 0}
        });
        let handoff_input = json!({
            "idempotency_key": "codex:cross-client:smoke",
            "source_client": "codex",
            "source_reference": "thread:cross-client",
            "source_message_refs": ["message:1"],
            "context_summary": "isolated cross-client mission test",
            "title": "Cross-client collaboration mission",
            "objective": "Verify handoff, assignment, confirmation, host execution and shared query",
            "workspace": {
                "root": workspace.to_string_lossy(),
                "read_scope": ["."],
                "write_scope": [".himind-workflow-fixture"]
            },
            "acceptance_criteria": ["fixture writes its state file"],
            "workflow": {
                "workflow_id": installed.package.id,
                "workflow_version": installed.package.version,
                "workflow_sha256": digest,
                "entrypoint": "full"
            },
            "plan_mode": "imported",
            "imported_plan": plan
        });

        let mut codex = initialize_client(&gateway, "Codex");
        activate_for_client(&gateway, &mut codex, "mission.");
        let denied = call_tool(
            &gateway,
            &mut codex,
            "mission.handoff.create",
            handoff_input.clone(),
        );
        assert_eq!(denied["isError"], true, "{denied}");
        assert!(crate::mission::MissionStore::open_default()
            .unwrap()
            .list(10)
            .unwrap()
            .is_empty());

        let created = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut codex,
            "mission.handoff.create",
            handoff_input.clone(),
        );
        assert_eq!(created["isError"], false, "{created}");
        let mission = created["structuredContent"].clone();
        let mission_id = mission["mission_id"].as_str().unwrap().to_string();
        assert_eq!(mission["status"], "awaiting_assignment");

        let replayed = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut codex,
            "mission.handoff.create",
            handoff_input.clone(),
        );
        assert_eq!(replayed["isError"], false, "{replayed}");
        assert_eq!(replayed["structuredContent"]["mission_id"], mission_id);
        let mut conflicting = handoff_input;
        conflicting["objective"] = json!("different request under the same idempotency key");
        let conflict = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut codex,
            "mission.handoff.create",
            conflicting,
        );
        assert_eq!(conflict["isError"], true, "{conflict}");

        let mut claude = initialize_client(&gateway, "Claude Code");
        activate_for_client(&gateway, &mut claude, "mission.");
        let options_result = call_tool(
            &gateway,
            &mut claude,
            "mission.assignment.options",
            json!({"mission_id": mission_id}),
        );
        assert_eq!(options_result["isError"], false, "{options_result}");
        assert!(options_result["structuredContent"]["roles"]
            .as_array()
            .is_some_and(|roles| roles.iter().any(|role| role["role_id"] == "ui.auditor")));
        let selected_expert = options_result["structuredContent"]["experts"]
            .as_array()
            .and_then(|experts| experts.first())
            .cloned()
            .expect("fixture Mission must expose an installed Expert");
        let assignment_roles = options_result["structuredContent"]["roles"]
            .as_array()
            .expect("fixture Mission must expose workflow roles")
            .iter()
            .map(|role| {
                json!({
                    "expert": {
                        "expert_id": selected_expert["id"],
                        "expert_version": selected_expert["version"],
                        "expert_digest": selected_expert["digest"]
                    },
                    "role_id": role["role_id"],
                    "label": role["label"],
                    "executor": "himind.fixture",
                    "service_id": "",
                    "model": ""
                })
            })
            .collect::<Vec<_>>();
        let mut incomplete_assignment_roles = assignment_roles.clone();
        incomplete_assignment_roles.pop();
        let incomplete_assignment = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut claude,
            "mission.assignment.apply",
            json!({
                "mission_id": mission_id,
                "input": {
                    "roles": incomplete_assignment_roles,
                    "task_roles": [{"task_id": "smoke", "role_id": "ui.auditor"}],
                    "applied_by": "second-client",
                    "recommended": false
                }
            }),
        );
        assert_eq!(
            incomplete_assignment["isError"], true,
            "every fixed workflow slot must be assigned: {incomplete_assignment}"
        );
        let missing_task_mapping = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut claude,
            "mission.assignment.apply",
            json!({
                "mission_id": mission_id,
                "input": {
                    "roles": assignment_roles.clone(),
                    "task_roles": [],
                    "applied_by": "second-client",
                    "recommended": false
                }
            }),
        );
        assert_eq!(
            missing_task_mapping["isError"], true,
            "every imported task must map to an assigned slot: {missing_task_mapping}"
        );
        let mut invalid_assignment_roles = assignment_roles.clone();
        invalid_assignment_roles[0]["service_id"] = json!("service-not-in-directory");
        let rejected_binding = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut claude,
            "mission.assignment.apply",
            json!({
                "mission_id": mission_id,
                "input": {
                    "roles": invalid_assignment_roles,
                    "task_roles": [{"task_id": "smoke", "role_id": "ui.auditor"}],
                    "applied_by": "second-client",
                    "recommended": false
                }
            }),
        );
        assert_eq!(
            rejected_binding["isError"], true,
            "invalid catalog binding must be rejected: {rejected_binding}"
        );
        let assigned = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut claude,
            "mission.assignment.apply",
            json!({
                "mission_id": mission_id,
                "input": {
                    "roles": assignment_roles,
                    "task_roles": [{"task_id": "smoke", "role_id": "ui.auditor"}],
                    "applied_by": "second-client",
                    "recommended": false
                }
            }),
        );
        assert_eq!(assigned["isError"], false, "{assigned}");
        assert_eq!(
            assigned["structuredContent"]["status"],
            "awaiting_confirmation"
        );

        let store = crate::mission::MissionStore::open_default().unwrap();
        let ready_to_confirm = store.get(&mission_id).unwrap();
        let confirm_input = json!({
            "mission_id": mission_id,
            "plan_sha256": ready_to_confirm.plan_sha256,
            "selected_task_ids": ["smoke"],
            "approved_paths": [".himind-workflow-fixture"],
            "approved_absolute_read_paths": [],
            "approved_absolute_write_paths": [],
            "confirmed_by": "second-client"
        });
        let unapproved_confirmation = call_tool(
            &gateway,
            &mut claude,
            "mission.plan.confirm",
            confirm_input.clone(),
        );
        assert_eq!(
            unapproved_confirmation["isError"], true,
            "{unapproved_confirmation}"
        );
        assert_eq!(
            store.get(&mission_id).unwrap().status,
            crate::mission::MissionStatus::AwaitingConfirmation
        );
        let confirmed = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut claude,
            "mission.plan.confirm",
            confirm_input,
        );
        assert_eq!(confirmed["isError"], false, "{confirmed}");
        assert_eq!(confirmed["structuredContent"]["status"], "active");
        let confirmed: crate::mission::MissionView =
            serde_json::from_value(confirmed["structuredContent"].clone()).unwrap();
        assert_eq!(confirmed.status, crate::mission::MissionStatus::Active);

        // The same host recovery works across clients; a model cannot assert
        // its own permission approval or bypass the environment wait with resume.
        store
            .suspend_runtime(
                &mission_id,
                "smoke",
                &json!({"code":"runtime_workspace_blocked"}),
            )
            .unwrap();
        activate_for_client(&gateway, &mut codex, "workspace.runtime.");
        activate_for_client(&gateway, &mut claude, "workspace.runtime.");
        let diagnosis = call_tool(
            &gateway,
            &mut codex,
            "workspace.runtime.check",
            json!({"workspace":workspace.to_string_lossy()}),
        );
        assert_eq!(diagnosis["isError"], false, "{diagnosis}");
        let resolve_input = json!({"workspace":workspace.to_string_lossy(),
            "expected_fingerprint":diagnosis["structuredContent"]["fingerprint"],
            "action":"files_only","mission_id":mission_id,"expected_plan_sha256":confirmed.plan_sha256});
        let denied = call_tool(
            &gateway,
            &mut codex,
            "workspace.runtime.resolve",
            resolve_input.clone(),
        );
        assert_eq!(denied["isError"], true, "{denied}");
        assert_eq!(
            store.get(&mission_id).unwrap().status,
            crate::mission::MissionStatus::Waiting
        );
        let resolved = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut claude,
            "workspace.runtime.resolve",
            resolve_input,
        );
        assert_eq!(resolved["isError"], false, "{resolved}");
        assert_eq!(resolved["structuredContent"]["mission"]["status"], "active");
        assert_eq!(resolved["structuredContent"]["shell_verified"], false);
        assert!(store
            .runtime_files_only(&mission_id, &confirmed.plan_sha256)
            .unwrap());

        drop(codex);
        drop(claude);

        let supervisor_options = gateway.options().clone();
        let mut final_mission = confirmed;
        for _ in 0..4 {
            let errors =
                crate::app::mission_supervisor::scan_once(&gateway, &supervisor_options, &store)
                    .unwrap();
            assert!(errors.is_empty(), "supervisor errors: {errors:?}");
            final_mission = store.get(&mission_id).unwrap();
            if final_mission.status == crate::mission::MissionStatus::Completed {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            final_mission.status,
            crate::mission::MissionStatus::Completed,
            "{final_mission:#?}"
        );
        assert!(workspace
            .join(".himind-workflow-fixture/development.json")
            .is_file());

        let mut third_client = initialize_client(&gateway, "Qoder");
        activate_for_client(&gateway, &mut third_client, "mission.");
        let shared = call_tool(
            &gateway,
            &mut third_client,
            "mission.get",
            json!({"mission_id": mission_id}),
        );
        assert_eq!(shared["isError"], false, "{shared}");
        assert_eq!(shared["structuredContent"]["status"], "completed");
        assert_eq!(shared["structuredContent"]["mission_id"], mission_id);
        assert_eq!(
            shared["structuredContent"]["tasks"][0]["verification_passed"],
            true
        );

        let exported = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut third_client,
            "mission.workflow.export",
            json!({
                "mission_id": mission_id,
                "workflow_id": "com.himind.workflow.cross-client-smoke",
                "version": "1.0.0",
                "name": "Cross-client smoke workflow",
                "entrypoint": "start"
            }),
        );
        assert_eq!(exported["isError"], false, "{exported}");
        assert_eq!(exported["structuredContent"]["state"], "tested");
        assert_eq!(
            exported["structuredContent"]["package_id"],
            "com.himind.workflow.cross-client-smoke"
        );
        let candidate_path = exported["structuredContent"]["candidate_path"]
            .as_str()
            .unwrap();
        assert!(
            Path::new(candidate_path).is_file(),
            "export candidate was not persisted: {candidate_path}"
        );
        assert!(
            !candidate_path.contains(&mission_id),
            "export used the Mission ID as its package identity"
        );

        // An approved recovery still cannot revive a retired executor or alter
        // its Mission history. The positive path below uses an external executor.
        let retired_mission = store.create(&serde_json::from_value(json!({
            "title":"Retired recovery fixture", "workspace": {
                "root":workspace.to_string_lossy(), "read_scope":["."], "write_scope":[".himind-workflow-fixture"]
            }
        })).unwrap()).unwrap();
        let retired_plan = store
            .propose_plan(
                &retired_mission.mission_id,
                &serde_json::from_value(plan.clone()).unwrap(),
            )
            .unwrap();
        let retired_active = store
            .confirm_plan(
                &retired_mission.mission_id,
                &retired_plan.plan_sha256,
                &["smoke".into()],
                &[".himind-workflow-fixture".into()],
                &[],
                &[],
                "fixture-user",
            )
            .unwrap();
        store
            .suspend_runtime(
                &retired_mission.mission_id,
                "smoke",
                &json!({"code":"runtime_workspace_blocked"}),
            )
            .unwrap();
        let retired_before =
            serde_json::to_value(store.snapshot(&retired_mission.mission_id, 0).unwrap()).unwrap();
        activate_for_client(&gateway, &mut third_client, "workspace.runtime.");
        let retired_resolved = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut third_client,
            "workspace.runtime.resolve",
            json!({"workspace":workspace.to_string_lossy(),"action":"full_access",
                "mission_id":retired_mission.mission_id,"expected_plan_sha256":retired_active.plan_sha256}),
        );
        assert_eq!(retired_resolved["isError"], true, "{retired_resolved}");
        assert!(retired_resolved["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("BUILTIN_RUNTIME_RETIRED:"));
        assert_eq!(
            serde_json::to_value(store.snapshot(&retired_mission.mission_id, 0).unwrap()).unwrap(),
            retired_before
        );
        store
            .control(&retired_mission.mission_id, "cancel")
            .unwrap();

        // Full access is a Mission choice, not an ACL repair. Exercise the
        // actual cross-client approval route without a permission fingerprint.
        let full_mission = store.create(&serde_json::from_value(json!({
            "title":"Full access recovery fixture", "workspace": {
                "root":workspace.to_string_lossy(), "read_scope":["."], "write_scope":[".himind-workflow-fixture"]
            }
        })).unwrap()).unwrap();
        let mut external_plan = plan.clone();
        external_plan["tasks"][0]["execution"]["executor"] = json!("personal.codex");
        let full_plan = store
            .propose_plan(
                &full_mission.mission_id,
                &serde_json::from_value(external_plan).unwrap(),
            )
            .unwrap();
        let configured = call_tool(
            &gateway,
            &mut third_client,
            "mission.permission.set",
            json!({
                "mission_id":full_mission.mission_id,"expected_plan_sha256":full_plan.plan_sha256,"permission_mode":"full_access"
            }),
        );
        assert_eq!(configured["isError"], false, "{configured}");
        let configured_hash = configured["structuredContent"]["plan_sha256"]
            .as_str()
            .unwrap();
        assert_ne!(configured_hash, full_plan.plan_sha256);
        assert_eq!(
            configured["structuredContent"]["status"],
            "awaiting_confirmation"
        );
        assert!(store
            .confirm_plan(
                &full_mission.mission_id,
                &full_plan.plan_sha256,
                &["smoke".into()],
                &[".himind-workflow-fixture".into()],
                &[],
                &[],
                "fixture-user"
            )
            .is_err());
        // Recover a restricted task, so the action must change effective access.
        let restricted = call_tool(
            &gateway,
            &mut third_client,
            "mission.permission.set",
            json!({
                "mission_id":full_mission.mission_id,"expected_plan_sha256":configured_hash,"permission_mode":"workspace_write"
            }),
        );
        assert_eq!(restricted["isError"], false, "{restricted}");
        let full_active = store
            .confirm_plan(
                &full_mission.mission_id,
                restricted["structuredContent"]["plan_sha256"]
                    .as_str()
                    .unwrap(),
                &["smoke".into()],
                &[".himind-workflow-fixture".into()],
                &[],
                &[],
                "fixture-user",
            )
            .unwrap();
        store
            .suspend_runtime(
                &full_mission.mission_id,
                "smoke",
                &json!({"code":"runtime_workspace_blocked"}),
            )
            .unwrap();
        activate_for_client(&gateway, &mut third_client, "workspace.runtime.");
        let full_resolution = json!({"workspace":workspace.to_string_lossy(),"action":"full_access",
            "mission_id":full_mission.mission_id,"expected_plan_sha256":full_active.plan_sha256});
        let denied = call_tool(
            &gateway,
            &mut third_client,
            "workspace.runtime.resolve",
            full_resolution.clone(),
        );
        assert_eq!(denied["isError"], true, "{denied}");
        assert_eq!(
            store
                .runtime_mode(&full_mission.mission_id, &full_active.plan_sha256)
                .unwrap(),
            "default"
        );
        let mut fourth_client = initialize_client(&gateway, "Codex");
        activate_for_client(&gateway, &mut fourth_client, "workspace.runtime.");
        let full_resolved = call_tool_with_user_approval(
            &gateway,
            Arc::clone(&approval_manager),
            &mut fourth_client,
            "workspace.runtime.resolve",
            full_resolution,
        );
        assert_eq!(full_resolved["isError"], false, "{full_resolved}");
        assert_eq!(full_resolved["structuredContent"]["mode"], "full_access");
        assert_eq!(
            full_resolved["structuredContent"]["mission"]["status"],
            "active"
        );
        assert_eq!(
            full_resolved["structuredContent"]["permission_prepared"],
            false
        );
        assert!(full_resolved["structuredContent"]["repair"].is_null());
        assert_eq!(
            crate::mission::MissionStore::open_default()
                .unwrap()
                .runtime_mode(&full_mission.mission_id, &full_active.plan_sha256)
                .unwrap(),
            "full_access"
        );
        store.control(&full_mission.mission_id, "cancel").unwrap();
        drop(fourth_client);
        drop(third_client);
        drop(store);
        let reopened = crate::mission::MissionStore::new(home.join("mission-runs.sqlite3"));
        let persisted = reopened.get(&mission_id).unwrap();
        assert_eq!(persisted.status, crate::mission::MissionStatus::Completed);

        println!(
            "{}",
            serde_json::to_string(&json!({
                "result": "passed",
                "mission_id": mission_id,
                "clients": ["Codex", "Claude Code", "Qoder"],
                "states_seen": ["awaiting_assignment", "awaiting_confirmation", "active", "completed"],
                "plan_confirmed_through_mcp": true,
                "idempotent_replay": true,
                "conflicting_replay_rejected": true,
                "source_sessions_closed_before_execution": true,
                "restart_read_same_mission": true,
                "implementation_run_id": persisted.tasks[0].attempt_run_id,
                "verification_run_id": persisted.tasks[0].verification_run_id,
                "verification_passed": persisted.tasks[0].verification_passed,
            }))
            .unwrap()
        );
        drop(reopened);
        let _ = std::fs::remove_dir_all(root);
    }

    static TEST_GATEWAY_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_gateway() -> CapabilityGateway {
        test_gateway_for_mode(crate::app::runtime_mode::AgentMode::Connected)
    }

    fn test_gateway_for_mode(mode: crate::app::runtime_mode::AgentMode) -> CapabilityGateway {
        let mut options = Options::from_env();
        options.set_api_base("http://127.0.0.1:9");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default();
        let sequence = TEST_GATEWAY_COUNTER.fetch_add(1, Ordering::Relaxed);
        options.state_path = std::env::temp_dir().join(format!(
            "himind-agent-mcp-test-{}-{nonce}-{sequence}.json",
            std::process::id()
        ));
        options.set_mode(mode);
        CapabilityGateway::new(
            options,
            Arc::new(Mutex::new(LocalWorkerStatus {
                dashboard_worker_online: false,
                dashboard_agent_id: String::new(),
                dashboard_worker_error: String::new(),
                dashboard_worker_state: "not_applicable".to_string(),
                dashboard_worker_reason_code: "stdio_companion_gateway_only".to_string(),
                worker_transport: "stdio".to_string(),
                local_service_online: false,
                local_service_error: String::new(),
                distribution_update_available: false,
                distribution_update_version: String::new(),
                distribution_update_url: String::new(),
                distribution_update_sha256: String::new(),
                distribution_update_signature: String::new(),
                distribution_update_signature_key_id: String::new(),
                distribution_update_signature_algorithm: String::new(),
            })),
        )
    }

    #[test]
    fn workspace_session_mcp_reads_synthetic_native_history_end_to_end() {
        let _lock = crate::store::paths::test_env_lock();
        let root = std::env::current_dir()
            .unwrap()
            .join(".himind")
            .join(format!("session-mcp-fixture-{}", std::process::id()));
        let codex = root.join("codex");
        std::fs::create_dir_all(codex.join("sessions")).unwrap();
        let _agent = EnvironmentRestore::set("HIMIND_AGENT_HOME", root.join("agent"));
        let _source = EnvironmentRestore::set("CODEX_HOME", &codex);
        let records = [
            json!({"type":"session_meta","timestamp":"2026-11-16T10:00:00Z","payload":{"id":"synthetic-mcp","cwd":"G:/synthetic-unregistered"}}),
            json!({"type":"response_item","timestamp":"2026-11-16T10:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"实现合成配置"}]}}),
            json!({"type":"response_item","timestamp":"2026-11-16T10:10:00Z","payload":{"type":"message","role":"assistant","phase":"final","content":[{"type":"output_text","text":"合成配置已完成"}]}}),
        ];
        let path = codex.join("sessions/synthetic.jsonl");
        let bytes = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, &bytes).unwrap();
        let gateway = test_gateway();
        let mut session = initialize_client(&gateway, "history-fixture");
        activate_for_client(&gateway, &mut session, "workspace.session.");
        let result = call_tool(
            &gateway,
            &mut session,
            "workspace.session.list",
            json!({"scope":"unassigned","sources":["codex"]}),
        );
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["structuredContent"]["total"], 1);
        let request = json!({"sources":["codex"],"scope":"unassigned","from":"2026-11-16T00:00:00Z","to":"2026-11-17T00:00:00Z","limit":1});
        let one = call_tool(
            &gateway,
            &mut session,
            "workspace.session.activity",
            request.clone(),
        );
        assert_eq!(one["isError"], false, "{one}");
        assert_eq!(
            one["structuredContent"]["activities"][0]["session"]["native_id"],
            "synthetic-mcp"
        );
        let mut next = request;
        next["cursor"] = one["structuredContent"]["next_cursor"].clone();
        let two = call_tool(&gateway, &mut session, "workspace.session.activity", next);
        assert_eq!(two["isError"], false, "{two}");
        assert!(two["structuredContent"]["next_cursor"].is_null());
        assert_ne!(
            one["structuredContent"]["activities"][0]["message"]["id"],
            two["structuredContent"]["activities"][0]["message"]["id"]
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), bytes);
        if let Some(extension_root) = std::env::var_os("HIMIND_HISTORY_EXTENSIONS_FIXTURE") {
            let extension_root = PathBuf::from(extension_root);
            let collector = std::env::var_os("HIMIND_HISTORY_COLLECTOR_FIXTURE")
                .expect("collector fixture binary required");
            let worklog = std::env::var_os("HIMIND_HISTORY_WORKLOG_FIXTURE")
                .expect("worklog fixture binary required");
            let dispatch_gateway = Arc::new(test_gateway());
            let dispatch = Arc::new(move |id: &str, input: Value, call_id: &str| {
                let mut context = crate::capability::types::InvocationContext::new(
                    crate::capability::types::InvocationSource::Plugin,
                    "synthetic-worklog",
                );
                context.request_id = format!("work-log-test:{call_id}");
                dispatch_gateway
                    .invoke(&context, id, input)
                    .map_err(|e| e.to_string())
            });
            let broker = crate::capability::capability_broker::CapabilityBrokerSession::start(
                "com.himind.work-log-collector",
                "work-log.session.scan",
                "work-log-session-scan-test",
                &["workspace.session.activity".into()],
                vec![],
                Duration::from_secs(60),
                dispatch,
            )
            .unwrap()
            .unwrap();
            let run = |binary: &std::ffi::OsStr, method: &str, params: Value| {
                let mut process = Command::new(binary)
                    .env("HIMIND_CAPABILITY_BROKER_URL", &broker.url)
                    .env("HIMIND_CAPABILITY_BROKER_TOKEN", &broker.token)
                    .env(
                        "HIMIND_PLUGIN_DATA_ROOT",
                        root.join("extension-data").join("com.test.mcp-plugin"),
                    )
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let request = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
                writeln!(process.stdin.take().unwrap(), "{request}").unwrap();
                let output = process.wait_with_output().unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let response: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert!(response.get("error").is_none(), "{response}");
                response["result"].clone()
            };
            let material = run(
                &collector,
                "work-log.session.scan",
                json!({"backend":"agent","source":"codex","date":"2026-11-16","home":root.join("fixture-home"),"material_root":root.join("material")}),
            );
            let digest_schema: Value = serde_json::from_slice(
                &std::fs::read(
                    extension_root
                        .join("workflows/daily-work-log/artifacts/session-digest.schema.json"),
                )
                .unwrap(),
            )
            .unwrap();
            jsonschema::validator_for(&digest_schema)
                .unwrap()
                .validate(&material)
                .unwrap();
            assert_eq!(material["total"], 1);
            assert_eq!(material["entries"][0]["minutes"], 10);
            assert_eq!(material["entries"][0]["provider"], "agent");
            assert!(material["entries"][0]["evidence"].is_array());
            let params = json!({"log_root":root.join("worklog"),"resolve_projects":false,"entries":material["entries"]});
            let manifest: Value = serde_json::from_slice(
                &std::fs::read(extension_root.join("plugins/work-log/plugin.json")).unwrap(),
            )
            .unwrap();
            let schema = &manifest["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["id"] == "work-log.entry.upsert")
                .unwrap()["input_schema"];
            jsonschema::validator_for(schema)
                .unwrap()
                .validate(&params)
                .unwrap();
            run(&worklog, "work-log.entry.upsert", params.clone());
            run(&worklog, "work-log.entry.upsert", params);
            let read = run(
                &worklog,
                "work-log.entry.read",
                json!({"log_root":root.join("worklog"),"date":"2026-11-16"}),
            );
            assert_eq!(read["entries"].as_array().unwrap().len(), 1);
            assert_eq!(read["entries"][0]["minutes_method"], "message_intervals_v1");
            drop(broker);
        }
        drop(session);
        drop(gateway);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_session_tools_activate_for_history_consumers() {
        let gateway = test_gateway();
        let mut session = initialize_client(&gateway, "history-consumer");
        activate_for_client(&gateway, &mut session, "workspace.session.");
        let listing =
            handle_request_with_session(&gateway, "tools/list", json!({}), &mut session).unwrap();
        for operation in ["sources", "list", "messages", "activity"] {
            let name = format!("workspace.session.{operation}");
            let tool = listing["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["name"] == name)
                .unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
        }
        let invalid = call_tool(
            &gateway,
            &mut session,
            "workspace.session.activity",
            json!({"from":"invalid","to":"invalid"}),
        );
        assert_eq!(invalid["isError"], true);
    }

    #[test]
    fn initialize_uses_a_supported_requested_protocol_version() {
        assert_eq!(
            negotiate_protocol_version(&json!({ "protocolVersion": "2024-11-05" })),
            "2024-11-05"
        );
    }

    #[test]
    fn initialize_falls_back_to_the_latest_supported_protocol_version() {
        assert_eq!(
            negotiate_protocol_version(&json!({ "protocolVersion": "future-version" })),
            "2025-11-25"
        );
    }

    #[test]
    fn initialize_client_info_is_retained_for_run_attribution() {
        let session = McpSessionState {
            ai_client_id: mcp_client_id_from_client_info(&json!({
                "clientInfo": {"name": "Visual Studio Code", "version": "1.100.0"}
            })),
            device_id: "dev-mcp-test".to_string(),
            ..McpSessionState::default()
        };
        let context = mcp_invocation_context_for_session(&session);
        assert_eq!(context.principal, "ai-client:visual-studio-code@1.100.0");
        assert_eq!(context.ai_client_id, "mcp:visual-studio-code@1.100.0");
        assert_eq!(context.device_id, "dev-mcp-test");
    }

    #[test]
    fn initialize_instructions_identify_short_video_as_independent_local_workflow() {
        assert!(MCP_INSTRUCTIONS.contains("short.video.*"));
        assert!(MCP_INSTRUCTIONS.contains("Independent 模式完整可用"));
        assert!(MCP_INSTRUCTIONS.contains("不依赖 Dashboard"));
        assert!(MCP_INSTRUCTIONS.contains("Agent 本机审批策略"));
    }

    #[test]
    fn initialize_instructions_teach_market_discovery_before_giving_up() {
        let instructions = super::mcp_instructions();
        assert!(instructions.contains(MCP_MARKET_INSTRUCTIONS));
        assert!(instructions.contains("market.search"));
        assert!(instructions.contains("market.install.plan"));
        assert!(instructions.contains("market.install"));
        assert!(instructions.contains("模型不得代替用户批准"));
    }

    #[test]
    fn session_projection_keeps_bootstrap_small_and_requires_activation() {
        let gateway = test_gateway();
        let mut session = McpSessionState::default();
        let listed =
            handle_request_with_session(&gateway, "tools/list", json!({}), &mut session).unwrap();
        let tools = listed["tools"].as_array().unwrap();
        assert!(
            tools.len() <= 9,
            "bootstrap projection grew unexpectedly: {tools:?}"
        );
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "system.capability.search"));
        // 市场能力属于 Bootstrap：客户端装能力之前先要能看见市场，
        // 否则"缺能力"这件事只能靠人来解决。
        assert!(tools.iter().any(|tool| tool["name"] == "market.search"));
        assert!(tools.iter().any(|tool| tool["name"] == "market.installed"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "market.install.plan"));
        assert!(tools.iter().any(|tool| tool["name"] == "market.install"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "system.capability.describe"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "system.capability.activate"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "system.capability.invoke"));
        assert!(!tools
            .iter()
            .any(|tool| tool["name"] == "workbench.business.project.list"));
        assert!(!tools.iter().any(|tool| tool["name"] == "ai.client.import"));

        let blocked = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({ "name": "ai.client.import", "arguments": {} }),
            &mut session,
        )
        .unwrap();
        assert_eq!(blocked["isError"], true);
        assert!(blocked["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not active"));

        let activated = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({
                "name": "system.capability.activate",
                "arguments": { "ids": ["ai.client.list"] }
            }),
            &mut session,
        )
        .unwrap();
        assert_eq!(activated["isError"], false);
        assert_eq!(
            activated["structuredContent"]["activated"],
            json!(["ai.client.list"])
        );

        let listed =
            handle_request_with_session(&gateway, "tools/list", json!({}), &mut session).unwrap();
        assert!(listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "ai.client.list"));

        let called = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({
                "name": "system.capability.invoke",
                "arguments": { "id": "ai.client.list", "arguments": {} }
            }),
            &mut session,
        )
        .unwrap();
        assert_eq!(
            called["isError"], false,
            "dynamic capability call failed: {called}"
        );
    }

    #[test]
    fn default_projection_exposes_preactivated_abilities() {
        let gateway = test_gateway();
        let mut session = McpSessionState {
            default_activated: ["ai.client.list".to_string()].into_iter().collect(),
            ..McpSessionState::default()
        };
        let listed =
            handle_request_with_session(&gateway, "tools/list", json!({}), &mut session).unwrap();
        let names = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert!(
            names.contains(&"ai.client.list"),
            "preactivated capability must be projected: {names:?}"
        );
        assert!(
            !names.contains(&"workbench.business.project.list"),
            "unlisted capabilities must stay hidden: {names:?}"
        );
    }

    #[test]
    fn extension_activation_api_projects_local_contracts_without_auto_activating_candidates() {
        let _lock = crate::store::paths::test_env_lock();
        let root = std::env::temp_dir().join(format!("activation-mcp-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let _home = EnvironmentRestore::set("HIMIND_AGENT_HOME", &root);
        let gateway = test_gateway_for_mode(crate::app::runtime_mode::AgentMode::Independent);
        let mut session = McpSessionState::default();
        let ids = [
            "extension.plugin.candidate.activate",
            "extension.workflow.candidate.activate",
            "extension.activation.list",
            "extension.activation.rollback",
        ];
        let activation = call_tool(
            &gateway,
            &mut session,
            "system.capability.activate",
            json!({"ids":ids}),
        );
        assert_ne!(activation["isError"], true);
        let tools =
            handle_request_with_session(&gateway, "tools/list", json!({}), &mut session).unwrap();
        for id in ids {
            let tool = tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == id)
                .unwrap();
            assert_eq!(tool["annotations"]["availability"], "local");
            assert_eq!(
                tool["annotations"]["approvalRequired"],
                !id.ends_with(".list")
            );
        }
        let listed = call_tool(
            &gateway,
            &mut session,
            "extension.activation.list",
            json!({}),
        );
        assert_ne!(listed["isError"], true);
        assert_eq!(listed["structuredContent"]["activations"], json!([]));
        assert!(!root.join("plugin-development.json").exists());
        assert!(!root.join("workflows").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn default_activation_survives_registry_generation_change() {
        let gateway = test_gateway();
        let mut session = McpSessionState {
            default_activated: ["ai.client.list".to_string()].into_iter().collect(),
            ..McpSessionState::default()
        };
        session.synchronize_generation("sha256:one");
        gateway.replace_business_catalog_for_test(BusinessCatalogSnapshot::dashboard(
            "session-generation-two".into(),
            Vec::new(),
        ));
        session.synchronize_generation(&mcp_registry_generation(&gateway).unwrap());
        assert!(session.default_activated.contains("ai.client.list"));
        assert!(session.activated_capabilities.is_empty());
        let listed =
            handle_request_with_session(&gateway, "tools/list", json!({}), &mut session).unwrap();
        assert!(listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "ai.client.list"));
    }

    #[test]
    fn parse_default_activation_filters_unknown_ids() {
        let known = ["ai.client.list", "workbench.business.project.list"]
            .into_iter()
            .map(str::to_string)
            .collect::<BTreeSet<_>>();
        let parsed = parse_default_activation_ids(
            "workbench.business.project.list, ai.client.list , no.such.capability",
            &known,
        );
        assert_eq!(
            parsed,
            ["ai.client.list", "workbench.business.project.list"]
                .into_iter()
                .map(str::to_string)
                .collect::<BTreeSet<_>>()
        );
        assert!(parse_default_activation_ids("   ", &known).is_empty());
        assert!(parse_default_activation_ids("nothing.known,also.missing", &known).is_empty());
    }

    #[test]
    fn catalog_search_is_lightweight_and_describe_returns_schema() {
        let gateway = test_gateway();
        let mut session = McpSessionState::default();
        let search = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({
                "name": "system.capability.search",
                "arguments": { "query": "ai.client", "limit": 5 }
            }),
            &mut session,
        )
        .unwrap();
        assert_eq!(search["isError"], false);
        let item = &search["structuredContent"]["items"][0];
        assert!(item["schemaBytes"].as_u64().unwrap() > 0);
        assert!(item.get("inputSchema").is_none());

        let described = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({
                "name": "system.capability.describe",
                "arguments": { "id": "ai.client.import" }
            }),
            &mut session,
        )
        .unwrap();
        assert_eq!(described["isError"], false);
        assert!(described["structuredContent"]["inputSchema"]["properties"]["target"].is_object());
    }

    #[test]
    fn extension_toolchain_is_searchable_activatable_and_versioned() {
        let gateway = test_gateway();
        let mut session = McpSessionState::default();
        let search = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({
                "name": "system.capability.search",
                "arguments": { "query": "extension.plugin.scaffold", "limit": 10 }
            }),
            &mut session,
        )
        .unwrap();
        assert_eq!(search["isError"], false);
        assert!(search["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "extension.plugin.scaffold"));

        let described = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({
                "name": "system.capability.describe",
                "arguments": { "id": "extension.plugin.scaffold" }
            }),
            &mut session,
        )
        .unwrap();
        assert_eq!(described["isError"], false);
        assert_eq!(
            described["structuredContent"]["version"],
            crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION
        );

        let activated = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({
                "name": "system.capability.activate",
                "arguments": { "ids": ["extension.plugin.scaffold"] }
            }),
            &mut session,
        )
        .unwrap();
        assert_eq!(activated["isError"], false);
        let listed =
            handle_request_with_session(&gateway, "tools/list", json!({}), &mut session).unwrap();
        assert!(listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "extension.plugin.scaffold"));
    }

    #[test]
    fn registry_change_invalidates_old_session_activation_before_invoke() {
        let gateway = test_gateway();
        let mut session = McpSessionState::default();
        let listed =
            handle_request_with_session(&gateway, "tools/list", json!({}), &mut session).unwrap();
        let generation = listed["_meta"]["himind"]["registryGeneration"]
            .as_str()
            .unwrap()
            .to_string();
        let activated = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({
                "name": "system.capability.activate",
                "arguments": { "ids": ["ai.client.list"] }
            }),
            &mut session,
        )
        .unwrap();
        assert_eq!(activated["isError"], false);
        assert!(session.activated_capabilities.contains("ai.client.list"));

        gateway.replace_business_catalog_for_test(BusinessCatalogSnapshot::dashboard(
            "session-generation-two".into(),
            Vec::new(),
        ));
        let changed = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({
                "name": "system.capability.invoke",
                "arguments": { "id": "ai.client.list", "arguments": {} }
            }),
            &mut session,
        )
        .unwrap();
        assert_ne!(
            mcp_registry_generation(&gateway).unwrap(),
            generation,
            "the provider catalog change must produce a new MCP generation"
        );
        assert_eq!(changed["isError"], true);
        assert!(changed["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not active"));
        assert!(session.activated_capabilities.is_empty());
    }

    #[test]
    fn session_activation_is_invalidated_when_registry_generation_changes() {
        let mut session = McpSessionState {
            activated_capabilities: ["plugin.example.run".to_string()].into_iter().collect(),
            default_activated: ["workbench.business.exhibit.list".to_string()]
                .into_iter()
                .collect(),
            activation_generation: Some("sha256:one".to_string()),
            projection_changed: false,
            legacy_compatibility: false,
            ..McpSessionState::default()
        };
        session.synchronize_generation("sha256:two");
        assert!(session.activated_capabilities.is_empty());
        assert!(session
            .default_activated
            .contains("workbench.business.exhibit.list"));
        assert!(session.take_projection_changed());
        assert_eq!(session.activation_generation.as_deref(), Some("sha256:two"));
    }

    #[test]
    fn initialize_explains_stdio_worker_boundary_and_exhibit_id_rule() {
        let result = handle_request(
            &test_gateway(),
            "initialize",
            json!({ "protocolVersion": "2025-11-25" }),
        )
        .unwrap();
        let instructions = result["instructions"].as_str().unwrap();
        assert!(instructions.contains("dashboard_worker_state=not_applicable"));
        assert!(instructions.contains("workbench.business.exhibit.list"));
        assert!(instructions.contains("pid"));
        assert!(instructions.contains("EX-xxxx"));
        assert_eq!(result["_meta"]["himind"]["runtime"]["schemaVersion"], 1);
        assert_eq!(result["_meta"]["himind"]["runtime"]["transport"], "stdio");
        assert_eq!(
            result["_meta"]["himind"]["runtime"]["dashboardWorkerExpected"],
            false
        );
        assert_eq!(
            result["_meta"]["himind"]["runtime"]["dashboardWorkerReasonCode"],
            "stdio_companion_gateway_only"
        );
        assert_eq!(result["_meta"]["himind"]["runtime"]["mode"], "connected");
        assert_eq!(
            result["_meta"]["himind"]["runtime"]["controlPlane"]["enabled"],
            true
        );
    }

    #[test]
    fn initialize_reports_independent_mode_control_plane_state() {
        let result = handle_request(
            &test_gateway_for_mode(crate::app::runtime_mode::AgentMode::Independent),
            "initialize",
            json!({ "protocolVersion": "2025-11-25" }),
        )
        .unwrap();
        let runtime = &result["_meta"]["himind"]["runtime"];
        assert_eq!(runtime["mode"], "independent");
        assert_eq!(runtime["dashboardEnabled"], false);
        assert_eq!(runtime["controlPlane"]["enabled"], false);
        assert_eq!(runtime["dashboardWorkerExpected"], false);
    }

    #[test]
    fn tools_list_cursor_is_strict_and_forward_only() {
        assert_eq!(parse_tool_cursor(&json!({})).unwrap(), 0);
        assert_eq!(
            parse_tool_cursor(&json!({ "cursor": "offset:128" })).unwrap(),
            128
        );
        assert!(parse_tool_cursor(&json!({ "cursor": "128" })).is_err());
        assert!(parse_tool_cursor(&json!({ "cursor": 128 })).is_err());
    }

    #[test]
    fn protocol_errors_use_standard_json_rpc_codes() {
        assert_eq!(
            mcp_error_code("resources/read", "unsupported MCP method: resources/read"),
            -32601
        );
        assert_eq!(
            mcp_error_code("tools/list", "invalid tools/list cursor"),
            -32602
        );
        assert_eq!(
            mcp_error_code("tools/call", "MCP tool name is required"),
            -32602
        );
        assert_eq!(
            mcp_error_code("tools/call", "capability not found: example"),
            -32000
        );
    }

    #[test]
    fn registry_notifications_are_emitted_once_per_generation() {
        let (tx, rx) = mpsc::channel();
        tx.send("sha256:generation-1".to_string()).unwrap();
        let mut server = McpServer::new(test_gateway(), String::new());
        server.initialized = true;
        server.registry_updates = Some(rx);
        assert_eq!(server.poll_registry_notifications().unwrap().len(), 3);
        assert!(server.poll_registry_notifications().unwrap().is_empty());
    }

    #[test]
    fn transport_server_processes_json_without_stdio() {
        let mut server = McpServer::new(test_gateway(), String::new());
        let initialized = server
            .process_line(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"transport-test","version":"1"}}}"#,
            )
            .unwrap();
        match initialized {
            McpServerAction::Respond {
                response,
                notifications,
            } => {
                assert_eq!(response["id"], 1);
                assert!(response.get("error").is_none(), "{response}");
                assert_eq!(response["result"]["serverInfo"]["name"], "himind-agent");
                assert!(notifications.is_empty());
            }
            action => panic!("initialize must return a response, got {action:?}"),
        }
        assert!(matches!(
            server
                .process_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .unwrap(),
            McpServerAction::None
        ));
        let listed = server
            .process_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#)
            .unwrap();
        match listed {
            McpServerAction::Respond { response, .. } => {
                assert_eq!(response["id"], 2);
                assert!(response["result"]["tools"].is_array());
            }
            action => panic!("tools/list must return a response, got {action:?}"),
        }
    }

    #[test]
    fn business_integration_catalog_change_updates_mcp_discovery_call_and_notifications() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut options = Options::from_env();
        options.set_api_base(&format!(
            "http://127.0.0.1:{}",
            listener.local_addr().unwrap().port()
        ));
        options.set_mode(crate::app::runtime_mode::AgentMode::Connected);
        options.state_path = std::env::temp_dir().join(format!(
            "himind-mcp-catalog-change-{}-{}.json",
            std::process::id(),
            TEST_GATEWAY_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        *options.platform_access.write().unwrap() = Some(AgentAccessToken {
            token: "test-access-token".into(),
            expires_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                .saturating_add(3600),
            scope: "business.example.read".into(),
            user_id: "user-test".into(),
            agent_id: "agent-test".into(),
        });
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let initial_generation = mcp_registry_generation(&gateway).unwrap();

        gateway.replace_business_catalog_for_test(BusinessCatalogSnapshot::dashboard(
            "dashboard-generation-two".into(),
            vec![BusinessCapabilityContract {
                id: "business.example.lookup".into(),
                version: "1.1.0".into(),
                name: "查询示例".into(),
                description: "通过动态 Dashboard catalog 查询示例。".into(),
                risk_level: "read_only".into(),
                http_method: "GET".into(),
                scope: "business.example.read".into(),
                route: "/api/integrations/ai/business/examples/{example_id}".into(),
                input_schema: json!({
                    "type":"object",
                    "properties":{
                        "example_id":{"type":"string"},
                        "q":{"type":"string"}
                    },
                    "required":["example_id"],
                    "additionalProperties":false
                }),
                execution_mode: "sync".into(),
                supports_progress: false,
                supports_cancel: false,
                idempotency: "safe".into(),
                retry_policy: "safe".into(),
                concurrency: "parallel".into(),
                approval_required: false,
            }],
        ));

        // Keep the async watcher covered by its own notification test. Here we
        // verify the deterministic change itself, so a slow CI scheduler cannot
        // consume the watcher's initial probe before the catalog replacement.
        let changed_generation = mcp_registry_generation(&gateway).unwrap();
        assert_ne!(changed_generation, initial_generation);

        let listed = handle_request(&gateway, "tools/list", json!({})).unwrap();
        let tool = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "business.example.lookup")
            .expect("dynamic catalog capability must be discoverable");
        assert_eq!(tool["annotations"]["contractSource"], "dashboard:catalog");
        assert_eq!(
            tool["annotations"]["contractGeneration"],
            "dashboard-generation-two"
        );
        assert_eq!(
            tool["annotations"]["dashboardRoute"],
            "/api/integrations/ai/business/examples/{example_id}"
        );

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                assert!(read > 0, "request ended before HTTP headers");
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&request);
            assert!(request
                .starts_with("GET /api/integrations/ai/business/examples/one?q=hello HTTP/1.1"));
            assert!(request
                .to_ascii_lowercase()
                .contains("authorization: bearer test-access-token"));
            let body = br#"{"item":{"id":"one","name":"hello"}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        let called = handle_request(
            &gateway,
            "tools/call",
            json!({
                "name":"business.example.lookup",
                "arguments":{"example_id":"one","q":"hello"}
            }),
        )
        .unwrap();
        assert_eq!(
            called["isError"], false,
            "dynamic capability call failed: {called}"
        );
        assert_eq!(called["structuredContent"]["item"]["id"], "one");
        server.join().unwrap();

        let (tx, rx) = mpsc::channel();
        tx.send(changed_generation.clone()).unwrap();
        let mut server = McpServer::new(gateway.clone(), String::new());
        server.initialized = true;
        server.last_generation = Some(initial_generation);
        server.registry_updates = Some(rx);
        let notifications = server.poll_registry_notifications().unwrap();
        assert_eq!(notifications.len(), 3);
        assert_eq!(
            notifications[0]["method"],
            "notifications/tools/list_changed"
        );
        assert_eq!(
            notifications[0]["params"]["registryGeneration"],
            changed_generation
        );
    }

    #[test]
    fn help_prompts_share_read_only_catalog_and_rendering() {
        let gateway = test_gateway();
        let prompts = handle_request(&gateway, "prompts/list", json!({})).unwrap();
        let prompt = prompts["prompts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == "help:core:agent-health")
            .unwrap();
        assert_eq!(prompt["_meta"]["himind"]["sourceId"], "core");
        let preview = handle_request(
            &gateway,
            "prompts/get",
            json!({
                "name":"help:core:agent-health", "arguments":{}
            }),
        )
        .unwrap();
        assert_eq!(preview["messages"][0]["role"], "user");
        let rendered = gateway
            .invoke(
                &crate::capability::types::InvocationContext::tauri(),
                "system.help.render",
                json!({"id":"help:core:agent-health","arguments":{}}),
            )
            .unwrap();
        assert_eq!(rendered["executed"], false);
        assert_eq!(preview["messages"][0]["content"]["text"], rendered["text"]);
        assert!(handle_request(
            &gateway,
            "prompts/get",
            json!({
                "name":"help:core:agent-health", "arguments":{"undeclared":"x"}
            })
        )
        .is_err());
        // `prompts/get` uses the same Help resolver as system.help.render, but
        // must never turn a blocked guide into an actionable user prompt.
        let blocked = crate::help::mcp_prompt_get(&[], "help:core:agent-health", &json!({}));
        assert!(blocked
            .unwrap_err()
            .to_string()
            .contains("帮助任务当前不可用"));
    }

    #[test]
    fn optional_mcp_discovery_lists_are_empty_and_well_formed() {
        let gateway = test_gateway();
        let resources = handle_request(&gateway, "resources/list", json!({})).unwrap();
        assert!(resources["resources"].is_array());
        assert!(resources["_meta"]["himind"]["registryGeneration"]
            .as_str()
            .is_some());
        // 现在有两类模板：Skill 附属资料与 Workflow 运行详情。
        // 断言从「完全相等」改成「包含」：新增资源不该让这条用例天天改。
        let templates = handle_request(&gateway, "resources/templates/list", json!({})).unwrap();
        let items = templates["resourceTemplates"].as_array().unwrap();
        assert!(items
            .iter()
            .any(|item| item["uriTemplate"] == "himind://skill/{skill_id}/{path}"));
        assert!(
            items
                .iter()
                .any(|item| item["uriTemplate"] == "himind://run/{run_id}"),
            "运行资源模板必须暴露：客户端靠它发现可读的运行"
        );
        assert!(
            items
                .iter()
                .any(|item| item["uriTemplate"] == "himind://ui-audit-ledger"),
            "审查台账必须暴露：它是跨运行追踪的唯一入口"
        );
        assert_eq!(
            items.len(),
            3,
            "模板数量变化必须是有意的，不能顺手加一个没人用的"
        );
        let prompts = handle_request(&gateway, "prompts/list", json!({})).unwrap();
        assert!(prompts["prompts"].is_array());
    }

    #[test]
    fn downstream_tool_results_keep_standard_content_and_error_fields() {
        let response = mcp_tool_call_result(json!({
            "content": [{ "type": "text", "text": "downstream failed" }],
            "isError": true
        }))
        .unwrap();
        assert_eq!(response["isError"], true);
        assert_eq!(response["content"][0]["text"], "downstream failed");
    }

    #[test]
    fn large_artifact_pages_fit_the_serialized_mcp_result_budget() {
        let raw_bytes: usize = 8 * 1024 * 1024;
        let encoded_bytes = 4 * raw_bytes.div_ceil(3);
        let result = json!({
            "artifact": {
                "artifact_id": "artifact-budget-fixture",
                "kind": "video/mp4",
                "title": "Budget Fixture",
                "role": "final_video",
                "path": "E:/HiMind/fixtures/final.mp4",
                "size": raw_bytes,
                "sha256": "a".repeat(64),
                "project_id": "project-budget-fixture",
                "created_at": "2026-12-10T00:00:00Z",
                "renderer": "local",
                "ready": true,
                "quality_status": "passed",
                "quality_report": { "status": "passed", "checks": [] },
                "lineage": { "project_revision": 1, "timeline_revision": 1 }
            },
            "kind":"video/mp4",
            "size":raw_bytes,
            "offset":0,
            "next_offset":raw_bytes,
            "eof":true,
            "base64":"A".repeat(encoded_bytes)
        });

        let projected = mcp_tool_call_result(result).expect("8 MiB artifact page should fit");
        assert_eq!(
            projected["content"][0]["text"],
            "Large structured result is available in structuredContent."
        );
        assert_eq!(
            projected["structuredContent"]["base64"]
                .as_str()
                .unwrap()
                .len(),
            encoded_bytes
        );
        let structured_bytes = serde_json::to_vec(&projected["structuredContent"])
            .unwrap()
            .len();
        let projected_bytes = serde_json::to_vec(&projected).unwrap().len();
        let response = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": projected
        });
        let response =
            enforce_mcp_response_budget(response).expect("complete JSON-RPC response should fit");
        let response_bytes = serde_json::to_vec(&response).unwrap().len() + 1;
        let ipc_event = crate::mcp_ipc::ServiceEvent::Mcp {
            session_id: "budget-fixture-session".to_string(),
            request_id: 1,
            payload: response,
        };
        let mut ipc_frame = Vec::new();
        crate::mcp_ipc::write_frame(&mut ipc_frame, &ipc_event)
            .expect("8 MiB artifact page should fit the IPC response frame");
        let ipc_frame_bytes = ipc_frame.len();
        let ipc_frame_limit_bytes = 16 * 1024 * 1024;
        println!(
            "artifact_page_raw_bytes={raw_bytes} base64_bytes={encoded_bytes} structured_bytes={structured_bytes} mcp_result_bytes={projected_bytes} json_rpc_response_bytes={response_bytes} ipc_event_frame_bytes={ipc_frame_bytes} mcp_response_limit_bytes={MAX_MCP_RESPONSE_BYTES} ipc_frame_limit_bytes={ipc_frame_limit_bytes}"
        );
        assert!(response_bytes <= MAX_MCP_RESPONSE_BYTES);
        assert!(ipc_frame_bytes <= ipc_frame_limit_bytes);
    }

    #[test]
    fn complete_json_rpc_responses_above_the_wire_budget_are_rejected() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "payload": "A".repeat(MAX_MCP_RESPONSE_BYTES) }
        });
        let serialized_bytes = serde_json::to_vec(&response).unwrap().len() + 1;
        assert!(serialized_bytes > MAX_MCP_RESPONSE_BYTES);

        let bounded = enforce_mcp_response_budget(response).unwrap();
        assert_eq!(bounded["id"], 1);
        assert_eq!(
            bounded["error"]["message"],
            format!(
                "MCP response size {serialized_bytes} bytes exceeds limit {MAX_MCP_RESPONSE_BYTES} bytes"
            )
        );
        assert!(serde_json::to_vec(&bounded).unwrap().len() + 1 <= MAX_MCP_RESPONSE_BYTES);
    }

    #[test]
    fn structured_mcp_results_above_the_wire_budget_are_rejected() {
        let result = json!({
            "base64":"A".repeat(MAX_MCP_RESPONSE_BYTES + 1)
        });
        let error = mcp_tool_call_result(result).unwrap_err().to_string();
        assert!(error.contains("MCP structured result size"));
        assert!(error.contains("exceeds response limit 12582912 bytes"));
    }

    #[test]
    fn expert_list_is_a_valid_mcp_result_through_both_invocation_routes() {
        let gateway = test_gateway();
        let id = "extension.expert.list";
        let mut session = McpSessionState {
            default_activated: [id.to_string()].into_iter().collect(),
            ..McpSessionState::default()
        };
        let direct = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({ "name": id, "arguments": {} }),
            &mut session,
        )
        .unwrap();
        assert_eq!(direct["isError"], false, "{direct}");
        let raw: Value =
            serde_json::from_str(direct["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(raw.is_array(), "{raw}");
        assert_eq!(direct["structuredContent"], json!({ "result": raw }));
        let wrapped = handle_request_with_session(
            &gateway,
            "tools/call",
            json!({ "name": "system.capability.invoke", "arguments": { "id": id, "arguments": {} } }),
            &mut session,
        )
        .unwrap();
        assert_eq!(wrapped, direct);
    }

    #[test]
    fn structured_authoring_errors_survive_mcp_tool_projection() {
        let error = crate::extension_authoring::blocked_error(
            "plugin",
            vec![crate::extension_authoring::blocker(
                "extension_workspace_unbound",
                "workspace",
                "当前 AI 工作区仍是 Agent 主目录",
                "调用 extension.workspace.bind",
                true,
            )],
            Vec::new(),
            vec!["调用 extension.workspace.bind 后重试".to_string()],
        );
        let response = mcp_tool_call_error(error.as_ref());
        assert_eq!(response["isError"], true);
        assert_eq!(response["structuredContent"]["state"], "blocked");
        assert_eq!(
            response["structuredContent"]["blockers"][0]["code"],
            "extension_workspace_unbound"
        );
    }

    #[test]
    fn tools_list_exposes_the_builtin_knowledge_search_capability() {
        let result = handle_request(&test_gateway(), "tools/list", json!({})).unwrap();
        let tools = result["tools"].as_array().unwrap();
        let knowledge = tools
            .iter()
            .find(|tool| tool["name"] == "workbench.knowledge.search")
            .expect("workbench.knowledge.search must be discoverable through MCP");
        assert_eq!(knowledge["inputSchema"]["required"], json!(["query"]));
        assert!(knowledge["description"]
            .as_str()
            .unwrap()
            .contains("不调用 HiMind 模型"));
    }

    #[test]
    fn tools_list_exposes_exhibit_route_id_contract() {
        let result = handle_request(&test_gateway(), "tools/list", json!({})).unwrap();
        let tools = result["tools"].as_array().unwrap();
        let list = tools
            .iter()
            .find(|tool| tool["name"] == "workbench.business.exhibit.list")
            .expect("workbench.business.exhibit.list must be discoverable");
        assert!(list["description"].as_str().unwrap().contains("pid"));
        let get = tools
            .iter()
            .find(|tool| tool["name"] == "workbench.business.exhibit.get")
            .expect("workbench.business.exhibit.get must be discoverable");
        assert!(
            get["inputSchema"]["properties"]["exhibit_id"]["description"]
                .as_str()
                .unwrap()
                .contains("EX-0021")
        );
    }

    #[test]
    fn exhibit_display_number_is_rejected_before_dashboard_authentication() {
        let result = handle_request(
            &test_gateway(),
            "tools/call",
            json!({
                "name": "workbench.business.exhibit.get",
                "arguments": { "exhibit_id": "EX-0021" }
            }),
        )
        .unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(
            result["structuredContent"]["code"],
            "EXHIBIT_ROUTE_ID_REQUIRED"
        );
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("pid"));
    }

    #[test]
    fn tools_list_exposes_ai_client_capabilities() {
        let result = handle_request(&test_gateway(), "tools/list", json!({})).unwrap();
        let tools = result["tools"].as_array().unwrap();
        for name in [
            "ai.client.list",
            "ai.client.status",
            "ai.client.import",
            "ai.client.remove",
            "ai.client.import.plan",
            "ai.client.remove.plan",
            "ai.service.list",
            "ai.service.custom.upsert",
            "ai.service.custom.remove",
            "ai.service.custom.model.list",
        ] {
            let tool = tools
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(tool["annotations"]["source"], "builtin");
        }
        for name in ["workbench.operation.get", "workbench.operation.cancel"] {
            let tool = tools
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(tool["annotations"]["availability"], "control_plane");
            assert!(tool["annotations"]["requiredScope"].as_str().is_some());
        }
        for name in [
            "ai.client.import.plan",
            "ai.client.remove.plan",
            "ai.service.list",
            "ai.service.custom.model.list",
        ] {
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(tool["annotations"]["riskLevel"], "read_only");
            assert_eq!(tool["annotations"]["approvalRequired"], false);
        }
        for name in [
            "ai.client.import",
            "ai.client.remove",
            "ai.service.custom.upsert",
            "ai.service.custom.remove",
        ] {
            // AI 连接域由 Agent 本机自管：写入/移除本机客户端配置与服务状态，
            // UI 层确认即可，不再进入 capability 审批流、也不创建 Dashboard 审批。
            assert_eq!(
                tools.iter().find(|tool| tool["name"] == name).unwrap()["annotations"]
                    ["approvalRequired"],
                false,
                "{name} must not require capability-level approval"
            );
        }
        assert_eq!(
            tools
                .iter()
                .find(|tool| tool["name"] == "ai.client.import")
                .unwrap()["annotations"]["riskLevel"],
            "local_write"
        );
        assert_eq!(
            tools
                .iter()
                .find(|tool| tool["name"] == "ai.client.import")
                .unwrap()["annotations"]["approvalRequired"],
            false
        );
        assert_eq!(
            tools
                .iter()
                .find(|tool| tool["name"] == "ai.client.remove")
                .unwrap()["annotations"]["destructiveHint"],
            true
        );
    }

    #[test]
    fn connected_mcp_exposes_project_management_capabilities() {
        let result = handle_request(&test_gateway(), "tools/list", json!({})).unwrap();
        let tools = result["tools"].as_array().unwrap();
        for name in [
            "workbench.business.project.list",
            "workbench.business.project.create",
            "workbench.business.exhibit.create",
            "workbench.business.project.managers.replace",
            "workbench.business.exhibit.crew.replace",
            "workbench.business.exhibit.crew.append",
            "workbench.business.exhibit.crew.remove",
            "workbench.business.project.exhibit.attach",
            "workbench.business.exhibit.workspace.checkout",
            "workbench.business.people.search",
            "workbench.business.requirement.list",
            "workbench.business.requirement.create",
            "workbench.business.requirement.assignment.update",
        ] {
            let tool = tools
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(tool["annotations"]["availability"], "control_plane");
            assert!(
                tool["annotations"]["requiredScope"].as_str().is_some(),
                "{name} must expose its Dashboard scope"
            );
        }
        let checkout = tools
            .iter()
            .find(|tool| tool["name"] == "workbench.business.exhibit.workspace.checkout")
            .unwrap();
        assert_eq!(checkout["annotations"]["executionMode"], "long_running");
        assert_eq!(checkout["annotations"]["supportsProgress"], true);
        assert_eq!(checkout["annotations"]["supportsCancel"], true);
        let crew_remove = tools
            .iter()
            .find(|tool| tool["name"] == "workbench.business.exhibit.crew.remove")
            .unwrap();
        assert_eq!(crew_remove["annotations"]["riskLevel"], "R3");
        assert_eq!(crew_remove["annotations"]["approvalRequired"], true);
        assert_eq!(crew_remove["annotations"]["idempotency"], "conditional");
    }

    #[test]
    fn tools_call_routes_knowledge_search_through_the_gateway() {
        let result = handle_request(
            &test_gateway(),
            "tools/call",
            json!({
                "name": "workbench.knowledge.search",
                "arguments": { "query": "知识平台架构" }
            }),
        )
        .unwrap();
        assert_eq!(result["isError"], true);
        let message = result["content"][0]["text"].as_str().unwrap();
        assert!(!message.contains("capability not found"), "{message}");
    }

    #[test]
    fn independent_mcp_exposes_local_authoring_and_hides_control_plane() {
        let gateway = test_gateway_for_mode(crate::app::runtime_mode::AgentMode::Independent);
        let result = handle_request(&gateway, "tools/list", json!({})).unwrap();
        let tools = result["tools"].as_array().unwrap();
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "extension.plugin.candidate.save"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "extension.skill.candidate.test"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "extension.workflow.candidate.save"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "extension.workflow.candidate.test"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "extension.workflow.candidate.confirm"));
        assert!(tools.iter().any(|tool| tool["name"] == "extension.test"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "extension.workspace.current"));
        assert!(!tools.iter().any(|tool| tool["name"] == "workspace.current"));
        for name in [
            "extension.authoring.preflight",
            "extension.workspace.bind",
            "extension.workspace.clear",
            "extension.revision.create",
        ] {
            assert!(
                tools.iter().any(|tool| tool["name"] == name),
                "missing local authoring capability: {name}"
            );
        }
        assert!(tools.iter().any(|tool| tool["name"] == "plugin.list"));
        assert!(tools.iter().any(|tool| tool["name"] == "mcp.server.list"));
        assert!(tools.iter().any(|tool| tool["name"] == "mcp.server.upsert"));
        assert!(tools.iter().any(|tool| tool["name"] == "mcp.server.remove"));
        assert!(tools
            .iter()
            .any(|tool| tool["name"] == "mcp.registration.apply-all"));
        assert!(!tools
            .iter()
            .any(|tool| tool["name"] == "workbench.knowledge.search"));
        assert!(!tools
            .iter()
            .any(|tool| tool["name"] == "extension.plugin.submission.submit"));
        assert!(!tools
            .iter()
            .any(|tool| tool["name"] == "workbench.business.project.create"));
    }

    #[test]
    fn cross_client_mission_handoff_assignment_execution_and_restart_are_shared() {
        // The Gateway registry is large enough to exhaust the default Rust test
        // stack on Windows. Run this E2E on a bounded dedicated stack.
        let handle = thread::Builder::new()
            .name("mission-cross-client-e2e".to_string())
            .stack_size(32 * 1024 * 1024)
            .spawn(cross_client_mission_e2e_body)
            .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn connected_mcp_exposes_mission_plan_confirmation_with_approval() {
        let gateway = test_gateway_for_mode(crate::app::runtime_mode::AgentMode::Connected);
        let result = handle_request(&gateway, "tools/list", json!({})).unwrap();
        let tools = result["tools"].as_array().unwrap();
        for name in [
            "mission.handoff.create",
            "mission.get",
            "mission.events.list",
            "mission.workspace.prepare",
            "mission.assignment.options",
            "mission.assignment.apply",
            "mission.permission.set",
            "mission.plan.propose",
            "mission.plan.confirm",
            "mission.follow-up.add",
            "mission.budget.extend",
            "mission.verification.retry",
            "mission.control",
            "mission.workflow.export",
        ] {
            assert!(
                tools.iter().any(|tool| tool["name"] == name),
                "missing Mission control capability: {name}"
            );
        }
        for (name, approval) in [
            ("workspace.runtime.check", false),
            ("workspace.runtime.resolve", true),
            ("mission.permission.set", false),
            ("mission.get", false),
            ("mission.events.list", false),
            ("mission.workspace.prepare", false),
            ("mission.assignment.options", false),
            ("mission.handoff.create", true),
            ("mission.assignment.apply", true),
            ("mission.plan.propose", false),
            ("mission.plan.confirm", true),
            ("mission.follow-up.add", true),
            ("mission.budget.extend", true),
            ("mission.verification.retry", true),
            ("mission.control", true),
            ("mission.workflow.export", true),
        ] {
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(tool["annotations"]["approvalRequired"], approval, "{name}");
        }
        let retry = tools
            .iter()
            .find(|tool| tool["name"] == "mission.verification.retry")
            .unwrap();
        let retry_override = &retry["inputSchema"]["properties"]["input"]["properties"]
            ["legacy_verification_override"];
        assert_eq!(
            retry_override["required"],
            json!([
                "expected_pause_event_id",
                "expected_runtime_failure_event_id"
            ])
        );
        let budget = tools
            .iter()
            .find(|tool| tool["name"] == "mission.budget.extend")
            .unwrap();
        let budget_override = &budget["inputSchema"]["properties"]["input"]["properties"]
            ["legacy_verification_override"];
        assert_eq!(
            budget_override["required"],
            json!([
                "expected_pause_event_id",
                "expected_runtime_failure_event_id"
            ])
        );
        assert!(budget_override["description"]
            .as_str()
            .unwrap()
            .contains("增额后 Mission 仍保持等待"));
        let budget_input = &budget["inputSchema"]["properties"]["input"];
        assert_eq!(
            budget_input["allOf"][0]["then"]["properties"]["additional_rounds"]["const"],
            0
        );
        assert_eq!(
            budget_input["allOf"][0]["then"]["properties"]["additional_minutes"]["minimum"],
            1
        );
        assert_eq!(
            budget_input["allOf"][0]["then"]["properties"]["unlimited_tokens"]["const"],
            false
        );
        assert!(!tools
            .iter()
            .any(|tool| tool["name"] == "mission.paths.authorize"));
    }

    #[test]
    fn connected_mcp_exposes_workflow_submission_control_plane() {
        let gateway = test_gateway_for_mode(crate::app::runtime_mode::AgentMode::Connected);
        let result = handle_request(&gateway, "tools/list", json!({})).unwrap();
        let tools = result["tools"].as_array().unwrap();
        for name in [
            "extension.workflow.submission.submit",
            "extension.workflow.submission.status",
        ] {
            let tool = tools
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(tool["annotations"]["availability"], "control_plane");
        }
    }
}

/// 近期运行的 MCP 资源条目。
///
/// 只暴露最近 12 条：客户端列资源时会一次性拿到全部条目，太多了会挤占上下文，
/// 而跨会话真正需要的通常就是「我刚才让它做的那件事」。
/// 审查台账的 MCP 资源：客户端可以直接读「还有哪些问题没修」。
fn audit_ledger_resource() -> Value {
    json!({
        "uri": "himind://ui-audit-ledger",
        "name": "界面审查台账",
        "description": "跨运行的界面问题清单：id、状态、复现位置。",
        "mimeType": "application/json",
    })
}

fn recent_run_resources(limit: usize) -> Vec<Value> {
    let Ok(ledger) = crate::store::local_runs::LocalRunLedger::open_default() else {
        return Vec::new();
    };
    let Ok(runs) = ledger.list_runs(limit.saturating_mul(3)) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for run in runs {
        if run.source != crate::agent_core_contracts::InteractionSource::Workflow {
            continue;
        }
        // 子运行（委派/重试）不单独暴露：它们在父运行的详情里看得到，
        // 单独列出来会让列表被同一次任务刷屏。
        if !run.parent_run_id.trim().is_empty() {
            continue;
        }
        let current = run
            .steps
            .iter()
            .find(|step| step.step_id == run.current_step_id);
        let title = current
            .map(|step| step.title.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| run.run_id.clone());
        items.push(json!({
            "uri": format!("himind://run/{}", run.run_id),
            "name": title,
            "description": format!("{:?} · {} 步", run.status, run.steps.len()),
            "mimeType": "application/json",
        }));
        if items.len() >= limit {
            break;
        }
    }
    items
}

/// 读取一条运行资源：与 `workflow.run.get` 同一份快照，保证两个入口说法一致。
fn read_run_resource(run_id: &str) -> Result<Value, Box<dyn Error>> {
    let run_id = run_id.trim();
    if run_id.is_empty() {
        return Err("run resource URI is missing run_id".into());
    }
    let snapshot = crate::app::commands::workflow_run_snapshot(run_id)?;
    Ok(json!({
        "contents": [{
            "uri": format!("himind://run/{run_id}"),
            "mimeType": "application/json",
            "text": serde_json::to_string(&snapshot)?,
        }]
    }))
}
