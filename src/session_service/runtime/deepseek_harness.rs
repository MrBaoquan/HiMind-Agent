//! Managed conversations backed by the separately installed DeepSeek Harness ACP profile.
use super::{
    control::SessionRuntimeReference,
    controller,
    events::{native_item_id, SessionRuntimeEvent},
    preview,
};
use crate::{
    channels::contracts::require_identifier,
    runtime::{
        acp::{deepseek_chat_only, deepseek_harness::Installation},
        owned_tree::OwnedTree,
    },
    store::local_runs::{channel_session_profiles::PersonalChatExecutionProfile, LocalRunLedger},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, MutexGuard, OnceLock, TryLockError, Weak,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) use crate::runtime::acp::deepseek_harness::PROVIDER;
pub(crate) const EXECUTION_ACCESS: &str = "read_only";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(900);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(7);
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MODEL_OPERATION_TIMEOUT: Duration = Duration::from_secs(90);
const MODEL_CONTROLLER_TIMEOUT: Duration = Duration::from_secs(100);

fn controller_timeout(operation: &str) -> Duration {
    match operation {
        "settings" | "set_model" => MODEL_CONTROLLER_TIMEOUT,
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
}

pub(crate) fn call(workspace: &str, request: Request) -> Result<Value, String> {
    let workspace = crate::workspace_registry::normalize_path(workspace)?;
    if !Path::new(&workspace).is_dir() {
        return Err("SESSION_WORKSPACE_INVALID".into());
    }
    let owner = if request.operation == "interrupt" {
        controller::existing(PROVIDER, &workspace).ok_or("DEEPSEEK_HARNESS_TURN_NOT_OWNED")?
    } else {
        let scope = workspace.clone();
        controller::resolve(PROVIDER, &workspace, move |listener, token, stop, ready| {
            thread::spawn(move || serve(listener, token, scope, stop, ready));
        })?
    };
    let timeout = controller_timeout(&request.operation);
    owner.call_with_timeout(
        serde_json::to_value(request).map_err(|_| "DEEPSEEK_HARNESS_REQUEST_INVALID")?,
        timeout,
    )
}

pub(crate) fn read_preview(workspace: &str, managed_id: &str) -> Option<preview::Preview> {
    if let Some(snapshot) = preview::snapshot(managed_id) {
        return Some(snapshot);
    }
    let value = controller::existing(PROVIDER, workspace)?
        .call_with_timeout(
            json!({"operation":"preview","session_id":managed_id}),
            Duration::from_millis(350),
        )
        .ok()?;
    serde_json::from_value(value).ok()?
}

pub(crate) fn read_settings(workspace: &str, managed_id: &str) -> Result<Value, String> {
    call(
        workspace,
        Request {
            operation: "settings".into(),
            session_id: Some(managed_id.into()),
            content: None,
            request_id: None,
            expected_turn_id: None,
            model_id: None,
        },
    )
}

pub(in crate::session_service) fn create_personal_chat_native(
    workspace: &Path,
    policy_version: u16,
    policy_sha256: &str,
    expected_provider: &crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin,
) -> Result<String, String> {
    let installation = Installation::discover()?;
    if installation.personal_chat_provider_pin()? != *expected_provider {
        return Err("PERSONAL_CHAT_EXECUTION_PROVIDER_VERSION_DRIFT".into());
    }
    let mut process =
        Process::connect_chat_only(&installation, workspace, policy_version, policy_sha256)?;
    create_native(
        &mut process,
        &crate::extension_workspace::display_path(workspace),
    )
}

fn create_native(process: &mut Process, cwd: &str) -> Result<String, String> {
    let made = process.rpc(
        "session/new",
        json!({"cwd":cwd,"mcpServers":[]}),
        CONNECT_TIMEOUT,
    )?;
    let native_id = made["sessionId"]
        .as_str()
        .and_then(native_item_id)
        .ok_or("DEEPSEEK_HARNESS_SESSION_INVALID")?;
    process.close_session(native_id)?;
    Ok(native_id.to_owned())
}

type Reply = mpsc::Sender<Result<(), String>>;
type Control = mpsc::SyncSender<Reply>;

struct ActiveTurn {
    turn: String,
    cancel: Control,
}

enum OwnerScope {
    Workspace {
        installation: Installation,
        workspace: String,
    },
    Personal {
        installation_id: String,
        local_principal_id: String,
    },
}

struct Owner {
    scope: OwnerScope,
    ledger: LocalRunLedger,
    active: Mutex<HashMap<String, ActiveTurn>>,
}

#[derive(Clone, Hash, Eq, PartialEq)]
struct PersonalOwnerKey {
    ledger: PathBuf,
    installation_id: String,
    local_principal_id: String,
}

/// Native control for trusted local host code. The caller verifies channel
/// admission or the desktop identity before resolving this owner.
#[derive(Clone)]
pub(in crate::session_service) struct PersonalChatRuntime(Arc<Owner>);

impl PersonalChatRuntime {
    pub(in crate::session_service) fn new(
        ledger: LocalRunLedger,
        installation_id: &str,
        local_principal_id: &str,
    ) -> Result<Self, String> {
        require_identifier("INSTALLATION_ID", installation_id)?;
        require_identifier("LOCAL_PRINCIPAL_ID", local_principal_id)?;
        if !ledger.path().is_absolute() {
            return Err("PERSONAL_CHAT_SCRATCH_ROOT_INVALID".into());
        }
        let ledger_root = ledger
            .path()
            .parent()
            .and_then(|path| std::fs::canonicalize(path).ok())
            .ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        let ledger_file = ledger
            .path()
            .file_name()
            .ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        static OWNERS: OnceLock<Mutex<HashMap<PersonalOwnerKey, Weak<Owner>>>> = OnceLock::new();
        let key = PersonalOwnerKey {
            ledger: ledger_root.join(ledger_file),
            installation_id: installation_id.into(),
            local_principal_id: local_principal_id.into(),
        };
        let mut owners = OWNERS
            .get_or_init(Mutex::default)
            .lock()
            .map_err(|_| "DEEPSEEK_HARNESS_OWNER_UNAVAILABLE")?;
        owners.retain(|_, owner| owner.strong_count() > 0);
        if let Some(owner) = owners.get(&key).and_then(Weak::upgrade) {
            return Ok(Self(owner));
        }
        let owner = Arc::new(Owner {
            scope: OwnerScope::Personal {
                installation_id: installation_id.into(),
                local_principal_id: local_principal_id.into(),
            },
            ledger,
            active: Mutex::default(),
        });
        owners.insert(key, Arc::downgrade(&owner));
        Ok(Self(owner))
    }

    pub(in crate::session_service) fn send(
        &self,
        session_id: &str,
        content: &str,
        provider_request_id: &str,
    ) -> Result<Value, String> {
        let session = self.0.personal_profile(session_id)?.binding;
        let request = Request {
            operation: "send".into(),
            session_id: None,
            content: Some(content.into()),
            request_id: Some(provider_request_id.into()),
            expected_turn_id: None,
            model_id: None,
        };
        self.0.start(session, request)
    }

    pub(in crate::session_service) fn interrupt(
        &self,
        session_id: &str,
        expected_turn_id: &str,
    ) -> Result<Value, String> {
        let session = self.0.personal_profile(session_id)?.binding;
        self.0.interrupt(&session, expected_turn_id)
    }

    pub(in crate::session_service) fn reconcile(&self, session_id: &str) -> Result<Value, String> {
        let session = self.0.personal_profile(session_id)?.binding;
        self.0.reconcile(&session)
    }
}

impl Owner {
    fn active_now(&self) -> Result<MutexGuard<'_, HashMap<String, ActiveTurn>>, String> {
        self.active.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "DEEPSEEK_HARNESS_REQUEST_BUSY".into(),
            TryLockError::Poisoned(_) => "DEEPSEEK_HARNESS_OWNER_UNAVAILABLE".into(),
        })
    }

    fn workspace_binding(
        &self,
        session: Option<&str>,
        workspace: &str,
    ) -> Result<SessionRuntimeReference, String> {
        let session = session.ok_or("DEEPSEEK_HARNESS_REQUEST_INVALID")?;
        let bound = self
            .ledger
            .get_public_session_binding(session)
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?
            .ok_or("DEEPSEEK_HARNESS_SESSION_NOT_FOUND")?;
        if !bound.matches_owner(PROVIDER, workspace) {
            return Err("SESSION_WORKSPACE_MISMATCH".into());
        }
        Ok(bound)
    }

    fn personal_profile(&self, session_id: &str) -> Result<PersonalChatExecutionProfile, String> {
        let OwnerScope::Personal {
            installation_id,
            local_principal_id,
        } = &self.scope
        else {
            return Err("PERSONAL_CHAT_OWNER_DENIED".into());
        };
        let profile = self
            .ledger
            .personal_chat_session_profile(session_id, installation_id, local_principal_id)
            .map_err(|error| match error.to_string().as_str() {
                "PERSONAL_CHAT_OWNER_DENIED" | "PERSONAL_CHAT_SESSION_ID_INVALID" => {
                    "PERSONAL_CHAT_SESSION_UNAVAILABLE"
                }
                _ => "PERSONAL_CHAT_PROFILE_UNAVAILABLE",
            })?
            .ok_or_else(|| "PERSONAL_CHAT_SESSION_UNAVAILABLE".to_string())?;
        crate::session_service::personal_chat::require_current_provider_pin(
            profile.create_binding.execution_provider.as_ref(),
        )?;
        Ok(profile)
    }

    fn dispatch(self: &Arc<Self>, payload: Value) -> Result<Value, String> {
        let OwnerScope::Workspace {
            installation,
            workspace,
        } = &self.scope
        else {
            return Err("DEEPSEEK_HARNESS_REQUEST_INVALID".into());
        };
        let request: Request =
            serde_json::from_value(payload).map_err(|_| "DEEPSEEK_HARNESS_REQUEST_INVALID")?;
        match request.operation.as_str() {
            "probe" => {
                let _process = Process::connect(installation, Path::new(workspace))?;
                return Ok(json!({"available":true,"execution_access":EXECUTION_ACCESS}));
            }
            "create" => {
                let mut process = Process::connect(installation, Path::new(workspace))?;
                let native_id = create_native(&mut process, workspace)?;
                return Ok(json!({"provider_session_id":native_id}));
            }
            _ => {}
        }
        let session = self.workspace_binding(request.session_id.as_deref(), workspace)?;
        let id = &session.session_id;
        match request.operation.as_str() {
            "preview" => Ok(json!(preview::snapshot(id))),
            "settings" | "set_model" => {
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
                let mut process = Process::connect_with_deadline(
                    installation,
                    Path::new(workspace),
                    Some(Instant::now() + MODEL_OPERATION_TIMEOUT),
                )?;
                inspect_model_settings(
                    &mut process,
                    &session.provider_session_id,
                    workspace,
                    requested,
                )
            }
            "reconcile" => self.reconcile(&session),
            "interrupt" => {
                let expected = request
                    .expected_turn_id
                    .as_deref()
                    .ok_or("SESSION_TURN_REQUIRED")?;
                self.interrupt(&session, expected)
            }
            "send" => self.start(session, request),
            _ => Err("DEEPSEEK_HARNESS_REQUEST_INVALID".into()),
        }
    }

    fn reconcile(&self, session: &SessionRuntimeReference) -> Result<Value, String> {
        let active = self.active_now()?;
        let live = active.contains_key(&session.session_id);
        let recovered = if live {
            false
        } else {
            let state = self.turn_state(&session.session_id)?;
            self.close_unknown(session, state["active_turn"].as_str().unwrap_or_default())?
        };
        Ok(json!({"live":live,"complete_at_snapshot":false,"recovered_unknown_turn":recovered}))
    }

    fn interrupt(
        &self,
        session: &SessionRuntimeReference,
        expected: &str,
    ) -> Result<Value, String> {
        let (send, receive) = mpsc::channel();
        {
            let active = self.active_now()?;
            let turn = active
                .get(&session.session_id)
                .filter(|entry| entry.turn == expected)
                .ok_or("DEEPSEEK_HARNESS_TURN_NOT_OWNED")?;
            turn.cancel
                .try_send(send)
                .map_err(|_| "DEEPSEEK_HARNESS_STOP_UNAVAILABLE")?;
        }
        receive
            .recv_timeout(CANCEL_TIMEOUT + CONNECT_TIMEOUT + Duration::from_secs(1))
            .map_err(|_| "DEEPSEEK_HARNESS_STOP_UNCONFIRMED")??;
        Ok(accepted(expected))
    }

    fn connect_for_turn(
        &self,
        session: &SessionRuntimeReference,
    ) -> Result<(Process, String), String> {
        match &self.scope {
            OwnerScope::Workspace {
                installation,
                workspace,
            } => {
                let process = Process::connect(installation, Path::new(workspace))?;
                Ok((process, workspace.clone()))
            }
            OwnerScope::Personal { .. } => {
                let profile = self.personal_profile(&session.session_id)?;
                if &profile.binding != session {
                    return Err("SESSION_BINDING_CHANGED".into());
                }
                let installation = Installation::discover()?;
                let process = Process::connect_chat_only(
                    &installation,
                    &profile.runtime_cwd,
                    profile.policy_version,
                    &profile.policy_sha256,
                )?;
                Ok((
                    process,
                    crate::extension_workspace::display_path(&profile.runtime_cwd),
                ))
            }
        }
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
        let turn = format!("deepseek-{:x}", Sha256::digest(request_id.as_bytes()));
        let (cancel, control) = mpsc::sync_channel(1);
        let (delivered, receipt) = mpsc::channel();
        {
            let mut active = self.active_now()?;
            if active.contains_key(&session.session_id) {
                return Err("SESSION_BUSY".into());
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
            active.insert(
                session.session_id.clone(),
                ActiveTurn {
                    turn: turn.clone(),
                    cancel,
                },
            );
        }
        let owner = self.clone();
        let queued = turn.clone();
        thread::spawn(move || {
            if let Err(err) = owner.run(
                &session,
                &queued,
                &request_id,
                &content,
                control,
                &delivered,
            ) {
                let _ = owner.close_unknown(&session, &queued);
                let _ = delivered.send(Err(err));
            }
            preview::clear(&session.session_id, Some(&queued), None);
            if let Ok(mut active) = owner.active.lock() {
                active.remove(&session.session_id);
            }
        });
        receipt
            .recv_timeout(2 * CONNECT_TIMEOUT + Duration::from_secs(1))
            .map_err(|_| "DEEPSEEK_HARNESS_DELIVERY_UNCONFIRMED")??;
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
            runtime_provider: PROVIDER.into(),
            provider_session_id: session.provider_session_id.clone(),
            provider_event_id: format!("deepseek-{:x}", Sha256::digest(bytes)),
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
        if turn.is_empty()
            || self.turn_state(&session.session_id)?["active_turn"].as_str() != Some(turn)
        {
            return Ok(false);
        }
        self.record(session, turn, "turn.failed", turn, json!({
            "outcome":"unknown","origin":"host_observation","reason":"native_connection_lost","native_outcome":"unknown"
        }))?;
        self.ledger
            .set_session_stream_state(&session.session_id, "stopped")
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?;
        Ok(true)
    }

    fn run(
        &self,
        session: &SessionRuntimeReference,
        turn: &str,
        request_id: &str,
        content: &str,
        controls: mpsc::Receiver<Reply>,
        delivered: &Reply,
    ) -> Result<(), String> {
        let native = &session.provider_session_id;
        let (mut process, cwd) = self.connect_for_turn(session)?;
        process.rpc(
            "session/resume",
            json!({"cwd":cwd,"sessionId":native,"mcpServers":[]}),
            CONNECT_TIMEOUT,
        )?;
        // Record the locally admitted request before offering it to the child.
        // Wire failure leaves an unknown outcome, never a retry of the prompt.
        self.record(session, turn, "turn.started", turn, json!({}))?;
        self.record(
            session,
            turn,
            "message.user",
            turn,
            json!({"content":content,"request_id":request_id,"delivery_evidence":"local_dispatch"}),
        )?;
        self.ledger
            .set_session_stream_state(&session.session_id, "live")
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?;
        let prompt = process.request(
            "session/prompt",
            json!({"sessionId":native,"prompt":[{"type":"text","text":content}]}),
        )?;
        let _ = delivered.send(Ok(()));
        let deadline = Instant::now() + PROMPT_TIMEOUT;
        let mut cancel = None;
        let mut message = AssistantMessage::default();
        let status = loop {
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
                    process.write(json!({
                        "jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":native}
                    }))?;
                    cancel = Some((reply, Instant::now() + CANCEL_TIMEOUT));
                }
            }
            let Some(row) = process.next(Duration::from_millis(75))? else {
                continue;
            };
            process.require_no_chat_only_tool_activity(&row)?;
            if row["id"].as_u64() == Some(prompt) && row.get("method").is_none() {
                break turn_result(&row);
            }
            if row["method"] == "session/update" && row["params"]["sessionId"] == *native {
                let update = &row["params"]["update"];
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
            } else {
                process.reject_request(&row)?;
            }
        };
        self.settle_message(session, turn, &mut message)?;
        process.close_session(native)?;
        self.ledger
            .set_session_stream_state(&session.session_id, "stopped")
            .map_err(|_| "DEEPSEEK_HARNESS_LEDGER_UNAVAILABLE")?;
        self.record(
            session,
            turn,
            status.0,
            turn,
            json!({"outcome":status.1,"origin":"native_prompt_response","request_id":request_id}),
        )?;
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
    fn model_rpc(&mut self, method: &str, params: Value) -> Result<Value, String>;
}

fn inspect_model_settings(
    process: &mut impl ModelConnection,
    session_id: &str,
    workspace: &str,
    requested: Option<&str>,
) -> Result<Value, String> {
    let mut setter_attempted = false;
    let result = (|| {
        let resume = json!({"sessionId":session_id,"cwd":workspace,"mcpServers":[]});
        let mut current = process.model_rpc("session/resume", resume.clone())?;
        if let Some(requested) = requested {
            if !model_options(&current)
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
        let default = process.model_rpc("session/new", json!({"cwd":workspace,"mcpServers":[]}))?;
        let default_id = default["sessionId"]
            .as_str()
            .and_then(native_item_id)
            .ok_or("DEEPSEEK_HARNESS_SESSION_INVALID")?;
        process.model_rpc("session/close", json!({"sessionId":default_id}))?;
        Ok(model_settings(&current, &default))
    })();
    if setter_attempted {
        result.map_err(|_: String| "SESSION_MODEL_CHANGE_UNCONFIRMED".into())
    } else {
        result
    }
}

fn model_options(config: &Value) -> Vec<Value> {
    fn append(rows: &[Value], depth: usize, result: &mut Vec<Value>) {
        if depth > 4 {
            return;
        }
        for row in rows.iter().take(256) {
            if result.len() >= 256 {
                return;
            }
            if let Some(children) = row["options"].as_array() {
                append(children, depth + 1, result);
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
            if let Ok(route) = serde_json::from_str::<Vec<String>>(id) {
                if route.len() == 2
                    && route.iter().all(|part| {
                        !part.is_empty() && part.len() <= 256 && !part.chars().any(char::is_control)
                    })
                {
                    projected["provider"] = json!(route[0]);
                    projected["model"] = json!(route[1]);
                }
            }
            result.push(projected);
        }
    }
    let mut result = Vec::new();
    if let Some(rows) = model_option(config).and_then(|row| row["options"].as_array()) {
        append(rows, 0, &mut result);
    }
    result
}

fn model_settings(current_config: &Value, default_config: &Value) -> Value {
    fn selection(config: &Value) -> Option<Value> {
        let entries = config["configOptions"].as_array()?;
        let model =
            entries.iter().find(|entry| entry["category"] == "model")?["currentValue"].as_str()?;
        let route: Vec<String> = serde_json::from_str(model).ok()?;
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
    let available = model_options(current_config);
    let current_id = model_option(current_config)
        .and_then(|row| row["currentValue"].as_str())
        .filter(|id| available.iter().any(|row| row["id"] == *id));
    let (current, default) = (selection(current_config), selection(default_config));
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
    child: Child,
    tree: OwnedTree,
    input: Option<ChildStdin>,
    frames: mpsc::Receiver<Result<Value, ()>>,
    next_id: u64,
    deadline: Option<Instant>,
    personal_launch: Option<deepseek_chat_only::LaunchDirectory>,
}

impl Process {
    fn connect(installation: &Installation, workspace: &Path) -> Result<Self, String> {
        Self::connect_with_deadline(installation, workspace, None)
    }

    fn connect_with_deadline(
        installation: &Installation,
        workspace: &Path,
        deadline: Option<Instant>,
    ) -> Result<Self, String> {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into());
        }
        let command = installation.acp_command(workspace)?;
        Self::start(command, None, deadline)
    }

    fn connect_chat_only(
        installation: &Installation,
        workspace: &Path,
        policy_version: u16,
        policy_sha256: &str,
    ) -> Result<Self, String> {
        let launch =
            deepseek_chat_only::prepare(installation, workspace, policy_version, policy_sha256)?;
        let mut process = Self::start(
            launch.command,
            Some((launch.ready_line, launch.launch_directory)),
            Some(Instant::now() + CONNECT_TIMEOUT),
        )?;
        // The attestation deadline covers startup. Resume and close use their
        // own RPC timeouts even when the prompt took longer than startup.
        process.deadline = None;
        Ok(process)
    }

    fn start(
        mut command: std::process::Command,
        personal: Option<(String, deepseek_chat_only::LaunchDirectory)>,
        deadline: Option<Instant>,
    ) -> Result<Self, String> {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into());
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if personal.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let (mut child, tree) =
            OwnedTree::spawn(&mut command).map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?;
        let input = child
            .stdin
            .take()
            .ok_or("DEEPSEEK_HARNESS_PIPE_UNAVAILABLE")?;
        let stdout = child
            .stdout
            .take()
            .ok_or("DEEPSEEK_HARNESS_PIPE_UNAVAILABLE")?;
        let (personal_launch, readiness) = if let Some((expected, launch_directory)) = personal {
            let stderr = child
                .stderr
                .take()
                .ok_or("DEEPSEEK_HARNESS_PIPE_UNAVAILABLE")?;
            let (ready, receive) = mpsc::sync_channel(1);
            thread::spawn(move || {
                deepseek_chat_only::watch_ready(BufReader::new(stderr), expected, || {
                    let _ = ready.send(());
                });
            });
            (Some(launch_directory), Some(receive))
        } else {
            (None, None)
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
            child,
            tree,
            input: Some(input),
            frames,
            next_id: 0,
            deadline,
            personal_launch,
        };
        let reply = process.rpc(
            "initialize",
            json!({
                "protocolVersion":1,"clientCapabilities":{},
                "clientInfo":{"name":"himind-agent","version":env!("CARGO_PKG_VERSION")}
            }),
            CONNECT_TIMEOUT,
        )?;
        if reply["protocolVersion"] != 1
            || reply["agentInfo"]["name"] != "deepseek-harness-acp"
            || !reply["agentCapabilities"]["sessionCapabilities"]["resume"].is_object()
            || !reply["agentCapabilities"]["sessionCapabilities"]["close"].is_object()
        {
            return Err("DEEPSEEK_HARNESS_ACP_UNSUPPORTED".into());
        }
        if let Some(readiness) = readiness {
            let remaining = deadline
                .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                .unwrap_or(CONNECT_TIMEOUT);
            readiness
                .recv_timeout(remaining)
                .map_err(|_| "DEEPSEEK_CHAT_ONLY_POLICY_NOT_READY")?;
        }
        Ok(process)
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
            self.require_no_chat_only_tool_activity(&row)?;
            if row["id"].as_u64() == Some(id) && row.get("method").is_none() {
                return row
                    .get("result")
                    .filter(|value| value.is_object())
                    .cloned()
                    .ok_or_else(|| "DEEPSEEK_HARNESS_ACP_REJECTED".into());
            }
            self.reject_request(&row)?;
        }
        Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into())
    }

    fn require_no_chat_only_tool_activity(&mut self, row: &Value) -> Result<(), String> {
        if self.personal_launch.is_some()
            && (row["method"] == "session/request_permission"
                || (row["method"] == "session/update"
                    && matches!(
                        row["params"]["update"]["sessionUpdate"].as_str(),
                        Some("tool_call" | "tool_call_update")
                    )))
        {
            self.reject_request(row)?;
            return Err("DEEPSEEK_CHAT_ONLY_TOOL_ACTIVITY_UNEXPECTED".into());
        }
        Ok(())
    }

    fn reject_request(&mut self, row: &Value) -> Result<(), String> {
        let (Some(id), Some(method)) = (row.get("id"), row["method"].as_str()) else {
            return Ok(());
        };
        if method == "session/request_permission" {
            return self.write(json!({
                "jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}
            }));
        }
        self.write(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not supported"}}))
    }

    fn close_session(&mut self, id: &str) -> Result<(), String> {
        self.rpc("session/close", json!({"sessionId":id}), CONNECT_TIMEOUT)?;
        Ok(())
    }
}

impl ModelConnection for Process {
    fn model_rpc(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.rpc(method, params, CONNECT_TIMEOUT)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.input.take();
        let deadline = Instant::now() + Duration::from_millis(750);
        while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(25));
        }
        if self.tree.terminate(&mut self.child).is_err() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn serve(
    listener: TcpListener,
    token: String,
    workspace: String,
    stop: Arc<AtomicBool>,
    ready: Reply,
) {
    let owner = (|| -> Result<_, String> {
        Ok(Arc::new(Owner {
            scope: OwnerScope::Workspace {
                installation: Installation::discover()?,
                workspace: workspace.clone(),
            },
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
    controller::unpublish(PROVIDER, &workspace, &token);
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::local_runs::channel_session_profiles::PersonalChatCreateIntent;

    const PERSONAL_SESSION: &str = "managed:d5a9ab57-b1fa-4fd3-adae-73df10ea4bb5";
    const PERSONAL_INSTALLATION: &str = "test-installation";
    const PERSONAL_PRINCIPAL: &str = "test-owner";

    struct PersonalFixture(PathBuf);

    impl PersonalFixture {
        fn new() -> Self {
            let fixture = Self(std::env::temp_dir().join(format!(
                "himind-dsh-personal-runtime-{:032x}",
                rand::random::<u128>()
            )));
            std::fs::create_dir(&fixture.0).unwrap();
            let ledger = fixture.ledger();
            let request = "personal-runtime-fixture";
            let mut create_binding =
                crate::store::local_runs::channel_session_profiles::test_personal_chat_binding();
            create_binding.execution_provider =
                Some(crate::runtime::acp::deepseek_harness::personal_chat_provider_pin().unwrap());
            ledger
                .reserve_personal_chat_session_create(
                    request,
                    &PersonalChatCreateIntent {
                        managed_session_id: PERSONAL_SESSION.into(),
                        installation_id: PERSONAL_INSTALLATION.into(),
                        local_principal_id: PERSONAL_PRINCIPAL.into(),
                        policy_version: deepseek_chat_only::POLICY_VERSION,
                        policy_sha256: deepseek_chat_only::policy_hash(),
                        create_binding,
                    },
                )
                .unwrap();
            ledger
                .mark_personal_chat_native_created(
                    request,
                    PERSONAL_INSTALLATION,
                    PERSONAL_PRINCIPAL,
                    "fixture-native-session",
                )
                .unwrap();
            ledger
                .finish_personal_chat_session_create(
                    request,
                    PERSONAL_INSTALLATION,
                    PERSONAL_PRINCIPAL,
                )
                .unwrap();
            fixture
        }

        fn ledger(&self) -> LocalRunLedger {
            LocalRunLedger::new(self.0.join("local-runs.sqlite3"))
        }

        fn runtime(&self, installation: &str, principal: &str) -> PersonalChatRuntime {
            PersonalChatRuntime::new(self.ledger(), installation, principal).unwrap()
        }
    }

    impl Drop for PersonalFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn personal_runtime_shares_precise_cancellation_and_rejects_foreign_controls() {
        let fixture = PersonalFixture::new();
        let desktop = fixture.runtime(PERSONAL_INSTALLATION, PERSONAL_PRINCIPAL);
        let channel = fixture.runtime(PERSONAL_INSTALLATION, PERSONAL_PRINCIPAL);
        let (cancel, control) = mpsc::sync_channel::<Reply>(1);
        desktop.0.active.lock().unwrap().insert(
            PERSONAL_SESSION.into(),
            ActiveTurn {
                turn: "active-turn".into(),
                cancel,
            },
        );
        assert_eq!(channel.reconcile(PERSONAL_SESSION).unwrap()["live"], true);
        assert_eq!(
            channel.interrupt(PERSONAL_SESSION, "old-turn").unwrap_err(),
            "DEEPSEEK_HARNESS_TURN_NOT_OWNED"
        );
        for foreign in [
            fixture.runtime(PERSONAL_INSTALLATION, "another-principal"),
            fixture.runtime("another-installation", PERSONAL_PRINCIPAL),
        ] {
            assert_eq!(
                foreign
                    .send(PERSONAL_SESSION, "fixture", "provider-request")
                    .unwrap_err(),
                "PERSONAL_CHAT_SESSION_UNAVAILABLE"
            );
            assert_eq!(
                foreign
                    .interrupt(PERSONAL_SESSION, "active-turn")
                    .unwrap_err(),
                "PERSONAL_CHAT_SESSION_UNAVAILABLE"
            );
        }
        assert!(matches!(control.try_recv(), Err(mpsc::TryRecvError::Empty)));
        let native = thread::spawn(move || {
            control
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .send(Ok(()))
                .unwrap();
        });
        assert_eq!(
            channel.interrupt(PERSONAL_SESSION, "active-turn").unwrap(),
            accepted("active-turn")
        );
        native.join().unwrap();
    }

    #[test]
    fn private_turn_reconcile_uses_persisted_binding_and_one_terminal_event() {
        let fixture = PersonalFixture::new();
        let before = fixture.runtime(PERSONAL_INSTALLATION, PERSONAL_PRINCIPAL);
        let profile = before.0.personal_profile(PERSONAL_SESSION).unwrap();
        assert!(profile.binding.workspace_ref.is_none());
        before
            .0
            .record(
                &profile.binding,
                "lost-turn",
                "turn.started",
                "lost-turn",
                json!({}),
            )
            .unwrap();
        drop(before);

        let reopened = fixture.runtime(PERSONAL_INSTALLATION, PERSONAL_PRINCIPAL);
        assert_eq!(
            reopened
                .0
                .workspace_binding(Some(PERSONAL_SESSION), "fixture-workspace")
                .unwrap_err(),
            "DEEPSEEK_HARNESS_SESSION_NOT_FOUND"
        );
        assert_eq!(
            reopened.reconcile(PERSONAL_SESSION).unwrap()["recovered_unknown_turn"],
            true
        );
        assert_eq!(
            reopened.reconcile(PERSONAL_SESSION).unwrap()["recovered_unknown_turn"],
            false
        );
        let (events, more) = fixture
            .ledger()
            .list_session_events(PERSONAL_SESSION, 0, 10)
            .unwrap();
        assert!(!more);
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].event.event_type, "turn.failed");
        assert_eq!(events[1].event.payload["native_outcome"], "unknown");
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
            child,
            tree,
            input,
            frames,
            next_id: 0,
            deadline: Some(Instant::now()),
            personal_launch: None,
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
            scope: OwnerScope::Workspace {
                installation: Installation::fixture(),
                workspace,
            },
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        });
        let binding = SessionRuntimeReference::new_managed(
            PROVIDER,
            "native-busy",
            Some(crate::extension_workspace::display_path(&root)),
            None,
        )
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
            .all(|result| result.as_ref().unwrap_err() == "DEEPSEEK_HARNESS_REQUEST_BUSY"));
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
    fn managed_identity_is_scoped_and_unknown_recovery_never_replays_or_closes_another_turn() {
        let root =
            std::env::temp_dir().join(format!("himind-harness-ledger-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = crate::workspace_registry::normalize_path(
            &crate::extension_workspace::display_path(&root),
        )
        .unwrap();
        let owner = Owner {
            scope: OwnerScope::Workspace {
                installation: Installation::fixture(),
                workspace: workspace.clone(),
            },
            ledger: LocalRunLedger::new(root.join("ledger.sqlite3")),
            active: Mutex::default(),
        };
        let first = SessionRuntimeReference::new_managed(
            PROVIDER,
            "native-harness-a",
            Some(workspace.clone()),
            None,
        )
        .unwrap();
        let second = SessionRuntimeReference::new_managed(
            PROVIDER,
            "native-harness-b",
            Some(workspace.clone()),
            None,
        )
        .unwrap();
        assert_ne!(first.session_id, first.provider_session_id);
        for session in [&first, &second] {
            owner.ledger.register_session_binding(session).unwrap();
            owner
                .record(session, "old", "turn.started", "old", json!({}))
                .unwrap();
        }
        assert_eq!(
            owner
                .workspace_binding(Some(&first.session_id), &workspace)
                .unwrap()
                .provider_session_id,
            "native-harness-a"
        );
        assert!(owner
            .workspace_binding(Some(&first.provider_session_id), &workspace)
            .is_err());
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
