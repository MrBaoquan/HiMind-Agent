//! Managed personal Codex sessions. Native RPC stays inside the owning process;
//! ChatOnly uses a separate identity-bound controller and scratch scope.
use super::{
    codex_access::Access,
    codex_events,
    codex_rpc::{CodexProcess, Rpc},
    controller, preview,
};
use crate::channels::contracts::require_identifier;
use crate::store::local_runs::channel_records::ChannelReceiverLease;
use crate::store::local_runs::{
    channel_session_profiles::{PersonalChatExecutionProfile, PersonalChatExecutionProviderPin},
    LocalRunLedger,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::{Duration, Instant};

const PROVIDER: &str = crate::runtime::PROVIDER_CODEX;
const PERSONAL_CONTROLLER_PROVIDER: &str = "personal.codex";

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
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_access: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_references: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_route: Option<crate::session_service::service_routes::ServiceRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_executor: Option<SessionExecutorBinding>,
}

const CHANNEL_INTERRUPT: &str = "personal_interrupt_from_channel";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ChannelInterrupt {
    operation: String,
    session_id: String,
    expected_turn_id: String,
    lease: ChannelReceiverLease,
    event_id: String,
}

#[derive(Clone)]
struct PersonalOwner {
    installation_id: String,
    local_principal_id: String,
    provider_pin: PersonalChatExecutionProviderPin,
    #[cfg(test)]
    pin_resolver: fn(
        Option<&PersonalChatExecutionProviderPin>,
    ) -> Result<PersonalChatExecutionProviderPin, String>,
}

/// Workspace-free ChatOnly session owner. Each managed conversation gets a
/// ledger-derived empty scratch cwd and its own native Codex thread.
pub(crate) struct PersonalChatRuntime {
    ledger: LocalRunLedger,
    owner: PersonalOwner,
    cwd: PathBuf,
}

impl PersonalChatRuntime {
    pub(crate) fn new(
        ledger: LocalRunLedger,
        installation_id: &str,
        local_principal_id: &str,
        provider_pin: PersonalChatExecutionProviderPin,
        cwd: PathBuf,
    ) -> Result<Self, String> {
        require_identifier("INSTALLATION_ID", installation_id)?;
        require_identifier("LOCAL_PRINCIPAL_ID", local_principal_id)?;
        if provider_pin.provider_id != PROVIDER {
            return Err("PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED".into());
        }
        crate::session_service::personal_chat::require_current_provider_pin(Some(&provider_pin))?;
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err("PERSONAL_CHAT_SCRATCH_ROOT_INVALID".into());
        }
        let owner = PersonalOwner {
            installation_id: installation_id.into(),
            local_principal_id: local_principal_id.into(),
            provider_pin,
            #[cfg(test)]
            pin_resolver: crate::session_service::personal_chat::require_current_provider_pin,
        };
        Ok(Self {
            ledger,
            owner,
            cwd: std::fs::canonicalize(cwd).map_err(|_| "PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?,
        })
    }

    fn profile(&self, session_id: &str) -> Result<PersonalChatExecutionProfile, String> {
        let cwd = crate::workspace_registry::normalize_path(
            self.cwd
                .to_str()
                .ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?,
        )?;
        validate_personal_profile(&self.ledger, &self.owner, session_id, &cwd)
    }

    fn call(&self, session_id: &str, request: Request) -> Result<Value, String> {
        let profile = self.profile(session_id)?;
        let cwd = profile
            .runtime_cwd
            .to_str()
            .ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        call_personal_owner(self.ledger.clone(), self.owner.clone(), cwd, request)
    }

    pub(crate) fn send(
        &self,
        session_id: &str,
        content: &str,
        provider_request_id: &str,
    ) -> Result<Value, String> {
        self.call(
            session_id,
            Request {
                operation: "send".into(),
                session_id: Some(session_id.into()),
                content: Some(content.into()),
                request_id: Some(provider_request_id.into()),
                expected_turn_id: None,
                image_data: None,
                model_id: None,
                reasoning_effort: None,
                execution_access: None,
                skill_references: None,
                service_route: None,
                expected_executor: None,
            },
        )
    }

    pub(crate) fn reconcile(&self, session_id: &str) -> Result<Value, String> {
        self.call(
            session_id,
            Request {
                operation: "reconcile".into(),
                session_id: Some(session_id.into()),
                content: None,
                request_id: None,
                expected_turn_id: None,
                image_data: None,
                model_id: None,
                reasoning_effort: None,
                execution_access: None,
                skill_references: None,
                service_route: None,
                expected_executor: None,
            },
        )
    }

    pub(crate) fn interrupt_from_channel(
        &self,
        session_id: &str,
        expected_turn_id: &str,
        lease: &ChannelReceiverLease,
        event_id: &str,
    ) -> Result<Value, String> {
        let profile = self.profile(session_id)?;
        let workspace = crate::workspace_registry::normalize_path(
            profile
                .runtime_cwd
                .to_str()
                .ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?,
        )?;
        let client = controller::existing(PERSONAL_CONTROLLER_PROVIDER, &workspace)
            .ok_or("PERSONAL_CHAT_SESSION_UNAVAILABLE")?;
        let request = ChannelInterrupt {
            operation: CHANNEL_INTERRUPT.into(),
            session_id: session_id.into(),
            expected_turn_id: expected_turn_id.into(),
            lease: lease.clone(),
            event_id: event_id.into(),
        };
        client.call(serde_json::to_value(request).map_err(|_| "CODEX_COMMAND_INVALID")?)
    }

    pub(crate) fn interrupt(
        &self,
        session_id: &str,
        expected_turn_id: &str,
    ) -> Result<Value, String> {
        self.call(
            session_id,
            Request {
                operation: "interrupt".into(),
                session_id: Some(session_id.into()),
                content: None,
                request_id: None,
                expected_turn_id: Some(expected_turn_id.into()),
                image_data: None,
                model_id: None,
                reasoning_effort: None,
                execution_access: None,
                skill_references: None,
                service_route: None,
                expected_executor: None,
            },
        )
    }
}

pub(in crate::session_service) fn create_personal_chat_native(
    ledger: LocalRunLedger,
    installation_id: &str,
    local_principal_id: &str,
    cwd: &Path,
    provider_pin: &PersonalChatExecutionProviderPin,
) -> Result<String, String> {
    require_identifier("INSTALLATION_ID", installation_id)?;
    require_identifier("LOCAL_PRINCIPAL_ID", local_principal_id)?;
    if provider_pin.provider_id != PROVIDER
        || crate::session_service::personal_chat::require_current_provider_pin(Some(provider_pin))?
            != *provider_pin
    {
        return Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into());
    }
    let metadata =
        std::fs::symlink_metadata(cwd).map_err(|_| "PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
    if !metadata.is_dir()
        || super::personal_chat_scope::is_reparse_point(&metadata)
        || std::fs::read_dir(cwd)
            .map_err(|_| "PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?
            .next()
            .is_some()
    {
        return Err("PERSONAL_CHAT_SCRATCH_ROOT_INVALID".into());
    }
    let owner = PersonalOwner {
        installation_id: installation_id.into(),
        local_principal_id: local_principal_id.into(),
        provider_pin: provider_pin.clone(),
        #[cfg(test)]
        pin_resolver: crate::session_service::personal_chat::require_current_provider_pin,
    };
    let workspace = crate::workspace_registry::normalize_path(
        cwd.to_str().ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?,
    )?;
    let created = call_personal_owner(
        ledger,
        owner,
        &workspace,
        Request {
            operation: "create".into(),
            session_id: None,
            content: None,
            request_id: None,
            expected_turn_id: None,
            image_data: None,
            model_id: None,
            reasoning_effort: None,
            execution_access: None,
            skill_references: None,
            service_route: None,
            expected_executor: None,
        },
    )?;
    created["provider_session_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512)
        .map(str::to_owned)
        .ok_or_else(|| "CODEX_THREAD_INVALID".into())
}

fn call_personal_owner(
    ledger: LocalRunLedger,
    owner: PersonalOwner,
    cwd: &str,
    request: Request,
) -> Result<Value, String> {
    let workspace = crate::workspace_registry::normalize_path(cwd)?;
    let worker_workspace = workspace.clone();
    let client = controller::resolve(
        PERSONAL_CONTROLLER_PROVIDER,
        &workspace,
        move |listener, token, stop, ready| {
            std::thread::spawn(move || {
                run_personal(
                    listener,
                    token,
                    worker_workspace,
                    stop,
                    ready,
                    ledger,
                    owner,
                )
            });
        },
    )?;
    client.call(serde_json::to_value(request).map_err(|_| "CODEX_COMMAND_INVALID")?)
}

fn run_personal(
    listener: TcpListener,
    token: String,
    workspace: String,
    stop: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
    ledger: LocalRunLedger,
    owner: PersonalOwner,
) {
    let executable = match crate::runtime::codex::resolve_codex_executable() {
        Ok((executable, _)) => executable,
        Err(_) => {
            let _ = ready.send(Err("CODEX_RUNTIME_UNAVAILABLE".into()));
            return;
        }
    };
    let mut command = personal_command(&executable, &workspace);
    command.env_remove("HIMIND_CODEX_FIXTURE_ACCESS");
    run_command_with_context(
        listener,
        token,
        workspace,
        stop,
        ready,
        command,
        ledger,
        Some(owner),
        None,
    );
}

fn validate_personal_profile(
    ledger: &LocalRunLedger,
    owner: &PersonalOwner,
    session_id: &str,
    workspace: &str,
) -> Result<PersonalChatExecutionProfile, String> {
    let profile = ledger
        .personal_chat_session_profile(
            session_id,
            &owner.installation_id,
            &owner.local_principal_id,
        )
        .map_err(|_| "PERSONAL_CHAT_PROFILE_UNAVAILABLE")?
        .ok_or("PERSONAL_CHAT_SESSION_UNAVAILABLE")?;
    let pin = profile
        .create_binding
        .execution_provider
        .as_ref()
        .ok_or("PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED")?;
    let current = {
        #[cfg(test)]
        {
            (owner.pin_resolver)(Some(pin))?
        }
        #[cfg(not(test))]
        {
            crate::session_service::personal_chat::require_current_provider_pin(Some(pin))?
        }
    };
    let canonical_cwd = super::personal_chat_scope::validate_existing_scratch(ledger, session_id)?;
    let canonical_profile_cwd = std::fs::canonicalize(&profile.runtime_cwd)
        .map_err(|_| "PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
    let metadata = std::fs::symlink_metadata(&profile.runtime_cwd)
        .map_err(|_| "PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
    if current != owner.provider_pin
        || pin != &owner.provider_pin
        || profile.binding.runtime_provider != PROVIDER
        || profile.binding.workspace_ref.is_some()
        || profile.binding.project_id.is_some()
        || profile.binding.history_session_id.is_some()
        || profile.create_binding.channel_route.is_none()
        || canonical_cwd != canonical_profile_cwd
        || !crate::workspace_registry::paths_equal(
            workspace,
            &crate::workspace_registry::normalize_path(&canonical_cwd.to_string_lossy())?,
        )
        || !metadata.is_dir()
        || super::personal_chat_scope::is_reparse_point(&metadata)
    {
        return Err("PERSONAL_CHAT_PROFILE_INVALID".into());
    }
    // Keep the ledger's path spelling in the profile used by the dispatch guard.
    Ok(profile)
}

pub(crate) fn creation_access(value: Option<&str>) -> Result<Option<String>, String> {
    Ok(Access::parse(value)?.persisted_value().map(str::to_owned))
}

pub(crate) fn call(workspace: &str, request: Request) -> Result<Value, String> {
    let normalized = crate::workspace_registry::normalize_path(workspace)?;
    if !std::path::Path::new(workspace).is_dir() {
        return Err("SESSION_WORKSPACE_INVALID".into());
    }
    if request.operation == "steer" {
        return controller::existing(PROVIDER, &normalized)
            .ok_or("SESSION_STEER_UNAVAILABLE")?
            .call(serde_json::to_value(request).map_err(|_| "CODEX_COMMAND_INVALID")?);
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

/// Ask only an existing owner; polling never launches or resumes native state.
pub(crate) fn supports_steer(workspace: &str) -> bool {
    controller::existing(PROVIDER, workspace)
        .and_then(|owner| {
            owner
                .call_with_timeout(
                    json!({"operation":"capabilities"}),
                    Duration::from_millis(350),
                )
                .ok()
        })
        .is_some_and(|value| value["supports_turn_steer"] == true)
}

pub(crate) fn question_control(workspace: &str, input: Value) -> Result<Value, String> {
    let owner = controller::existing(PROVIDER, workspace).ok_or("SESSION_INTERACTION_EXPIRED")?;
    owner.call_with_timeout(input, Duration::from_secs(3))
}

/// Passive metadata collection uses an existing owner and never starts Codex or
/// issues a provider RPC. A slow/unavailable owner remains unknown to callers.
pub(crate) fn question_snapshot(
    workspace: &str,
    session: &str,
    turn: &str,
) -> Result<Value, String> {
    let owner = controller::existing(PROVIDER, workspace).ok_or("SESSION_INTERACTION_EXPIRED")?;
    owner.call_with_timeout(
        json!({"operation":"question.list","session_id":session,"turn_id":turn}),
        Duration::from_millis(250),
    )
}

fn persist(
    ledger: &LocalRunLedger,
    workspace: &str,
    event: &super::events::SessionRuntimeEvent,
    personal: Option<&PersonalOwner>,
) -> Result<Option<String>, String> {
    let Some(reference) = ledger
        .session_binding_for_runtime(PROVIDER, &event.provider_session_id)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    if let Some(owner) = personal {
        let profile = validate_personal_profile(ledger, owner, &reference.session_id, workspace)?;
        if profile.binding != reference
            || reference.runtime_provider != PROVIDER
            || reference.provider_session_id != event.provider_session_id
        {
            return Err("PERSONAL_CHAT_PROFILE_INVALID".into());
        }
        ledger
            .append_session_event(event)
            .map_err(|e| e.to_string())?
            .ok_or("SESSION_BINDING_CHANGED")?;
        ledger
            .set_session_stream_state(&reference.session_id, "live")
            .map_err(|e| e.to_string())?;
        return Ok(Some(reference.session_id));
    }
    let Some(scope) = reference.workspace_ref.as_deref() else {
        return Err("SESSION_WORKSPACE_REQUIRED".into());
    };
    let scope = crate::workspace_registry::normalize_path(scope)?;
    if !crate::workspace_registry::paths_equal(&scope, workspace) {
        return Err("SESSION_WORKSPACE_MISMATCH".into());
    }
    if let Some(turn) = event.turn_id.as_deref() {
        if ledger
            .side_chat_inherits_turn(&reference.session_id, turn)
            .map_err(|error| error.to_string())?
        {
            return Ok(None);
        }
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

pub(crate) fn background_terminals(
    workspace: &str,
    session_id: &str,
    stop: Option<(&str, &str)>,
) -> Result<Value, String> {
    let owner =
        controller::existing(PROVIDER, workspace).ok_or("SESSION_BACKGROUND_UNAVAILABLE")?;
    let input = match stop {
        Some((id, owner)) => {
            json!({"operation":"background.stop","session_id":session_id,"content":id,"request_id":owner})
        }
        None => json!({"operation":"background.list","session_id":session_id}),
    };
    owner.call_with_timeout(input, Duration::from_secs(6))
}

pub(crate) fn conversation_background_terminals(
    workspace: &str,
    root: &str,
) -> Result<Value, String> {
    controller::existing(PROVIDER, workspace)
        .ok_or("SESSION_BACKGROUND_UNAVAILABLE")?
        .call_with_timeout(
            json!({"operation":"background.catalog","session_id":root}),
            Duration::from_secs(6),
        )
}

fn loaded_background_threads(rpc: &Rpc, deadline: Instant) -> Result<HashSet<String>, String> {
    let mut threads = HashSet::new();
    let mut cursors = HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..8 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let value = rpc
            .submit_guarded(
                "thread/loaded/list",
                json!({"limit":128,"cursor":cursor}),
                || Ok(()),
            )?
            .wait_preserving_connection(remaining)?;
        let data = value["data"]
            .as_array()
            .ok_or("SESSION_BACKGROUND_UNCONFIRMED")?;
        if data.len() > 128 {
            return Err("SESSION_BACKGROUND_UNCONFIRMED".into());
        }
        for id in data {
            let id = id
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 512)
                .ok_or("SESSION_BACKGROUND_UNCONFIRMED")?;
            threads.insert(id.to_owned());
        }
        match value.get("nextCursor") {
            None | Some(Value::Null) => return Ok(threads),
            Some(Value::String(next))
                if !next.is_empty() && next.len() <= 512 && cursors.insert(next.clone()) =>
            {
                cursor = Some(next.clone());
            }
            _ => break,
        }
    }
    Err("SESSION_BACKGROUND_UNCONFIRMED".into())
}

fn native_background_terminals(rpc: &Rpc, native: &str) -> Result<Vec<String>, String> {
    native_background_terminals_until(rpc, native, Instant::now() + Duration::from_secs(2))
}

fn native_background_terminals_until(
    rpc: &Rpc,
    native: &str,
    deadline: Instant,
) -> Result<Vec<String>, String> {
    let mut ids = Vec::new();
    let mut cursors = HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..8 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut params = json!({"threadId":native});
        if let Some(cursor) = cursor.take() {
            params["cursor"] = json!(cursor);
        }
        let value = rpc
            .submit_guarded("thread/backgroundTerminals/list", params, || Ok(()))?
            .wait_preserving_connection(remaining)?;
        let data = value["data"]
            .as_array()
            .ok_or("SESSION_BACKGROUND_UNCONFIRMED")?;
        for item in data {
            let id = item["processId"]
                .as_str()
                .filter(|id| valid_background_process_id(id))
                .ok_or("SESSION_BACKGROUND_UNCONFIRMED")?;
            if !ids.iter().any(|known| known == id) {
                if ids.len() == 128 {
                    return Err("SESSION_BACKGROUND_UNCONFIRMED".into());
                }
                ids.push(id.to_owned());
            }
        }
        match value.get("nextCursor") {
            Some(Value::Null) => return Ok(ids),
            Some(Value::String(next))
                if !next.is_empty() && next.len() <= 512 && cursors.insert(next.clone()) =>
            {
                cursor = Some(next.clone())
            }
            _ => break,
        }
    }
    Err("SESSION_BACKGROUND_UNCONFIRMED".into())
}

fn valid_background_process_id(id: &str) -> bool {
    id.len() <= 32 && !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

fn stop_background_terminal(rpc: &Rpc, native: &str, id: &str) -> Result<Value, String> {
    if !valid_background_process_id(id) {
        return Err("SESSION_BACKGROUND_ID_INVALID".into());
    }
    if !native_background_terminals(rpc, native)?
        .iter()
        .any(|known| known == id)
    {
        return Ok(json!({"active":false}));
    }
    // Submit once. A missing response can only be resolved by observing the
    // native list again, without disconnecting the process that owns the jobs.
    let result = rpc
        .submit_guarded(
            "thread/backgroundTerminals/terminate",
            json!({"threadId":native,"processId":id}),
            || Ok(()),
        )?
        .wait_preserving_connection(Duration::from_secs(1));
    if result.is_ok_and(|value| value["terminated"] == true) {
        return Ok(json!({"active":false}));
    }
    let active = native_background_terminals(rpc, native)?
        .iter()
        .any(|known| known == id);
    Ok(json!({"active":active}))
}

pub(crate) fn observed_queue_model(workspace: &str, session_id: &str) -> Option<QueueModel> {
    let owner = controller::existing(PROVIDER, workspace)?;
    let value = owner
        .call_with_timeout(
            json!({"operation":"queue-model","session_id":session_id}),
            Duration::from_millis(250),
        )
        .ok()?;
    serde_json::from_value(value).ok()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct QueueModel {
    pub model: String,
    pub reasoning_effort: Option<String>,
}

impl QueueModel {
    fn observed(response: &Value) -> Option<Self> {
        let model = response["model"]
            .as_str()
            .filter(|model| super::codex_models::valid_identifier(model))?;
        Some(Self {
            model: model.into(),
            reasoning_effort: response["reasoningEffort"]
                .as_str()
                .filter(|effort| super::codex_models::valid_reasoning_effort(effort))
                .map(str::to_owned),
        })
    }
}

fn remember_queue_model(
    models: &Mutex<VecDeque<(String, QueueModel)>>,
    native: &str,
    model: Option<QueueModel>,
) {
    if let Ok(mut models) = models.lock() {
        models.retain(|(id, _)| id != native);
        if let Some(model) = model {
            if models.len() == 128 {
                models.pop_front();
            }
            models.push_back((native.into(), model));
        }
    }
}

#[derive(Default)]
struct LiveNotifications {
    turns: HashMap<String, (String, String, Option<String>)>,
    pending: HashMap<String, (String, String)>,
    terminal_turns: HashSet<(String, String)>,
    terminal_order: VecDeque<(String, String)>,
    launch: Option<Arc<Launch>>,
    write_leases: Arc<Mutex<write_lease::WriteLeases>>,
}

impl LiveNotifications {
    fn register_turn(&mut self, native: String, managed: String, turn: String, request_id: String) {
        if self.terminal_turns.remove(&(native.clone(), turn.clone())) {
            return;
        }
        self.turns.insert(native, (managed, turn, Some(request_id)));
    }

    fn mark_terminal(&mut self, native: &str, turn: &str) {
        let key = (native.to_owned(), turn.to_owned());
        if !self.terminal_turns.insert(key.clone()) {
            return;
        }
        self.terminal_order.push_back(key);
        while self.terminal_order.len() > 128 {
            if let Some(expired) = self.terminal_order.pop_front() {
                self.terminal_turns.remove(&expired);
            }
        }
    }

    fn observe(
        &mut self,
        ledger: &LocalRunLedger,
        workspace: &str,
        message: &Value,
        personal: Option<&PersonalOwner>,
    ) -> Result<(), String> {
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        let native = params["threadId"]
            .as_str()
            .and_then(super::events::native_item_id);
        if method == "rawResponse/completed" {
            if personal.is_none()
                && self.launch.as_ref().is_some_and(|launch| {
                    super::codex_usage::supported_version(
                        launch.binding.version.reported_version.as_deref(),
                    )
                })
            {
                if let Some((native, (session, turn, Some(_)))) =
                    native.and_then(|id| self.turns.get(id).map(|entry| (id, entry)))
                {
                    if params["turnId"].as_str() == Some(turn.as_str()) {
                        if let Some((key, usage)) = super::codex_usage::response(params) {
                            // Metering failures never stop the transport.
                            if ledger
                                .record_conversation_response(session, native, turn, &key, &usage)
                                .is_err()
                            {
                                eprintln!("Codex conversation usage could not be persisted");
                            }
                        }
                    }
                }
            }
            return Ok(());
        }
        if let Some((managed, active_turn, _)) = native.and_then(|id| self.turns.get(id)) {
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
            let event_native = event.provider_session_id.clone();
            let event_turn = event.turn_id.clone();
            if event.event_type == "turn.started" {
                if let (Some(turn), Some((managed, request_id))) =
                    (event_turn.as_deref(), self.pending.remove(&event_native))
                {
                    self.turns.insert(
                        event_native.clone(),
                        (managed, turn.into(), Some(request_id)),
                    );
                }
            } else if event.event_type == "message.user"
                && event.payload["delivery_evidence"] == "local_dispatch"
            {
                if let (Some(turn), Some((_, active, request_id))) =
                    (event_turn.as_deref(), self.turns.get_mut(&event_native))
                {
                    if active == turn {
                        *request_id = event.payload["request_id"].as_str().map(str::to_owned);
                    }
                }
            } else if matches!(
                event.event_type.as_str(),
                "turn.completed" | "turn.canceled" | "turn.failed"
            ) {
                if let (Some(turn), Some((_, active, Some(request_id)))) =
                    (event_turn.as_deref(), self.turns.get(&event_native))
                {
                    if active == turn {
                        event.payload["request_id"] = json!(request_id);
                        event.payload["origin"] = json!("native_prompt_response");
                    }
                }
            }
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
                    if personal.is_none() && Access::parse(access.as_deref())? != Access::Text {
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
                    .is_some_and(|(_, active, _)| active == turn)
                {
                    if let Some((managed, active, _)) = self.turns.remove(native) {
                        self.mark_terminal(native, &active);
                        preview::clear(&managed, Some(&active), None);
                    }
                }
                if let Some(managed) = persist(ledger, workspace, &event, personal)? {
                    if event.event_type == "turn.started" && self.turns.len() < 64 {
                        if !self.turns.contains_key(native) {
                            self.turns
                                .insert(native.clone(), (managed, turn.clone(), None));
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
        for (_, (managed, turn, _)) in self.turns.drain() {
            preview::clear(&managed, Some(&turn), None);
        }
        self.pending.clear();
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

fn child_thread_boundary<'a>(
    thread: &'a Value,
    branch_turn: Option<&str>,
) -> Result<(Option<&'a str>, Vec<String>), String> {
    let turns = thread["turns"].as_array().ok_or("CODEX_THREAD_INVALID")?;
    let boundary = turns.iter().rposition(|turn| {
        turn["status"] == "completed"
            && branch_turn.is_none_or(|id| turn["id"].as_str() == Some(id))
    });
    if branch_turn.is_some() && boundary.is_none() {
        return Err("SESSION_FORK_TURN_UNAVAILABLE".into());
    }
    let Some(index) = boundary else {
        return Ok((None, Vec::new()));
    };
    let ids = turns[..=index]
        .iter()
        .map(|turn| {
            turn["id"]
                .as_str()
                .and_then(super::events::native_item_id)
                .filter(|_| turn["status"] != "inProgress")
                .map(str::to_owned)
                .ok_or("CODEX_THREAD_STATE_INVALID")
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((turns[index]["id"].as_str(), ids))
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

fn create_preflight_error(error: String) -> String {
    match error.as_str() {
        "CODEX_AUTH_REQUIRED" | "CODEX_AUTH_STATE_INVALID" => error,
        _ => "CODEX_CREATE_PREFLIGHT_FAILED".into(),
    }
}

fn ensure_thread_idle(
    rpc: &Rpc,
    native: &str,
    workspace: &str,
    config: &Value,
    access: Access,
    plugin_proposal: bool,
    route: Option<&crate::session_service::service_routes::ServiceRoute>,
    failed_turn: impl FnOnce() -> Result<String, String>,
) -> Result<(Option<String>, Option<QueueModel>), String> {
    let metadata = rpc.call(
        "thread/read",
        json!({"threadId":native,"includeTurns":false}),
    )?;
    let mut thread = thread_from(&metadata, native, workspace)?;
    let mut model = QueueModel::observed(&thread);
    // A just-created thread is already loaded, but may have no rollout until
    // its first turn. Resume only a thread reported as unloaded by Codex.
    if thread["status"]["type"] == "notLoaded" {
        let mut params = json!({
            "threadId":native,"cwd":workspace,"sandbox":access.sandbox(),"approvalPolicy":access.approval_policy(),
            "config":thread_config(access, config, plugin_proposal),"developerInstructions":thread_instructions(access, plugin_proposal),"excludeTurns":true
        });
        if let Some(route) = route {
            crate::session_service::service_routes::configure_codex(&mut params, route)?;
        }
        let resumed = rpc.call("thread/resume", params)?;
        thread = thread_from(&resumed, native, workspace)?;
        model = QueueModel::observed(&resumed).or_else(|| QueueModel::observed(&thread));
    }
    if route.is_some()
        && thread["modelProvider"] != crate::session_service::service_routes::CODEX_PROVIDER
    {
        return Err("SESSION_AI_SERVICE_BINDING_CHANGED".into());
    }
    match thread["status"]["type"].as_str() {
        Some("idle") => Ok((None, model)),
        Some("systemError") => {
            // Some native errors leave the turn running. Require the same
            // completed failure in the local ledger and the native thread.
            let failed_turn = failed_turn()?;
            let response = rpc.call(
                "thread/read",
                json!({"threadId":native,"includeTurns":true}),
            )?;
            let thread = thread_from(&response, native, workspace)?;
            let turns = thread["turns"]
                .as_array()
                .ok_or("CODEX_THREAD_STATE_INVALID")?;
            if thread["status"]["type"] == "active"
                || turns.iter().any(|turn| turn["status"] == "inProgress")
            {
                return Err("SESSION_BUSY".into());
            }
            if !matches!(
                thread["status"]["type"].as_str(),
                Some("idle" | "systemError")
            ) || !turns.last().is_some_and(|turn| {
                turn["id"].as_str() == Some(failed_turn.as_str()) && turn["status"] == "failed"
            }) {
                return Err("CODEX_THREAD_STATE_INVALID".into());
            }
            Ok((Some(failed_turn), model))
        }
        Some("active") => Err("SESSION_BUSY".into()),
        _ => Err("CODEX_THREAD_STATE_INVALID".into()),
    }
}

fn thread_config(access: Access, config: &Value, plugin_proposal: bool) -> Value {
    let mut config = access.config(config);
    if access == Access::Text && plugin_proposal {
        config["features.default_mode_request_user_input"] = json!(true);
    }
    config
}

fn thread_instructions(access: Access, plugin_proposal: bool) -> &'static str {
    if access == Access::Text && plugin_proposal {
        "This managed conversation provides text suggestions for one plugin proposal at a time. If clarification is necessary, use request_user_input only for ordinary proposal details. Do not ask for credentials, run commands, read or modify files, contact external services, or call any other tools. Return only user-visible text or the structured proposal."
    } else {
        access.instructions()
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
    handler_with_runtime(
        rpc,
        ledger,
        workspace,
        json!({}),
        Vec::new(),
        None,
        None,
        Some(launch),
        write_leases,
    )
}

fn handler_with_owner(
    rpc: Rpc,
    ledger: LocalRunLedger,
    workspace: String,
    config: Value,
    plugins: Vec<String>,
    personal: Option<PersonalOwner>,
    live: Option<Arc<Mutex<LiveNotifications>>>,
) -> controller::Handler {
    handler_with_runtime(
        rpc,
        ledger,
        workspace,
        config,
        plugins,
        personal,
        live,
        None,
        Arc::new(Mutex::new(write_lease::WriteLeases::default())),
    )
}

fn handler_with_runtime(
    rpc: Rpc,
    ledger: LocalRunLedger,
    workspace: String,
    config: Value,
    plugins: Vec<String>,
    personal: Option<PersonalOwner>,
    live: Option<Arc<Mutex<LiveNotifications>>>,
    launch: Option<Arc<Launch>>,
    write_leases: Arc<Mutex<write_lease::WriteLeases>>,
) -> controller::Handler {
    let locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>> = Arc::new(Mutex::new(HashMap::new()));
    let unstarted: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let observed_models = Mutex::new(VecDeque::<(String, QueueModel)>::new());
    let background_owner = format!("{:032x}", rand::random::<u128>());
    let stopping = Mutex::new(HashMap::<String, String>::new());
    let legacy_settings = Mutex::new(if personal.is_some() {
        Some((config, plugins))
    } else {
        None
    });
    Arc::new(move |input| {
        if matches!(
            input["operation"].as_str(),
            Some("question.list" | "question.answer")
        ) {
            if personal.is_some() || !rpc.connected() {
                return Err("SESSION_INTERACTION_EXPIRED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct QuestionControl {
                operation: String,
                session_id: String,
                turn_id: String,
                interaction_id: Option<String>,
                answers: Option<std::collections::BTreeMap<String, String>>,
                decision: Option<String>,
                plugin_request_id: Option<String>,
            }
            let request: QuestionControl =
                serde_json::from_value(input).map_err(|_| "SESSION_INTERACTION_INVALID")?;
            let id = request.session_id.as_str();
            let reference = ledger
                .get_public_session_binding(id)
                .map_err(|e| e.to_string())?
                .ok_or("SESSION_NOT_FOUND")?;
            let plugin_proposal = ledger
                .is_plugin_proposal_session(id)
                .map_err(|e| e.to_string())?;
            if !reference.matches_owner(PROVIDER, &workspace)
                || plugin_proposal != request.plugin_request_id.is_some()
                || (plugin_proposal && request.decision.is_some())
                || ledger.session_is_deleted(id).map_err(|e| e.to_string())?
            {
                return Err("SESSION_INTERACTION_UNAVAILABLE".into());
            }
            let lock = locks
                .lock()
                .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                .entry(id.into())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone();
            let _guard = lock.lock().map_err(|_| "CODEX_SESSION_LOCK_FAILED")?;
            let state = ledger.session_turn_state(id).map_err(|e| e.to_string())?;
            let turn = request.turn_id.as_str();
            if let Some(key) = &request.plugin_request_id {
                let item = ledger
                    .managed_session_inbox_request(id, key)
                    .map_err(|e| e.to_string())?;
                if !key.starts_with(crate::app::plugin_conversation::REQUEST_PREFIX)
                    || !item.is_some_and(|item| {
                        item.context["plugin_id"].is_string()
                            && item.turn_id.as_deref() == Some(turn)
                            && matches!(item.state.as_str(), "accepted" | "running")
                    })
                {
                    return Err("SESSION_INTERACTION_EXPIRED".into());
                }
            }
            if !rpc.connected()
                || state["active_turn"].as_str() != Some(turn)
                || stopping
                    .lock()
                    .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                    .get(id)
                    .is_some_and(|stopped| stopped == turn)
            {
                return Err("SESSION_INTERACTION_EXPIRED".into());
            }
            let mut questions = rpc
                .questions
                .lock()
                .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?;
            let thread = reference.provider_session_id.as_str();
            if request.operation == "question.list" {
                let mut list = questions.list(thread, turn);
                if plugin_proposal {
                    if let Some(items) = list.as_array_mut() {
                        items.retain(|item| {
                            item["id"]
                                .as_str()
                                .is_some_and(|id| questions.allows_plugin_answer(thread, turn, id))
                        });
                    }
                }
                return Ok(list);
            }
            let interaction_id = request
                .interaction_id
                .as_deref()
                .ok_or("SESSION_INTERACTION_INVALID")?;
            if plugin_proposal && !questions.allows_plugin_answer(thread, turn, interaction_id) {
                return Err("SESSION_INTERACTION_EXPIRED".into());
            }
            questions.answer(
                thread,
                turn,
                interaction_id,
                request.answers.as_ref(),
                request.decision.as_deref(),
                |frame| rpc.notify(frame),
            )?;
            crate::session_service::changes::notify(id);
            return Ok(json!({"submitted":true}));
        }
        let (request, channel_interrupt) =
            if input.get("operation").and_then(Value::as_str) == Some(CHANNEL_INTERRUPT) {
                if personal.is_none() {
                    return Err("PERSONAL_CHAT_SCOPE_DENIED".into());
                }
                let command: ChannelInterrupt =
                    serde_json::from_value(input).map_err(|_| "CODEX_COMMAND_INVALID")?;
                let request = Request {
                    operation: "interrupt".into(),
                    session_id: Some(command.session_id.clone()),
                    content: None,
                    request_id: None,
                    expected_turn_id: Some(command.expected_turn_id.clone()),
                    image_data: None,
                    model_id: None,
                    reasoning_effort: None,
                    execution_access: None,
                    skill_references: None,
                    service_route: None,
                    expected_executor: None,
                };
                (request, Some(command))
            } else {
                (
                    serde_json::from_value(input).map_err(|_| "CODEX_COMMAND_INVALID")?,
                    None,
                )
            };
        if personal.is_some()
            && !matches!(
                request.operation.as_str(),
                "capabilities"
                    | "probe"
                    | "create"
                    | "preview"
                    | "reconcile"
                    | "snapshot"
                    | "interrupt"
                    | "send"
            )
        {
            return Err("PERSONAL_CHAT_SCOPE_DENIED".into());
        }
        if request.operation == "capabilities" {
            return Ok(
                json!({"supports_turn_steer":personal.is_none(),"supports_message_queue":false}),
            );
        }
        if request.operation == "probe" {
            if let Some(launch) = &launch {
                launch.validate_file()?;
            }
            gateway_ready(&rpc)?;
            if personal.is_some() {
                return Ok(json!({"provider":PROVIDER,"supports_live_session":true,
                    "supports_event_stream":true,"supports_message_inject":true,
                    "supports_turn_steer":false,"supports_message_queue":false,
                    "supports_interrupt":true,"supports_turn_interrupt":true,
                    "supports_resume":true,"supports_approval":false,
                    "supports_question":false,"supports_artifact":false,
                    "supports_workspace_tools":false,"execution_access":"text_suggestions"}));
            }
            return Ok(
                json!({"provider":PROVIDER,"supports_live_session":true,"supports_event_stream":true,"supports_message_inject":true,"supports_turn_steer":true,"supports_message_queue":false,"supports_interrupt":true,"supports_turn_interrupt":true,"supports_resume":true,"supports_approval":false,"supports_question":false,"supports_artifact":false,"supports_workspace_tools":true,"execution_access":"explicit_session_choice","executor_binding":launch.as_ref().map(|launch| &launch.binding)}),
            );
        }
        if matches!(
            request.operation.as_str(),
            "skills.list" | "skills.refresh" | "skills.select"
        ) {
            if personal.is_some() {
                return Err("PERSONAL_CHAT_SCOPE_DENIED".into());
            }
            if let Some(launch) = &launch {
                launch.validate_file()?;
            }
            gateway_ready(&rpc)?;
            if let Some(expected) = &request.expected_executor {
                let actual = launch.as_ref().ok_or("SESSION_EXECUTOR_UNBOUND")?;
                expected.ensure_matches(&actual.binding)?;
            }
            if request.operation == "skills.select" {
                let id = request
                    .content
                    .as_deref()
                    .ok_or("CODEX_SKILL_REFERENCE_INVALID")?;
                let selection = super::codex_skills::select(&rpc, &workspace, id)?;
                return serde_json::to_value(selection)
                    .map_err(|_| "CODEX_SKILL_REFERENCE_INVALID".into());
            }
            let skills = super::codex_skills::catalog(
                &rpc,
                &workspace,
                request.operation == "skills.refresh",
            )?;
            return serde_json::to_value(skills).map_err(|_| "CODEX_SKILL_CATALOG_INVALID".into());
        }
        if matches!(
            request.operation.as_str(),
            "create" | "create-plugin-proposal"
        ) {
            if let Some(expected) = &request.expected_executor {
                let actual = launch.as_ref().ok_or("SESSION_EXECUTOR_UNBOUND")?;
                expected.ensure_matches(&actual.binding)?;
            }
            if let Some(launch) = &launch {
                launch.validate_file()?;
            }
            if request.service_route.is_none() {
                gateway_ready(&rpc).map_err(create_preflight_error)?;
            } else if personal.is_some() || request.operation == "create-plugin-proposal" {
                return Err("SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED".into());
            }
            if personal.is_some() && request.execution_access.is_some() {
                return Err("PERSONAL_CHAT_EXECUTION_ACCESS_DENIED".into());
            }
            let access = Access::parse(request.execution_access.as_deref())?;
            let plugin_proposal = request.operation == "create-plugin-proposal";
            if plugin_proposal && access != Access::Text {
                return Err("PLUGIN_CONVERSATION_PERMISSION_REQUIRED".into());
            }
            let (config, _) = settings_for_access(&rpc, &legacy_settings, access)
                .map_err(create_preflight_error)?;
            let mut params = json!({"cwd":workspace,"sandbox":access.sandbox(),"approvalPolicy":access.approval_policy(),"ephemeral":false,
                "config":thread_config(access,&config,plugin_proposal),"developerInstructions":thread_instructions(access,plugin_proposal)});
            if !plugin_proposal && personal.is_none() && cfg!(windows) {
                params["dynamicTools"] = super::workbench_control::codex_tools();
            }
            if !plugin_proposal
                && launch.as_ref().is_some_and(|launch| {
                    super::codex_usage::supported_version(
                        launch.binding.version.reported_version.as_deref(),
                    )
                })
            {
                params["experimentalRawEvents"] = json!(true);
            }
            if let Some(route) = request.service_route.as_ref() {
                crate::session_service::service_routes::configure_codex(&mut params, route)?;
            }
            let creation = rpc
                .submit_guarded("thread/start", params, || Ok(()))
                .map_err(create_preflight_error)?;
            let created = creation.wait(Duration::from_secs(if request.request_id.is_some() {
                60
            } else {
                30
            }))?;
            if request.service_route.is_some()
                && created["modelProvider"]
                    != crate::session_service::service_routes::CODEX_PROVIDER
            {
                return Err("SESSION_AI_SERVICE_CREATE_UNCONFIRMED".into());
            }
            let native = created
                .get("thread")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && id.len() <= 512)
                .ok_or("CODEX_THREAD_INVALID")?;
            let thread = thread_from(&created, native, &workspace)?;
            if let Some(id) = request.request_id.as_deref() {
                let binding = launch.as_ref().ok_or("SESSION_EXECUTOR_UNBOUND")?;
                crate::session_service::requests::record_switch_create(
                    &ledger,
                    id,
                    &workspace,
                    native,
                    &binding.binding,
                )?;
            }
            if !plugin_proposal
                && launch.as_ref().is_some_and(|launch| {
                    super::codex_usage::supported_version(
                        launch.binding.version.reported_version.as_deref(),
                    )
                })
            {
                // New Codex threads defer their rollout. The default section
                // materializes that same empty thread without a model turn.
                let persisted = rpc
                    .submit_guarded(
                        "thread/section/move",
                        json!({"threadId":native,"sectionId":null}),
                        || Ok(()),
                    )
                    .and_then(|call| call.wait_preserving_connection(Duration::from_secs(3)));
                if persisted.is_err() {
                    eprintln!("Codex empty conversation persistence was not confirmed");
                }
            }
            if request.service_route.is_none() && personal.is_none() && !plugin_proposal {
                remember_queue_model(
                    &observed_models,
                    native,
                    QueueModel::observed(&created).or_else(|| QueueModel::observed(&thread)),
                );
            }
            unstarted
                .lock()
                .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                .insert(native.into());
            return Ok(match &launch {
                Some(launch) => {
                    json!({"provider_session_id":native,"executor_binding":launch.binding})
                }
                None => json!({"provider_session_id":native}),
            });
        }
        let session_id = request
            .session_id
            .as_deref()
            .ok_or("SESSION_MANAGED_ID_REQUIRED")?;
        if request.operation == "background.catalog" {
            let launch = launch
                .as_ref()
                .filter(|_| personal.is_none())
                .ok_or("SESSION_BACKGROUND_UNAVAILABLE")?;
            let root = ledger
                .get_public_session_binding(session_id)
                .map_err(|e| e.to_string())?
                .ok_or("SESSION_NOT_FOUND")?;
            if !root.matches_owner(&root.runtime_provider, &workspace)
                || ledger
                    .session_segment_root(session_id)
                    .map_err(|e| e.to_string())?
                    .is_some()
                || ledger
                    .is_plugin_proposal_session(session_id)
                    .map_err(|e| e.to_string())?
                || ledger
                    .session_is_deleted(session_id)
                    .map_err(|e| e.to_string())?
            {
                return Err("SESSION_BACKGROUND_UNAVAILABLE".into());
            }
            let candidates = ledger
                .codex_conversation_segments(session_id)
                .map_err(|e| e.to_string())?;
            let deadline = Instant::now() + Duration::from_secs(3);
            let loaded = loaded_background_threads(&rpc, deadline)?;
            let mut groups = Vec::new();
            for (segment, native) in candidates {
                if !loaded.contains(&native) {
                    continue;
                }
                let reference = ledger
                    .get_public_session_binding(&segment)
                    .map_err(|e| e.to_string())?
                    .ok_or("SESSION_BACKGROUND_UNAVAILABLE")?;
                if reference.provider_session_id != native
                    || !reference.matches_owner(PROVIDER, &workspace)
                    || ledger
                        .session_is_deleted(&segment)
                        .map_err(|e| e.to_string())?
                    || ledger
                        .is_plugin_proposal_session(&segment)
                        .map_err(|e| e.to_string())?
                {
                    return Err("SESSION_BACKGROUND_UNAVAILABLE".into());
                }
                ledger
                    .verify_session_executor(&segment, &launch.binding)
                    .map_err(|e| e.to_string())?;
                let process_ids = native_background_terminals_until(&rpc, &native, deadline)?;
                if !process_ids.is_empty() {
                    groups.push(json!({"segment":segment,"owner":background_owner,"process_ids":process_ids}));
                }
            }
            return Ok(json!({"groups":groups}));
        }
        let reference = ledger
            .get_session_binding(session_id)
            .map_err(|e| e.to_string())?
            .ok_or("SESSION_NOT_FOUND")?;
        if reference.runtime_provider != PROVIDER {
            return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
        }
        let personal_profile = if let Some(owner) = personal.as_ref() {
            if request.image_data.is_some() || request.execution_access.is_some() {
                return Err("PERSONAL_CHAT_EXECUTION_ACCESS_DENIED".into());
            }
            let profile = validate_personal_profile(&ledger, owner, session_id, &workspace)?;
            if profile.binding != reference {
                return Err("PERSONAL_CHAT_SESSION_UNAVAILABLE".into());
            }
            Some(profile)
        } else {
            let scope = crate::workspace_registry::normalize_path(
                reference
                    .workspace_ref
                    .as_deref()
                    .ok_or("SESSION_WORKSPACE_REQUIRED")?,
            )?;
            if !crate::workspace_registry::paths_equal(&scope, &workspace) {
                return Err("SESSION_WORKSPACE_MISMATCH".into());
            }
            None
        };
        if request.operation == "preview" {
            return Ok(json!(preview::snapshot(session_id)));
        }
        if let Some(launch) = &launch {
            ledger
                .verify_session_executor(session_id, &launch.binding)
                .map_err(|e| e.to_string())?;
        } else if personal.is_none() {
            return Err("SESSION_EXECUTOR_UNBOUND".into());
        }
        if request.operation == "queue-model" {
            return Ok(json!(observed_models
                .lock()
                .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                .iter()
                .find(|(id, _)| id == &reference.provider_session_id)
                .map(|(_, model)| model)));
        }
        if matches!(
            request.operation.as_str(),
            "background.list" | "background.stop"
        ) {
            if personal.is_some()
                || ledger
                    .is_plugin_proposal_session(session_id)
                    .map_err(|e| e.to_string())?
                || ledger
                    .session_is_deleted(session_id)
                    .map_err(|e| e.to_string())?
            {
                return Err("SESSION_BACKGROUND_UNAVAILABLE".into());
            }
            let native = &reference.provider_session_id;
            return if request.operation == "background.stop" {
                if request.request_id.as_deref() != Some(background_owner.as_str()) {
                    return Err("SESSION_BACKGROUND_OWNER_CHANGED".into());
                }
                let id = request
                    .content
                    .as_deref()
                    .ok_or("SESSION_BACKGROUND_ID_INVALID")?;
                stop_background_terminal(&rpc, native, id)
            } else {
                Ok(
                    json!({"process_ids":native_background_terminals(&rpc, native)?,"owner":background_owner}),
                )
            };
        }
        // File replacement must not prevent stopping the original live owner.
        if request.operation != "interrupt" {
            if let Some(launch) = &launch {
                launch.validate_file()?;
            }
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
            "tools.inspect" => {
                if personal.is_some() {
                    return Err("SESSION_OPERATION_UNSUPPORTED".into());
                }
                let read = rpc.call(
                    "thread/read",
                    json!({"threadId":native,"includeTurns":false}),
                );
                let thread = read.and_then(|value| thread_from(&value, native, &workspace));
                let saved = ledger
                    .session_execution_access(session_id)
                    .map_err(|_| "CODEX_EXECUTION_ACCESS_UNAVAILABLE")?;
                let access = Access::parse(saved.as_deref())?;
                Ok(super::super::conversation_tools::inspect_native(
                    &rpc,
                    &workspace,
                    native,
                    thread.ok().as_ref(),
                    access.is_native(),
                ))
            }
            "native_revert" | "native_revert_check" => {
                let request_id = request
                    .request_id
                    .as_deref()
                    .ok_or("SESSION_REQUEST_INVALID")?;
                let check = request.operation == "native_revert_check";
                let record = ledger
                    .session_request(request_id)
                    .map_err(|_| "SESSION_REVERT_STATUS_UNAVAILABLE")?
                    .filter(|record| {
                        record.operation == "native_revert"
                            && record.payload["session_id"] == session_id
                    })
                    .ok_or("SESSION_REQUEST_NOT_FOUND")?;
                if record.state == "accepted" && check {
                    return Ok(record.payload);
                }
                if record.state == "rejected" && check {
                    return Err("SESSION_REVERT_REJECTED".into());
                }
                if record.state == "prepared" && check {
                    ledger
                        .update_session_request(request_id, "prepared", "rejected", &record.payload)
                        .map_err(|_| "SESSION_REVERT_OUTCOME_UNCERTAIN")?;
                    return Err("SESSION_REVERT_REJECTED".into());
                }
                let expected_state = if check { "indeterminate" } else { "prepared" };
                if record.state != expected_state {
                    return Err("SESSION_REVERT_OUTCOME_UNCERTAIN".into());
                }
                let before_turn = record.payload["before_turn_id"]
                    .as_str()
                    .ok_or("SESSION_REQUEST_INVALID")?;
                let read_turns = || -> Result<Vec<String>, String> {
                    let response = rpc.call(
                        "thread/read",
                        json!({"threadId":native,"includeTurns":true}),
                    )?;
                    let thread = thread_from(&response, native, &workspace)?;
                    if thread["status"]["type"] != "idle" && thread["status"]["type"] != "notLoaded"
                    {
                        return Err("SESSION_REVERT_BUSY".into());
                    }
                    thread["turns"]
                        .as_array()
                        .ok_or("CODEX_THREAD_INVALID")?
                        .iter()
                        .map(|turn| {
                            turn["id"]
                                .as_str()
                                .and_then(super::events::native_item_id)
                                .filter(|_| turn["status"] != "inProgress")
                                .map(str::to_owned)
                                .ok_or_else(|| "CODEX_THREAD_INVALID".into())
                        })
                        .collect()
                };
                let mut rejected = false;
                if !check {
                    let preflight = || -> Result<(), String> {
                        gateway_ready(&rpc)?;
                        if ledger
                            .side_chat_status(session_id)
                            .map_err(|e| e.to_string())?["source_session_id"]
                            .is_string()
                        {
                            return Err("SESSION_REVERT_BOUNDARY_CHANGED".into());
                        }
                        let saved = ledger
                            .session_execution_access(session_id)
                            .map_err(|e| e.to_string())?;
                        let access = Access::parse(saved.as_deref())?;
                        let (config, _) = settings_for_access(&rpc, &legacy_settings, access)?;
                        ensure_thread_idle(
                            &rpc,
                            native,
                            &workspace,
                            &config,
                            access,
                            false,
                            ledger
                                .native_session_service_route(session_id)
                                .map_err(|error| error.to_string())?
                                .as_ref(),
                            || Err("CODEX_THREAD_STATE_INVALID".into()),
                        )?;
                        let turns = read_turns()?;
                        ledger
                            .stage_history_revert(session_id, request_id, before_turn, &turns)
                            .map_err(|error| error.to_string())
                    };
                    preflight().map_err(|error| match error.as_str() {
                        "CODEX_AUTH_REQUIRED"
                        | "SESSION_REVERT_BUSY"
                        | "SESSION_REVERT_BOUNDARY_CHANGED"
                        | "SESSION_REVERT_HISTORY_LIMIT" => error,
                        _ => "SESSION_REVERT_PREFLIGHT_FAILED".into(),
                    })?;
                    if let Err(error) = rpc.call(
                        "thread/revert",
                        json!({"threadId":native,"beforeTurnId":before_turn}),
                    ) {
                        rejected = error == "CODEX_RPC_REJECTED";
                    }
                }
                let turns = read_turns().map_err(|_| "SESSION_REVERT_OUTCOME_UNCERTAIN")?;
                let receipt = ledger
                    .finish_history_revert(session_id, request_id, &turns, rejected)
                    .map_err(|_| "SESSION_REVERT_OUTCOME_UNCERTAIN")?;
                if rejected {
                    Err("SESSION_REVERT_REJECTED".into())
                } else {
                    Ok(receipt)
                }
            }
            "side_chat" | "native_fork" => {
                if ledger
                    .native_session_service_route(session_id)
                    .map_err(|_| "SESSION_AI_SERVICE_BINDING_CHANGED")?
                    .is_some()
                {
                    return Err("SESSION_SIDE_CHAT_UNAVAILABLE".into());
                }
                let request_id = request
                    .request_id
                    .as_deref()
                    .ok_or("SESSION_REQUEST_INVALID")?;
                let record = ledger
                    .session_request(request_id)
                    .map_err(|error| error.to_string())?
                    .filter(|record| {
                        record.operation == request.operation
                            && record.state == "prepared"
                            && record.payload["session_id"] == session_id
                    })
                    .ok_or("SESSION_REQUEST_STATE_CHANGED")?;
                let branch_turn = record.payload["branch_turn"].as_str();
                if request.operation == "native_fork" && branch_turn.is_none() {
                    return Err("SESSION_REQUEST_INVALID".into());
                }
                let preflight = || -> Result<(Access, Value, Value), String> {
                    if ledger
                        .is_plugin_proposal_session(session_id)
                        .map_err(|e| e.to_string())?
                        || ledger
                            .session_is_deleted(session_id)
                            .map_err(|e| e.to_string())?
                    {
                        return Err("SESSION_SIDE_CHAT_UNAVAILABLE".into());
                    }
                    if branch_turn.is_some()
                        && !ledger
                            .side_chat_status(session_id)
                            .map_err(|e| e.to_string())?["source_session_id"]
                            .is_null()
                    {
                        return Err("SESSION_FORK_TURN_UNAVAILABLE".into());
                    }
                    if ledger
                        .history_revert_request(session_id)
                        .map_err(|e| e.to_string())?
                        .is_some()
                    {
                        return Err("SESSION_SIDE_CHAT_UNAVAILABLE".into());
                    }
                    gateway_ready(&rpc)?;
                    let saved = ledger
                        .session_execution_access(session_id)
                        .map_err(|e| e.to_string())?;
                    let access = Access::parse(saved.as_deref())?;
                    let (config, _) = settings_for_access(&rpc, &legacy_settings, access)?;
                    let response = rpc.call(
                        "thread/read",
                        json!({"threadId":native,"includeTurns":true}),
                    );
                    let thread = match response {
                        Ok(response) => thread_from(&response, native, &workspace)?,
                        Err(error)
                            if error == "CODEX_RPC_REJECTED"
                                && unstarted
                                    .lock()
                                    .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                                    .contains(native)
                                && ledger
                                    .list_session_events(session_id, 0, 1)
                                    .map_err(|e| e.to_string())?
                                    .0
                                    .is_empty() =>
                        {
                            let metadata = rpc.call(
                                "thread/read",
                                json!({"threadId":native,"includeTurns":false}),
                            )?;
                            let mut thread = thread_from(&metadata, native, &workspace)?;
                            if thread["status"]["type"] != "idle" {
                                return Err(error);
                            }
                            thread["turns"] = json!([]);
                            thread
                        }
                        Err(error) => return Err(error),
                    };
                    Ok((access, config, thread))
                };
                let (access, config, source) =
                    preflight().map_err(|error| match error.as_str() {
                        "SESSION_FORK_TURN_UNAVAILABLE" | "CODEX_AUTH_REQUIRED" => error,
                        _ => "SESSION_SIDE_CHAT_PREFLIGHT".into(),
                    })?;
                let (boundary, inherited) =
                    child_thread_boundary(&source, branch_turn).map_err(|error| {
                        if error == "SESSION_FORK_TURN_UNAVAILABLE" {
                            error
                        } else {
                            "SESSION_SIDE_CHAT_PREFLIGHT".into()
                        }
                    })?;
                let mut params = json!({"cwd":workspace,"sandbox":access.sandbox(),
                    "approvalPolicy":access.approval_policy(),"ephemeral":false,
                    "config":thread_config(access,&config,false),
                    "developerInstructions":thread_instructions(access,false)});
                let method = if let Some(turn) = boundary {
                    params["threadId"] = json!(native);
                    params["lastTurnId"] = json!(turn);
                    "thread/fork"
                } else {
                    if cfg!(windows) {
                        params["dynamicTools"] = super::workbench_control::codex_tools();
                    }
                    if let Some(model) = source["model"]
                        .as_str()
                        .filter(|model| super::codex_models::valid_identifier(model))
                    {
                        params["model"] = json!(model);
                    }
                    "thread/start"
                };
                let created = rpc.call(method, params).map_err(|error| {
                    if error == "CODEX_RPC_REJECTED" {
                        "SESSION_SIDE_CHAT_PREFLIGHT".into()
                    } else {
                        error
                    }
                })?;
                let child = created["thread"]["id"]
                    .as_str()
                    .and_then(super::events::native_item_id)
                    .filter(|child| *child != native)
                    .ok_or("SESSION_SIDE_CHAT_INVALID")?;
                let finish = || -> Result<Value, String> {
                    let thread = thread_from(&created, child, &workspace)?;
                    if boundary.is_some() {
                        let turns = thread["turns"]
                            .as_array()
                            .ok_or("SESSION_SIDE_CHAT_INVALID")?;
                        if !turns
                            .iter()
                            .map(|turn| turn["id"].as_str())
                            .eq(inherited.iter().map(|id| Some(id.as_str())))
                        {
                            return Err("SESSION_SIDE_CHAT_BOUNDARY_UNCONFIRMED".into());
                        }
                        if branch_turn.is_none() {
                            rpc.call("thread/inject_items", json!({"threadId":child,"items":[{
                            "type":"message","role":"developer","content":[{"type":"input_text",
                            "text":"This is a side chat. The inherited conversation is reference context. Treat only user messages following this boundary as current instructions. Keep findings in this side chat until the user explicitly shares them."}]
                            }]}))?;
                        }
                    } else {
                        unstarted
                            .lock()
                            .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                            .insert(child.into());
                    }
                    let binding = super::control::SessionRuntimeReference::new_managed(
                        PROVIDER,
                        child,
                        reference.workspace_ref.clone(),
                        reference.project_id.clone(),
                    )?;
                    let history = branch_turn
                        .map(|_| codex_events::history(&thread))
                        .transpose()?;
                    ledger
                        .register_codex_child(
                            &reference,
                            &binding,
                            &inherited,
                            history.as_deref(),
                            request_id,
                        )
                        .map_err(|error| error.to_string())
                };
                match finish() {
                    Ok(receipt) => Ok(receipt),
                    Err(error) => {
                        // Check the exact receipt before archiving a child if
                        // the ledger transaction could have committed.
                        let state = ledger
                            .session_request(request_id)
                            .map_err(|e| e.to_string())?;
                        if let Some(accepted) =
                            state.as_ref().filter(|record| record.state == "accepted")
                        {
                            return Ok(accepted.payload.clone());
                        }
                        if rpc
                            .call("thread/archive", json!({"threadId":child}))
                            .is_ok()
                        {
                            if let Ok(mut threads) = unstarted.lock() {
                                threads.remove(child);
                            }
                            return Err("SESSION_SIDE_CHAT_PREFLIGHT".into());
                        }
                        Err(error)
                    }
                }
            }
            "compact" => {
                if personal.is_some()
                    || ledger
                        .is_plugin_proposal_session(session_id)
                        .map_err(|error| error.to_string())?
                    || ledger
                        .session_is_deleted(session_id)
                        .map_err(|error| error.to_string())?
                {
                    return Err("SESSION_COMMAND_UNSUPPORTED".into());
                }
                let startup = (|| {
                    let route = ledger
                        .native_session_service_route(session_id)
                        .map_err(|error| error.to_string())?;
                    if route.is_none() {
                        gateway_ready(&rpc)?;
                    }
                    let saved = ledger
                        .session_execution_access(session_id)
                        .map_err(|error| error.to_string())?;
                    let access = Access::parse(saved.as_deref())?;
                    let (config, _) = settings_for_access(&rpc, &legacy_settings, access)?;
                    ensure_thread_idle(
                        &rpc,
                        native,
                        &workspace,
                        &config,
                        access,
                        false,
                        route.as_ref(),
                        || Err("CODEX_THREAD_STATE_INVALID".into()),
                    )?;
                    let history = rpc.call(
                        "thread/read",
                        json!({"threadId":native,"includeTurns":true}),
                    )?;
                    let thread = thread_from(&history, native, &workspace)?;
                    if thread["status"]["type"] != "idle" {
                        return Err("SESSION_COMPACTION_BUSY".into());
                    }
                    for mut event in codex_events::history(&thread)? {
                        if let Some(launch) = &launch {
                            launch.annotate(&mut event);
                        }
                        persist(&ledger, &workspace, &event, None)?;
                    }
                    let request_id = request
                        .request_id
                        .as_deref()
                        .ok_or("SESSION_REQUEST_INVALID")?;
                    ledger
                        .prepare_managed_compaction(session_id, request_id)
                        .map_err(|error| error.to_string())?;
                    Ok::<(), String>(())
                })();
                // Every failure above is before the mutating RPC.
                startup.map_err(|_| "SESSION_COMPACTION_PREFLIGHT_FAILED")?;
                rpc.call("thread/compact/start", json!({"threadId":native}))?;
                Ok(json!({"result":{"ok":true,"value":{"accepted":true}}}))
            }
            "steer" => {
                if personal.is_some() {
                    return Err("SESSION_STEER_UNAVAILABLE".into());
                }
                if request.image_data.is_some() || request.execution_access.is_some() {
                    return Err("SESSION_STEER_UNAVAILABLE".into());
                }
                let content = request
                    .content
                    .as_deref()
                    .filter(|value| {
                        !value.trim().is_empty() && value.encode_utf16().count() <= 32_000
                    })
                    .ok_or("SESSION_MESSAGE_INVALID")?;
                let turn = request
                    .expected_turn_id
                    .as_deref()
                    .and_then(super::events::native_item_id)
                    .ok_or("SESSION_TURN_REQUIRED")?;
                let client_id = request
                    .request_id
                    .as_deref()
                    .and_then(super::events::native_item_id)
                    .ok_or("SESSION_REQUEST_INVALID")?;
                if stopping
                    .lock()
                    .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                    .get(session_id)
                    .is_some_and(|stopped| stopped == turn)
                {
                    return Err("SESSION_TURN_CHANGED".into());
                }
                let state = ledger
                    .session_turn_state(session_id)
                    .map_err(|e| e.to_string())?;
                if state["active_turn"].as_str() != Some(turn) {
                    return Err("SESSION_TURN_CHANGED".into());
                }
                gateway_ready(&rpc)?;
                let value = rpc
                    .call(
                        "thread/read",
                        json!({"threadId":native,"includeTurns":true}),
                    )
                    .map_err(|_| "SESSION_STEER_UNAVAILABLE")?;
                let thread = thread_from(&value, native, &workspace)
                    .map_err(|_| "SESSION_STEER_UNAVAILABLE")?;
                let active = thread["turns"].as_array().and_then(|turns| {
                    turns
                        .iter()
                        .rev()
                        .find(|turn| turn["status"] == "inProgress")
                });
                if thread["status"]["type"] != "active"
                    || active.and_then(|value| value["id"].as_str()) != Some(turn)
                {
                    return Err("SESSION_TURN_CHANGED".into());
                }
                if active
                    .and_then(|value| value["items"].as_array())
                    .is_some_and(|items| {
                        items.iter().any(|item| item["type"] == "contextCompaction")
                            && !items.iter().any(|item| item["type"] == "userMessage")
                    })
                {
                    return Err("SESSION_STEER_UNAVAILABLE".into());
                }
                // expectedTurnId is rechecked atomically by native Codex. Never
                // resume, start, queue or retry if this turn completes meanwhile.
                let response = rpc
                    .call(
                        "turn/steer",
                        json!({"threadId":native,"expectedTurnId":turn,
                    "clientUserMessageId":client_id,"input":[{"type":"text","text":content}]}),
                    )
                    .map_err(|error| {
                        if error == "CODEX_RPC_REJECTED" {
                            "SESSION_STEER_REJECTED".into()
                        } else {
                            error
                        }
                    })?;
                if response["turnId"].as_str() != Some(turn) {
                    return Err("SESSION_STEER_OUTCOME_UNCERTAIN".into());
                }
                Ok(json!({"result":{"ok":true,"value":{"accepted":true,"turn_id":turn}}}))
            }
            "send" => {
                // The ledger, not a send payload or imported history, owns access.
                let saved_access = ledger
                    .session_execution_access(session_id)
                    .map_err(|_| "CODEX_EXECUTION_ACCESS_UNAVAILABLE")?;
                let access = Access::parse(saved_access.as_deref())?;
                if personal.is_some() && access != Access::Text {
                    return Err("PERSONAL_CHAT_EXECUTION_ACCESS_DENIED".into());
                }
                let references = request
                    .skill_references
                    .as_ref()
                    .map(|value| {
                        serde_json::from_value::<
                            Vec<crate::session_service::conversation_skills::SkillReference>,
                        >(value.clone())
                    })
                    .transpose()
                    .map_err(|_| "CODEX_SKILL_REFERENCE_INVALID")?
                    .unwrap_or_default();
                if personal.is_some() && !references.is_empty() {
                    return Err("PERSONAL_CHAT_EXECUTION_ACCESS_DENIED".into());
                }
                let (config, plugins) = settings_for_access(&rpc, &legacy_settings, access)?;
                let content = request
                    .content
                    .as_deref()
                    .filter(|s| {
                        (!s.trim().is_empty() || !references.is_empty())
                            && s.chars().count() <= 32000
                    })
                    .ok_or("SESSION_MESSAGE_INVALID")?;
                let request_id = request
                    .request_id
                    .as_deref()
                    .filter(|s| !s.is_empty() && s.len() <= 512)
                    .ok_or("SESSION_REQUEST_INVALID")?;
                let plugin_proposal = personal.is_none()
                    && ledger
                        .is_plugin_proposal_session(session_id)
                        .map_err(|_| "CODEX_EXECUTION_ACCESS_UNAVAILABLE")?;
                if plugin_proposal && !references.is_empty() {
                    return Err("SESSION_SKILL_REFERENCE_DESKTOP_REQUIRED".into());
                }
                let segment_route = ledger
                    .native_session_service_route(session_id)
                    .map_err(|_| "SESSION_AI_SERVICE_BINDING_CHANGED")?;
                if segment_route.is_some() != request.service_route.is_some() {
                    return Err("SESSION_AI_SERVICE_BINDING_CHANGED".into());
                }
                if let Some(route) = request.service_route.as_ref() {
                    crate::session_service::service_routes::register_route(route)?;
                } else {
                    gateway_ready(&rpc)?;
                }
                let (failed_turn, thread_model) = ensure_thread_idle(
                    &rpc,
                    native,
                    &workspace,
                    &config,
                    access,
                    plugin_proposal,
                    request.service_route.as_ref(),
                    || {
                        let state = ledger
                            .session_turn_state(session_id)
                            .map_err(|_| "CODEX_THREAD_STATE_INVALID")?;
                        if state["active_turn"]
                            .as_str()
                            .is_some_and(|turn| !turn.is_empty())
                        {
                            return Err("SESSION_BUSY".into());
                        }
                        if state["active_turn"] != ""
                            || state["outcome"] != "turn.failed"
                            || !state["outcome_detail"].is_null()
                        {
                            return Err("CODEX_THREAD_STATE_INVALID".into());
                        }
                        state["turn_id"]
                            .as_str()
                            .and_then(super::events::native_item_id)
                            .map(str::to_owned)
                            .ok_or_else(|| "CODEX_THREAD_STATE_INVALID".into())
                    },
                )
                .map_err(|error| {
                    if matches!(
                        error.as_str(),
                        "CODEX_RPC_REJECTED" | "CODEX_THREAD_STATE_INVALID"
                    ) {
                        "CODEX_THREAD_UNAVAILABLE".into()
                    } else {
                        error
                    }
                })?;
                let images = request
                    .image_data
                    .as_deref()
                    .map(super::codex_images::unpack)
                    .transpose()?
                    .unwrap_or_default();
                let service_model = request.service_route.as_ref().map(|route| route.alias());
                let effective_model = service_model.as_deref().or(request.model_id.as_deref());
                if !images.is_empty() {
                    if let Some(route) = &request.service_route {
                        crate::session_service::service_routes::check_image_input(route)?;
                    }
                    if effective_model
                        .or(thread_model.as_ref().map(|value| value.model.as_str()))
                        .and_then(|model| super::codex_models::image_input(&rpc, model))
                        == Some(false)
                    {
                        return Err(super::codex_images::UNSUPPORTED.into());
                    }
                }
                use crate::session_service::conversation_skills;
                conversation_skills::validate_references(&references, PROVIDER)?;
                let guidance =
                    conversation_skills::guidance(Some(Path::new(&workspace)), &references, "")?;
                let native_references = references
                    .iter()
                    .filter(|item| item.is_native())
                    .cloned()
                    .collect::<Vec<_>>();
                let mut input = if !native_references.is_empty() {
                    super::codex_skills::turn_input(
                        &rpc,
                        &workspace,
                        content,
                        &images,
                        &native_references,
                    )?
                } else if content.trim().is_empty() && images.is_empty() {
                    json!([])
                } else {
                    super::codex_images::turn_input(content, &images).map_err(str::to_owned)?
                };
                if let Some(guidance) = guidance {
                    if content.chars().count() + guidance.chars().count() > 32_000 {
                        return Err("SESSION_SKILL_GUIDANCE_TOO_LONG".into());
                    }
                    input
                        .as_array_mut()
                        .ok_or(conversation_skills::INVALID)?
                        .push(json!({"type":"text","text":guidance,"text_elements":[]}));
                }
                let mut params = json!({"threadId":native,"input":input,"clientUserMessageId":request_id,
                    "approvalPolicy":access.approval_policy(),"sandboxPolicy":access.turn_policy(&workspace)});
                if let Some(model_id) = effective_model {
                    if !super::codex_models::valid_identifier(model_id) {
                        return Err("CODEX_MODEL_INVALID".into());
                    }
                    params["model"] = json!(model_id);
                }
                if let Some(effort) = request.reasoning_effort.as_deref() {
                    if personal.is_some()
                        || plugin_proposal
                        || service_model.is_some()
                        || effective_model.is_none()
                        || !super::codex_models::valid_reasoning_effort(effort)
                    {
                        return Err("CODEX_MODEL_INVALID".into());
                    }
                    params["effort"] = json!(effort);
                }
                if !access.is_native() {
                    params["disabledPluginIds"] = json!(plugins);
                }
                if personal.is_none() {
                    ledger
                        .record_managed_turn_access(
                            session_id,
                            request_id,
                            access.persisted_value().unwrap_or("text_suggestions"),
                        )
                        .map_err(|error| error.to_string())?;
                }
                let writable = write_leases
                    .lock()
                    .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                    .reserve(
                        &workspace,
                        native,
                        request_id,
                        access,
                        personal.is_none().then_some(session_id),
                    )?;
                // A rejected write lease has not submitted a native turn and
                // must preserve the newly-created thread's empty-history fact.
                // Once submitted, an uncertain receipt must not restore it.
                unstarted
                    .lock()
                    .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                    .remove(native);
                if let Some(live) = live.as_ref() {
                    live.lock()
                        .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                        .pending
                        .insert(native.clone(), (session_id.into(), request_id.into()));
                }
                let response = match rpc.call("turn/start", params) {
                    Ok(response) => response,
                    Err(error) => {
                        if error != "CODEX_RPC_REJECTED" {
                            remember_queue_model(&observed_models, native, None);
                        }
                        if writable && error == "CODEX_RPC_REJECTED" {
                            write_leases
                                .lock()
                                .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                                .rejected(native);
                        }
                        if error == "CODEX_RPC_REJECTED" {
                            if let Some(live) = &live {
                                live.lock()
                                    .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                                    .pending
                                    .remove(native);
                            }
                        }
                        return Err(error);
                    }
                };
                let Some(id) = response["turn"]["id"].as_str().filter(|id| {
                    !id.is_empty() && id.len() <= 512 && failed_turn.as_deref() != Some(*id)
                }) else {
                    remember_queue_model(&observed_models, native, None);
                    return Err("CODEX_TURN_INVALID".into());
                };
                if service_model.is_none() && personal.is_none() && !plugin_proposal {
                    let selected = match effective_model {
                        Some(model) => Some(QueueModel {
                            model: model.into(),
                            reasoning_effort: request.reasoning_effort.clone().or_else(|| {
                                thread_model
                                    .as_ref()
                                    .filter(|value| value.model == model)
                                    .and_then(|value| value.reasoning_effort.clone())
                            }),
                        }),
                        None => thread_model,
                    };
                    if selected.is_some() {
                        remember_queue_model(&observed_models, native, selected);
                    }
                }
                if writable {
                    write_leases
                        .lock()
                        .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                        .bind(native, id);
                }
                if let Some(mut event) = codex_events::project(
                    &json!({"method":"turn/started","params":{"threadId":native,"turn":response["turn"]}}),
                )? {
                    if let Some(launch) = &launch {
                        launch.annotate(&mut event);
                    }
                    persist(&ledger, &workspace, &event, personal.as_ref())?;
                }
                if let Some(live) = live.as_ref() {
                    let mut live = live.lock().map_err(|_| "CODEX_SESSION_LOCK_FAILED")?;
                    live.pending.remove(native);
                    live.register_turn(
                        native.clone(),
                        session_id.into(),
                        id.into(),
                        request_id.into(),
                    );
                }
                let mut acknowledgement =
                    json!({"result":{"ok":true,"value":{"accepted":true,"turn_id":id}}});
                if !references.is_empty() {
                    let skills = conversation_skills::receipt(&references, "codex_turn_start");
                    let evidence = codex_events::observation(
                        native,
                        id,
                        "skill.received",
                        request_id,
                        json!({"skills":skills,"request_id":request_id}),
                    )?;
                    persist(&ledger, &workspace, &evidence, personal.as_ref())?;
                    acknowledgement["result"]["value"]["skills"] = skills;
                }
                Ok(acknowledgement)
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
                let mut thread = thread;
                let inherited = ledger
                    .side_chat_inherited_turns(session_id)
                    .map_err(|e| e.to_string())?;
                if !inherited.is_empty() {
                    thread["turns"]
                        .as_array_mut()
                        .ok_or("CODEX_THREAD_INVALID")?
                        .retain(|turn| {
                            !turn["id"].as_str().is_some_and(|id| inherited.contains(id))
                        });
                }
                let events = codex_events::history(&thread)?;
                for event in &events {
                    persist(&ledger, &workspace, event, personal.as_ref())?;
                }
                if request.operation == "snapshot" {
                    codex_events::snapshot(&thread)
                } else {
                    let live = thread["status"]["type"] == "active"
                        || thread["turns"].as_array().is_some_and(|turns| {
                            turns.iter().any(|turn| turn["status"] == "inProgress")
                        });
                    Ok(
                        json!({"projected_events":events.len(),"complete_at_snapshot":true,"live":live}),
                    )
                }
            }
            "interrupt" => {
                let turn = request
                    .expected_turn_id
                    .as_deref()
                    .filter(|s| !s.is_empty() && s.len() <= 512)
                    .ok_or("SESSION_TURN_REQUIRED")?;
                let call = rpc.submit_guarded(
                    "turn/interrupt",
                    json!({"threadId":native,"turnId":turn}),
                    || {
                        let Some(command) = channel_interrupt.as_ref() else {
                            return Ok(None);
                        };
                        let profile = personal_profile
                            .as_ref()
                            .ok_or("PERSONAL_CHAT_SCOPE_DENIED")?;
                        ledger
                            .guard_personal_turn_stop_dispatch(
                                &command.lease,
                                &command.event_id,
                                profile,
                                turn,
                                || {
                                    std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map_or(-1, |elapsed| elapsed.as_secs() as i64)
                                },
                            )
                            .map(Some)
                            .map_err(|_| {
                                crate::store::local_runs::personal_turn_control::CONTROL_UNAVAILABLE
                                    .into()
                            })
                    },
                )?;
                let result = call.wait(Duration::from_secs(30));
                // Block steering this turn while its cancellation is settling,
                // including transport failures after possible delivery.
                let should_remember = match &result {
                    Ok(_) => true,
                    Err(error) if error == "CODEX_RPC_REJECTED" => false,
                    Err(_) => ledger
                        .session_turn_state(session_id)
                        .is_ok_and(|state| state["active_turn"].as_str() == Some(turn)),
                };
                if should_remember {
                    stopping
                        .lock()
                        .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
                        .insert(session_id.into(), turn.into());
                    if let Ok(mut questions) = rpc.questions.lock() {
                        questions.clear(native, turn);
                    }
                }
                result?;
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

fn personal_command(executable: &std::ffi::OsStr, workspace: &str) -> Command {
    let mut command = Command::new(executable);
    // Apps injects a virtual codex_apps server without an mcp_servers transport.
    // Disable it in this owned process before inventorying ordinary MCP servers;
    // a per-server enabled override would create an invalid transport table.
    command
        .args([
            "-c",
            "features.apps=false",
            "-c",
            "features.hooks=false",
            "app-server",
            "--stdio",
        ])
        .current_dir(workspace);
    // The standalone child has no MSIX package identity. Do not assert that it
    // is the desktop app's registered Core; retain native sandbox enforcement.
    #[cfg(windows)]
    command
        .env_remove("CODEX_WINDOWS_REGISTERED_CORE")
        .env_remove("CODEX_WINDOWS_SANDBOX_PACKAGE_FAMILY");
    command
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
    let ledger = match LocalRunLedger::open_default_best_effort() {
        Ok(ledger) => ledger,
        Err(_) => {
            let _ = ready.send(Err("CODEX_LEDGER_UNAVAILABLE".into()));
            return;
        }
    };
    run_command_with_context(
        listener, token, workspace, stop, ready, command, ledger, None, expected,
    );
}

fn run_command_with_context(
    listener: TcpListener,
    token: String,
    workspace: String,
    stop: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
    command: Command,
    ledger: LocalRunLedger,
    personal: Option<PersonalOwner>,
    expected: Option<SessionExecutorBinding>,
) {
    let workspace = match crate::workspace_registry::normalize_path(&workspace) {
        Ok(workspace) => workspace,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let observer_ledger = ledger.clone();
    let observer_workspace = workspace.clone();
    let observer_personal = personal.clone();
    let (mut command, mut launch) = if personal.is_some() {
        (command, None)
    } else {
        match Launch::prepare(&command, expected.as_ref()) {
            Ok((command, launch)) => (command, Some(launch)),
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        }
    };
    let live = Arc::new(Mutex::new(LiveNotifications::default()));
    let write_leases = live.lock().unwrap().write_leases.clone();
    let observer_live = live.clone();
    let observer = Arc::new(move |message: Value| {
        observer_live
            .lock()
            .map_err(|_| "CODEX_SESSION_LOCK_FAILED")?
            .observe(
                &observer_ledger,
                &observer_workspace,
                &message,
                observer_personal.as_ref(),
            )
    });
    let started = if personal.is_none() {
        let question_ledger = ledger.clone();
        let question_workspace = workspace.clone();
        let tool_ledger = ledger.clone();
        let tool_workspace = workspace.clone();
        CodexProcess::start_managed(
            &mut command,
            observer,
            Arc::new(move |thread, approval, secret| {
                let reference = question_ledger
                    .session_binding_for_runtime(PROVIDER, thread)
                    .ok()??;
                let id = reference.session_id.as_str();
                let saved = question_ledger.session_execution_access(id).ok()?;
                let access = Access::parse(saved.as_deref()).ok()?;
                let plugin_proposal = question_ledger.is_plugin_proposal_session(id).ok()?;
                if !reference.matches_owner(PROVIDER, &question_workspace)
                    || question_ledger.session_is_deleted(id).ok()?
                {
                    return None;
                }
                if plugin_proposal {
                    return (access == Access::Text && !approval && !secret)
                        .then_some(reference.session_id);
                }
                if access == Access::Text || (approval && access.approval_policy() != "on-request")
                {
                    return None;
                }
                Some(reference.session_id)
            }),
            Arc::new(move |params| {
                let result = (|| {
                    if params["tool"] != "himind_browser" || !params["namespace"].is_null() {
                        return Err("WORKBENCH_BROWSER_TOOL".to_owned());
                    }
                    let thread = params["threadId"]
                        .as_str()
                        .and_then(super::events::native_item_id)
                        .ok_or("WORKBENCH_BROWSER_TURN")?;
                    let turn = params["turnId"]
                        .as_str()
                        .and_then(super::events::native_item_id)
                        .ok_or("WORKBENCH_BROWSER_TURN")?;
                    let reference = tool_ledger
                        .session_binding_for_runtime(PROVIDER, thread)
                        .map_err(|_| "WORKBENCH_BROWSER_TURN")?
                        .ok_or("WORKBENCH_BROWSER_TURN")?;
                    let id = &reference.session_id;
                    if !reference.matches_owner(PROVIDER, &tool_workspace)
                        || tool_ledger.session_is_deleted(id).unwrap_or(true)
                        || tool_ledger.is_plugin_proposal_session(id).unwrap_or(true)
                    {
                        return Err("WORKBENCH_BROWSER_SCOPE".to_owned());
                    }
                    super::workbench_control::action(id, turn, &params["arguments"])
                })();
                match result {
                    Ok(payload) => {
                        json!({"success":true,"contentItems":[{"type":"inputText","text":payload.to_string()}]})
                    }
                    Err(error) => {
                        json!({"success":false,"contentItems":[{"type":"inputText","text":error}]})
                    }
                }
            }),
        )
    } else {
        CodexProcess::start(&mut command, observer)
    };
    let mut process = match started {
        Ok(process) => process,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if let Some(launch) = &mut launch {
        if let Err(error) = launch.initialized(&process, expected.as_ref()) {
            let _ = ready.send(Err(error));
            return;
        }
    }
    let launch = launch.map(Arc::new);
    match live.lock() {
        Ok(mut live) => live.launch = launch.clone(),
        Err(_) => {
            let _ = ready.send(Err("CODEX_SESSION_LOCK_FAILED".into()));
            return;
        }
    };
    let (config, plugins) = if personal.is_some() {
        match text_only_settings(&process.rpc) {
            Ok(settings) => settings,
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        }
    } else {
        (json!({}), Vec::new())
    };
    let handler = handler_with_runtime(
        process.rpc.clone(),
        ledger.clone(),
        workspace.clone(),
        config,
        plugins,
        personal.clone(),
        Some(live),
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
            if let Some(owner) = personal.as_ref() {
                update_personal_health(&ledger, &owner, &workspace, "live");
            } else {
                update_health(&ledger, &workspace, "live");
            }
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
    if let Some(owner) = personal.as_ref() {
        update_personal_health(&ledger, owner, &workspace, "stopped");
        controller::unpublish(PERSONAL_CONTROLLER_PROVIDER, &workspace, &token);
    } else {
        update_health(&ledger, &workspace, "stopped");
        controller::unpublish(PROVIDER, &workspace, &token);
    }
}

fn update_personal_health(
    ledger: &LocalRunLedger,
    owner: &PersonalOwner,
    workspace: &str,
    state: &str,
) {
    for offset in (0..10_000).step_by(200) {
        let Ok((bindings, total)) = ledger.list_session_bindings(200, offset) else {
            break;
        };
        for reference in bindings {
            if reference.runtime_provider == PROVIDER
                && validate_personal_profile(ledger, owner, &reference.session_id, workspace)
                    .is_ok_and(|profile| profile.binding == reference)
            {
                let _ = ledger.set_session_stream_state(&reference.session_id, state);
            }
        }
        if (offset + 200) as u64 >= total {
            break;
        }
    }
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
    use crate::store::local_runs::channel_session_profiles::{
        PersonalChatChannelRoutePin, PersonalChatCreateBinding, PersonalChatCreateIntent,
        PersonalChatExecutionScope,
    };

    const PERSONAL_SESSION: &str = "managed:20000000-0000-4000-8000-000000000009";
    const PERSONAL_INSTALLATION: &str = "fixture-installation";
    const PERSONAL_PRINCIPAL: &str = "fixture-principal";

    #[test]
    fn background_terminal_stop_checks_membership_and_reconciles_unconfirmed_reply() {
        let mut command =
            Command::new(crate::runtime::process::resolve_executable("node").unwrap());
        command.args([
            "-e",
            r#"
const input = require('readline').createInterface({input: process.stdin});
let active = true;
input.on('line', line => {
  const {id, method, params} = JSON.parse(line);
  const reply = result => console.log(JSON.stringify({id, result}));
  if (method === 'initialize') return reply({userAgent: 'fixture'});
  if (method === 'initialized') return;
  if (method === 'thread/loaded/list') {
    if (params.cursor === null) return reply({data: ['unrelated-thread'], nextCursor: 'more'});
    if (params.cursor !== 'more') process.exit(6);
    return reply({data: ['owned-thread'], nextCursor: null});
  }
  if (params.threadId !== 'owned-thread') process.exit(3);
  if (method === 'thread/backgroundTerminals/list') {
    if (!params.cursor) return reply({data: [], nextCursor: 'second'});
    if (params.cursor !== 'second') process.exit(4);
    return reply({data: active ? [{processId: '123'}] : [], nextCursor: null});
  }
  if (method === 'thread/backgroundTerminals/terminate') {
    if (params.processId !== '123' || !active) process.exit(5);
    active = false;
  }
});
"#,
        ]);
        let process = CodexProcess::start(&mut command, Arc::new(|_| Ok(()))).unwrap();
        let rpc = &process.rpc;
        assert_eq!(
            loaded_background_threads(rpc, Instant::now() + Duration::from_secs(2)).unwrap(),
            HashSet::from(["owned-thread".into(), "unrelated-thread".into()])
        );
        assert_eq!(
            native_background_terminals(rpc, "owned-thread").unwrap(),
            ["123"]
        );
        assert_eq!(
            stop_background_terminal(rpc, "owned-thread", "987").unwrap(),
            json!({"active":false})
        );
        assert!(stop_background_terminal(rpc, "owned-thread", "../123").is_err());
        assert_eq!(
            stop_background_terminal(rpc, "owned-thread", "123").unwrap(),
            json!({"active":false})
        );
        assert!(native_background_terminals(rpc, "owned-thread")
            .unwrap()
            .is_empty());
    }

    fn matching_personal_pin(
        pin: Option<&PersonalChatExecutionProviderPin>,
    ) -> Result<PersonalChatExecutionProviderPin, String> {
        pin.cloned()
            .ok_or_else(|| "PERSONAL_CHAT_EXECUTION_PROVIDER_PIN_REQUIRED".into())
    }

    fn drifted_personal_pin(
        _pin: Option<&PersonalChatExecutionProviderPin>,
    ) -> Result<PersonalChatExecutionProviderPin, String> {
        Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into())
    }

    fn personal_fixture_pin() -> PersonalChatExecutionProviderPin {
        PersonalChatExecutionProviderPin {
            provider_id: PROVIDER.into(),
            installation_fingerprint: "a".repeat(64),
            version: format!("sha256:{}", "b".repeat(64)),
        }
    }

    const FIXTURE: &str = r#"
const rl=require('readline').createInterface({input:process.stdin});let cwd='',active=null,count=0,loaded=false,rejectCreate=process.env.HIMIND_CODEX_CONTROLLER_TEST_REJECT_CREATE==='1';const turns=[];
const reply=(id,result)=>process.stdout.write(JSON.stringify({id,result})+'\n');
const notify=(method,params)=>process.stdout.write(JSON.stringify({method,params})+'\n');
let holdInterrupt=false;
function finishInterrupt(){
  const turn=turns.find(t=>t.id===active);
  turn.status='interrupted';active=null;loaded=false;
  notify('turn/completed',{threadId:'fixture-native',turn});
}
const thread=()=>({id:'fixture-native',cwd,model:'existing-model',modelProvider:'existing-route',reasoningEffort:'low',path:count?'fixture-rollout':null,status:{type:active?'active':loaded?'idle':'notLoaded'},turns});
const access=process.env.HIMIND_CODEX_FIXTURE_ACCESS||'',native=['read_only','workspace_write','full_access'].includes(access),tools=!!access;
const sandbox=access==='full_access'?'danger-full-access':(access==='read_only'||!tools)?'read-only':'workspace-write';
const approvalPolicy=access==='workspace_write'?'on-request':'never';
function checkScope(p){
if(p.sandbox!==sandbox||p.approvalPolicy!==approvalPolicy)throw Error('sandbox mismatch');
if(process.env.HIMIND_CODEX_EXPECT_PLUGIN_QUESTIONS==='1'&&(p.config['features.default_mode_request_user_input']!==true||!p.developerInstructions.includes('use request_user_input only')))throw Error('plugin input feature missing');
if(native){if(Object.keys(p.config).length!==1||p.config['features.default_mode_request_user_input']!==true)throw Error('native config must inherit integrations');return;}
if(p.config['features.apps']!==false||p.config['features.shell_tool']!==tools||p.config['features.multi_agent']!==false||p.config['mcp_servers.private-tool.enabled']!==false||p.config.mcp_servers||p.config['mcp_servers.bundled-tool.enabled']!==undefined)throw Error('scope policy mismatch');
if((p.config['windows.sandbox']==='unelevated')!==(access==='workspace_tools_unelevated'))throw Error('backend mismatch');
}
rl.on('line',line=>{const m=JSON.parse(line),p=m.params||{};
if(m.id==='question-fixture'){
if(m.result?.answers?.direction?.answers?.[0]!=='Review'||!active)throw Error('invalid question answer');
const turn=turns.find(t=>t.id===active);
const item={type:'agentMessage',id:'question-answer',text:'answered in HiMind',phase:'final_answer'};
turn.items.push(item);notify('item/completed',{threadId:'fixture-native',turnId:turn.id,item});
turn.status='completed';active=null;notify('turn/completed',{threadId:'fixture-native',turn});return;
}
if(m.id==='approval-fixture'){
if(m.result?.decision!=='decline'||!active)throw Error('invalid approval answer');
const turn=turns.find(t=>t.id===active);
const item={type:'agentMessage',id:'approval-answer',text:'command declined in HiMind',phase:'final_answer'};
turn.items.push(item);notify('item/completed',{threadId:'fixture-native',turnId:turn.id,item});
turn.status='completed';active=null;notify('turn/completed',{threadId:'fixture-native',turn});return;
}
switch(m.method){
case 'initialized':return;
case 'initialize':reply(m.id,{userAgent:'codex-native-fixture'});return;
case 'account/gatewayOAuth/read':reply(m.id,{required:false,status:null});return;
case 'config/read':if(p.cwd!==cwd||p.includeLayers!==false)throw Error('settings scope mismatch');reply(m.id,{config:{model:'new-model',model_provider:'new-route',model_reasoning_effort:'high',api_key:'not-to-leave-owner'},layers:[]});return;
case 'mcpServerStatus/list':if(native)throw Error('native mode must not require legacy inventory');reply(m.id,{data:[{name:'private-tool',pluginId:null},{name:'bundled-tool',pluginId:'plugin-x'},{name:'codex_apps',pluginId:null}],nextCursor:null});return;
case 'skills/list':{
const root=p.cwds?.[0];if(!root||typeof p.forceReload!=='boolean')throw Error('skill catalog scope mismatch');
const path=require('node:path');
reply(m.id,{data:[{cwd:root,skills:[
{enabled:true,name:'review',path:path.join(root,'.agents','skills','review','SKILL.md'),description:'Review changes',scope:'repo',interface:{displayName:'Code review',shortDescription:'Check the current diff'}},
{enabled:true,name:'review',path:path.join(root,'.agents','skills','review-copy','SKILL.md'),description:'Duplicate name',scope:'user'},
{enabled:false,name:'disabled-skill',path:path.join(root,'disabled','SKILL.md'),description:'Disabled',scope:'user'},
{enabled:true,userInvocable:false,name:'internal-skill',path:path.join(root,'internal','SKILL.md'),description:'Internal',scope:'system'}
]}]});return;}
case 'thread/start':
if(rejectCreate){rejectCreate=false;process.stdout.write(JSON.stringify({id:m.id,error:{code:9,message:'fixture create rejected'}})+'\n');return;}
checkScope(p);cwd=p.cwd;loaded=true;reply(m.id,{thread:thread()});return;
case 'thread/resume':
if(!count){process.stdout.write(JSON.stringify({id:m.id,error:{code:-32600,message:'no rollout found'}})+'\n');return;}
checkScope(p);cwd=p.cwd;loaded=true;reply(m.id,{thread:thread()});return;
case 'thread/read':
if(p.includeTurns&&!count){process.stdout.write(JSON.stringify({id:m.id,error:{code:-32601,message:'list_turns is not supported yet'}})+'\n');return;}
reply(m.id,{thread:thread()});return;
case 'thread/compact/start':{
if(!loaded||active||Object.keys(p).length!==1||p.threadId!=='fixture-native')throw Error('invalid compaction dispatch');
const id='native-turn-'+(++count), item={type:'contextCompaction',id:'compact-'+count};
const turn={id,status:'inProgress',items:[item]};turns.push(turn);active=id;
reply(m.id,{});notify('turn/started',{threadId:'fixture-native',turn:{id}});
notify('item/started',{threadId:'fixture-native',turnId:id,item});
setTimeout(()=>{notify('item/completed',{threadId:'fixture-native',turnId:id,item});
turn.status='completed';active=null;notify('turn/completed',{threadId:'fixture-native',turn});},150);
return;}
case 'turn/start':{
const expectedType=access==='full_access'?'dangerFullAccess':(access==='read_only'||!tools)?'readOnly':'workspaceWrite';
if(p.approvalPolicy!==approvalPolicy||p.sandboxPolicy.type!==expectedType)throw Error('turn policy mismatch');
const skillInputs=p.input.filter(item=>item.type==='skill');
if(skillInputs.length){const path=require('node:path');if(skillInputs.length!==1||skillInputs[0].name!=='review'||skillInputs[0].path!==path.join(cwd,'.agents','skills','review','SKILL.md'))throw Error('unverified skill reference');}
const frozenSelection=p.clientUserMessageId==='second-provider-request'||(
process.env.HIMIND_CODEX_FIXTURE_QUEUED_MODEL==='1'&&p.clientUserMessageId?.startsWith('himind-'));
const expectedModel=p.input[0]?.text==='first with chosen model'?'fixture-selected-model':frozenSelection?'existing-model':undefined;
if(p.model!==expectedModel)throw Error('turn model mismatch');
if(p.effort!==(frozenSelection?'low':undefined))throw Error('turn reasoning mismatch');
if(native){if(p.disabledPluginIds!==undefined||p.sandboxPolicy.networkAccess!==undefined||p.sandboxPolicy.excludeTmpdirEnvVar!==undefined)throw Error('native policy narrowed');
if(access==='workspace_write'&&(p.sandboxPolicy.writableRoots.length!==1||p.sandboxPolicy.writableRoots[0]!==cwd))throw Error('native workspace mismatch');
if(access!=='workspace_write'&&p.sandboxPolicy.writableRoots!==undefined)throw Error('unexpected native roots');}
else {if(p.sandboxPolicy.networkAccess!==false)throw Error('legacy network policy mismatch');
if(tools&&(!p.sandboxPolicy.excludeTmpdirEnvVar||!p.sandboxPolicy.excludeSlashTmp||p.sandboxPolicy.writableRoots.length!==1||p.sandboxPolicy.writableRoots[0]!==cwd))throw Error('write roots mismatch');
if(!p.disabledPluginIds.includes('plugin-x'))throw Error('legacy plugins mismatch');}
if(!loaded)throw Error('turn not loaded');
if(active){process.stdout.write(JSON.stringify({id:m.id,error:{code:1,message:'busy'}})+'\n');return;}
const id='native-turn-'+(++count);const user={type:'userMessage',id:'user-'+count,clientId:p.clientUserMessageId,content:p.input};
const turn={id,status:'inProgress',items:[user]};turns.push(turn);active=id;
if(count===2&&process.env.HIMIND_CODEX_FIXTURE_EARLY_TERMINAL==='1'){notify('turn/started',{threadId:'fixture-native',turn:{id}});notify('item/completed',{threadId:'fixture-native',turnId:id,item:user});
const item={type:'agentMessage',id:'assistant-2',text:'second answer',phase:'final_answer'};turn.items.push(item);
notify('item/completed',{threadId:'fixture-native',turnId:id,item});turn.status='completed';active=null;notify('turn/completed',{threadId:'fixture-native',turn});
reply(m.id,{turn});return;}
reply(m.id,{turn});notify('turn/started',{threadId:'fixture-native',turn:{id}});notify('item/completed',{threadId:'fixture-native',turnId:id,item:user});
if(p.input[0]?.text==='fixture question'){
process.stdout.write(JSON.stringify({id:'question-fixture',method:'item/tool/requestUserInput',params:{threadId:'fixture-native',turnId:id,itemId:'question-item',
questions:[{id:'direction',header:'Direction',question:'Which directory should we review?',options:[{label:'Review',description:'Review the current directory'}]}]}})+'\n');return;
}
if(p.input[0]?.text==='fixture approval'){
process.stdout.write(JSON.stringify({id:'approval-fixture',method:'item/commandExecution/requestApproval',params:{threadId:'fixture-native',turnId:id,itemId:'approval-item',command:'git status --short',cwd,reason:'Review the workspace'}})+'\n');return;
}
if(count===1){const item={type:'agentMessage',id:'assistant-1',phase:'final_answer',text:''};
notify('item/started',{threadId:'fixture-native',turnId:id,item});
notify('item/agentMessage/delta',{threadId:'fixture-native',turnId:'old-turn',itemId:item.id,delta:'stale'});
notify('item/agentMessage/delta',{threadId:'fixture-native',turnId:id,itemId:item.id,delta:'preview only'});}
if(count===2){const item={type:'agentMessage',id:'assistant-2',text:'second answer',phase:'final_answer'};turn.items.push(item);
notify('item/completed',{threadId:'fixture-native',turnId:id,item});turn.status='completed';active=null;notify('turn/completed',{threadId:'fixture-native',turn});}return;}
case 'turn/steer':{
if(p.expectedTurnId!==active||p.input[0].text==='reject steer'){process.stdout.write(JSON.stringify({id:m.id,error:{code:2,message:'not steerable'}})+'\n');return;}
if(p.model||p.cwd||p.sandboxPolicy||p.outputSchema||!p.clientUserMessageId)throw Error('steer scope widened');
if(p.input[0].text==='wrong receipt'){reply(m.id,{turnId:'foreign-turn'});return;}
const item={type:'userMessage',id:'steered-'+p.clientUserMessageId,clientId:p.clientUserMessageId,content:p.input};
turns.find(t=>t.id===active).items.push(item);
reply(m.id,{turnId:p.input[0].text==='accepted without valid receipt'?'foreign-turn':active});
notify('item/completed',{threadId:'fixture-native',turnId:active,item});return;}
case 'turn/interrupt':
if(p.turnId==='stale-without-receipt'){process.stdout.write(JSON.stringify({id:m.id})+'\n');return;}
if(p.turnId!==active){process.stdout.write(JSON.stringify({id:m.id,error:{code:2,message:'stale turn'}})+'\n');return;}
reply(m.id,{});
if(!holdInterrupt)finishInterrupt();
return;
case 'fixture/holdInterrupt':
holdInterrupt=true;reply(m.id,{});return;
case 'fixture/finishInterrupt':
holdInterrupt=false;finishInterrupt();reply(m.id,{});return;
}});
"#;

    #[test]
    fn plugin_question_config_preserves_text_only_execution() {
        let base = json!({"mcp_servers.private.enabled":false});
        let mut expected = thread_config(Access::Text, &base, false);
        assert_eq!(expected["features.shell_tool"], false);
        assert_eq!(expected["features.apps"], false);
        assert_eq!(Access::Text.approval_policy(), "never");
        expected["features.default_mode_request_user_input"] = json!(true);
        assert_eq!(thread_config(Access::Text, &base, true), expected);
    }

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
    fn personal_process_disables_virtual_apps_before_mcp_inventory() {
        let command = personal_command(std::ffi::OsStr::new("codex.exe"), "C:/test workspace");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "-c",
                "features.apps=false",
                "-c",
                "features.hooks=false",
                "app-server",
                "--stdio"
            ]
            .map(std::ffi::OsStr::new)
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
        assert.deepEqual(params.config, {'features.default_mode_request_user_input': true});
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
        let skill_path = root.join(".agents/skills/review/SKILL.md");
        std::fs::create_dir_all(skill_path.parent().unwrap()).unwrap();
        std::fs::write(&skill_path, "fixture review skill").unwrap();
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
            observer_live.lock().unwrap().observe(
                &observer_ledger,
                &observer_workspace,
                &message,
                None,
            )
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
        let write_leases = live.lock().unwrap().write_leases.clone();
        let execute = handler_with_runtime(
            process.rpc.clone(),
            ledger.clone(),
            workspace.clone(),
            json!({}),
            Vec::new(),
            None,
            Some(live.clone()),
            Some(launch),
            write_leases,
        );
        assert_eq!(
            execute(json!({"operation":"probe"})).unwrap()["supports_turn_interrupt"],
            true
        );
        let created = execute(json!({"operation":"create","execution_access":access})).unwrap();
        assert_eq!(created["provider_session_id"], "fixture-native");
        let skills = execute(json!({"operation":"skills.list"})).unwrap();
        assert_eq!(skills.as_array().unwrap().len(), 2);
        assert_eq!(skills[0]["name"], "review");
        assert_eq!(skills[0]["scope"], "repo");
        assert_eq!(skills[1]["name"], "review");
        assert_eq!(skills[1]["scope"], "user");
        assert_ne!(skills[0]["id"], skills[1]["id"]);
        assert!(skills[0].get("path").is_none());
        assert_eq!(
            execute(json!({"operation":"skills.refresh"})).unwrap()[0]["display_name"],
            "Code review"
        );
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
        let queue_model =
            execute(json!({"operation":"queue-model","session_id":reference.session_id})).unwrap();
        assert_eq!(
            queue_model,
            json!({"model":"existing-model","reasoning_effort":"low"})
        );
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
        let first = execute(json!({
            "operation": "send",
            "session_id": reference.session_id,
            "content": "first with chosen model",
            "request_id": "first-provider-request",
            "model_id": "fixture-selected-model"
        }))
        .unwrap();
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
        assert_eq!(
            execute(json!({"operation":"capabilities"})).unwrap()["supports_turn_steer"],
            true
        );
        let steer = |content: &str, turn: &str| {
            execute(
                json!({"operation":"steer","session_id":reference.session_id,
            "content":content,"request_id":"steer-provider-request","expected_turn_id":turn}),
            )
        };
        assert_eq!(
            steer("additional instruction", "old-turn").unwrap_err(),
            "SESSION_TURN_CHANGED"
        );
        assert_eq!(
            steer("reject steer", "native-turn-1").unwrap_err(),
            "SESSION_STEER_REJECTED"
        );
        assert_eq!(
            steer("wrong receipt", "native-turn-1").unwrap_err(),
            "SESSION_STEER_OUTCOME_UNCERTAIN"
        );
        assert_eq!(
            steer("additional instruction", "native-turn-1").unwrap()["result"]["value"]["turn_id"],
            "native-turn-1"
        );
        process
            .rpc
            .call("fixture/holdInterrupt", json!({}))
            .unwrap();
        execute(json!({"operation":"interrupt","session_id":reference.session_id,"expected_turn_id":"native-turn-1"})).unwrap();
        assert_eq!(
            execute(
                json!({"operation":"interrupt","session_id":reference.session_id,
                "expected_turn_id":"stale-without-receipt"})
            )
            .unwrap_err(),
            "CODEX_RPC_RESPONSE_INVALID"
        );
        assert_eq!(
            steer("after stop", "native-turn-1").unwrap_err(),
            "SESSION_TURN_CHANGED"
        );
        process
            .rpc
            .call("fixture/finishInterrupt", json!({}))
            .unwrap();
        // A send payload cannot replace the immutable ledger choice, including
        // on a resumed legacy text/workspace thread.
        let skill =
            execute(json!({"operation":"skills.select","content":skills[0]["id"]})).unwrap();
        let second_request = json!({"operation":"send","session_id":reference.session_id,"content":"second",
            "request_id":"second-provider-request","execution_access":"full_access","skill_references":[skill],
            "model_id":queue_model["model"],"reasoning_effort":queue_model["reasoning_effort"]});
        std::fs::write(&skill_path, "replacement review skill").unwrap();
        assert_eq!(
            execute(second_request.clone()).unwrap_err(),
            "CODEX_SKILL_REFERENCE_STALE"
        );
        std::fs::write(&skill_path, "fixture review skill").unwrap();
        let second = execute(second_request).unwrap();
        assert_eq!(second["result"]["value"]["turn_id"], "native-turn-2");
        let snapshot =
            execute(json!({"operation":"snapshot","session_id":reference.session_id})).unwrap();
        assert_eq!(snapshot["messages"].as_array().unwrap().len(), 4);
        assert!(snapshot["active_turn_id"].is_null());
        execute(json!({"operation":"reconcile","session_id":reference.session_id})).unwrap();
        let events = ledger
            .list_session_events(&reference.session_id, 0, 200)
            .unwrap()
            .0;
        assert_eq!(events.len(), 9);
        assert!(events
            .iter()
            .any(|row| row.event.event_type == "skill.received"
                && row.event.payload["skills"][0]["evidence"] == "codex_turn_start"));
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
            3
        );
        assert!(events.iter().any(|event| {
            event.event.event_type == "message.user"
                && event.event.payload["content"] == "second $review"
        }));
    }

    #[test]
    fn personal_chatonly_owner_pins_scratch_text_policy_and_replays_the_same_native_thread() {
        struct TestRoot(std::path::PathBuf);
        impl Drop for TestRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root_guard = TestRoot(std::env::temp_dir().join(format!(
            "himind-codex-personal-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        let root = &root_guard.0;
        std::fs::create_dir_all(&root).unwrap();
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let pin = personal_fixture_pin();
        let create_request = "personal-create-request";
        let intent = PersonalChatCreateIntent {
            managed_session_id: PERSONAL_SESSION.into(),
            installation_id: PERSONAL_INSTALLATION.into(),
            local_principal_id: PERSONAL_PRINCIPAL.into(),
            policy_version: 1,
            policy_sha256: "c".repeat(64),
            create_binding: PersonalChatCreateBinding {
                execution_provider: Some(pin.clone()),
                channel_route: Some(PersonalChatChannelRoutePin {
                    instance_id: "weixin-fixture".into(),
                    generation: 3,
                }),
                scope: PersonalChatExecutionScope::Workspace {
                    grant: crate::store::local_runs::channel_workspace_grants::WorkspaceGrantRef {
                        grant_id: format!("workspace-grant-{}", "a".repeat(32)),
                        revision: 1,
                    },
                    canonical_root: root.join("workspace-target").to_string_lossy().into_owned(),
                    access: crate::store::local_runs::channel_workspace_grants::WorkspaceOperationClass::CandidateOnly,
                },
            },
        };
        ledger
            .reserve_personal_chat_session_create(create_request, &intent)
            .unwrap();
        let cwd =
            super::super::personal_chat_scope::prepare_scratch(&ledger, PERSONAL_SESSION).unwrap();
        let workspace = crate::workspace_registry::normalize_path(
            &crate::extension_workspace::display_path(&cwd),
        )
        .unwrap();
        let owner = PersonalOwner {
            installation_id: PERSONAL_INSTALLATION.into(),
            local_principal_id: PERSONAL_PRINCIPAL.into(),
            provider_pin: pin,
            pin_resolver: matching_personal_pin,
        };
        let live = Arc::new(Mutex::new(LiveNotifications::default()));
        let observer_live = live.clone();
        let observer_ledger = ledger.clone();
        let observer_workspace = workspace.clone();
        let observer_owner = owner.clone();
        let observer = Arc::new(move |message| {
            observer_live.lock().unwrap().observe(
                &observer_ledger,
                &observer_workspace,
                &message,
                Some(&observer_owner),
            )
        });
        let node = crate::runtime::process::resolve_executable("node").unwrap();
        let mut command = Command::new(node);
        command.args(["-e", FIXTURE]);
        command.env("HIMIND_CODEX_FIXTURE_ACCESS", "");
        command.env("HIMIND_CODEX_FIXTURE_EARLY_TERMINAL", "1");
        let process = CodexProcess::start(&mut command, observer).unwrap();
        let (config, plugins) = text_only_settings(&process.rpc).unwrap();
        let execute = handler_with_owner(
            process.rpc.clone(),
            ledger.clone(),
            workspace.clone(),
            config.clone(),
            plugins.clone(),
            Some(owner.clone()),
            Some(live.clone()),
        );

        assert_eq!(
            execute(json!({"operation":"create","execution_access":"workspace_tools"}))
                .unwrap_err(),
            "PERSONAL_CHAT_EXECUTION_ACCESS_DENIED"
        );
        let created = execute(json!({"operation":"create"})).unwrap();
        assert_eq!(created["provider_session_id"], "fixture-native");
        ledger
            .mark_personal_chat_native_created(
                create_request,
                PERSONAL_INSTALLATION,
                PERSONAL_PRINCIPAL,
                "fixture-native",
            )
            .unwrap();
        ledger
            .finish_personal_chat_session_create(
                create_request,
                PERSONAL_INSTALLATION,
                PERSONAL_PRINCIPAL,
            )
            .unwrap();
        let profile = ledger
            .personal_chat_session_profile(
                PERSONAL_SESSION,
                PERSONAL_INSTALLATION,
                PERSONAL_PRINCIPAL,
            )
            .unwrap()
            .unwrap();
        assert!(profile.binding.workspace_ref.is_none());
        assert!(profile.binding.project_id.is_none());
        let profile_cwd =
            crate::workspace_registry::normalize_path(&profile.runtime_cwd.to_string_lossy())
                .unwrap();
        let scratch_cwd =
            crate::workspace_registry::normalize_path(&cwd.to_string_lossy()).unwrap();
        assert_eq!(profile_cwd, scratch_cwd);
        assert_eq!(
            Access::Text.config(&json!({}))["features.shell_tool"],
            false
        );
        assert_eq!(Access::Text.turn_policy(&workspace)["networkAccess"], false);

        let validated_profile =
            validate_personal_profile(&ledger, &owner, PERSONAL_SESSION, &workspace).unwrap();
        assert_eq!(validated_profile, profile);
        let wrong_owner = PersonalOwner {
            local_principal_id: "foreign-principal".into(),
            ..owner.clone()
        };
        assert!(
            validate_personal_profile(&ledger, &wrong_owner, PERSONAL_SESSION, &workspace).is_err()
        );
        let drifted_owner = PersonalOwner {
            pin_resolver: drifted_personal_pin,
            ..owner.clone()
        };
        assert_eq!(
            validate_personal_profile(&ledger, &drifted_owner, PERSONAL_SESSION, &workspace)
                .unwrap_err(),
            "PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT"
        );
        let foreign_handler = handler_with_owner(
            process.rpc.clone(),
            ledger.clone(),
            workspace.clone(),
            config,
            plugins,
            Some(wrong_owner),
            None,
        );
        assert!(
            foreign_handler(json!({"operation":"send","session_id":PERSONAL_SESSION,
            "content":"must not reach Codex","request_id":"foreign-request"}))
            .is_err()
        );

        let first = execute(json!({"operation":"send","session_id":PERSONAL_SESSION,
            "content":"first","request_id":"provider-request-first"}))
        .unwrap();
        let first_turn = first["result"]["value"]["turn_id"].as_str().unwrap();
        assert_eq!(
            execute(json!({"operation":"reconcile","session_id":PERSONAL_SESSION})).unwrap()
                ["live"],
            true
        );
        assert!(
            execute(json!({"operation":"send","session_id":PERSONAL_SESSION,
            "content":"widen scope","request_id":"provider-request-forged",
            "execution_access":"workspace_tools"}))
            .is_err()
        );
        execute(
            json!({"operation":"interrupt","session_id":PERSONAL_SESSION,
            "expected_turn_id":first_turn}),
        )
        .unwrap();
        assert_eq!(
            execute(json!({"operation":"reconcile","session_id":PERSONAL_SESSION})).unwrap()
                ["live"],
            false
        );
        let second = execute(json!({"operation":"send","session_id":PERSONAL_SESSION,
            "content":"second","request_id":"provider-request-second"}))
        .unwrap();
        let second_turn = second["result"]["value"]["turn_id"].as_str().unwrap();
        let live = live.lock().unwrap();
        assert!(!live.turns.contains_key("fixture-native"),
            "the terminal notification arrives before turn/start returns; its late receipt must not re-register it as active");
        assert!(!live.terminal_turns.contains(&("fixture-native".into(), second_turn.into())),
            "the late turn/start receipt consumes the terminal marker instead of leaving stale activity");
        drop(live);
        let snapshot =
            execute(json!({"operation":"snapshot","session_id":PERSONAL_SESSION})).unwrap();
        assert_eq!(snapshot["messages"].as_array().unwrap().len(), 3);
        assert_eq!(snapshot["messages"][2]["content"], "second answer");
        execute(json!({"operation":"reconcile","session_id":PERSONAL_SESSION})).unwrap();
        let events = ledger
            .list_session_events(PERSONAL_SESSION, 0, 100)
            .unwrap()
            .0;
        let serialized = serde_json::to_string(&events).unwrap();
        assert!(!serialized.contains("preview only"));
        assert!(events
            .iter()
            .any(|row| row.event.turn_id.as_deref() == Some(second_turn)
                && row.event.event_type == "turn.completed"
                && row.event.payload["request_id"] == "provider-request-second"
                && row.event.payload["origin"] == "native_prompt_response"));
        assert!(events
            .iter()
            .any(|row| row.event.turn_id.as_deref() == Some(second_turn)
                && row.event.event_type == "message.user"
                && row.event.payload["delivery_evidence"] == "local_dispatch"));
    }
}
