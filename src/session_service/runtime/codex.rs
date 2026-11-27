//! Managed personal Codex sessions. Native RPC stays inside the owning process;
//! other Agent clients reuse its protected workspace-scoped controller.
use super::{
    codex_access::Access,
    codex_events,
    codex_rpc::{CodexProcess, Rpc},
    controller, preview,
};
use crate::runtime::codex_policy;
use crate::store::local_runs::LocalRunLedger;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::{Duration, Instant};

const PROVIDER: &str = crate::runtime::PROVIDER_CODEX;

mod binding;
mod write_lease;
use crate::store::local_runs::session_executor::SessionExecutorBinding;
use binding::Launch;
#[cfg(test)]
mod executor_binding_tests;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub operation: String,
    pub session_id: Option<String>,
    pub content: Option<String>,
    pub request_id: Option<String>,
    pub expected_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_access: Option<String>,
}

pub(crate) fn creation_access(value: Option<&str>) -> Result<Option<String>, String> {
    Ok(Access::parse(value)?.persisted_value().map(str::to_owned))
}

pub(crate) fn call(workspace: &str, request: Request) -> Result<Value, String> {
    let normalized = crate::workspace_registry::normalize_path(workspace)?;
    if !std::path::Path::new(workspace).is_dir() {
        return Err("SESSION_WORKSPACE_INVALID".into());
    }
    let value = serde_json::to_value(&request).map_err(|_| "CODEX_COMMAND_INVALID")?;
    if let Some(owner) = controller::existing(PROVIDER, &normalized) {
        return owner.call(value);
    }
    // Cold recovery pins the persisted program before any discovery can select
    // an alternative. Unbound legacy history stays readable in the ledger.
    let expected = request
        .session_id
        .as_deref()
        .map(|id| -> Result<SessionExecutorBinding, String> {
            let ledger = LocalRunLedger::open_default_best_effort()
                .map_err(|_| "CODEX_LEDGER_UNAVAILABLE")?;
            let reference = ledger
                .get_session_binding(id)
                .map_err(|e| e.to_string())?
                .ok_or("SESSION_NOT_FOUND")?;
            if reference.runtime_provider != PROVIDER {
                return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
            }
            let scope = crate::workspace_registry::normalize_path(
                reference
                    .workspace_ref
                    .as_deref()
                    .ok_or("SESSION_WORKSPACE_REQUIRED")?,
            )?;
            if !crate::workspace_registry::paths_equal(&scope, &normalized) {
                return Err("SESSION_WORKSPACE_MISMATCH".into());
            }
            ledger
                .session_executor_binding(id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "SESSION_EXECUTOR_UNBOUND".into())
        })
        .transpose()?;
    let worker_workspace = normalized.clone();
    let client = controller::resolve(
        PROVIDER,
        &normalized,
        move |listener, token, stop, ready| {
            std::thread::spawn(move || {
                run(listener, token, worker_workspace, stop, ready, expected)
            });
        },
    )?;
    client.call(value)
}

fn persist(
    ledger: &LocalRunLedger,
    workspace: &str,
    event: &super::events::SessionRuntimeEvent,
) -> Result<Option<String>, String> {
    let Some(reference) = ledger
        .session_binding_for_runtime(PROVIDER, &event.provider_session_id)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let Some(scope) = reference.workspace_ref.as_deref() else {
        return Err("SESSION_WORKSPACE_REQUIRED".into());
    };
    let scope = crate::workspace_registry::normalize_path(scope)?;
    if !crate::workspace_registry::paths_equal(&scope, workspace) {
        return Err("SESSION_WORKSPACE_MISMATCH".into());
    }
    ledger
        .append_session_event(event)
        .map_err(|e| e.to_string())?
        .ok_or("SESSION_BINDING_CHANGED")?;
    ledger
        .set_session_stream_state(&reference.session_id, "live")
        .map_err(|e| e.to_string())?;
    Ok(Some(reference.session_id))
}

/// Read from the existing owner (which can be a companion process). Polling
/// presentation never launches a Codex process or issues a native RPC.
pub(crate) fn read_preview(workspace: &str, session_id: &str) -> Option<preview::Preview> {
    if let Some(current) = preview::snapshot(session_id) {
        return Some(current);
    }
    let owner = controller::existing(PROVIDER, workspace)?;
    let response = owner
        .call_with_timeout(
            json!({"operation":"preview","session_id":session_id}),
            Duration::from_millis(350),
        )
        .ok()?;
    serde_json::from_value(response).ok()
}

/// Explicit metadata reads reuse an existing owner; they never launch/resume a thread.
pub(crate) fn read_settings(workspace: &str, session_id: &str) -> Result<Value, String> {
    controller::existing(PROVIDER, workspace)
        .ok_or("SESSION_SETTINGS_OFFLINE")?
        .call(json!({"operation":"settings","session_id":session_id}))
}

#[derive(Default)]
struct LiveNotifications {
    turns: HashMap<String, (String, String)>,
    launch: Option<Arc<Launch>>,
    write_leases: Arc<Mutex<write_lease::WriteLeases>>,
}

impl LiveNotifications {
    fn observe(
        &mut self,
        ledger: &LocalRunLedger,
        workspace: &str,
        message: &Value,
    ) -> Result<(), String> {
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        let native = params["threadId"]
            .as_str()
            .and_then(super::events::native_item_id);
        if let Some((managed, active_turn)) = native.and_then(|id| self.turns.get(id)) {
            let turn = params["turnId"]
                .as_str()
                .or_else(|| params["turn"]["id"].as_str());
            if turn == Some(active_turn.as_str()) {
                let item = &params["item"];
                let id = if method == "item/agentMessage/delta" {
                    params["itemId"].as_str()
                } else {
                    item["id"].as_str()
                };
                match (method, id.and_then(super::events::native_item_id)) {
                    ("item/started", Some(id))
                        if item["type"] == "agentMessage"
                            && item["phase"].as_str().is_none_or(|phase| {
                                matches!(phase, "commentary" | "final_answer")
                            }) =>
                    {
                        let settled = codex_events::event_id(
                            native.unwrap(),
                            active_turn,
                            "message.assistant",
                            id,
                        )?;
                        preview::begin(managed, active_turn, id, None, Some(settled));
                    }
                    ("item/agentMessage/delta", Some(id)) => {
                        if let Some(delta) = params["delta"].as_str() {
                            preview::append(managed, active_turn, id, delta);
                        }
                    }
                    ("item/completed", Some(id)) if item["type"] == "agentMessage" => {
                        preview::clear(managed, Some(active_turn), Some(id));
                    }
                    _ => {}
                }
            }
        }
        if let Some(mut event) = codex_events::project(message)? {
            if let Some(launch) = &self.launch {
                launch.annotate(&mut event);
            }
            if event.event_type == "tool.completed" {
                if let Some(reference) = ledger
                    .session_binding_for_runtime(PROVIDER, &event.provider_session_id)
                    .map_err(|error| error.to_string())?
                {
                    let access = ledger
                        .session_execution_access(&reference.session_id)
                        .map_err(|error| error.to_string())?;
                    if Access::parse(access.as_deref())? != Access::Text {
                        super::native_review::codex(workspace, message, &mut event);
                    }
                }
            }
            let native = &event.provider_session_id;
            if let Some(turn) = event.turn_id.as_ref() {
                if matches!(
                    event.event_type.as_str(),
                    "turn.completed" | "turn.canceled" | "turn.failed"
                ) && self
                    .turns
                    .get(native)
                    .is_some_and(|(_, active)| active == turn)
                {
                    if let Some((managed, active)) = self.turns.remove(native) {
                        preview::clear(&managed, Some(&active), None);
                    }
                }
                if let Some(managed) = persist(ledger, workspace, &event)? {
                    if event.event_type == "turn.started" && self.turns.len() < 64 {
                        if let Some((old, previous)) =
                            self.turns.insert(native.clone(), (managed, turn.clone()))
                        {
                            preview::clear(&old, Some(&previous), None);
                        }
                    }
                }
            }
        }
        self.write_leases
            .lock()
            .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
            .observe(message);
        Ok(())
    }
}

impl Drop for LiveNotifications {
    fn drop(&mut self) {
        for (_, (managed, turn)) in self.turns.drain() {
            preview::clear(&managed, Some(&turn), None);
        }
    }
}

fn thread_from(value: &Value, native: &str, workspace: &str) -> Result<Value, String> {
    let thread = value.get("thread").ok_or("CODEX_THREAD_INVALID")?;
    if thread.get("id").and_then(Value::as_str) != Some(native) {
        return Err("CODEX_THREAD_ID_MISMATCH".into());
    }
    let cwd = thread
        .get("cwd")
        .and_then(Value::as_str)
        .ok_or("CODEX_THREAD_WORKSPACE_MISSING")?;
    let cwd = crate::workspace_registry::normalize_path(cwd)?;
    if !crate::workspace_registry::paths_equal(&cwd, workspace) {
        return Err("SESSION_WORKSPACE_MISMATCH".into());
    }
    Ok(thread.clone())
}

fn gateway_ready(rpc: &Rpc) -> Result<(), String> {
    let value = rpc.call("account/gatewayOAuth/read", json!({}))?;
    match value.get("required").and_then(Value::as_bool) {
        Some(false) => Ok(()),
        Some(true) if value.get("status").and_then(Value::as_str) == Some("succeeded") => Ok(()),
        Some(true) => Err("CODEX_AUTH_REQUIRED".into()),
        _ => Err("CODEX_AUTH_STATE_INVALID".into()),
    }
}

fn ensure_thread_idle(
    rpc: &Rpc,
    native: &str,
    workspace: &str,
    config: &Value,
    access: Access,
) -> Result<(), String> {
    let metadata = rpc.call(
        "thread/read",
        json!({"threadId":native,"includeTurns":false}),
    )?;
    let mut thread = thread_from(&metadata, native, workspace)?;
    // A just-created thread is already loaded, but may have no rollout until
    // its first turn. Resume only a thread reported as unloaded by Codex.
    if thread["status"]["type"] == "notLoaded" {
        let resumed = rpc.call(
            "thread/resume",
            json!({
                "threadId":native,"cwd":workspace,"sandbox":access.sandbox(),"approvalPolicy":codex_policy::approval_policy(),
                "config":access.config(config),"developerInstructions":access.instructions(),"excludeTurns":true
            }),
        )?;
        thread = thread_from(&resumed, native, workspace)?;
    }
    match thread["status"]["type"].as_str() {
        Some("idle") => Ok(()),
        Some("active") => Err("SESSION_BUSY".into()),
        _ => Err("CODEX_THREAD_STATE_INVALID".into()),
    }
}

fn text_only_settings(rpc: &Rpc) -> Result<(Value, Vec<String>), String> {
    let mut servers = serde_json::Map::new();
    let mut plugins = HashSet::new();
    let mut cursor = Value::Null;
    for _ in 0..10 {
        let listed = rpc.call(
            "mcpServerStatus/list",
            json!({"cursor":cursor,"limit":100,"detail":"toolsAndAuthOnly"}),
        )?;
        let data = listed
            .get("data")
            .and_then(Value::as_array)
            .ok_or("CODEX_TOOL_INVENTORY_INVALID")?;
        for server in data {
            disable_inventory_server(server, &mut servers, &mut plugins)?;
        }
        cursor = listed.get("nextCursor").cloned().unwrap_or(Value::Null);
        if cursor.is_null() {
            let mut plugins: Vec<_> = plugins.into_iter().collect();
            plugins.sort();
            return Ok((Value::Object(servers), plugins));
        }
    }
    Err("CODEX_TOOL_INVENTORY_LIMIT".into())
}

fn disable_inventory_server(
    server: &Value,
    overrides: &mut serde_json::Map<String, Value>,
    plugins: &mut HashSet<String>,
) -> Result<(), String> {
    let name = server
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or("CODEX_TOOL_INVENTORY_INVALID")?;
    match server.get("pluginId") {
        Some(Value::String(id)) if !id.is_empty() && id.len() <= 512 => {
            // Plugin-provided servers do not have transport definitions under
            // mcp_servers. Disable their owning plugins on turn/start instead.
            plugins.insert(id.clone());
        }
        None | Some(Value::Null) => {
            // Codex's virtual apps server has no mcp_servers transport entry.
            // Legacy thread config disables features.apps instead; inventing a
            // dotted transport override would break native config loading.
            if name == "codex_apps" {
                return Ok(());
            }
            // Native thread config accepts dotted overrides. Replacing the
            // whole table discards each server's transport and cannot load.
            // Its path parser splits literal dots (including quoted segments),
            // so refuse a name that cannot target exactly one server safely.
            if !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            {
                return Err("CODEX_TOOL_INVENTORY_INVALID".into());
            }
            overrides.insert(format!("mcp_servers.{name}.enabled"), json!(false));
        }
        _ => return Err("CODEX_TOOL_INVENTORY_INVALID".into()),
    }
    Ok(())
}

type LegacySettings = Mutex<Option<(Value, Vec<String>)>>;

fn settings_for_access(
    rpc: &Rpc,
    cache: &LegacySettings,
    access: Access,
) -> Result<(Value, Vec<String>), String> {
    if access.is_native() {
        return Ok((json!({}), Vec::new()));
    }
    let mut cached = cache.lock().map_err(|_| "CODEX_SESSION_LOCK_FAILED")?;
    if cached.is_none() {
        *cached = Some(text_only_settings(rpc)?);
    }
    cached
        .clone()
        .ok_or_else(|| "CODEX_TOOL_INVENTORY_INVALID".into())
}

fn handler(
    rpc: Rpc,
    ledger: LocalRunLedger,
    workspace: String,
    launch: Arc<Launch>,
    write_leases: Arc<Mutex<write_lease::WriteLeases>>,
) -> controller::Handler {
    let locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>> = Arc::new(Mutex::new(HashMap::new()));
    let unstarted: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let legacy_settings = Mutex::new(None);
    Arc::new(move |input| {
        let request: Request =
            serde_json::from_value(input).map_err(|_| "CODEX_COMMAND_INVALID")?;
        if request.operation == "probe" {
            launch.validate_file()?;
            gateway_ready(&rpc)?;
            return Ok(
                json!({"provider":PROVIDER,"supports_live_session":true,"supports_event_stream":true,"supports_message_inject":true,"supports_interrupt":true,"supports_turn_interrupt":true,"supports_resume":true,"supports_approval":false,"supports_question":false,"supports_artifact":false,"supports_workspace_tools":true,"execution_access":"explicit_session_choice"}),
            );
        }
        if request.operation == "create" {
            launch.validate_file()?;
            gateway_ready(&rpc)?;
            let access = Access::parse(request.execution_access.as_deref())?;
            let (config, _) = settings_for_access(&rpc, &legacy_settings, access)?;
            let created=rpc.call("thread/start",json!({"cwd":workspace,"sandbox":access.sandbox(),"approvalPolicy":codex_policy::approval_policy(),"ephemeral":false,"config":access.config(&config),"developerInstructions":access.instructions()}))?;
            let native = created
                .get("thread")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && id.len() <= 512)
                .ok_or("CODEX_THREAD_INVALID")?;
            thread_from(&created, native, &workspace)?;
            unstarted
                .lock()
                .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                .insert(native.into());
            return Ok(json!({"provider_session_id":native,"executor_binding":launch.binding}));
        }
        let session_id = request
            .session_id
            .as_deref()
            .ok_or("SESSION_MANAGED_ID_REQUIRED")?;
        let reference = ledger
            .get_session_binding(session_id)
            .map_err(|e| e.to_string())?
            .ok_or("SESSION_NOT_FOUND")?;
        if reference.runtime_provider != PROVIDER {
            return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
        }
        let scope = crate::workspace_registry::normalize_path(
            reference
                .workspace_ref
                .as_deref()
                .ok_or("SESSION_WORKSPACE_REQUIRED")?,
        )?;
        if !crate::workspace_registry::paths_equal(&scope, &workspace) {
            return Err("SESSION_WORKSPACE_MISMATCH".into());
        }
        if request.operation == "preview" {
            return Ok(json!(preview::snapshot(session_id)));
        }
        ledger
            .verify_session_executor(session_id, &launch.binding)
            .map_err(|e| e.to_string())?;
        // File replacement must not prevent stopping the original live owner.
        if request.operation != "interrupt" {
            launch.validate_file()?;
        }
        if request.operation == "settings" {
            let config = rpc.call(
                "config/read",
                json!({"cwd":workspace,"includeLayers":false}),
            );
            let thread = rpc
                .call(
                    "thread/read",
                    json!({"threadId":reference.provider_session_id,"includeTurns":false}),
                )
                .and_then(|value| thread_from(&value, &reference.provider_session_id, &workspace));
            // Only normalized identifiers leave the owner. Never return native config/layers.
            return Ok(super::super::settings::codex(
                config.ok().as_ref(),
                thread.ok().as_ref(),
            ));
        }
        let lock = locks
            .lock()
            .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
            .entry(session_id.into())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _guard = lock.lock().map_err(|_| "CODEX_SESSION_LOCK_FAILED")?;
        let native = &reference.provider_session_id;
        match request.operation.as_str() {
            "send" => {
                // The ledger, not a send payload or imported history, owns access.
                let saved_access = ledger
                    .session_execution_access(session_id)
                    .map_err(|_| "CODEX_EXECUTION_ACCESS_UNAVAILABLE")?;
                let access = Access::parse(saved_access.as_deref())?;
                let (config, plugins) = settings_for_access(&rpc, &legacy_settings, access)?;
                let content = request
                    .content
                    .as_deref()
                    .filter(|s| !s.trim().is_empty() && s.chars().count() <= 32000)
                    .ok_or("SESSION_MESSAGE_INVALID")?;
                let request_id = request
                    .request_id
                    .as_deref()
                    .filter(|s| !s.is_empty() && s.len() <= 512)
                    .ok_or("SESSION_REQUEST_INVALID")?;
                gateway_ready(&rpc)?;
                ensure_thread_idle(&rpc, native, &workspace, &config, access).map_err(|error| {
                    if error == "CODEX_RPC_REJECTED" {
                        "CODEX_THREAD_UNAVAILABLE".into()
                    } else {
                        error
                    }
                })?;
                let input = super::codex_images::turn_input(content, request.image_data.as_deref())
                    .map_err(str::to_owned)?;
                let mut params = json!({"threadId":native,"input":input,"clientUserMessageId":request_id,
                    "approvalPolicy":codex_policy::approval_policy(),"sandboxPolicy":access.turn_policy(&workspace)});
                if !access.is_native() {
                    params["disabledPluginIds"] = json!(plugins);
                }
                let writable = write_leases
                    .lock()
                    .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                    .reserve(&workspace, native, request_id, access)?;
                // A rejected write lease has not submitted a native turn and
                // must preserve the newly-created thread's empty-history fact.
                // Once submitted, an uncertain receipt must not restore it.
                unstarted
                    .lock()
                    .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                    .remove(native);
                let response = match rpc.call("turn/start", params) {
                    Ok(response) => response,
                    Err(error) => {
                        if writable && error == "CODEX_RPC_REJECTED" {
                            write_leases
                                .lock()
                                .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                                .rejected(native);
                        }
                        return Err(error);
                    }
                };
                let turn = response.get("turn").ok_or("CODEX_TURN_INVALID")?;
                let id = turn
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty() && id.len() <= 512)
                    .ok_or("CODEX_TURN_INVALID")?;
                if writable {
                    write_leases
                        .lock()
                        .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                        .bind(native, id);
                }
                if let Some(mut event) = codex_events::project(
                    &json!({"method":"turn/started","params":{"threadId":native,"turn":{"id":id}}}),
                )? {
                    launch.annotate(&mut event);
                    persist(&ledger, &workspace, &event)?;
                }
                Ok(json!({"result":{"ok":true,"value":{"accepted":true,"turn_id":id}}}))
            }
            "snapshot" | "reconcile" => {
                let thread = match rpc.call(
                    "thread/read",
                    json!({"threadId":native,"includeTurns":true}),
                ) {
                    Ok(read) => thread_from(&read, native, &workspace)?,
                    Err(error) if error == "CODEX_RPC_REJECTED" => {
                        let metadata = rpc.call(
                            "thread/read",
                            json!({"threadId":native,"includeTurns":false}),
                        )?;
                        let mut thread = thread_from(&metadata, native, &workspace)?;
                        // Native history is unavailable before the first turn.
                        // Only this controller's newly created, unsubmitted threads
                        // can safely be treated as empty after a history rejection.
                        if thread["status"]["type"] != "idle"
                            || !unstarted
                                .lock()
                                .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                                .contains(native)
                        {
                            return Err(error);
                        }
                        let (saved, _) = ledger
                            .list_session_events(session_id, 0, 1)
                            .map_err(|e| e.to_string())?;
                        if !saved.is_empty() {
                            return Err(error);
                        }
                        thread["turns"] = json!([]);
                        thread
                    }
                    Err(error) => return Err(error),
                };
                let events = codex_events::history(&thread)?;
                for event in &events {
                    persist(&ledger, &workspace, event)?;
                }
                if request.operation == "snapshot" {
                    codex_events::snapshot(&thread)
                } else {
                    Ok(json!({"projected_events":events.len(),"complete_at_snapshot":true}))
                }
            }
            "interrupt" => {
                let turn = request
                    .expected_turn_id
                    .as_deref()
                    .filter(|s| !s.is_empty() && s.len() <= 512)
                    .ok_or("SESSION_TURN_REQUIRED")?;
                rpc.call("turn/interrupt", json!({"threadId":native,"turnId":turn}))?;
                Ok(json!({"result":{"ok":true,"value":{"accepted":true,"turn_id":turn}}}))
            }
            _ => Err("CODEX_COMMAND_INVALID".into()),
        }
    })
}

fn run(
    listener: TcpListener,
    token: String,
    workspace: String,
    stop: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
    expected: Option<SessionExecutorBinding>,
) {
    let executable = if let Some(expected) = &expected {
        expected.instance.executable.clone().into_os_string()
    } else {
        match crate::runtime::codex::resolve_codex_executable() {
            Ok((executable, _)) => executable,
            Err(_) => {
                let _ = ready.send(Err("CODEX_RUNTIME_UNAVAILABLE".into()));
                return;
            }
        }
    };
    let command = managed_command(&executable, &workspace);
    run_command(listener, token, workspace, stop, ready, command, expected);
}

pub(super) fn managed_command(executable: &std::ffi::OsStr, workspace: &str) -> Command {
    let mut command = crate::runtime::codex::standalone_command(executable);
    // Capability restrictions belong to the immutable session profile. A
    // workspace controller also serves explicit native Full Access sessions,
    // so blanket process-wide feature disables would silently narrow them.
    command
        .args(["app-server", "--stdio"])
        .current_dir(workspace);
    command
}

fn run_command(
    listener: TcpListener,
    token: String,
    workspace: String,
    stop: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
    command: Command,
    expected: Option<SessionExecutorBinding>,
) {
    let workspace = match crate::workspace_registry::normalize_path(&workspace) {
        Ok(workspace) => workspace,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let ledger = match LocalRunLedger::open_default_best_effort() {
        Ok(ledger) => ledger,
        Err(_) => {
            let _ = ready.send(Err("CODEX_LEDGER_UNAVAILABLE".into()));
            return;
        }
    };
    let observer_ledger = ledger.clone();
    let observer_workspace = workspace.clone();
    let (mut command, mut launch) = match Launch::prepare(&command, expected.as_ref()) {
        Ok(launch) => launch,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let live = Arc::new(Mutex::new(LiveNotifications::default()));
    let write_leases = live.lock().unwrap().write_leases.clone();
    let observer_live = live.clone();
    let observer = Arc::new(move |message: Value| {
        observer_live
            .lock()
            .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
            .observe(&observer_ledger, &observer_workspace, &message)
    });
    let mut process = match CodexProcess::start(&mut command, observer) {
        Ok(process) => process,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if let Err(error) = launch.initialized(&process, expected.as_ref()) {
        let _ = ready.send(Err(error));
        return;
    }
    let launch = Arc::new(launch);
    match live.lock() {
        Ok(mut live) => live.launch = Some(launch.clone()),
        Err(_) => {
            let _ = ready.send(Err("CODEX_SESSION_LOCK_FAILED".into()));
            return;
        }
    }
    let handler = handler(
        process.rpc.clone(),
        ledger.clone(),
        workspace.clone(),
        launch,
        write_leases.clone(),
    );
    if ready.send(Ok(())).is_err() {
        return;
    }
    let connections = Arc::new(AtomicUsize::new(0));
    let mut heartbeat = Instant::now();
    while !stop.load(Ordering::Acquire) && process.is_alive() {
        match listener.accept() {
            Ok((stream, _)) => {
                if connections.fetch_add(1, Ordering::AcqRel) >= 32 {
                    connections.fetch_sub(1, Ordering::AcqRel);
                    drop(stream);
                    continue;
                }
                let handler = handler.clone();
                let token = token.clone();
                let count = connections.clone();
                std::thread::spawn(move || {
                    let _ = controller::serve(stream, &token, &handler);
                    count.fetch_sub(1, Ordering::AcqRel);
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25))
            }
            Err(_) => break,
        }
        if heartbeat.elapsed() >= Duration::from_secs(5) {
            update_health(&ledger, &workspace, "live");
            heartbeat = Instant::now();
        }
    }
    let drained = process.drain_signal();
    drop(process);
    if drained.load(Ordering::Acquire) {
        if let Ok(mut leases) = write_leases.lock() {
            leases.process_drained();
        }
    }
    update_health(&ledger, &workspace, "stopped");
    controller::unpublish(PROVIDER, &workspace, &token);
}

fn update_health(ledger: &LocalRunLedger, workspace: &str, state: &str) {
    for offset in (0..10_000).step_by(200) {
        let Ok((bindings, total)) = ledger.list_session_bindings(200, offset) else {
            break;
        };
        for reference in bindings {
            if reference.runtime_provider == PROVIDER
                && reference
                    .workspace_ref
                    .as_deref()
                    .and_then(|s| crate::workspace_registry::normalize_path(s).ok())
                    .is_some_and(|s| crate::workspace_registry::paths_equal(&s, workspace))
            {
                let _ = ledger.set_session_stream_state(&reference.session_id, state);
            }
        }
        if (offset + 200) as u64 >= total {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
const rl=require('readline').createInterface({input:process.stdin});let cwd='',active=null,count=0,loaded=false,rejectCreate=process.env.HIMIND_CODEX_CONTROLLER_TEST_REJECT_CREATE==='1';const turns=[];
const reply=(id,result)=>process.stdout.write(JSON.stringify({id,result})+'\n');
const notify=(method,params)=>process.stdout.write(JSON.stringify({method,params})+'\n');
const thread=()=>({id:'fixture-native',cwd,model:'existing-model',modelProvider:'existing-route',reasoningEffort:'low',path:count?'fixture-rollout':null,status:{type:active?'active':loaded?'idle':'notLoaded'},turns});
const access=process.env.HIMIND_CODEX_FIXTURE_ACCESS||'',native=['read_only','workspace_write','full_access'].includes(access),tools=!!access;
const sandbox=access==='full_access'?'danger-full-access':(access==='read_only'||!tools)?'read-only':'workspace-write';
function checkScope(p){
if(p.sandbox!==sandbox||p.approvalPolicy!=='never')throw Error('sandbox mismatch');
if(native){if(Object.keys(p.config).length)throw Error('native config must be inherited');return;}
if(p.config['features.apps']!==false||p.config['features.shell_tool']!==tools||p.config['features.multi_agent']!==false||p.config['mcp_servers.private-tool.enabled']!==false||p.config.mcp_servers||p.config['mcp_servers.bundled-tool.enabled']!==undefined)throw Error('scope policy mismatch');
if((p.config['windows.sandbox']==='unelevated')!==(access==='workspace_tools_unelevated'))throw Error('backend mismatch');
}
rl.on('line',line=>{const m=JSON.parse(line),p=m.params||{};switch(m.method){
case 'initialized':return;
case 'initialize':reply(m.id,{userAgent:'codex-native-fixture'});return;
case 'account/gatewayOAuth/read':reply(m.id,{required:false,status:null});return;
case 'config/read':if(p.cwd!==cwd||p.includeLayers!==false)throw Error('settings scope mismatch');reply(m.id,{config:{model:'new-model',model_provider:'new-route',model_reasoning_effort:'high',api_key:'not-to-leave-owner'},layers:[]});return;
case 'mcpServerStatus/list':if(native)throw Error('native mode must not require legacy inventory');reply(m.id,{data:[{name:'private-tool',pluginId:null},{name:'bundled-tool',pluginId:'plugin-x'},{name:'codex_apps',pluginId:null}],nextCursor:null});return;
case 'thread/start':
if(rejectCreate){rejectCreate=false;process.stdout.write(JSON.stringify({id:m.id,error:{code:9,message:'fixture create rejected'}})+'\n');return;}
checkScope(p);cwd=p.cwd;loaded=true;reply(m.id,{thread:thread()});return;
case 'thread/resume':
if(!count){process.stdout.write(JSON.stringify({id:m.id,error:{code:-32600,message:'no rollout found'}})+'\n');return;}
checkScope(p);cwd=p.cwd;loaded=true;reply(m.id,{thread:thread()});return;
case 'thread/read':
if(p.includeTurns&&!count){process.stdout.write(JSON.stringify({id:m.id,error:{code:-32601,message:'list_turns is not supported yet'}})+'\n');return;}
reply(m.id,{thread:thread()});return;
case 'turn/start':{
const expectedType=access==='full_access'?'dangerFullAccess':(access==='read_only'||!tools)?'readOnly':'workspaceWrite';
if(p.approvalPolicy!=='never'||p.sandboxPolicy.type!==expectedType)throw Error('turn policy mismatch');
if(native){if(p.disabledPluginIds!==undefined||p.sandboxPolicy.networkAccess!==undefined||p.sandboxPolicy.excludeTmpdirEnvVar!==undefined)throw Error('native policy narrowed');
if(access==='workspace_write'&&(p.sandboxPolicy.writableRoots.length!==1||p.sandboxPolicy.writableRoots[0]!==cwd))throw Error('native workspace mismatch');
if(access!=='workspace_write'&&p.sandboxPolicy.writableRoots!==undefined)throw Error('unexpected native roots');}
else {if(p.sandboxPolicy.networkAccess!==false)throw Error('legacy network policy mismatch');
if(tools&&(!p.sandboxPolicy.excludeTmpdirEnvVar||!p.sandboxPolicy.excludeSlashTmp||p.sandboxPolicy.writableRoots.length!==1||p.sandboxPolicy.writableRoots[0]!==cwd))throw Error('write roots mismatch');
if(!p.disabledPluginIds.includes('plugin-x'))throw Error('legacy plugins mismatch');}
if(!loaded)throw Error('turn not loaded');
if(active){process.stdout.write(JSON.stringify({id:m.id,error:{code:1,message:'busy'}})+'\n');return;}
const id='native-turn-'+(++count);const user={type:'userMessage',id:'user-'+count,clientId:p.clientUserMessageId,content:p.input};
const turn={id,status:'inProgress',items:[user]};turns.push(turn);active=id;reply(m.id,{turn});
notify('turn/started',{threadId:'fixture-native',turn:{id}});notify('item/completed',{threadId:'fixture-native',turnId:id,item:user});
if(count===1){const item={type:'agentMessage',id:'assistant-1',phase:'final_answer',text:''};
notify('item/started',{threadId:'fixture-native',turnId:id,item});
notify('item/agentMessage/delta',{threadId:'fixture-native',turnId:'old-turn',itemId:item.id,delta:'stale'});
notify('item/agentMessage/delta',{threadId:'fixture-native',turnId:id,itemId:item.id,delta:'preview only'});}
if(count===2){const item={type:'agentMessage',id:'assistant-2',text:'second answer',phase:'final_answer'};turn.items.push(item);
notify('item/completed',{threadId:'fixture-native',turnId:id,item});turn.status='completed';active=null;notify('turn/completed',{threadId:'fixture-native',turn});}return;}
case 'turn/interrupt':
if(p.turnId!==active){process.stdout.write(JSON.stringify({id:m.id,error:{code:2,message:'stale turn'}})+'\n');return;}
const turn=turns.find(t=>t.id===active);turn.status='interrupted';active=null;loaded=false;reply(m.id,{});notify('turn/completed',{threadId:'fixture-native',turn});return;
}});
"#;

    #[test]
    fn managed_process_inherits_native_features_and_uses_thread_scoped_restrictions() {
        let command = managed_command(std::ffi::OsStr::new("codex.exe"), "C:/test workspace");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["app-server", "--stdio"].map(std::ffi::OsStr::new)
        );
        assert_eq!(
            command.get_current_dir(),
            Some(std::path::Path::new("C:/test workspace"))
        );
        let removed = command
            .get_envs()
            .map(|(key, value)| (key.to_string_lossy().to_string(), value.is_none()))
            .collect::<std::collections::BTreeMap<_, _>>();
        if cfg!(windows) {
            assert_eq!(removed.len(), 2);
            assert_eq!(removed.get("CODEX_WINDOWS_REGISTERED_CORE"), Some(&true));
            assert_eq!(
                removed.get("CODEX_WINDOWS_SANDBOX_PACKAGE_FAMILY"),
                Some(&true)
            );
        } else {
            assert!(removed.is_empty());
        }
    }

    #[test]
    fn configured_mcp_disable_overrides_preserve_native_transport_definitions() {
        let mut overrides = serde_json::Map::new();
        let mut plugins = HashSet::new();
        disable_inventory_server(
            &json!({"name":"private-tool","pluginId":null}),
            &mut overrides,
            &mut plugins,
        )
        .unwrap();
        assert_eq!(
            Value::Object(overrides),
            json!({"mcp_servers.private-tool.enabled":false})
        );
        assert!(plugins.is_empty());
    }

    #[test]
    fn legacy_virtual_apps_are_disabled_by_feature_without_inventing_mcp_transport() {
        let mut overrides = serde_json::Map::new();
        let mut plugins = HashSet::new();
        disable_inventory_server(
            &json!({"name":"codex_apps","pluginId":null}),
            &mut overrides,
            &mut plugins,
        )
        .unwrap();
        assert!(overrides.is_empty());
        assert_eq!(Access::Text.config(&json!({}))["features.apps"], false);
        assert!(plugins.is_empty());
    }

    #[test]
    fn plugin_mcp_disable_uses_owner_without_inventing_a_config_transport() {
        let mut overrides = serde_json::Map::new();
        let mut plugins = HashSet::new();
        disable_inventory_server(
            &json!({"name":"bundled-tool","pluginId":"plugin-x"}),
            &mut overrides,
            &mut plugins,
        )
        .unwrap();
        assert!(overrides.is_empty());
        assert_eq!(plugins, HashSet::from(["plugin-x".to_string()]));
    }

    #[test]
    fn unsafe_inventory_names_and_plugin_ids_fail_before_overriding_config() {
        for server in [
            json!({"name":"other.enabled"}),
            json!({"name":"quoted\"name"}),
            json!({"name":"private-tool","pluginId":""}),
            json!({"name":"private-tool","pluginId":7}),
        ] {
            let mut overrides = serde_json::Map::new();
            let mut plugins = HashSet::new();
            assert_eq!(
                disable_inventory_server(&server, &mut overrides, &mut plugins).unwrap_err(),
                "CODEX_TOOL_INVENTORY_INVALID"
            );
            assert!(overrides.is_empty());
            assert!(plugins.is_empty());
        }
    }

    #[test]
    fn controller_fixture_child() {
        let Some(workspace) = std::env::var_os("HIMIND_CODEX_CONTROLLER_TEST_WORKSPACE") else {
            return;
        };
        let workspace = workspace.to_string_lossy().to_string();
        // Unit-test leases use a process-scoped store; the public protocol
        // fixture must hold its competing lease inside the native owner.
        let mut foreign = (std::env::var("HIMIND_CODEX_CONTROLLER_TEST_FOREIGN_LEASE").as_deref()
            == Ok("1"))
        .then(|| {
            crate::workspace_lease::RuntimeLeaseGuard::acquire(
                std::path::Path::new(&workspace),
                "foreign-public-fixture",
                60,
            )
            .unwrap()
        });
        let mut worker = None;
        let mut stop_handle = None;
        let worker_workspace = workspace.clone();
        controller::resolve(PROVIDER, &workspace, |listener, token, stop, ready| {
            stop_handle = Some(stop.clone());
            worker = Some(std::thread::spawn(move || {
                let mut command =
                    Command::new(crate::runtime::process::resolve_executable("node").unwrap());
                command.args(["-e", FIXTURE]);
                run_command(
                    listener,
                    token,
                    worker_workspace,
                    stop,
                    ready,
                    command,
                    None,
                );
            }));
        })
        .unwrap();
        use std::io::Read;
        loop {
            let mut byte = [0u8; 1];
            if std::io::stdin().read(&mut byte).unwrap_or(0) == 0 || byte[0] != b'r' {
                break;
            }
            foreign.take();
            std::fs::write(
                std::path::Path::new(&workspace).join("fixture-foreign-lease-released"),
                b"released",
            )
            .unwrap();
        }
        stop_handle.unwrap().store(true, Ordering::Release);
        worker.unwrap().join().unwrap();
    }

    #[test]
    fn native_adapter_preserves_two_turns_and_never_interrupts_a_newer_turn_with_an_old_id() {
        verify_native_adapter_access(None);
    }

    #[test]
    fn workspace_tools_use_exact_scoped_policy_on_create_send_and_resume() {
        verify_native_adapter_access(Some("workspace_tools"));
    }

    #[test]
    fn explicit_native_full_access_uses_inherited_tools_on_create_send_and_resume() {
        verify_native_adapter_access(Some("full_access"));
    }

    #[test]
    fn explicit_native_read_only_uses_native_read_policy_on_create_send_and_resume() {
        verify_native_adapter_access(Some("read_only"));
    }

    #[test]
    fn explicit_native_workspace_uses_native_policy_on_create_send_and_resume() {
        verify_native_adapter_access(Some("workspace_write"));
    }

    #[test]
    #[cfg(windows)]
    fn compatibility_tools_use_only_the_explicit_thread_backend() {
        verify_native_adapter_access(Some("workspace_tools_unelevated"));
    }

    const MIXED_CONTROLLER_FIXTURE: &str = r#"
const assert = require('node:assert/strict');
const readline = require('node:readline').createInterface({input: process.stdin});
const order = process.env.HIMIND_CODEX_FIXTURE_LEGACY_FIRST === '1'
    ? ['legacy-thread', 'full-thread'] : ['full-thread', 'legacy-thread'];
const threads = new Map();
const calls = [];
const reply = (id, result) => process.stdout.write(JSON.stringify({id, result}) + '\n');
const metadata = thread => ({id: thread.id, cwd: thread.cwd, status: {type: thread.loaded ? 'idle' : 'notLoaded'}});

function checkScope(params, threadId) {
    assert.equal(params.approvalPolicy, 'never');
    assert.equal(params.sandbox, threadId === 'full-thread' ? 'danger-full-access' : 'workspace-write');
    if (threadId === 'full-thread') {
        assert.deepEqual(params.config, {});
    } else {
        assert.equal(params.config['features.apps'], false);
        assert.equal(params.config['features.hooks'], false);
        assert.equal(params.config['features.shell_tool'], true);
        assert.equal(params.config['mcp_servers.private-tool.enabled'], false);
    }
}

readline.on('line', line => {
    const {id, method, params = {}} = JSON.parse(line);
    switch (method) {
        case 'initialized': return;
        case 'initialize': return reply(id, {userAgent: 'mixed-permission-fixture'});
        case 'account/gatewayOAuth/read': return reply(id, {required: false});
        case 'mcpServerStatus/list':
            calls.push('inventory');
            return reply(id, {data: [{name: 'private-tool', pluginId: null}, {name: 'bundled-tool', pluginId: 'plugin-x'}], nextCursor: null});
        case 'thread/start': {
            const threadId = order[threads.size];
            assert.ok(threadId, 'a resume must not create another native thread');
            checkScope(params, threadId);
            const thread = {id: threadId, cwd: params.cwd, loaded: true, turnCount: 0};
            threads.set(threadId, thread);
            calls.push('create:' + threadId);
            return reply(id, {thread: metadata(thread)});
        }
        case 'fixture/calls': return reply(id, calls);
    }
    const thread = threads.get(params.threadId);
    assert.ok(thread, 'every operation must retain an original native thread ID');
    switch (method) {
        case 'thread/read': return reply(id, {thread: metadata(thread)});
        case 'thread/resume':
            assert.equal(thread.loaded, false);
            assert.equal(params.cwd, thread.cwd);
            checkScope(params, thread.id);
            thread.loaded = true;
            calls.push('resume:' + thread.id);
            return reply(id, {thread: metadata(thread)});
        case 'turn/start': {
            assert.equal(thread.loaded, true);
            assert.equal(params.approvalPolicy, 'never');
            if (thread.id === 'full-thread') {
                assert.deepEqual(params.sandboxPolicy, {type: 'dangerFullAccess'});
                assert.equal(Object.hasOwn(params, 'disabledPluginIds'), false);
            } else {
                assert.equal(params.sandboxPolicy.type, 'workspaceWrite');
                assert.equal(params.sandboxPolicy.networkAccess, false);
                assert.deepEqual(params.sandboxPolicy.writableRoots, [thread.cwd]);
                assert.deepEqual(params.disabledPluginIds, ['plugin-x']);
            }
            calls.push('send:' + thread.id);
            thread.loaded = false; // Force the next send to resume this precise thread.
            const turn = {id: thread.id + '-' + (++thread.turnCount), status: 'completed'};
            process.stdout.write(JSON.stringify({method: 'turn/completed', params: {threadId: thread.id, turn}}) + '\n');
            return reply(id, {turn});
        }
        default: throw Error('unexpected RPC: ' + method);
    }
});
"#;

    #[test]
    fn shared_controller_keeps_legacy_and_full_access_isolated_in_both_orders() {
        for legacy_first in [true, false] {
            let root = std::env::temp_dir().join(format!(
                "himind-codex-mixed-{}-{legacy_first}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let workspace = crate::workspace_registry::normalize_path(
                &crate::extension_workspace::display_path(&root),
            )
            .unwrap();
            let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
            let mut command =
                Command::new(crate::runtime::process::resolve_executable("node").unwrap());
            command.args(["-e", MIXED_CONTROLLER_FIXTURE]).env(
                "HIMIND_CODEX_FIXTURE_LEGACY_FIRST",
                if legacy_first { "1" } else { "0" },
            );
            let (mut command, mut launch) = Launch::prepare(&command, None).unwrap();
            let write_leases = Arc::new(Mutex::new(write_lease::WriteLeases::default()));
            let observed_leases = write_leases.clone();
            let process = CodexProcess::start(
                &mut command,
                Arc::new(move |message| {
                    observed_leases.lock().unwrap().observe(&message);
                    Ok(())
                }),
            )
            .unwrap();
            launch.initialized(&process, None).unwrap();
            let execute = handler(
                process.rpc.clone(),
                ledger.clone(),
                workspace.clone(),
                Arc::new(launch),
                write_leases,
            );
            let mut profiles = [
                ("workspace_tools", "legacy-thread"),
                ("full_access", "full-thread"),
            ];
            if !legacy_first {
                profiles.reverse();
            }
            let mut bindings = Vec::new();
            let mut expected_calls = Vec::new();
            let send = |session_id: &str, native: &str, index: usize| {
                let expected_turn = format!("{native}-{index}");
                let accepted = execute(json!({
                    "operation":"send", "session_id":session_id,
                    "content":"mixed permission regression", "request_id":expected_turn,
                }))
                .unwrap();
                assert_eq!(accepted["result"]["value"]["turn_id"], expected_turn);
            };
            for (access, native) in profiles {
                let created =
                    execute(json!({"operation":"create","execution_access":access})).unwrap();
                assert_eq!(created["provider_session_id"], native);
                let reference = super::super::control::SessionRuntimeReference::new_managed(
                    PROVIDER,
                    native,
                    Some(workspace.clone()),
                    None,
                )
                .unwrap();
                ledger
                    .register_session_binding_with_executor(
                        &reference,
                        Some(access),
                        Some(&serde_json::from_value(created["executor_binding"].clone()).unwrap()),
                    )
                    .unwrap();
                send(&reference.session_id, native, 1);
                if access == "workspace_tools" {
                    expected_calls.push("inventory".to_owned());
                }
                expected_calls.extend([format!("create:{native}"), format!("send:{native}")]);
                bindings.push((reference, access, native));
            }
            for (reference, access, native) in bindings {
                send(&reference.session_id, native, 2);
                expected_calls.extend([format!("resume:{native}"), format!("send:{native}")]);
                assert_eq!(
                    ledger.get_session_binding(&reference.session_id).unwrap(),
                    Some(reference.clone())
                );
                assert_eq!(
                    ledger
                        .session_execution_access(&reference.session_id)
                        .unwrap()
                        .as_deref(),
                    Some(access)
                );
            }
            assert_eq!(
                process.rpc.call("fixture/calls", json!({})).unwrap(),
                json!(expected_calls)
            );
        }
    }

    fn verify_native_adapter_access(access: Option<&str>) {
        let root = std::env::temp_dir().join(format!(
            "himind-codex-native-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = crate::workspace_registry::normalize_path(
            &crate::extension_workspace::display_path(&root),
        )
        .unwrap();
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let observer_ledger = ledger.clone();
        let observer_workspace = workspace.clone();
        let live = Arc::new(Mutex::new(LiveNotifications::default()));
        let observer_live = live.clone();
        let observer = Arc::new(move |message| {
            observer_live
                .lock()
                .unwrap()
                .observe(&observer_ledger, &observer_workspace, &message)
        });
        let node = crate::runtime::process::resolve_executable("node").unwrap();
        let mut command = Command::new(node);
        command.args(["-e", FIXTURE]);
        command.env("HIMIND_CODEX_FIXTURE_ACCESS", access.unwrap_or_default());
        let (mut command, mut launch) = Launch::prepare(&command, None).unwrap();
        let process = CodexProcess::start(&mut command, observer).unwrap();
        launch.initialized(&process, None).unwrap();
        let launch = Arc::new(launch);
        live.lock().unwrap().launch = Some(launch.clone());
        let execute = handler(
            process.rpc.clone(),
            ledger.clone(),
            workspace.clone(),
            launch,
            live.lock().unwrap().write_leases.clone(),
        );
        assert_eq!(
            execute(json!({"operation":"probe"})).unwrap()["supports_turn_interrupt"],
            true
        );
        let created = execute(json!({"operation":"create","execution_access":access})).unwrap();
        assert_eq!(created["provider_session_id"], "fixture-native");
        let reference = super::super::control::SessionRuntimeReference::new_managed(
            PROVIDER,
            "fixture-native",
            Some(workspace),
            None,
        )
        .unwrap();
        ledger
            .register_session_binding_with_executor(
                &reference,
                access,
                Some(&serde_json::from_value(created["executor_binding"].clone()).unwrap()),
            )
            .unwrap();
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            reopened
                .session_execution_access(&reference.session_id)
                .unwrap()
                .as_deref(),
            Access::parse(access).unwrap().persisted_value()
        );
        let settings =
            execute(json!({"operation":"settings","session_id":reference.session_id})).unwrap();
        assert_eq!(settings["current_model"]["model"], "existing-model");
        assert_eq!(settings["new_conversation_default"]["model"], "new-model");
        assert!(!settings.to_string().contains("not-to-leave-owner"));
        assert!(ledger
            .list_session_events(&reference.session_id, 0, 10)
            .unwrap()
            .0
            .is_empty());
        let empty =
            execute(json!({"operation":"snapshot","session_id":reference.session_id})).unwrap();
        assert_eq!(empty["messages"], json!([]));
        if Access::parse(access).unwrap().writable() {
            let foreign =
                crate::workspace_lease::RuntimeLeaseGuard::acquire(&root, "foreign-writer", 60)
                    .unwrap();
            assert_eq!(execute(json!({"operation":"send","session_id":reference.session_id,"content":"must not dispatch","request_id":"lease-rejected-request"})).unwrap_err(), "CODEX_WORKSPACE_WRITE_BUSY");
            let empty =
                execute(json!({"operation":"snapshot","session_id":reference.session_id})).unwrap();
            assert_eq!(empty["messages"], json!([]));
            drop(foreign);
        }
        let first=execute(json!({"operation":"send","session_id":reference.session_id,"content":"first","request_id":"first-provider-request"})).unwrap();
        assert_eq!(first["result"]["value"]["turn_id"], "native-turn-1");
        if Access::parse(access).unwrap().writable() {
            assert!(crate::workspace_lease::RuntimeLeaseGuard::acquire(
                &root,
                "competing-active-turn",
                60,
            )
            .is_err());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let visible =
                execute(json!({"operation":"preview","session_id":reference.session_id})).unwrap();
            if !visible.is_null() {
                assert_eq!(visible["content"], "preview only");
                assert_eq!(visible["turn_id"], "native-turn-1");
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(execute(json!({"operation":"send","session_id":reference.session_id,"content":"busy input","request_id":"busy-request"})).unwrap_err(),"SESSION_BUSY");
        assert_eq!(
            execute(json!({"operation":"interrupt","session_id":reference.session_id}))
                .unwrap_err(),
            "SESSION_TURN_REQUIRED"
        );
        assert_eq!(execute(json!({"operation":"interrupt","session_id":reference.session_id,"expected_turn_id":"old-turn"})).unwrap_err(),"CODEX_RPC_REJECTED");
        execute(json!({"operation":"interrupt","session_id":reference.session_id,"expected_turn_id":"native-turn-1"})).unwrap();
        // A send payload cannot replace the immutable ledger choice, including
        // on a resumed legacy text/workspace thread.
        let second=execute(json!({"operation":"send","session_id":reference.session_id,"content":"second","request_id":"second-provider-request","execution_access":"full_access"})).unwrap();
        assert_eq!(second["result"]["value"]["turn_id"], "native-turn-2");
        let snapshot =
            execute(json!({"operation":"snapshot","session_id":reference.session_id})).unwrap();
        assert_eq!(snapshot["messages"].as_array().unwrap().len(), 3);
        assert!(snapshot["active_turn_id"].is_null());
        execute(json!({"operation":"reconcile","session_id":reference.session_id})).unwrap();
        let events = ledger
            .list_session_events(&reference.session_id, 0, 200)
            .unwrap()
            .0;
        assert_eq!(events.len(), 7);
        assert!(
            execute(json!({"operation":"preview","session_id":reference.session_id}))
                .unwrap()
                .is_null()
        );
        assert!(!serde_json::to_string(&events)
            .unwrap()
            .contains("preview only"));
        assert!(events.iter().any(|e| e.event.event_type == "turn.canceled"
            && e.event.turn_id.as_deref() == Some("native-turn-1")));
        assert!(events.iter().any(|e| e.event.event_type == "turn.completed"
            && e.event.turn_id.as_deref() == Some("native-turn-2")));
        assert_eq!(
            events
                .iter()
                .filter(|e| e.event.event_type == "message.user")
                .count(),
            2
        );
    }
}
