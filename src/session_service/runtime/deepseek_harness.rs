//! Shared managed ACP owner. Harness keeps its existing public entrypoints;
//! backend launch, handshake, empty-session and model differences are explicit.
pub(in crate::session_service) use super::deepseek_harness_personal::{
    create_personal_chat_native, PersonalChatRuntime,
};

use super::{
    control::SessionRuntimeReference,
    controller,
    events::{native_item_id, SessionRuntimeEvent},
    preview,
};
use crate::{
    runtime::{
        acp::managed::{binding::Launch, Backend, ExecutionAccess, Installation},
        owned_tree::OwnedTree,
    },
    store::local_runs::{session_executor::SessionExecutorBinding, LocalRunLedger},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Child, ChildStdin, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, MutexGuard, TryLockError,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) use crate::runtime::acp::deepseek_harness::PROVIDER;
pub(crate) const EXECUTION_ACCESS: &str = "read_only";

mod approvals;
pub(crate) mod commands;
#[cfg(test)]
mod executor_binding_tests;
#[cfg(test)]
mod instance_tests;

pub(crate) fn creation_access(value: Option<&str>) -> Result<Option<String>, String> {
    creation_access_for(Backend::Harness, value)
}

pub(crate) fn creation_access_for(
    backend: Backend,
    value: Option<&str>,
) -> Result<Option<String>, String> {
    if backend == Backend::Antigravity && value != Some("full_access") {
        return Err("ANTIGRAVITY_EXECUTION_ACCESS_UNAVAILABLE".into());
    }
    // Missing access is the old immutable read-only contract. Preserve its
    // absent durable-intent field so retries of pre-upgrade requests match.
    value
        .map(|value| {
            backend
                .access(Some(value))
                .map(|access| access.as_str().into())
        })
        .transpose()
}

fn native_write_lease(
    workspace: &Path,
    turn: &str,
    access: ExecutionAccess,
    target: &str,
) -> Result<Option<crate::workspace_lease::RuntimeLeaseGuard>, String> {
    access
        .writable()
        .then(|| {
            crate::workspace_lease::RuntimeLeaseGuard::acquire_for_target(
                workspace, turn, target, 900,
            )
        })
        .transpose()
        .map_err(|_| "DEEPSEEK_HARNESS_WORKSPACE_WRITE_BUSY".into())
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const OPENCODE_ADMISSION_TIMEOUT: Duration = Duration::from_secs(24);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(900);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(7);
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MODEL_OPERATION_TIMEOUT: Duration = Duration::from_secs(90);
const MODEL_CONTROLLER_TIMEOUT: Duration = Duration::from_secs(100);

pub(crate) fn discover_models(
    backend: Backend,
    workspace: &str,
    instance: Option<&str>,
) -> Result<Value, String> {
    let result = (|| {
        let workspace_path = Path::new(workspace);
        if !workspace_path.is_dir() {
            return Err("SESSION_WORKSPACE_INVALID".into());
        }
        let installation = Installation::discover_instance(backend, instance)?;
        let mut process = Process::connect_with_deadline(
            &installation,
            workspace_path,
            Some(Instant::now() + OPENCODE_ADMISSION_TIMEOUT),
            ExecutionAccess::ReadOnly,
            None,
            None,
        )?;
        let config = read_default_model_config(&mut process, workspace)?;
        Ok(json!(model_options(&config, backend)))
    })();
    result.map_err(|error| backend.error(error))
}

pub(crate) fn probe_workbuddy_installation(
    installation: &Installation,
    workspace: &Path,
) -> Result<(), String> {
    let backend = Backend::WorkBuddy;
    if installation.backend() != backend {
        return Err("WORKBUDDY_PROFILE_INVALID".into());
    }
    Process::connect_candidate(
        installation,
        workspace,
        Some(Instant::now() + OPENCODE_ADMISSION_TIMEOUT),
        ExecutionAccess::ReadOnly,
        None,
        None,
    )
    .map(drop)
    .map_err(|error| backend.error(error))
}

fn controller_timeout(operation: &str) -> Duration {
    match operation {
        "settings" | "model_settings" | "set_model" => MODEL_CONTROLLER_TIMEOUT,
        _ => Duration::from_secs(32),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub operation: String,
    pub session_id: Option<String>,
    pub content: Option<String>,
    pub request_id: Option<String>,
    pub expected_turn_id: Option<String>,
    pub model_id: Option<String>,
    pub execution_access: Option<String>,
    pub catalog_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_executor: Option<SessionExecutorBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_route: Option<super::super::service_routes::ServiceRoute>,
}

impl Request {
    fn validate_access(&self) -> Result<(), String> {
        self.validate_access_for(Backend::Harness)
    }

    fn validate_access_for(&self, backend: Backend) -> Result<(), String> {
        if self.service_route.is_some()
            && (backend != Backend::WorkBuddy || self.operation != "create")
        {
            return Err("SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED".into());
        }
        if self.operation != "command" && self.catalog_revision.is_some() {
            return Err("SESSION_COMMAND_INVALID".into());
        }
        if self.operation == "change_access" && backend == Backend::OpenCode {
            backend.access(Some(
                self.execution_access
                    .as_deref()
                    .ok_or("SESSION_EXECUTION_ACCESS_UNSUPPORTED")?,
            ))?;
        } else if self.operation == "create"
            || (self.operation == "probe" && backend == Backend::OpenCode)
        {
            let access = backend.access(self.execution_access.as_deref())?;
            if self.operation == "create"
                && backend == Backend::Antigravity
                && access != ExecutionAccess::FullAccess
            {
                return Err("ANTIGRAVITY_EXECUTION_ACCESS_UNAVAILABLE".into());
            }
        } else if self.execution_access.is_some() {
            return Err("SESSION_EXECUTION_ACCESS_IMMUTABLE".into());
        }
        Ok(())
    }
}

pub(crate) fn call(workspace: &str, request: Request) -> Result<Value, String> {
    call_for(Backend::Harness, workspace, request)
}

pub(crate) fn call_for(
    backend: Backend,
    workspace: &str,
    request: Request,
) -> Result<Value, String> {
    call_for_instance(backend, workspace, request, None)
}

pub(crate) fn call_for_instance(
    backend: Backend,
    workspace: &str,
    request: Request,
    instance: Option<&str>,
) -> Result<Value, String> {
    call_inner(backend, workspace, request, instance).map_err(|error| backend.error(error))
}

fn controller_key(backend: Backend, instance: &str) -> String {
    if instance == backend.provider() {
        // Keep pre-upgrade owner discovery and its protected record unchanged.
        backend.provider().into()
    } else {
        format!("{}@{instance}", backend.provider())
    }
}

fn recorded_instance(
    ledger: &LocalRunLedger,
    backend: Backend,
    workspace: &str,
    session_id: &str,
) -> Result<String, String> {
    let reference = ledger
        .get_session_binding(session_id)
        .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?
        .ok_or("DEEPSEEK_HARNESS_SESSION_NOT_FOUND")?;
    let workspace = crate::workspace_registry::normalize_path(workspace)?;
    if reference.runtime_provider != backend.provider()
        || !reference
            .workspace_ref
            .as_deref()
            .and_then(|scope| crate::workspace_registry::normalize_path(scope).ok())
            .is_some_and(|scope| crate::workspace_registry::paths_equal(&scope, &workspace))
    {
        return Err("SESSION_WORKSPACE_MISMATCH".into());
    }
    let stored = ledger
        .session_executor_binding(session_id)
        .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?;
    crate::runtime::acp::managed::selected_instance(
        backend,
        stored
            .as_ref()
            .map(|binding| binding.instance.instance_id.as_str()),
    )
}

pub(crate) fn owner_available(backend: Backend, workspace: &str, session_id: &str) -> bool {
    LocalRunLedger::open_default()
        .ok()
        .and_then(|ledger| recorded_instance(&ledger, backend, workspace, session_id).ok())
        .is_some_and(|instance| {
            controller::is_available(&controller_key(backend, &instance), workspace)
        })
}

pub(crate) fn question_control(workspace: &str, input: Value) -> Result<Value, String> {
    let session = input["session_id"].as_str().ok_or("SESSION_NOT_FOUND")?;
    let ledger = LocalRunLedger::open_default().map_err(|_| "SESSION_INTERACTION_EXPIRED")?;
    let instance = recorded_instance(&ledger, Backend::OpenCode, workspace, session)?;
    let owner = controller::existing(&controller_key(Backend::OpenCode, &instance), workspace)
        .ok_or("SESSION_INTERACTION_EXPIRED")?;
    let timeout = if input["operation"] == "question.list" {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(3)
    };
    owner.call_with_timeout(input, timeout)
}

fn call_inner(
    backend: Backend,
    workspace: &str,
    request: Request,
    selected: Option<&str>,
) -> Result<Value, String> {
    request.validate_access_for(backend)?;
    let mut instance = crate::runtime::acp::managed::selected_instance(backend, selected)?;
    let workspace = crate::workspace_registry::normalize_path(workspace)?;
    if !Path::new(&workspace).is_dir() {
        return Err("SESSION_WORKSPACE_INVALID".into());
    }
    if !matches!(request.operation.as_str(), "create" | "probe") {
        if selected.is_some() {
            return Err("SESSION_EXECUTOR_INSTANCE_IMMUTABLE".into());
        }
        let ledger =
            LocalRunLedger::open_default().map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?;
        instance = recorded_instance(
            &ledger,
            backend,
            &workspace,
            request
                .session_id
                .as_deref()
                .ok_or("DEEPSEEK_HARNESS_REQUEST_INVALID")?,
        )?;
    }
    let route = controller_key(backend, &instance);
    let owner = if matches!(request.operation.as_str(), "interrupt" | "settings") {
        // Passive settings reads must not discover or publish a new owner.
        controller::existing(&route, &workspace).ok_or(if request.operation == "interrupt" {
            "DEEPSEEK_HARNESS_TURN_NOT_OWNED"
        } else {
            "SESSION_SETTINGS_OFFLINE"
        })?
    } else {
        let scope = workspace.clone();
        controller::resolve(&route, &workspace, move |listener, token, stop, ready| {
            thread::spawn(move || serve(backend, instance, listener, token, scope, stop, ready));
        })?
    };
    let timeout = controller_timeout(&request.operation);
    owner.call_with_timeout(
        serde_json::to_value(request).map_err(|_| "DEEPSEEK_HARNESS_REQUEST_INVALID")?,
        timeout,
    )
}

pub(crate) fn read_preview(workspace: &str, managed_id: &str) -> Option<preview::Preview> {
    read_preview_for(Backend::Harness, workspace, managed_id)
}

pub(crate) fn read_preview_for(
    backend: Backend,
    workspace: &str,
    managed_id: &str,
) -> Option<preview::Preview> {
    if let Some(snapshot) = preview::snapshot(managed_id) {
        return Some(snapshot);
    }
    let ledger = LocalRunLedger::open_default().ok()?;
    let instance = recorded_instance(&ledger, backend, workspace, managed_id).ok()?;
    let value = controller::existing(&controller_key(backend, &instance), workspace)?
        .call_with_timeout(
            json!({"operation":"preview","session_id":managed_id}),
            Duration::from_millis(350),
        )
        .ok()?;
    serde_json::from_value(value).ok()?
}

pub(crate) fn read_settings(workspace: &str, managed_id: &str) -> Result<Value, String> {
    read_settings_for(Backend::Harness, workspace, managed_id)
}

pub(crate) fn read_settings_for(
    backend: Backend,
    workspace: &str,
    managed_id: &str,
) -> Result<Value, String> {
    read_settings_for_operation(backend, workspace, managed_id, "settings")
}

pub(crate) fn read_opencode_model_settings(
    workspace: &str,
    managed_id: &str,
) -> Result<Value, String> {
    read_settings_for_operation(Backend::OpenCode, workspace, managed_id, "model_settings")
}

fn read_settings_for_operation(
    backend: Backend,
    workspace: &str,
    managed_id: &str,
    operation: &str,
) -> Result<Value, String> {
    call_for(
        backend,
        workspace,
        Request {
            operation: operation.into(),
            session_id: Some(managed_id.into()),
            content: None,
            request_id: None,
            expected_turn_id: None,
            model_id: None,
            execution_access: None,
            catalog_revision: None,
            expected_executor: None,
            service_route: None,
        },
    )
}

type Reply = mpsc::Sender<Result<(), String>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptPhase {
    Connect,
    Resume,
    Service,
    Permissions,
    Model,
    Ledger,
    Write,
    Reply,
    Canceled,
}

impl PromptPhase {
    fn preparing(self) -> bool {
        matches!(
            self,
            Self::Connect | Self::Resume | Self::Service | Self::Permissions | Self::Model
        )
    }

    fn code(self) -> &'static str {
        match self {
            Self::Connect => "CONNECT",
            Self::Resume => "RESUME",
            Self::Service => "SERVICE",
            Self::Permissions => "PERMISSIONS",
            Self::Model => "MODEL",
            Self::Ledger => "LEDGER",
            Self::Write => "WRITE",
            Self::Reply => "REPLY",
            Self::Canceled => "CANCELED",
        }
    }
}

struct PromptDispatch(Mutex<PromptPhase>);

impl PromptDispatch {
    fn phase(&self) -> PromptPhase {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn enter(&self, next: PromptPhase) -> Result<(), String> {
        let mut phase = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *phase == PromptPhase::Canceled {
            return Err("ACP_PROMPT_PREPARATION_CANCELED".into());
        }
        *phase = next;
        Ok(())
    }

    fn receipt_timeout(&self) -> String {
        let mut phase = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let error = prompt_dispatch_error(*phase, "DEEPSEEK_HARNESS_RPC_TIMEOUT");
        // Shares the lock with entry into Ledger. A timed-out preparation
        // cannot publish turn events or send the prompt after rejection.
        if phase.preparing() {
            *phase = PromptPhase::Canceled;
        }
        error
    }
}

fn prompt_dispatch_error(phase: PromptPhase, error: &str) -> String {
    let cause = match error {
        "DEEPSEEK_HARNESS_RPC_TIMEOUT" => "TIMEOUT",
        "DEEPSEEK_HARNESS_ACP_REJECTED" => "REJECTED",
        "DEEPSEEK_HARNESS_PIPE_UNAVAILABLE"
        | "DEEPSEEK_HARNESS_CONNECTION_LOST"
        | "DEEPSEEK_HARNESS_DELIVERY_UNCONFIRMED" => "CONNECTION",
        "WORKBUDDY_AUTH_REQUIRED" | "ANTIGRAVITY_AUTH_REQUIRED" => "AUTH_REQUIRED",
        "WORKBUDDY_REQUEST_RECEIPT_UNCONFIRMED" => "REQUEST_MISMATCH",
        "SESSION_AI_SERVICE_BINDING_CHANGED" => "BINDING_CHANGED",
        _ => "FAILED",
    };
    if phase.preparing() {
        format!("ACP_PROMPT_NOT_SENT_{}__{cause}", phase.code())
    } else {
        format!("ACP_PROMPT_UNCONFIRMED_{}__{cause}", phase.code())
    }
}

pub(crate) fn prompt_dispatch_diagnostic(error: &str) -> Option<bool> {
    let (not_sent, detail) = match error.strip_prefix("ACP_PROMPT_NOT_SENT_") {
        Some(detail) => (true, detail),
        None => (false, error.strip_prefix("ACP_PROMPT_UNCONFIRMED_")?),
    };
    let (phase, cause) = detail.split_once("__")?;
    let phase_valid = if not_sent {
        matches!(
            phase,
            "CONNECT" | "RESUME" | "SERVICE" | "PERMISSIONS" | "MODEL"
        )
    } else {
        matches!(phase, "LEDGER" | "WRITE" | "REPLY" | "CANCELED")
    };
    (phase_valid
        && matches!(
            cause,
            "TIMEOUT"
                | "REJECTED"
                | "CONNECTION"
                | "AUTH_REQUIRED"
                | "REQUEST_MISMATCH"
                | "BINDING_CHANGED"
                | "FAILED"
        ))
    .then_some(not_sent)
}
type Control = mpsc::SyncSender<Reply>;

enum ActiveSession {
    ReadingCommands,
    Reconnecting,
    Turn {
        turn: String,
        cancel: Control,
        approvals: Arc<Mutex<approvals::Approvals>>,
    },
}

struct Owner {
    installation: Installation,
    workspace: String,
    ledger: LocalRunLedger,
    active: Mutex<HashMap<String, ActiveSession>>,
}

impl Owner {
    fn active_now(&self) -> Result<MutexGuard<'_, HashMap<String, ActiveSession>>, String> {
        self.active.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "SESSION_BUSY".into(),
            TryLockError::Poisoned(_) => "DEEPSEEK_HARNESS_OWNER_UNAVAILABLE".into(),
        })
    }

    fn binding(&self, session: Option<&str>) -> Result<SessionRuntimeReference, String> {
        let session = session.ok_or("DEEPSEEK_HARNESS_REQUEST_INVALID")?;
        let bound = self
            .ledger
            .get_session_binding(session)
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?
            .ok_or("DEEPSEEK_HARNESS_SESSION_NOT_FOUND")?;
        if bound.runtime_provider != self.installation.backend().provider()
            || !bound
                .workspace_ref
                .as_deref()
                .and_then(|scope| crate::workspace_registry::normalize_path(scope).ok())
                .is_some_and(|scope| {
                    crate::workspace_registry::paths_equal(&self.workspace, &scope)
                })
        {
            return Err("SESSION_WORKSPACE_MISMATCH".into());
        }
        if self
            .ledger
            .session_executor_binding(session)
            .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?
            .is_some_and(|executor| {
                executor.instance.instance_id != self.installation.instance_id()
            })
        {
            return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
        }
        Ok(bound)
    }

    fn access(&self, session: &SessionRuntimeReference) -> Result<ExecutionAccess, String> {
        let stored = self
            .ledger
            .session_execution_access(&session.session_id)
            .map_err(|_| "DEEPSEEK_HARNESS_EXECUTION_ACCESS_INVALID")?;
        self.installation.backend().access(stored.as_deref())
    }

    fn expected_executor(
        &self,
        session: &SessionRuntimeReference,
    ) -> Result<SessionExecutorBinding, String> {
        self.ledger
            .session_executor_binding(&session.session_id)
            .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?
            .ok_or_else(|| "SESSION_EXECUTOR_UNBOUND".into())
    }

    fn dispatch(self: &Arc<Self>, payload: Value) -> Result<Value, String> {
        if matches!(
            payload["operation"].as_str(),
            Some("question.list" | "question.answer")
        ) {
            if self.installation.backend() != Backend::OpenCode {
                return Err("SESSION_INTERACTION_UNAVAILABLE".into());
            }
            let control: approvals::Control =
                serde_json::from_value(payload).map_err(|_| "SESSION_INTERACTION_INVALID")?;
            self.binding(Some(&control.session_id))?;
            let active = self.active_now()?;
            let Some(ActiveSession::Turn {
                turn, approvals, ..
            }) = active.get(&control.session_id)
            else {
                return Err("SESSION_INTERACTION_EXPIRED".into());
            };
            if turn != &control.turn_id {
                return Err("SESSION_INTERACTION_EXPIRED".into());
            }
            let result = approvals
                .lock()
                .map_err(|_| "SESSION_INTERACTION_EXPIRED")?
                .control(&control, &self.workspace);
            return result;
        }
        let request: Request =
            serde_json::from_value(payload).map_err(|_| "DEEPSEEK_HARNESS_REQUEST_INVALID")?;
        request.validate_access_for(self.installation.backend())?;
        match request.operation.as_str() {
            "probe" => {
                let access = self
                    .installation
                    .backend()
                    .access(request.execution_access.as_deref())?;
                let deadline = Some(Instant::now() + OPENCODE_ADMISSION_TIMEOUT);
                let (mut process, launch) = Process::connect_with_launch(
                    &self.installation,
                    Path::new(&self.workspace),
                    deadline,
                    access,
                    None,
                    request.expected_executor.as_ref(),
                )?;
                if self.installation.backend() == Backend::OpenCode
                    && request.execution_access.is_some()
                {
                    let config = read_default_model_config(&mut process, &self.workspace)?;
                    crate::runtime::acp::managed::opencode_build_mode(&config)?;
                    if model_option(&config).is_none() {
                        return Err("OPENCODE_MODEL_CATALOG_UNAVAILABLE".into());
                    }
                }
                return Ok(
                    json!({"available":true,"execution_access":access.as_str(),"executor_binding":launch.binding}),
                );
            }
            "create" => {
                return self.create_bound(
                    request.execution_access.as_deref(),
                    request.expected_executor.as_ref(),
                    request.request_id.as_deref(),
                    request.service_route.as_ref(),
                );
            }
            _ => {}
        }
        let session = self.binding(request.session_id.as_deref())?;
        let id = &session.session_id;
        match request.operation.as_str() {
            "preview" => Ok(json!(preview::snapshot(id))),
            "commands" => {
                {
                    let mut active = self.active_now()?;
                    if active.contains_key(id) || active.len() >= 8 {
                        return Err("SESSION_COMMAND_BUSY".into());
                    }
                    active.insert(id.clone(), ActiveSession::ReadingCommands);
                }
                let result = (|| {
                    let access = self.access(&session)?;
                    let (mut process, _) = self.open_session(&session, access, None, true, None)?;
                    Ok(json!(process.collect_commands()?))
                })();
                if let Ok(mut active) = self.active.lock() {
                    active.remove(id);
                }
                result
            }
            "settings" | "model_settings" | "set_model" => {
                // A model operation owns this gate for its complete native
                // exchange. Do not queue a second request past its UI timeout.
                let active = self.active_now()?;
                if active.contains_key(id) {
                    return Err("SESSION_BUSY".into());
                }
                let requested = if request.operation == "set_model" {
                    Some(
                        request
                            .model_id
                            .as_deref()
                            .ok_or("SESSION_MODEL_REQUIRED")?,
                    )
                } else {
                    None
                };
                // Leave ten seconds for process teardown and the controller
                // response. All native RPCs consume one shared deadline.
                let deadline = Instant::now() + MODEL_OPERATION_TIMEOUT;
                let access = self.access(&session)?;
                if let Some(route) = self.service_route(&session)? {
                    if requested.is_some() {
                        return Err("SESSION_AI_SERVICE_MODEL_UNAVAILABLE".into());
                    }
                    return Ok(json!({
                        "state":"ready","current_model":{"model":route.model_id},
                        "current_model_id":route.model_id,"available_models":[],
                        "current_source":"native_configuration","can_change_model":false,
                        "execution_access":access.as_str()
                    }));
                }
                let workspace = Path::new(&self.workspace);
                let (mut process, launch) = Process::connect_with_launch(
                    &self.installation,
                    workspace,
                    Some(deadline),
                    access,
                    None,
                    Some(&self.expected_executor(&session)?),
                )?;
                let session_policy_verified = process.uses_opencode_session_policy()
                    && launch
                        .bind_opencode_session(
                            workspace,
                            access,
                            Some(&session.provider_session_id),
                            deadline.min(Instant::now() + OPENCODE_ADMISSION_TIMEOUT),
                        )
                        .is_ok();
                let mut settings = inspect_model_settings(
                    &mut process,
                    &session.provider_session_id,
                    &self.workspace,
                    requested,
                )?;
                settings["execution_access"] = json!(access.as_str());
                if process.backend == Backend::OpenCode {
                    settings["session_policy_verified"] = json!(session_policy_verified);
                }
                Ok(settings)
            }
            "reconcile" => {
                let active = self.active_now()?;
                let live = match active.get(id) {
                    Some(ActiveSession::Turn { .. }) => true,
                    Some(ActiveSession::ReadingCommands | ActiveSession::Reconnecting) => {
                        return Err("SESSION_BUSY".into());
                    }
                    None => false,
                };
                let recovered = if live {
                    false
                } else {
                    let state = self.turn_state(id)?;
                    self.close_unknown(&session, state["active_turn"].as_str().unwrap_or_default())?
                };
                Ok(
                    json!({"live":live,"complete_at_snapshot":false,"recovered_unknown_turn":recovered}),
                )
            }
            "repair_executor" | "change_access"
                if self.installation.backend() == Backend::OpenCode =>
            {
                {
                    let mut active = self.active_now()?;
                    if active.contains_key(id) || active.len() >= 8 {
                        return Err("SESSION_BUSY".into());
                    }
                    active.insert(id.clone(), ActiveSession::Reconnecting);
                }
                let result = if let Some(access) = request.execution_access.as_deref() {
                    self.change_opencode_access(&session, access)
                } else {
                    self.repair_executor(&session)
                };
                if let Ok(mut active) = self.active.lock() {
                    active.remove(id);
                }
                result
            }
            "reconnect" if self.installation.backend() == Backend::Harness => {
                {
                    let mut active = self.active_now()?;
                    if active.contains_key(id) || active.len() >= 8 {
                        return Err("SESSION_BUSY".into());
                    }
                    active.insert(id.clone(), ActiveSession::Reconnecting);
                }
                let result = (|| {
                    let state = self.turn_state(id)?;
                    self.close_unknown(
                        &session,
                        state["active_turn"].as_str().unwrap_or_default(),
                    )?;
                    let expected = self.expected_executor(&session)?;
                    let (mut process, _) = Process::connect_with_launch(
                        &self.installation,
                        Path::new(&self.workspace),
                        Some(Instant::now() + Duration::from_secs(28)),
                        ExecutionAccess::ReadOnly,
                        None,
                        Some(&expected),
                    )?;
                    let native = &session.provider_session_id;
                    let resumed = process.resume(&self.workspace, native)?;
                    if resumed
                        .get("sessionId")
                        .is_some_and(|id| id.as_str() != Some(native))
                    {
                        return Err("DEEPSEEK_HARNESS_SESSION_INVALID".into());
                    }
                    process.close_session(native)?;
                    drop(process);
                    self.ledger
                        .set_session_stream_state(id, "ready")
                        .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?;
                    Ok(json!({"native_session_verified":true}))
                })();
                if let Ok(mut active) = self.active.lock() {
                    active.remove(id);
                }
                result
            }
            "interrupt" => {
                let expected = request
                    .expected_turn_id
                    .as_deref()
                    .ok_or("SESSION_TURN_REQUIRED")?;
                let (send, receive) = mpsc::channel();
                {
                    let active = self.active_now()?;
                    match active.get(id) {
                        Some(ActiveSession::Turn { turn, cancel, .. }) if turn == expected => {
                            cancel
                                .try_send(send)
                                .map_err(|_| "DEEPSEEK_HARNESS_STOP_UNAVAILABLE")?
                        }
                        _ => return Err("DEEPSEEK_HARNESS_TURN_NOT_OWNED".into()),
                    }
                }
                receive
                    .recv_timeout(CANCEL_TIMEOUT + CONNECT_TIMEOUT + Duration::from_secs(1))
                    .map_err(|_| "DEEPSEEK_HARNESS_STOP_UNCONFIRMED")??;
                Ok(accepted(expected))
            }
            "send" | "command" => self.start(session, request),
            _ => Err("DEEPSEEK_HARNESS_REQUEST_INVALID".into()),
        }
    }

    fn connect(
        &self,
        access: ExecutionAccess,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
    ) -> Result<Process, String> {
        Process::connect(
            &self.installation,
            Path::new(&self.workspace),
            access,
            native_lease,
        )
    }

    fn change_opencode_access(
        &self,
        session: &SessionRuntimeReference,
        requested: &str,
    ) -> Result<Value, String> {
        let id = &session.session_id;
        self.ledger
            .require_idle_executor_migration(id)
            .map_err(|error| error.to_string())?;
        let expected = self.expected_executor(session)?;
        let previous = self.access(session)?;
        let access = Backend::OpenCode.access(Some(requested))?;
        let supports_update = expected
            .version
            .reported_version
            .as_deref()
            .is_some_and(crate::runtime::acp::managed::supports_opencode_access_change);
        if !supports_update {
            return Err("OPENCODE_SESSION_ACCESS_UPDATE_UNSUPPORTED".into());
        }
        if previous == access {
            return Ok(json!({"execution_access":access.as_str()}));
        }

        let workspace = Path::new(&self.workspace);
        let installation = self.installation.current()?;
        let deadline = Instant::now() + OPENCODE_ADMISSION_TIMEOUT;
        let candidate = installation
            .launch_candidates(Some(&expected.instance.executable))
            .into_iter()
            .next()
            .ok_or("SESSION_EXECUTOR_BINDING_CONFLICT")?;
        let (_process, current) = Process::connect_candidate(
            &candidate,
            workspace,
            Some(deadline),
            previous,
            None,
            Some(&expected),
        )?;
        let mut next = Launch::prepare(&candidate, workspace, access)?;
        next.binding.version = current.binding.version.clone();
        if next.binding.instance.executable != expected.instance.executable
            || next.binding.instance.executable_sha256 != expected.instance.executable_sha256
        {
            return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
        }
        current.change_opencode_session_access(
            workspace,
            &session.provider_session_id,
            previous,
            access,
            deadline,
        )?;
        self.ledger
            .update_opencode_native_access(
                id,
                previous.as_str(),
                access.as_str(),
                &expected,
                &next.binding,
            )
            .map_err(|error| {
                eprintln!("OpenCode access changed before the ledger update completed: {error}");
                "OPENCODE_SESSION_ACCESS_UPDATE_UNCONFIRMED".to_owned()
            })?;
        Ok(json!({"execution_access":access.as_str()}))
    }

    fn repair_executor(&self, session: &SessionRuntimeReference) -> Result<Value, String> {
        let id = &session.session_id;
        self.ledger
            .require_idle_executor_migration(id)
            .map_err(|error| error.to_string())?;
        let previous = self.expected_executor(session)?;
        let persisted_access = self
            .ledger
            .session_execution_access(id)
            .map_err(|error| error.to_string())?;
        let access = self
            .installation
            .backend()
            .access(persisted_access.as_deref())?;
        let installation = self.installation.current()?;
        let workspace = Path::new(&self.workspace);
        let native = &session.provider_session_id;
        let deadline = Instant::now() + OPENCODE_ADMISSION_TIMEOUT;
        let mut failure = None;
        for candidate in installation.launch_candidates(None) {
            let launch = Launch::prepare(&candidate, workspace, access)?;
            let next = &launch.binding.instance.executable;
            if next != &previous.instance.executable
                && (!installation.allows_desktop_migration(&previous.instance.executable, next)
                    || launch.binding.instance.configuration_sha256
                        != previous.instance.configuration_sha256
                    || launch.binding.version.configured != previous.version.configured)
            {
                continue;
            }
            let expected = (next == &previous.instance.executable).then_some(&previous);
            let attempt = (|| {
                let (mut process, launch) = Process::connect_candidate(
                    &candidate,
                    workspace,
                    Some(deadline),
                    access,
                    None,
                    expected,
                )?;
                if !process.uses_opencode_session_policy() {
                    return Err("OPENCODE_SESSION_POLICY_UNAVAILABLE".into());
                }
                let migrate_legacy_read_only = expected.is_none()
                    && persisted_access.as_deref() == Some("read_only")
                    && previous.version.reported_name.as_deref() == Some("OpenCode")
                    && previous.version.reported_version.as_deref() == Some("2.2.7")
                    && launch.binding.version.reported_version.as_deref() == Some("2.4.4");
                let actual = if migrate_legacy_read_only {
                    self.ledger
                        .require_idle_executor_migration(id)
                        .map_err(|error| error.to_string())?;
                    launch.restore_legacy_opencode_read_only(workspace, native, deadline)?
                } else {
                    launch.bind_opencode_session(workspace, access, Some(native), deadline)?
                };
                let config = process.resume(&self.workspace, native)?;
                if actual != *native
                    || config
                        .get("sessionId")
                        .is_some_and(|value| value.as_str() != Some(native))
                {
                    return Err("OPENCODE_SESSION_BINDING_UNCONFIRMED".into());
                }
                ensure_native_mode(&mut process, native, config)?;
                process.close_session(native)?;
                launch.validate_file()?;
                Ok(launch.binding)
            })();
            match attempt {
                Ok(binding) => {
                    let migrated = expected.is_none();
                    if migrated {
                        self.ledger
                            .migrate_opencode_executor(
                                session,
                                &previous,
                                &binding,
                                persisted_access.as_deref(),
                            )
                            .map_err(|error| error.to_string())?;
                    }
                    return Ok(json!({"migrated":migrated,"native_session_verified":true}));
                }
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Err(failure.unwrap_or_else(|| "SESSION_EXECUTOR_BINDING_CONFLICT".into()))
    }

    fn create(&self, requested: Option<&str>) -> Result<Value, String> {
        self.create_bound(requested, None, None, None)
    }

    fn create_bound(
        &self,
        requested: Option<&str>,
        expected: Option<&SessionExecutorBinding>,
        switch_create_request: Option<&str>,
        route: Option<&super::super::service_routes::ServiceRoute>,
    ) -> Result<Value, String> {
        let backend = self.installation.backend();
        let access = backend.access(requested)?;
        let workspace = Path::new(&self.workspace);
        let deadline =
            (backend == Backend::OpenCode).then(|| Instant::now() + OPENCODE_ADMISSION_TIMEOUT);
        let (mut process, launch) = Process::connect_with_route(
            &self.installation,
            workspace,
            deadline,
            access,
            None,
            expected,
            route,
        )?;
        let session_policy = process.uses_opencode_session_policy();
        let (native_id, config) = if session_policy {
            let id = launch.bind_opencode_session(
                workspace,
                access,
                None,
                deadline.ok_or("OPENCODE_SESSION_PREPARATION_UNCONFIRMED")?,
            )?;
            launch.validate_file()?;
            let resumed = process.resume(&self.workspace, &id)?;
            (id, resumed)
        } else {
            let made = process.rpc(
                "session/new",
                json!({"cwd":self.workspace,"mcpServers":[]}),
                CONNECT_TIMEOUT,
            )?;
            let id = made["sessionId"]
                .as_str()
                .and_then(native_item_id)
                .ok_or("DEEPSEEK_HARNESS_SESSION_INVALID")?;
            (id.to_owned(), made)
        };
        process.verify_service_model(&config)?;
        ensure_native_mode(&mut process, &native_id, config)?;
        if session_policy || backend.close_after_create() {
            process.close_session(&native_id)?;
        }
        if let Some(id) = switch_create_request {
            crate::session_service::requests::record_switch_create(
                &self.ledger,
                id,
                &self.workspace,
                &native_id,
                &launch.binding,
            )?;
        }
        Ok(json!({"provider_session_id":native_id,"executor_binding":launch.binding}))
    }

    fn start(
        self: &Arc<Self>,
        session: SessionRuntimeReference,
        request: Request,
    ) -> Result<Value, String> {
        let content = request
            .content
            .filter(|text| !text.trim().is_empty() && text.chars().count() <= 32_000)
            .ok_or("DEEPSEEK_HARNESS_REQUEST_INVALID")?;
        let request_id = request
            .request_id
            .filter(|id| native_item_id(id).is_some())
            .ok_or("DEEPSEEK_HARNESS_REQUEST_INVALID")?;
        let revision = if request.operation == "command" {
            Some(
                request
                    .catalog_revision
                    .filter(|value| commands::valid_revision(value))
                    .ok_or("SESSION_COMMAND_INVALID")?,
            )
        } else {
            None
        };
        let turn = format!(
            "{}-{:x}",
            self.installation.backend().namespace(),
            Sha256::digest(request_id.as_bytes())
        );
        let (cancel, control) = mpsc::sync_channel(1);
        let (delivered, receipt) = mpsc::channel();
        let approvals = Arc::new(Mutex::new(approvals::Approvals::default()));
        let (access, native_lease) = {
            let mut active = self.active_now()?;
            if let Some(operation) = active.get(&session.session_id) {
                return Err(match operation {
                    ActiveSession::ReadingCommands => "SESSION_COMMAND_CATALOG_READING",
                    ActiveSession::Reconnecting => "SESSION_BUSY",
                    ActiveSession::Turn { .. } => "SESSION_BUSY",
                }
                .into());
            }
            if active.len() >= 8 {
                return Err("DEEPSEEK_HARNESS_OWNER_BUSY".into());
            }
            if self.turn_state(&session.session_id)?["active_turn"]
                .as_str()
                .is_some_and(|active| !active.is_empty())
            {
                return Err("DEEPSEEK_HARNESS_TURN_RECOVERY_REQUIRED".into());
            }
            let access = self.access(&session)?;
            self.expected_executor(&session)?;
            let native_lease = native_write_lease(
                Path::new(&self.workspace),
                &turn,
                access,
                &format!("conversation:{}", session.session_id),
            )?;
            active.insert(
                session.session_id.clone(),
                ActiveSession::Turn {
                    turn: turn.clone(),
                    cancel,
                    approvals: approvals.clone(),
                },
            );
            (access, native_lease)
        };
        let dispatch = Arc::new(PromptDispatch(Mutex::new(PromptPhase::Connect)));
        let worker_dispatch = dispatch.clone();
        let owner = self.clone();
        let queued = turn.clone();
        thread::spawn(move || {
            let outcome = owner.run(
                &session,
                &queued,
                &request_id,
                &content,
                revision.as_deref(),
                request.model_id.as_deref(),
                &approvals,
                control,
                &delivered,
                access,
                native_lease.as_ref(),
                &worker_dispatch,
            );
            // run's owned native tree drains before its workspace fence.
            drop(native_lease);
            let failure = outcome.err().map(|error| {
                let phase = worker_dispatch.phase();
                let diagnostic = prompt_dispatch_error(phase, &error);
                if !phase.preparing() && phase != PromptPhase::Canceled {
                    let _ =
                        owner.close_unknown_with_diagnostic(&session, &queued, Some(&diagnostic));
                }
                if phase.preparing()
                    && matches!(
                        error.as_str(),
                        "SESSION_COMMAND_CATALOG_UNAVAILABLE"
                            | "SESSION_COMMAND_STALE"
                            | "SESSION_COMMAND_INVALID"
                            | "SESSION_MODEL_INVALID"
                            | "SESSION_MODEL_UNAVAILABLE"
                            | "SESSION_TURN_MODEL_UNCONFIRMED"
                            | "OPENCODE_RUNTIME_UNAVAILABLE"
                            | "OPENCODE_PROFILE_UNAVAILABLE"
                    )
                {
                    error
                } else {
                    diagnostic
                }
            });
            preview::clear(&session.session_id, Some(&queued), None);
            if let Ok(mut active) = owner.active.lock() {
                active.remove(&session.session_id);
            }
            if let Some(diagnostic) = failure {
                let _ = delivered.send(Err(diagnostic));
            }
        });
        receipt
            .recv_timeout(2 * CONNECT_TIMEOUT + Duration::from_secs(1))
            .map_err(|_| dispatch.receipt_timeout())??;
        Ok(accepted(&turn))
    }

    fn turn_state(&self, id: &str) -> Result<Value, String> {
        self.ledger
            .session_turn_state(id)
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE".into())
    }

    fn record(
        &self,
        session: &SessionRuntimeReference,
        turn: &str,
        kind: &str,
        identity: &str,
        payload: Value,
    ) -> Result<(), String> {
        let bytes =
            serde_json::to_vec(&(session.provider_session_id.as_str(), turn, kind, identity))
                .map_err(|_| "DEEPSEEK_HARNESS_FRAME_INVALID")?;
        let event = SessionRuntimeEvent {
            runtime_provider: self.installation.backend().provider().into(),
            provider_session_id: session.provider_session_id.clone(),
            provider_event_id: format!(
                "{}-{:x}",
                self.installation.backend().namespace(),
                Sha256::digest(bytes)
            ),
            provider_sequence: None,
            turn_id: Some(turn.into()),
            event_type: kind.into(),
            occurred_at_ms: None,
            payload,
        };
        self.ledger
            .append_session_event(&event)
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?
            .ok_or("DEEPSEEK_HARNESS_BINDING_UNAVAILABLE")?;
        Ok(())
    }

    fn close_unknown(&self, session: &SessionRuntimeReference, turn: &str) -> Result<bool, String> {
        self.close_unknown_with_diagnostic(session, turn, None)
    }

    fn close_unknown_with_diagnostic(
        &self,
        session: &SessionRuntimeReference,
        turn: &str,
        diagnostic: Option<&str>,
    ) -> Result<bool, String> {
        if turn.is_empty()
            || self.turn_state(&session.session_id)?["active_turn"].as_str() != Some(turn)
        {
            return Ok(false);
        }
        let mut outcome = json!({
            "outcome":"unknown","origin":"host_observation","reason":"native_connection_lost","native_outcome":"unknown"
        });
        if let Some(diagnostic) = diagnostic {
            outcome["delivery_error"] = json!(diagnostic);
        }
        self.record(session, turn, "turn.failed", turn, outcome)?;
        self.ledger
            .set_session_stream_state(&session.session_id, "stopped")
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?;
        Ok(true)
    }

    fn service_route(
        &self,
        session: &SessionRuntimeReference,
    ) -> Result<Option<super::super::service_routes::ServiceRoute>, String> {
        if self.installation.backend() != Backend::WorkBuddy {
            return Ok(None);
        }
        self.ledger
            .native_session_service_route(&session.session_id)
            .map_err(|_| "SESSION_AI_SERVICE_BINDING_CHANGED".into())
    }

    fn open_session(
        &self,
        session: &SessionRuntimeReference,
        access: ExecutionAccess,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
        track_commands: bool,
        dispatch: Option<&PromptDispatch>,
    ) -> Result<(Process, Value), String> {
        let native = &session.provider_session_id;
        let expected = self.expected_executor(session)?;
        let workspace = Path::new(&self.workspace);
        let deadline = (self.installation.backend() == Backend::OpenCode)
            .then(|| Instant::now() + OPENCODE_ADMISSION_TIMEOUT);
        if let Some(dispatch) = dispatch {
            dispatch.enter(PromptPhase::Service)?;
        }
        let route = self.service_route(session)?;
        if let Some(dispatch) = dispatch {
            dispatch.enter(PromptPhase::Connect)?;
        }
        let (mut process, launch) = Process::connect_with_route(
            &self.installation,
            workspace,
            deadline,
            access,
            native_lease,
            Some(&expected),
            route.as_ref(),
        )?;
        if let Some(dispatch) = dispatch {
            dispatch.enter(PromptPhase::Resume)?;
        }
        if process.uses_opencode_session_policy() {
            launch.bind_opencode_session(
                workspace,
                access,
                Some(native),
                deadline.ok_or("OPENCODE_SESSION_BINDING_UNCONFIRMED")?,
            )?;
            launch.validate_file()?;
        }
        if track_commands {
            process.commands_session = Some((session.session_id.clone(), native.clone()));
        }
        let resumed = process.resume(&self.workspace, native)?;
        if let Some(dispatch) = dispatch {
            dispatch.enter(PromptPhase::Service)?;
        }
        process.verify_service_model(&resumed)?;
        if let Some(dispatch) = dispatch {
            dispatch.enter(PromptPhase::Permissions)?;
        }
        let config = ensure_native_mode(&mut process, native, resumed)?;
        Ok((process, config))
    }

    fn run(
        &self,
        session: &SessionRuntimeReference,
        turn: &str,
        request_id: &str,
        content: &str,
        catalog_revision: Option<&str>,
        model_id: Option<&str>,
        approvals: &Mutex<approvals::Approvals>,
        controls: mpsc::Receiver<Reply>,
        delivered: &Reply,
        access: ExecutionAccess,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
        dispatch: &PromptDispatch,
    ) -> Result<(), String> {
        let native = &session.provider_session_id;
        let (mut process, config) = self
            .open_session(
                session,
                access,
                native_lease,
                catalog_revision.is_some(),
                Some(dispatch),
            )
            .map_err(|error| {
                if catalog_revision.is_some() {
                    "SESSION_COMMAND_CATALOG_UNAVAILABLE".into()
                } else {
                    error
                }
            })?;
        dispatch.enter(PromptPhase::Model)?;
        if let Some(model_id) = model_id.filter(|_| process.service_route.is_none()) {
            select_turn_model(&mut process, native, &config, model_id)?;
        }
        let prompt_text = if let Some(revision) = catalog_revision {
            let catalog = process
                .collect_commands()
                .map_err(|_| "SESSION_COMMAND_CATALOG_UNAVAILABLE")?;
            commands::authorize(&catalog, content, revision)?;
            content.into()
        } else {
            commands::message_prompt(content)
        };
        if process
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            if catalog_revision.is_some() {
                return Err("SESSION_COMMAND_CATALOG_UNAVAILABLE".into());
            }
            return Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into());
        }
        process.deadline = None;
        dispatch.enter(PromptPhase::Ledger)?;
        self.ledger
            .record_managed_turn_access(&session.session_id, request_id, access.as_str())
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?;
        let workbuddy_request = if process.backend == Backend::WorkBuddy {
            Some(workbuddy_request_id(request_id, native))
        } else {
            None
        };
        // Record the locally admitted request before offering it to the child.
        // Wire failure leaves an unknown outcome, never a retry of the prompt.
        self.record(
            session,
            turn,
            "turn.started",
            turn,
            json!({"execution_access":access.as_str(),"executor_binding":process.executor,
                "executor_launch":{"pid":process.child.id(),"observed_at":process.executor.as_ref().map(|binding| &binding.observed_at)}}),
        )?;
        self.record(
            session,
            turn,
            "message.user",
            turn,
            if let Some(native_request) = &workbuddy_request {
                json!({"content":content,"request_id":request_id,"delivery_evidence":"local_dispatch",
                    "native_request_id":native_request})
            } else {
                json!({"content":content,"request_id":request_id,"delivery_evidence":"local_dispatch"})
            },
        )?;
        self.ledger
            .set_session_stream_state(&session.session_id, "live")
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?;
        process.permission_session = Some(native.clone());
        let mut params = json!({"sessionId":native,"prompt":[{"type":"text","text":prompt_text}]});
        if let Some(native_request) = &workbuddy_request {
            params["_meta"] = json!({"codebuddy.ai/conversationRequestId":native_request});
        }
        dispatch.enter(PromptPhase::Write)?;
        let prompt = process.request("session/prompt", params)?;
        dispatch.enter(PromptPhase::Reply)?;
        let _ = delivered.send(Ok(()));
        let deadline = Instant::now() + PROMPT_TIMEOUT;
        let mut cancel = None;
        let mut message = AssistantMessage::default();
        let outcome: Result<_, String> = (|| loop {
            if Instant::now() >= deadline {
                return Err("DEEPSEEK_HARNESS_TURN_TIMEOUT".into());
            }
            if let Some((_, expires)) = &cancel {
                if Instant::now() >= *expires {
                    return Err("DEEPSEEK_HARNESS_STOP_UNCONFIRMED".into());
                }
            }
            if let Ok(reply) = controls.try_recv() {
                if cancel.is_some() {
                    let _ = reply.send(Err("DEEPSEEK_HARNESS_STOP_UNAVAILABLE".into()));
                } else {
                    process.permission_session = None;
                    process.write(json!({
                        "jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":native}
                    }))?;
                    cancel = Some((reply, Instant::now() + CANCEL_TIMEOUT));
                }
            }
            let decisions = approvals
                .lock()
                .map_err(|_| "SESSION_INTERACTION_UNAVAILABLE")?
                .drain(cancel.is_some());
            for decision in decisions {
                process.write(decision)?;
            }
            let Some(row) = process.next(Duration::from_millis(75))? else {
                continue;
            };
            if row["id"].as_u64() == Some(prompt) && row.get("method").is_none() {
                if let Some(request) = &workbuddy_request {
                    if row.get("result").is_some()
                        && row["result"]["_meta"]["codebuddy.ai/conversationRequestId"] != *request
                    {
                        return Err("WORKBUDDY_REQUEST_RECEIPT_UNCONFIRMED".into());
                    }
                }
                break Ok((turn_result(&row), row["error"]["code"].as_i64()));
            }
            if row["method"] == "session/update" && row["params"]["sessionId"] == *native {
                let update = &row["params"]["update"];
                if workbuddy_request.as_deref().is_some_and(|request| {
                    update["_meta"]["codebuddy.ai/conversationRequestId"]
                        .as_str()
                        .is_some_and(|observed| observed != request)
                }) {
                    continue;
                }
                if update["sessionUpdate"] == "agent_message_chunk" {
                    if let Some((id, text)) = assistant_chunk(update) {
                        if message.id.as_deref() != Some(id) {
                            self.settle_message(session, turn, &mut message)?;
                            message.id = Some(id.to_owned());
                            preview::begin(&session.session_id, turn, id, None, None);
                        }
                        if message.extend(text) {
                            preview::append(&session.session_id, turn, id, text);
                        }
                    }
                } else if let Some((kind, id, payload)) = tool_activity(update) {
                    self.settle_message(session, turn, &mut message)?;
                    self.record(session, turn, kind, id, payload)?;
                }
            } else if process.backend == Backend::OpenCode
                && row["method"] == "session/request_permission"
            {
                let waiting = access == ExecutionAccess::FullAccess
                    && cancel.is_none()
                    && approvals
                        .lock()
                        .map_err(|_| "SESSION_INTERACTION_UNAVAILABLE")?
                        .receive(&row, native);
                if waiting {
                    crate::session_service::changes::notify(&session.session_id);
                } else if let Some(id) = row.get("id") {
                    process.write(json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}}))?;
                }
            } else {
                process.reject_request(&row)?;
            }
        })();
        process.permission_session = None;
        self.settle_message(session, turn, &mut message)?;
        let (status, native_error_code) = outcome?;
        // The prompt reply is already authoritative if the close exchange fails.
        let _ = process.close_session(native);
        // A native terminal/cancel response is not process-tree exit evidence.
        // Drain before publishing the terminal event or confirming the stop.
        drop(process);
        self.ledger
            .set_session_stream_state(&session.session_id, "stopped")
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?;
        let mut outcome = json!({"outcome":status.1});
        if self.installation.backend() == Backend::Antigravity && status.0 == "turn.completed" {
            outcome["origin"] = json!("native_prompt_response");
            outcome["request_id"] = json!(request_id);
        }
        // A successful WorkBuddy result echoed this request's native ID.
        if let Some(native_request) = workbuddy_request.filter(|_| status.0 == "turn.completed") {
            outcome["origin"] = json!("native_prompt_response");
            outcome["request_id"] = json!(request_id);
            outcome["native_request_id"] = json!(native_request);
        }
        if let Some(code) = native_error_code {
            outcome["native_error_code"] = json!(code);
        }
        self.record(session, turn, status.0, turn, outcome)?;
        if let Some((reply, _)) = cancel {
            let _ = reply.send(if status.0 == "turn.canceled" {
                Ok(())
            } else {
                Err("DEEPSEEK_HARNESS_STOP_UNCONFIRMED".into())
            });
        }
        Ok(())
    }

    fn settle_message(
        &self,
        session: &SessionRuntimeReference,
        turn: &str,
        message: &mut AssistantMessage,
    ) -> Result<(), String> {
        if let Some(id) = message.id.take() {
            if !message.text.is_empty() {
                self.record(
                    session,
                    turn,
                    "message.assistant",
                    &format!("{id}:{}", message.segment),
                    json!({"content":message.text}),
                )?;
                message.segment += 1;
                message.text.clear();
            }
            preview::clear(&session.session_id, Some(turn), Some(&id));
        }
        Ok(())
    }
}

fn workbuddy_request_id(request: &str, session: &str) -> String {
    let timestamp = chrono::Utc::now().timestamp_millis().to_be_bytes();
    let digest = Sha256::digest(format!("{session}:{request}"));
    let mut uuid = [0_u8; 16];
    uuid[..6].copy_from_slice(&timestamp[2..]);
    uuid[6..].copy_from_slice(&digest[..10]);
    uuid[6] = (uuid[6] & 0x0f) | 0x70;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;
    uuid.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Default)]
struct AssistantMessage {
    id: Option<String>,
    text: String,
    segment: u32,
}

impl AssistantMessage {
    fn extend(&mut self, delta: &str) -> bool {
        if self.text.len() + delta.len() > MAX_FRAME_BYTES / 2 {
            return false;
        }
        self.text.push_str(delta);
        true
    }
}

fn assistant_chunk(update: &Value) -> Option<(&str, &str)> {
    if update["content"]["type"] != "text" {
        return None;
    }
    let id = update["messageId"]
        .as_str()
        .and_then(native_item_id)
        .unwrap_or("assistant");
    Some((id, update["content"]["text"].as_str()?))
}

fn tool_activity(update: &Value) -> Option<(&'static str, &str, Value)> {
    let id = update["toolCallId"].as_str().and_then(native_item_id)?;
    match (
        update["sessionUpdate"].as_str()?,
        update["status"].as_str()?,
    ) {
        ("tool_call", "pending" | "in_progress") => {
            let label = update["title"]
                .as_str()
                .and_then(native_item_id)
                .unwrap_or("DeepSeek Harness");
            Some(("tool.started", id, json!({"activity_id":id,"label":label})))
        }
        ("tool_call_update", status @ ("completed" | "failed")) => Some((
            "tool.completed",
            id,
            json!({"activity_id":id,"outcome":if status == "completed" {"succeeded"} else {"failed"}}),
        )),
        _ => None,
    }
}

fn turn_result(row: &Value) -> (&'static str, &'static str) {
    if let Some(error) = row.get("error") {
        let description = error.to_string().to_ascii_lowercase();
        if [
            "missing_credential",
            "invalid_credential",
            "no api key",
            "authentication",
            "unauthorized",
            "user_not_logged_in",
        ]
        .iter()
        .any(|token| description.contains(token))
        {
            return ("turn.failed", "authentication_required");
        }
        return ("turn.failed", "failed");
    }
    match row["result"]["stopReason"].as_str() {
        Some("end_turn") => ("turn.completed", "succeeded"),
        Some("cancelled") => ("turn.canceled", "canceled"),
        Some("max_tokens") => ("turn.failed", "max_tokens"),
        Some("max_turn_requests") => ("turn.failed", "max_turn_requests"),
        Some("refusal") => ("turn.failed", "refusal"),
        _ => ("turn.failed", "unknown"),
    }
}

fn model_option(config: &Value) -> Option<&Value> {
    config["configOptions"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == "model" && row["category"] == "model" && row["type"] == "select")
}

trait ModelConnection {
    fn backend(&self) -> Backend {
        Backend::Harness
    }
    fn model_rpc(&mut self, method: &str, params: Value) -> Result<Value, String>;
    fn execution_access(&self) -> ExecutionAccess {
        ExecutionAccess::ReadOnly
    }
}

fn ensure_native_mode(
    process: &mut impl ModelConnection,
    session_id: &str,
    config: Value,
) -> Result<Value, String> {
    if process.backend() == Backend::WorkBuddy {
        let desired = match process.execution_access() {
            ExecutionAccess::ReadOnly => "plan",
            ExecutionAccess::FullAccess => "fullAccess",
            ExecutionAccess::WorkspaceWrite => {
                return Err("WORKBUDDY_WORKSPACE_SANDBOX_UNAVAILABLE".into())
            }
        };
        if workbuddy_mode_matches(&config, desired) {
            return Ok(config);
        }
        let changed = process.model_rpc(
            "session/set_config_option",
            json!({"sessionId":session_id,"configId":"mode","value":desired}),
        )?;
        if !workbuddy_mode_matches(&changed, desired) {
            return Err("WORKBUDDY_NATIVE_MODE_UNCONFIRMED".into());
        }
        return Ok(changed);
    }
    if process.backend() != Backend::OpenCode {
        return Ok(config);
    }
    if crate::runtime::acp::managed::opencode_build_mode(&config)? {
        return Ok(config);
    }
    let changed = process.model_rpc(
        "session/set_config_option",
        json!({"sessionId":session_id,"configId":"mode","value":"build"}),
    )?;
    if !crate::runtime::acp::managed::opencode_build_mode(&changed).unwrap_or(false) {
        return Err("OPENCODE_NATIVE_MODE_UNCONFIRMED".into());
    }
    Ok(changed)
}

fn workbuddy_mode_matches(config: &Value, desired: &str) -> bool {
    config["configOptions"].as_array().is_some_and(|options| {
        let mut modes = options.iter().filter(|row| row["id"] == "mode");
        modes
            .next()
            .is_some_and(|mode| mode["currentValue"] == desired)
            && modes.next().is_none()
    })
}

fn select_turn_model(
    process: &mut impl ModelConnection,
    session_id: &str,
    config: &Value,
    model: &str,
) -> Result<(), String> {
    if !model_options(config, process.backend())
        .iter()
        .any(|row| row["id"] == model)
    {
        return Err("SESSION_MODEL_UNAVAILABLE".into());
    }
    // Apply the durable choice to the actual prompt dispatch connection.
    // An earlier resume may report the model but still use its default route.
    let changed = process
        .model_rpc(
            "session/set_config_option",
            json!({"sessionId":session_id,"configId":"model","value":model}),
        )
        .map_err(|_| "SESSION_TURN_MODEL_UNCONFIRMED")?;
    if model_option(&changed).and_then(|entry| entry["currentValue"].as_str()) != Some(model) {
        return Err("SESSION_TURN_MODEL_UNCONFIRMED".into());
    }
    Ok(())
}

fn inspect_model_settings(
    process: &mut impl ModelConnection,
    session_id: &str,
    workspace: &str,
    requested: Option<&str>,
) -> Result<Value, String> {
    let backend = process.backend();
    let mut setter_attempted = false;
    let result = (|| {
        let resume = json!({"sessionId":session_id,"cwd":workspace,"mcpServers":[]});
        let mut current = process.model_rpc("session/resume", resume.clone())?;
        if let Some(requested) = requested {
            if !model_options(&current, backend)
                .iter()
                .any(|row| row["id"] == requested)
            {
                return Err("SESSION_MODEL_UNAVAILABLE".into());
            }
            // Delivery errors can occur after the child applies this request.
            // Offer the setter exactly once, and report any subsequent failure
            // as unconfirmed so callers refresh instead of resending it.
            setter_attempted = true;
            process.model_rpc(
                "session/set_config_option",
                json!({"sessionId":session_id,"configId":"model","value":requested}),
            )?;
            process.model_rpc("session/close", json!({"sessionId":session_id}))?;
            current = process.model_rpc("session/resume", resume)?;
            if model_option(&current).and_then(|row| row["currentValue"].as_str())
                != Some(requested)
            {
                return Err("SESSION_MODEL_CHANGE_UNCONFIRMED".into());
            }
        }
        process.model_rpc("session/close", json!({"sessionId":session_id}))?;
        let default = read_default_model_config(process, workspace)?;
        Ok(model_settings_for(&current, &default, backend))
    })();
    if setter_attempted {
        result.map_err(|_: String| "SESSION_MODEL_CHANGE_UNCONFIRMED".into())
    } else {
        result
    }
}

fn read_default_model_config(
    process: &mut impl ModelConnection,
    workspace: &str,
) -> Result<Value, String> {
    let config = process.model_rpc("session/new", json!({"cwd":workspace,"mcpServers":[]}))?;
    let id = config["sessionId"]
        .as_str()
        .and_then(native_item_id)
        .ok_or("DEEPSEEK_HARNESS_SESSION_INVALID")?;
    if process.backend() != Backend::WorkBuddy {
        process.model_rpc("session/close", json!({"sessionId":id}))?;
    }
    Ok(config)
}

fn model_options(config: &Value, backend: Backend) -> Vec<Value> {
    fn append(rows: &[Value], depth: usize, result: &mut Vec<Value>, backend: Backend) {
        if depth > 4 {
            return;
        }
        for row in rows.iter().take(256) {
            if result.len() >= 256 {
                return;
            }
            if let Some(children) = row["options"].as_array() {
                append(children, depth + 1, result, backend);
                continue;
            }
            let Some(id) = row["value"].as_str().filter(|id| {
                !id.is_empty() && id.len() <= 2048 && !id.chars().any(char::is_control)
            }) else {
                continue;
            };
            if result.iter().any(|item| item["id"] == id) {
                continue;
            }
            let label = row["name"]
                .as_str()
                .filter(|text| !text.trim().is_empty() && !text.chars().any(char::is_control))
                .map(|text| text.chars().take(160).collect::<String>())
                .unwrap_or_else(|| "Model".into());
            let mut projected = json!({"id":id,"label":label});
            if let Some(route) = backend.model_parts(id) {
                projected["provider"] = json!(route[0]);
                projected["model"] = json!(route[1]);
            }
            result.push(projected);
        }
    }
    let mut result = Vec::new();
    if let Some(rows) = model_option(config).and_then(|row| row["options"].as_array()) {
        append(rows, 0, &mut result, backend);
    }
    result
}

#[cfg(test)]
fn model_settings(current_config: &Value, default_config: &Value) -> Value {
    model_settings_for(current_config, default_config, Backend::Harness)
}

fn model_settings_for(current_config: &Value, default_config: &Value, backend: Backend) -> Value {
    fn selection(config: &Value, backend: Backend) -> Option<Value> {
        let entries = config["configOptions"].as_array()?;
        let model =
            entries.iter().find(|entry| entry["category"] == "model")?["currentValue"].as_str()?;
        if matches!(backend, Backend::WorkBuddy | Backend::Antigravity) {
            let model = model_options(config, backend)
                .into_iter()
                .find(|row| row["id"] == model)?;
            return Some(json!({"model":model["label"]}));
        }
        let route = backend.model_parts(model)?;
        let identifier = |text: &str| {
            !text.is_empty()
                && text.len() <= 256
                && text
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.:/+".contains(&c))
        };
        if route.len() != 2 || !route.iter().all(|id| identifier(id)) {
            return None;
        }
        let effort = entries
            .iter()
            .find(|entry| entry["category"] == "thought_level")
            .and_then(|entry| entry["currentValue"].as_str())
            .filter(|effort| identifier(effort));
        Some(json!({"provider":route[0],"model":route[1],"reasoning_effort":effort}))
    }
    let available = model_options(current_config, backend);
    let current_id = model_option(current_config)
        .and_then(|row| row["currentValue"].as_str())
        .filter(|id| available.iter().any(|row| row["id"] == *id));
    let (current, default) = (
        selection(current_config, backend),
        selection(default_config, backend),
    );
    let source = if current.is_some() {
        "native_configuration"
    } else {
        "unknown"
    };
    let state = match (current.is_some(), default.is_some()) {
        (true, true) => "ready",
        (false, false) => "unavailable",
        _ => "partial",
    };
    json!({
        "state":state,"current_model":current,"new_conversation_default":default,
        "current_source":source,"last_used_model":null,"can_change_model":!available.is_empty(),
        "current_model_id":current_id,"available_models":available,
        "execution_access":EXECUTION_ACCESS
    })
}

fn accepted(turn: &str) -> Value {
    json!({"result":{"ok":true,"value":{"accepted":true,"turn_id":turn}}})
}

struct Process {
    backend: Backend,
    executor: Option<SessionExecutorBinding>,
    access: ExecutionAccess,
    permission_session: Option<String>,
    commands_session: Option<(String, String)>,
    commands: Vec<commands::Command>,
    child: Child,
    tree: OwnedTree,
    input: Option<ChildStdin>,
    frames: mpsc::Receiver<Result<Value, ()>>,
    next_id: u64,
    deadline: Option<Instant>,
    requires_drain: bool,
    service_route: Option<super::super::service_routes::WorkBuddyRoute>,
}

impl Process {
    fn connect(
        installation: &Installation,
        workspace: &Path,
        access: ExecutionAccess,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
    ) -> Result<Self, String> {
        Self::connect_with_deadline(installation, workspace, None, access, native_lease, None)
    }

    fn connect_with_deadline(
        installation: &Installation,
        workspace: &Path,
        deadline: Option<Instant>,
        access: ExecutionAccess,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
        expected: Option<&SessionExecutorBinding>,
    ) -> Result<Self, String> {
        Self::connect_with_launch(
            installation,
            workspace,
            deadline,
            access,
            native_lease,
            expected,
        )
        .map(|(process, _)| process)
    }

    fn connect_with_launch(
        installation: &Installation,
        workspace: &Path,
        deadline: Option<Instant>,
        access: ExecutionAccess,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
        expected: Option<&SessionExecutorBinding>,
    ) -> Result<(Self, Launch), String> {
        Self::connect_with_route(
            installation,
            workspace,
            deadline,
            access,
            native_lease,
            expected,
            None,
        )
    }

    fn connect_with_route(
        installation: &Installation,
        workspace: &Path,
        deadline: Option<Instant>,
        access: ExecutionAccess,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
        expected: Option<&SessionExecutorBinding>,
        route: Option<&super::super::service_routes::ServiceRoute>,
    ) -> Result<(Self, Launch), String> {
        let current = installation.current()?;
        let candidates = current
            .launch_candidates(expected.map(|binding| binding.instance.executable.as_path()));
        let mut error = None;
        let fallback = candidates.len() > 1;
        for candidate in candidates {
            let attempt_deadline = if fallback && candidate.uses_desktop_fallback() {
                let limit = Instant::now() + Duration::from_secs(6);
                Some(deadline.map_or(limit, |end| end.min(limit)))
            } else {
                deadline
            };
            match Self::connect_candidate_with_route(
                &candidate,
                workspace,
                attempt_deadline,
                access,
                native_lease,
                expected,
                route,
            ) {
                Ok((mut process, launch)) => {
                    process.deadline = deadline;
                    return Ok((process, launch));
                }
                Err(reason) => {
                    error.get_or_insert(reason);
                }
            }
            if deadline.is_some_and(|end| Instant::now() >= end) {
                break;
            }
        }
        Err(error.unwrap_or_else(|| "OPENCODE_RUNTIME_UNAVAILABLE".into()))
    }

    fn connect_candidate(
        installation: &Installation,
        workspace: &Path,
        deadline: Option<Instant>,
        access: ExecutionAccess,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
        expected: Option<&SessionExecutorBinding>,
    ) -> Result<(Self, Launch), String> {
        Self::connect_candidate_with_route(
            installation,
            workspace,
            deadline,
            access,
            native_lease,
            expected,
            None,
        )
    }

    fn connect_candidate_with_route(
        installation: &Installation,
        workspace: &Path,
        deadline: Option<Instant>,
        access: ExecutionAccess,
        native_lease: Option<&crate::workspace_lease::RuntimeLeaseGuard>,
        expected: Option<&SessionExecutorBinding>,
        route: Option<&super::super::service_routes::ServiceRoute>,
    ) -> Result<(Self, Launch), String> {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into());
        }
        let mut launch = Launch::prepare(installation, workspace, access)?;
        let service_route = match route {
            Some(route) => Some(super::super::service_routes::configure_workbuddy(
                &mut launch.command,
                route,
            )?),
            None => {
                installation.require_native_account_config()?;
                None
            }
        };
        let command = &mut launch.command;
        if let Some(lease) = native_lease {
            lease.configure_child(command);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into());
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        launch.verify_before_spawn(expected)?;
        let (mut child, tree) = OwnedTree::spawn(&mut launch.command)
            .map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?;
        if let Err(error) = launch.validate_file() {
            terminate_owned(&mut child, &tree, native_lease.is_some());
            return Err(error);
        }
        let (Some(input), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            terminate_owned(&mut child, &tree, native_lease.is_some());
            return Err("DEEPSEEK_HARNESS_PIPE_UNAVAILABLE".into());
        };
        let (send, frames) = mpsc::sync_channel(32);
        thread::spawn(move || {
            let mut output = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                if !matches!(
                    (&mut output)
                        .take((MAX_FRAME_BYTES + 1) as u64)
                        .read_until(b'\n', &mut line),
                    Ok(1..)
                ) {
                    break;
                }
                let frame = if line.len() <= MAX_FRAME_BYTES && line.last() == Some(&b'\n') {
                    serde_json::from_slice(&line).map_err(|_| ())
                } else {
                    Err(())
                };
                let failed = frame.is_err();
                if send.send(frame).is_err() || failed {
                    break;
                }
            }
        });
        let mut process = Self {
            backend: installation.backend(),
            executor: None,
            access,
            permission_session: None,
            commands_session: None,
            commands: Vec::new(),
            child,
            tree,
            input: Some(input),
            frames,
            next_id: 0,
            deadline,
            requires_drain: native_lease.is_some(),
            service_route,
        };
        let reply = process.rpc(
            "initialize",
            json!({
                "protocolVersion":1,"clientCapabilities":{},
                "clientInfo":{"name":"himind-agent","version":env!("CARGO_PKG_VERSION")}
            }),
            CONNECT_TIMEOUT,
        )?;
        if !process.backend.handshake_matches(&reply) {
            return Err("DEEPSEEK_HARNESS_ACP_UNSUPPORTED".into());
        }
        launch.initialized(&reply, expected)?;
        process.executor = Some(launch.binding.clone());
        process.require_opencode_session_policy(installation)?;
        Ok((process, launch))
    }

    fn verify_service_model(&self, config: &Value) -> Result<(), String> {
        let Some(service) = &self.service_route else {
            return Ok(());
        };
        let model = model_option(config)
            .and_then(|option| option["currentValue"].as_str())
            .or_else(|| config["models"]["currentModelId"].as_str());
        if model != Some(&service.model) {
            return Err("SESSION_AI_SERVICE_MODEL_UNAVAILABLE".into());
        }
        Ok(())
    }

    fn uses_opencode_session_policy(&self) -> bool {
        self.backend == Backend::OpenCode
            && matches!(
                self.executor
                    .as_ref()
                    .and_then(|executor| executor.version.reported_version.as_deref()),
                Some("2.4.2" | "2.4.4")
            )
    }

    fn require_opencode_session_policy(&self, installation: &Installation) -> Result<(), String> {
        if !installation.uses_desktop_fallback() || self.uses_opencode_session_policy() {
            return Ok(());
        }
        Err("OPENCODE_SESSION_POLICY_UNAVAILABLE".into())
    }

    fn resume(&mut self, workspace: &str, session_id: &str) -> Result<Value, String> {
        self.rpc(
            if self.backend == Backend::WorkBuddy {
                "session/load"
            } else {
                "session/resume"
            },
            json!({"cwd":workspace,"sessionId":session_id,"mcpServers":[]}),
            CONNECT_TIMEOUT,
        )
    }

    fn next(&self, timeout: Duration) -> Result<Option<Value>, String> {
        match self.frames.recv_timeout(timeout) {
            Ok(Ok(value)) if value.is_object() && value["jsonrpc"] == "2.0" => Ok(Some(value)),
            Ok(_) => Err("DEEPSEEK_HARNESS_FRAME_INVALID".into()),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("DEEPSEEK_HARNESS_CONNECTION_LOST".into())
            }
        }
    }

    fn write(&mut self, value: Value) -> Result<(), String> {
        let input = self
            .input
            .as_mut()
            .ok_or("DEEPSEEK_HARNESS_PIPE_UNAVAILABLE")?;
        serde_json::to_writer(&mut *input, &value)
            .map_err(|_| "DEEPSEEK_HARNESS_DELIVERY_UNCONFIRMED")?;
        input
            .write_all(b"\n")
            .and_then(|_| input.flush())
            .map_err(|_| "DEEPSEEK_HARNESS_DELIVERY_UNCONFIRMED".into())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into());
        }
        self.next_id += 1;
        let id = self.next_id;
        self.write(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        Ok(id)
    }

    fn rpc(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let until = (Instant::now() + timeout)
            .min(self.deadline.unwrap_or_else(|| Instant::now() + timeout));
        if Instant::now() >= until {
            return Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into());
        }
        let id = self.request(method, params)?;
        while let Some(remaining) = until.checked_duration_since(Instant::now()) {
            let Some(row) = self.next(remaining)? else {
                break;
            };
            if row["id"].as_u64() == Some(id) && row.get("method").is_none() {
                if matches!(self.backend, Backend::WorkBuddy | Backend::Antigravity)
                    && row["error"]["code"] == -32000
                    && row["error"]["message"]
                        .as_str()
                        .is_some_and(|message| message.starts_with("Authentication required"))
                {
                    return Err(if self.backend == Backend::Antigravity {
                        "ANTIGRAVITY_AUTH_REQUIRED".into()
                    } else {
                        "WORKBUDDY_AUTH_REQUIRED".into()
                    });
                }
                return row
                    .get("result")
                    .filter(|value| value.is_object())
                    .cloned()
                    .ok_or_else(|| "DEEPSEEK_HARNESS_ACP_REJECTED".into());
            }
            self.observe_or_reject(&row)?;
        }
        Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into())
    }

    fn collect_commands(&mut self) -> Result<Vec<commands::Command>, String> {
        // ACP sends the catalog as a notification, which can follow the resume reply.
        let until = Instant::now() + Duration::from_millis(400);
        let until = until.min(self.deadline.unwrap_or(until));
        while let Some(remaining) = until.checked_duration_since(Instant::now()) {
            let Some(row) = self.next(remaining)? else {
                break;
            };
            self.observe_or_reject(&row)?;
        }
        Ok(std::mem::take(&mut self.commands))
    }

    fn observe_or_reject(&mut self, row: &Value) -> Result<(), String> {
        if let Some(commands) = self
            .commands_session
            .as_ref()
            .and_then(|(managed, native)| commands::update(row, managed, native))
        {
            self.commands = commands;
            return Ok(());
        }
        self.reject_request(row)
    }

    fn reject_request(&mut self, row: &Value) -> Result<(), String> {
        let (Some(id), Some(method)) = (row.get("id"), row["method"].as_str()) else {
            return Ok(());
        };
        if method == "session/request_permission" {
            let outcome = self.backend.permission_outcome(
                self.access,
                self.permission_session.as_deref(),
                &row["params"],
            );
            return self.write(json!({
                "jsonrpc":"2.0","id":id,"result":{"outcome":outcome}
            }));
        }
        self.write(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not supported"}}))
    }

    fn close_session(&mut self, id: &str) -> Result<(), String> {
        if self.backend == Backend::WorkBuddy {
            return Ok(());
        }
        self.rpc("session/close", json!({"sessionId":id}), CONNECT_TIMEOUT)?;
        Ok(())
    }
}

impl ModelConnection for Process {
    fn backend(&self) -> Backend {
        self.backend
    }
    fn model_rpc(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.rpc(method, params, CONNECT_TIMEOUT)
    }
    fn execution_access(&self) -> ExecutionAccess {
        self.access
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.input.take();
        let deadline = Instant::now() + Duration::from_millis(750);
        while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(25));
        }
        terminate_owned(&mut self.child, &self.tree, self.requires_drain);
    }
}

fn terminate_owned(child: &mut Child, tree: &OwnedTree, requires_drain: bool) {
    if tree.terminate(child).is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if requires_drain {
        // Keep this worker and its borrowed runtime fence until the owned job
        // proves empty. An unavailable query cannot authorize another writer;
        // controller timeouts remain unconfirmed, never a replay or success.
        while !matches!(tree.has_active_processes(), Ok(false)) {
            let _ = tree.terminate(child);
            thread::sleep(Duration::from_millis(25));
        }
    }
}

fn serve(
    backend: Backend,
    instance: String,
    listener: TcpListener,
    token: String,
    workspace: String,
    stop: Arc<AtomicBool>,
    ready: Reply,
) {
    let owner = (|| -> Result<_, String> {
        Ok(Arc::new(Owner {
            installation: Installation::discover_instance(backend, Some(&instance))?,
            workspace: workspace.clone(),
            ledger: LocalRunLedger::open_default_best_effort()
                .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?,
            active: Mutex::default(),
        }))
    })();
    let owner = match owner {
        Ok(owner) => owner,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let handler: controller::Handler = Arc::new(move |request| owner.dispatch(request));
    if ready.send(Ok(())).is_err() {
        return;
    }
    let connections = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                if connections.fetch_add(1, Ordering::AcqRel) >= 32 {
                    connections.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }
                let (handler, token, connections) =
                    (handler.clone(), token.clone(), connections.clone());
                thread::spawn(move || {
                    let _ = controller::serve(stream, &token, &handler);
                    connections.fetch_sub(1, Ordering::AcqRel);
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25))
            }
            Err(_) => break,
        }
    }
    controller::unpublish(&controller_key(backend, &instance), &workspace, &token);
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_dispatch_timeout_fences_late_preparation_but_preserves_uncertain_writes() {
        let dispatch = PromptDispatch(Mutex::new(PromptPhase::Resume));
        let code = dispatch.receipt_timeout();
        assert_eq!(code, "ACP_PROMPT_NOT_SENT_RESUME__TIMEOUT");
        assert_eq!(prompt_dispatch_diagnostic(&code), Some(true));
        assert!(dispatch.enter(PromptPhase::Ledger).is_err());
        assert!(dispatch.enter(PromptPhase::Write).is_err());

        let dispatch = PromptDispatch(Mutex::new(PromptPhase::Ledger));
        let code = dispatch.receipt_timeout();
        assert_eq!(prompt_dispatch_diagnostic(&code), Some(false));
        assert!(dispatch.enter(PromptPhase::Write).is_ok());
        let code = prompt_dispatch_error(dispatch.phase(), "private native diagnostic");
        assert_eq!(code, "ACP_PROMPT_UNCONFIRMED_WRITE__FAILED");
        assert_eq!(
            prompt_dispatch_diagnostic("ACP_PROMPT_NOT_SENT_WRITE__TIMEOUT"),
            None
        );
    }

    #[test]
    fn native_access_is_creation_only_and_per_turn_overrides_fail_before_discovery() {
        assert_eq!(creation_access(None).unwrap(), None);
        for mode in ["read_only", "workspace_write", "full_access"] {
            assert_eq!(creation_access(Some(mode)).unwrap().as_deref(), Some(mode));
            let create: Request =
                serde_json::from_value(json!({"operation":"create","execution_access":mode}))
                    .unwrap();
            assert!(create.validate_access().is_ok());
            let preview: Request =
                serde_json::from_value(json!({"operation":"probe","execution_access":mode}))
                    .unwrap();
            assert_eq!(
                preview.validate_access().unwrap_err(),
                "SESSION_EXECUTION_ACCESS_IMMUTABLE"
            );
            if mode == "workspace_write" {
                assert_eq!(
                    preview.validate_access_for(Backend::OpenCode).unwrap_err(),
                    "OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE"
                );
            } else {
                assert!(preview.validate_access_for(Backend::OpenCode).is_ok());
            }
            for operation in ["send", "interrupt", "settings", "set_model", "reconcile"] {
                let request: Request =
                    serde_json::from_value(json!({"operation":operation,"execution_access":mode}))
                        .unwrap();
                assert_eq!(
                    call("not-an-existing-workspace", request).unwrap_err(),
                    "SESSION_EXECUTION_ACCESS_IMMUTABLE"
                );
            }
        }
        for invalid in [
            "workspace_tools",
            "selected_workspace_files",
            "danger-full-access",
            "",
        ] {
            assert_eq!(
                creation_access(Some(invalid)).unwrap_err(),
                "DEEPSEEK_HARNESS_EXECUTION_ACCESS_UNAVAILABLE"
            );
        }
    }

    #[test]
    fn workbuddy_resumed_session_requires_reapplying_the_granted_mode() {
        struct WorkBuddy {
            selected: bool,
        }
        impl ModelConnection for WorkBuddy {
            fn backend(&self) -> Backend {
                Backend::WorkBuddy
            }
            fn execution_access(&self) -> ExecutionAccess {
                ExecutionAccess::FullAccess
            }
            fn model_rpc(&mut self, method: &str, params: Value) -> Result<Value, String> {
                assert_eq!(method, "session/set_config_option");
                assert_eq!(
                    params,
                    json!({"sessionId":"original","configId":"mode","value":"fullAccess"})
                );
                self.selected = true;
                Ok(json!({"configOptions":[{"id":"mode","currentValue":"fullAccess"}]}))
            }
        }
        let mut native = WorkBuddy { selected: false };
        let loaded = json!({"configOptions":[{"id":"mode","currentValue":"plan"}]});
        assert!(workbuddy_mode_matches(
            &ensure_native_mode(&mut native, "original", loaded).unwrap(),
            "fullAccess"
        ));
        assert!(native.selected);

        let request = workbuddy_request_id("first-host-request", "original");
        assert_eq!(request.len(), 32);
        assert_eq!(request.as_bytes()[12], b'7');
        assert!(matches!(request.as_bytes()[16], b'8' | b'9' | b'a' | b'b'));
    }

    #[test]
    fn writable_turn_lease_conflicts_and_failed_connection_cannot_release_ownership() {
        let _lock = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("himind-dsh-write-fence-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        assert!(
            native_write_lease(&root, "readonly", ExecutionAccess::ReadOnly, "")
                .unwrap()
                .is_none()
        );
        for access in [ExecutionAccess::WorkspaceWrite, ExecutionAccess::FullAccess] {
            let lease =
                native_write_lease(&root, "native-turn", access, "conversation:managed:fixture")
                    .unwrap()
                    .unwrap();
            assert!(native_write_lease(&root, "second-writer", access, "").is_err());
            let mut command = std::process::Command::new("unused-test-command");
            lease.configure_child(&mut command);
            assert!(command
                .get_envs()
                .any(|(key, value)| key == "HIMIND_RUNTIME_WORKSPACE_LEASE"
                    && value == Some(std::ffi::OsStr::new(lease.lease_id()))));
            // Expired connection setup fails before installation/source access.
            // The owner retains the fence until its own scoped guard drops.
            let failed = Process::connect_with_deadline(
                &Installation::fixture(),
                &root,
                Some(Instant::now()),
                access,
                Some(&lease),
                None,
            );
            assert!(matches!(failed, Err(error) if error == "DEEPSEEK_HARNESS_RPC_TIMEOUT"));
            assert!(native_write_lease(&root, "after-failed-connection", access, "").is_err());
            drop(lease);
            let replacement = native_write_lease(&root, "replacement", access, "")
                .unwrap()
                .unwrap();
            drop(replacement);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn native_tree_drains_before_the_runtime_write_fence_can_be_released() {
        use std::{cell::Cell, rc::Rc};
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{OpenProcess, WaitForSingleObject},
        };
        let _lock = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("himind-dsh-owned-fence-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let lease = native_write_lease(&root, "owned-turn", ExecutionAccess::FullAccess, "")
            .unwrap()
            .unwrap();
        let mut command = std::process::Command::new(
            std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()),
        );
        command
            .args(["/d", "/c", "echo R160_READY& ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        lease.configure_child(&mut command);
        let (mut child, tree) = OwnedTree::spawn(&mut command).unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert!(ready.contains("R160_READY"));
        assert!(tree.has_active_processes().unwrap());
        let observer = unsafe { OpenProcess(0x00100000, 0, child.id()) };
        assert!(!observer.is_null());
        let inspected = Rc::new(Cell::new(false));
        let seen = inspected.clone();
        let workspace = root.clone();
        crate::runtime::owned_tree::BEFORE_TERMINATE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                assert!(native_write_lease(
                    &workspace,
                    "during-drain",
                    ExecutionAccess::FullAccess,
                    "",
                )
                .is_err());
                seen.set(true);
            }))
        });
        let input = child.stdin.take();
        let (_send, frames) = mpsc::channel();
        let process = Process {
            backend: Backend::Harness,
            executor: None,
            access: ExecutionAccess::ReadOnly,
            permission_session: None,
            commands_session: None,
            commands: Vec::new(),
            child,
            tree,
            input,
            frames,
            next_id: 0,
            deadline: None,
            requires_drain: true,
            service_route: None,
        };
        drop(process);
        assert!(inspected.get());
        assert_eq!(unsafe { WaitForSingleObject(observer, 0) }, 0);
        unsafe {
            CloseHandle(observer);
        }
        assert!(native_write_lease(
            &root,
            "before-owner-return",
            ExecutionAccess::FullAccess,
            ""
        )
        .is_err());
        drop(lease);
        drop(
            native_write_lease(&root, "after-owner-return", ExecutionAccess::FullAccess, "")
                .unwrap(),
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn model_config(id: &str) -> Value {
        json!({"configOptions":[{"id":"model","category":"model","type":"select",
            "currentValue":id,"options":[{"value":"old","name":"Old"},{"value":"new","name":"New"}]}]})
    }

    struct ModelFixture {
        replies: std::collections::VecDeque<Result<Value, String>>,
        methods: Vec<String>,
    }

    impl ModelConnection for ModelFixture {
        fn model_rpc(&mut self, method: &str, _params: Value) -> Result<Value, String> {
            self.methods.push(method.into());
            self.replies.pop_front().expect("unexpected RPC or retry")
        }
    }

    #[test]
    fn model_change_timeout_or_lost_confirmation_never_retries_or_claims_success() {
        for replies in [
            vec![
                Ok(model_config("old")),
                Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into()),
            ],
            vec![
                Ok(model_config("old")),
                Ok(json!({})),
                Err("DEEPSEEK_HARNESS_CONNECTION_LOST".into()),
            ],
            vec![
                Ok(model_config("old")),
                Ok(json!({})),
                Ok(json!({})),
                Ok(model_config("old")),
            ],
        ] {
            let mut fixture = ModelFixture {
                replies: replies.into(),
                methods: vec![],
            };
            assert_eq!(
                inspect_model_settings(&mut fixture, "native", "workspace", Some("new"))
                    .unwrap_err(),
                "SESSION_MODEL_CHANGE_UNCONFIRMED"
            );
            assert_eq!(
                fixture
                    .methods
                    .iter()
                    .filter(|method| method.as_str() == "session/set_config_option")
                    .count(),
                1
            );
            assert!(fixture.replies.is_empty());
        }
        let mut unavailable = ModelFixture {
            replies: vec![Ok(model_config("old"))].into(),
            methods: vec![],
        };
        assert_eq!(
            inspect_model_settings(&mut unavailable, "native", "workspace", Some("unknown"))
                .unwrap_err(),
            "SESSION_MODEL_UNAVAILABLE"
        );
        assert_eq!(unavailable.methods, vec!["session/resume"]);
        let mut read_error = ModelFixture {
            replies: vec![Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into())].into(),
            methods: vec![],
        };
        assert_eq!(
            inspect_model_settings(&mut read_error, "native", "workspace", None).unwrap_err(),
            "DEEPSEEK_HARNESS_RPC_TIMEOUT"
        );
    }

    #[test]
    fn model_change_returns_only_a_confirmed_native_selection() {
        let mut default = model_config("old");
        default["sessionId"] = json!("default-native");
        let mut fixture = ModelFixture {
            replies: vec![
                Ok(model_config("old")),
                Ok(json!({})),
                Ok(json!({})),
                Ok(model_config("new")),
                Ok(json!({})),
                Ok(default),
                Ok(json!({})),
            ]
            .into(),
            methods: vec![],
        };
        let settings =
            inspect_model_settings(&mut fixture, "native", "workspace", Some("new")).unwrap();
        assert_eq!(settings["current_model_id"], "new");
        assert_eq!(
            fixture
                .methods
                .iter()
                .filter(|method| method.as_str() == "session/set_config_option")
                .count(),
            1
        );
        assert!(fixture.replies.is_empty());
    }

    #[test]
    fn expired_shared_model_deadline_prevents_a_late_setter_from_being_written() {
        // A disposable child enumerates this test harness and cannot mutate a
        // workspace. Its pipe lets us exercise the real request admission path.
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--list")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (mut child, tree) = OwnedTree::spawn(&mut command).unwrap();
        let input = child.stdin.take();
        let (_sender, frames) = mpsc::channel();
        let mut process = Process {
            backend: Backend::Harness,
            executor: None,
            access: ExecutionAccess::ReadOnly,
            permission_session: None,
            commands_session: None,
            commands: Vec::new(),
            child,
            tree,
            input,
            frames,
            next_id: 0,
            deadline: Some(Instant::now()),
            requires_drain: false,
            service_route: None,
        };
        assert_eq!(
            process
                .rpc(
                    "session/set_config_option",
                    json!({"value":"new"}),
                    CONNECT_TIMEOUT
                )
                .unwrap_err(),
            "DEEPSEEK_HARNESS_RPC_TIMEOUT"
        );
        assert_eq!(process.next_id, 0);
        assert_eq!(
            process
                .request("session/set_config_option", json!({"value":"new"}))
                .unwrap_err(),
            "DEEPSEEK_HARNESS_RPC_TIMEOUT"
        );
        assert_eq!(process.next_id, 0);
        assert!(controller_timeout("set_model") > MODEL_OPERATION_TIMEOUT + Duration::from_secs(5));
        assert_eq!(controller_timeout("settings"), MODEL_CONTROLLER_TIMEOUT);
        assert_eq!(controller_timeout("send"), Duration::from_secs(32));
    }

    #[test]
    fn requests_do_not_queue_behind_a_model_operation_or_execute_after_the_client_timeout() {
        let root = std::env::temp_dir().join(format!(
            "himind-harness-model-busy-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = crate::workspace_registry::normalize_path(
            &crate::extension_workspace::display_path(&root),
        )
        .unwrap();
        let owner = Arc::new(Owner {
            installation: Installation::fixture(),
            workspace: workspace.clone(),
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        });
        let binding =
            SessionRuntimeReference::new_managed(PROVIDER, "native-busy", Some(workspace), None)
                .unwrap();
        owner.ledger.register_session_binding(&binding).unwrap();
        let gate = owner.active.lock().unwrap();
        let (send, receive) = mpsc::channel();
        let worker_owner = owner.clone();
        let id = binding.session_id.clone();
        let worker = thread::spawn(move || {
            let results:Vec<_>=["settings","set_model","send","interrupt","reconcile"].into_iter().map(|operation|worker_owner.dispatch(json!({"operation":operation,"session_id":id,"model_id":"new","content":"hello","request_id":"request","expected_turn_id":"turn"}))).collect();
            send.send(results).unwrap();
        });
        let received = receive.recv_timeout(Duration::from_secs(1));
        drop(gate);
        worker.join().unwrap();
        let results = received.expect("request waited behind model operation");
        assert!(results
            .iter()
            .all(|result| result.as_ref().unwrap_err() == "SESSION_BUSY"));
        assert!(owner.active.lock().unwrap().is_empty());
        drop(owner);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_model_settings_keep_current_and_default_separate_and_redact_other_configuration() {
        let current = json!({"configOptions":[
            {"category":"model","currentValue":"[\"deepseek-account\",\"deepseek-flash\"]","secret":"not-to-project"},
            {"category":"thought_level","currentValue":"high"}],"token":"never-project"});
        let default = json!({"configOptions":[{"category":"model","currentValue":"[\"himind-agent\",\"custom-model\"]"}]});
        let settings = model_settings(&current, &default);
        assert_eq!(settings["current_model"]["provider"], "deepseek-account");
        assert_eq!(settings["current_model"]["model"], "deepseek-flash");
        assert_eq!(
            settings["new_conversation_default"]["model"],
            "custom-model"
        );
        assert!(settings["last_used_model"].is_null());
        assert_eq!(settings["can_change_model"], false);
        assert!(!settings.to_string().contains("not-to-project"));
        assert!(!settings.to_string().contains("never-project"));
        let unknown = model_settings(&Value::Null, &default);
        assert!(unknown["current_model"].is_null());
        assert_eq!(unknown["current_source"], "unknown");
    }

    #[test]
    fn model_choices_keep_native_values_and_drop_unrelated_fields_and_invalid_rows() {
        let native_id = r#"["deepseek-account","deepseek-flash"]"#;
        let config = json!({"configOptions":[{
            "id":"model","category":"model","type":"select","currentValue":native_id,
            "options":[{"group":"deepseek-account","options":[
                {"value":native_id,"name":"DeepSeek-V4.1-Flash","credential":"never-project"},
                {"value":native_id,"name":"duplicate"},
                {"value":"","name":"empty"},{"value":"bad\nvalue","name":"control"},
                {"value":"x".repeat(2049),"name":"too long"}
            ]}]
        },{"id":"other","category":"model","type":"select","currentValue":"private"}]});
        let settings = model_settings(&config, &config);
        assert_eq!(settings["current_model_id"], native_id);
        assert_eq!(settings["available_models"].as_array().unwrap().len(), 1);
        assert_eq!(settings["available_models"][0]["id"], native_id);
        assert_eq!(
            settings["available_models"][0]["provider"],
            "deepseek-account"
        );
        assert_eq!(settings["can_change_model"], true);
        assert!(!settings.to_string().contains("never-project"));
        assert!(!settings.to_string().contains("private"));
    }

    #[test]
    fn antigravity_model_settings_preserve_raw_cli_model_ids_without_provider_guessing() {
        let model = json!({
            "id":"model","category":"model","type":"select",
            "currentValue":"gemini-3-pro",
            "options":[
                {"value":"gemini-3-pro","name":"Gemini 3 Pro","apiKey":"never-project"},
                {"value":"gemini-3-flash","name":"Gemini 3 Flash"}
            ]
        });
        let config = json!({"sessionId":"native","configOptions":[model]});
        let settings = model_settings_for(&config, &config, Backend::Antigravity);
        assert_eq!(settings["state"], "ready");
        assert_eq!(settings["current_model_id"], "gemini-3-pro");
        assert_eq!(settings["current_model"]["model"], "Gemini 3 Pro");
        assert_eq!(settings["available_models"][0]["id"], "gemini-3-pro");
        assert_eq!(settings["available_models"][1]["id"], "gemini-3-flash");
        assert_eq!(settings["can_change_model"], true);
        assert!(!settings.to_string().contains("apiKey"));
    }

    #[test]
    fn model_catalog_reads_native_options_and_closes_its_temporary_session() {
        let native_id = r#"["deepseek-account","deepseek-flash"]"#;
        let config = json!({
            "sessionId": "temporary",
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": native_id,
                "options": [{"value": native_id, "name": "DeepSeek Flash", "secret": "never-project"}]
            }]
        });
        let mut fixture = ModelFixture {
            replies: [Ok(config), Ok(json!({}))].into(),
            methods: vec![],
        };
        let read = read_default_model_config(&mut fixture, "workspace").unwrap();
        let options = model_options(&read, Backend::Harness);
        assert_eq!(options[0]["id"], native_id);
        assert_eq!(options[0]["label"], "DeepSeek Flash");
        assert!(!options[0].to_string().contains("never-project"));
        assert_eq!(fixture.methods, vec!["session/new", "session/close"]);
    }

    #[test]
    fn managed_identity_is_scoped_and_unknown_recovery_never_replays_or_closes_another_turn() {
        let root =
            std::env::temp_dir().join(format!("himind-harness-ledger-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let stored_workspace = crate::extension_workspace::display_path(&root);
        let workspace = crate::workspace_registry::normalize_path(&stored_workspace).unwrap();
        let owner = Owner {
            installation: Installation::fixture(),
            workspace: workspace.clone(),
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        };
        let first = SessionRuntimeReference::new_managed(
            PROVIDER,
            "native-harness-a",
            Some(stored_workspace),
            None,
        )
        .unwrap();
        let second = SessionRuntimeReference::new_managed(
            PROVIDER,
            "native-harness-b",
            Some(workspace),
            None,
        )
        .unwrap();
        let foreign = SessionRuntimeReference::new_managed(
            PROVIDER,
            "native-harness-foreign",
            Some(crate::extension_workspace::display_path(
                &root.join("other"),
            )),
            None,
        )
        .unwrap();
        owner.ledger.register_session_binding(&foreign).unwrap();
        assert_eq!(
            owner.binding(Some(&foreign.session_id)),
            Err("SESSION_WORKSPACE_MISMATCH".into())
        );
        assert_ne!(first.session_id, first.provider_session_id);
        for session in [&first, &second] {
            owner.ledger.register_session_binding(session).unwrap();
            owner
                .record(session, "old", "turn.started", "old", json!({}))
                .unwrap();
        }
        assert_eq!(
            owner
                .binding(Some(&first.session_id))
                .unwrap()
                .provider_session_id,
            "native-harness-a"
        );
        assert!(owner.binding(Some(&first.provider_session_id)).is_err());
        assert!(owner.close_unknown(&first, "old").unwrap());
        assert!(!owner.close_unknown(&first, "old").unwrap());
        assert_eq!(
            owner.turn_state(&second.session_id).unwrap()["active_turn"],
            "old"
        );
        owner
            .record(&first, "new", "turn.started", "new", json!({}))
            .unwrap();
        assert!(!owner.close_unknown(&first, "old").unwrap());
        assert_eq!(
            owner.turn_state(&first.session_id).unwrap()["active_turn"],
            "new"
        );
        let events = owner
            .ledger
            .session_event_window(&first.session_id, 0, "after", 20)
            .unwrap();
        assert_eq!(events["events"].as_array().unwrap().len(), 3);
        assert_eq!(
            events["events"][1]["event"]["payload"]["native_outcome"],
            "unknown"
        );
        drop(owner);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn projections_discard_model_arguments_tool_output_and_private_reasoning() {
        let row = json!({"sessionUpdate":"tool_call","toolCallId":"native-tool-1","title":"read",
            "status":"in_progress","rawInput":{"api_key":"never-store-this"}});
        let (kind, id, payload) = tool_activity(&row).unwrap();
        assert_eq!((kind, id), ("tool.started", "native-tool-1"));
        assert!(!payload.to_string().contains("never-store"));
        assert!(tool_activity(
            &json!({"sessionUpdate":"tool_call","toolCallId":"bad\nid","status":"pending"})
        )
        .is_none());
        let (_, _, result) = tool_activity(
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"tool",
            "status":"failed","content":[{"type":"text","text":"private file contents"}]}),
        )
        .unwrap();
        assert_eq!(result["outcome"], "failed");
        assert!(!result.to_string().contains("private file"));
        assert!(assistant_chunk(
            &json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"image"}})
        )
        .is_none());
    }

    #[test]
    fn opencode_native_models_and_build_mode_keep_the_exact_native_ids() {
        struct OpenCodeFixture(ModelFixture);
        impl ModelConnection for OpenCodeFixture {
            fn backend(&self) -> Backend {
                Backend::OpenCode
            }
            fn model_rpc(&mut self, method: &str, params: Value) -> Result<Value, String> {
                self.0.model_rpc(method, params)
            }
        }
        let native = "himind/deepseek-xlcx/deepseek-v4.1-flash-1017";
        let config = json!({"configOptions":[{"id":"model","category":"model","type":"select","currentValue":native,"options":[{"value":native,"name":"Native Model","private":"hidden"}]}]});
        let mut fixture = OpenCodeFixture(ModelFixture {
            replies: [
                Ok(config.clone()),
                Ok(json!({})),
                Ok(json!({"sessionId":"default","configOptions":config["configOptions"]})),
                Ok(json!({})),
            ]
            .into(),
            methods: vec![],
        });
        let result =
            inspect_model_settings(&mut fixture, "native-session", "workspace", None).unwrap();
        assert_eq!(result["current_model_id"], native);
        assert_eq!(result["current_model"]["provider"], "himind");
        assert_eq!(
            result["current_model"]["model"],
            "deepseek-xlcx/deepseek-v4.1-flash-1017"
        );
        assert_eq!(result["available_models"][0]["id"], native);
        assert!(!result.to_string().contains("hidden"));
        assert_eq!(
            fixture.0.methods,
            vec![
                "session/resume",
                "session/close",
                "session/new",
                "session/close"
            ]
        );
        let build = json!({"configOptions":[{"id":"mode","currentValue":"build","options":[{"value":"build"}]}]});
        let plan = json!({"configOptions":[{"id":"mode","currentValue":"plan","options":[{"value":"build"}]}]});
        fixture.0.replies.push_back(Ok(build.clone()));
        ensure_native_mode(&mut fixture, "native-session", plan).unwrap();
        assert_eq!(
            fixture.0.methods.last().unwrap(),
            "session/set_config_option"
        );
        let calls = fixture.0.methods.len();
        ensure_native_mode(&mut fixture, "native-session", build).unwrap();
        assert_eq!(fixture.0.methods.len(), calls);
        assert_eq!(
            ensure_native_mode(&mut fixture, "native-session", Value::Null).unwrap_err(),
            "OPENCODE_NATIVE_MODE_UNAVAILABLE"
        );
        assert_eq!(fixture.0.methods.len(), calls);
    }

    #[test]
    fn opencode_rejects_unenforceable_or_per_turn_access_before_launch() {
        let create: Request = serde_json::from_value(
            json!({"operation":"create","execution_access":"workspace_write"}),
        )
        .unwrap();
        assert_eq!(
            call_for(Backend::OpenCode, "nonexistent-workspace", create).unwrap_err(),
            "OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE"
        );
        for mode in ["read_only", "full_access"] {
            let request: Request =
                serde_json::from_value(json!({"operation":"create","execution_access":mode}))
                    .unwrap();
            assert!(request.validate_access_for(Backend::OpenCode).is_ok());
            let request: Request =
                serde_json::from_value(json!({"operation":"send","execution_access":mode}))
                    .unwrap();
            assert_eq!(
                request.validate_access_for(Backend::OpenCode).unwrap_err(),
                "SESSION_EXECUTION_ACCESS_IMMUTABLE"
            );
        }
    }

    #[test]
    fn shared_owner_keeps_identical_native_ids_in_different_providers_separate() {
        let root = std::env::temp_dir().join(format!(
            "himind-acp-backend-scope-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = crate::workspace_registry::normalize_path(
            &crate::extension_workspace::display_path(&root),
        )
        .unwrap();
        let owner = Owner {
            installation: Installation::opencode_fixture(),
            workspace: workspace.clone(),
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        };
        let own = SessionRuntimeReference::new_managed(
            Backend::OpenCode.provider(),
            "same-native",
            Some(workspace.clone()),
            None,
        )
        .unwrap();
        let foreign =
            SessionRuntimeReference::new_managed(PROVIDER, "same-native", Some(workspace), None)
                .unwrap();
        for reference in [&own, &foreign] {
            owner.ledger.register_session_binding(reference).unwrap();
        }
        assert_eq!(
            owner
                .binding(Some(&own.session_id))
                .unwrap()
                .runtime_provider,
            Backend::OpenCode.provider()
        );
        assert_eq!(
            owner.binding(Some(&foreign.session_id)).unwrap_err(),
            "SESSION_WORKSPACE_MISMATCH"
        );
        owner
            .record(
                &own,
                "opencode-turn",
                "turn.started",
                "opencode-turn",
                json!({}),
            )
            .unwrap();
        assert_eq!(
            owner.turn_state(&own.session_id).unwrap()["active_turn"],
            "opencode-turn"
        );
        assert_eq!(
            owner.turn_state(&foreign.session_id).unwrap()["active_turn"],
            ""
        );
        assert!(owner.close_unknown(&own, "opencode-turn").unwrap());
        assert!(!owner.close_unknown(&own, "opencode-turn").unwrap());
        assert_eq!(
            owner.turn_state(&foreign.session_id).unwrap()["active_turn"],
            ""
        );
        assert!(owner
            .ledger
            .session_event_window(&foreign.session_id, 0, "after", 20)
            .unwrap()["events"]
            .as_array()
            .unwrap()
            .is_empty());
        drop(owner);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_result_never_promotes_limit_or_authentication_failure_to_success() {
        assert_eq!(
            turn_result(&json!({"result":{"stopReason":"end_turn"}})),
            ("turn.completed", "succeeded")
        );
        assert_eq!(
            turn_result(&json!({"result":{"stopReason":"cancelled"}})),
            ("turn.canceled", "canceled")
        );
        assert_eq!(
            turn_result(&json!({"result":{"stopReason":"max_tokens"}})),
            ("turn.failed", "max_tokens")
        );
        assert_eq!(
            turn_result(&json!({"error":{"code":-32603,"message":"MISSING_CREDENTIAL"}})),
            ("turn.failed", "authentication_required")
        );
        assert_eq!(
            turn_result(&json!({"result":{}})),
            ("turn.failed", "unknown")
        );
    }
}
