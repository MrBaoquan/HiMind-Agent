//! Identity-bound personal IM transport. This private module retains the
//! attested ChatOnly process and scratch policy; workspace sessions use the
//! managed native adapter and never enter this module as a fallback.
use super::{
    control::SessionRuntimeReference,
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
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock, TryLockError, Weak},
    thread,
    time::{Duration, Instant},
};

pub(crate) use crate::runtime::acp::deepseek_harness::PROVIDER;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(900);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(7);
const MAX_FRAME_BYTES: usize = 1024 * 1024;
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

struct Request {
    content: Option<String>,
    request_id: Option<String>,
}

type Reply = mpsc::Sender<Result<(), String>>;
type Control = mpsc::SyncSender<Reply>;

struct ActiveTurn {
    turn: String,
    cancel: Control,
}

struct PersonalScope {
    installation_id: String,
    local_principal_id: String,
}

struct Owner {
    scope: PersonalScope,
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
            scope: PersonalScope {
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
            content: Some(content.into()),
            request_id: Some(provider_request_id.into()),
        };
        self.0.start(session, request)
    }

    pub(in crate::session_service) fn interrupt_guarded<G>(
        &self,
        session_id: &str,
        expected_turn_id: &str,
        authorize_enqueue: impl FnOnce() -> Result<G, String>,
    ) -> Result<Value, String> {
        let session = self.0.personal_profile(session_id)?.binding;
        self.0
            .interrupt_guarded(&session, expected_turn_id, authorize_enqueue)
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

    fn personal_profile(&self, session_id: &str) -> Result<PersonalChatExecutionProfile, String> {
        let PersonalScope {
            installation_id,
            local_principal_id,
        } = &self.scope;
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
        self.interrupt_guarded(session, expected, || Ok(()))
    }

    fn interrupt_guarded<G>(
        &self,
        session: &SessionRuntimeReference,
        expected: &str,
        authorize_enqueue: impl FnOnce() -> Result<G, String>,
    ) -> Result<Value, String> {
        let (send, receive) = mpsc::channel();
        {
            let active = self.active_now()?;
            let turn = active
                .get(&session.session_id)
                .filter(|entry| entry.turn == expected)
                .ok_or("DEEPSEEK_HARNESS_TURN_NOT_OWNED")?;
            let _authorization = authorize_enqueue()?;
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
    _personal_launch: deepseek_chat_only::LaunchDirectory,
}

impl Process {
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
            (launch.ready_line, launch.launch_directory),
            Some(Instant::now() + CONNECT_TIMEOUT),
        )?;
        // The attestation deadline covers startup. Resume and close use their
        // own RPC timeouts even when the prompt took longer than startup.
        process.deadline = None;
        Ok(process)
    }

    fn start(
        mut command: std::process::Command,
        personal: (String, deepseek_chat_only::LaunchDirectory),
        deadline: Option<Instant>,
    ) -> Result<Self, String> {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err("DEEPSEEK_HARNESS_RPC_TIMEOUT".into());
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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
        let (expected, personal_launch) = personal;
        let readiness = {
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
            receive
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
            _personal_launch: personal_launch,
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
        {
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
        if row["method"] == "session/request_permission"
            || (row["method"] == "session/update"
                && matches!(
                    row["params"]["update"]["sessionUpdate"].as_str(),
                    Some("tool_call" | "tool_call_update")
                ))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::local_runs::channel_session_profiles::PersonalChatCreateIntent;

    const PERSONAL_SESSION: &str = "managed:d5a9ab57-b1fa-4fd3-adae-73df10ea4bb5";
    const PERSONAL_INSTALLATION: &str = "test-installation";
    const PERSONAL_PRINCIPAL: &str = "test-owner";

    struct PersonalFixture {
        root: PathBuf,
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
        _env_lock: MutexGuard<'static, ()>,
    }

    impl PersonalFixture {
        fn new() -> Self {
            let env_lock = crate::store::paths::test_env_lock();
            let root = std::env::temp_dir().join(format!(
                "himind-dsh-personal-runtime-{:032x}",
                rand::random::<u128>()
            ));
            std::fs::create_dir(&root).unwrap();
            let mut fixture = Self {
                root,
                previous: Vec::new(),
                _env_lock: env_lock,
            };
            for (name, path) in [
                ("LOCALAPPDATA", fixture.root.join("local")),
                ("ProgramFiles", fixture.root.join("programs")),
            ] {
                fixture.previous.push((name, std::env::var_os(name)));
                std::env::set_var(name, path);
            }
            // Exercise the real discovery and pin checks without requiring or
            // launching a desktop client for local ownership/control tests.
            let installation = fixture.root.join("local/Programs/DeepSeek Harness");
            for relative in [
                "DeepSeek Harness.exe",
                "resources/app.asar",
                "resources/runtime/cli/bin/dsh.cmd",
            ] {
                let path = installation.join(relative);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, b"installation fixture; never executed").unwrap();
            }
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
            LocalRunLedger::new(self.root.join("local-runs.sqlite3"))
        }

        fn runtime(&self, installation: &str, principal: &str) -> PersonalChatRuntime {
            PersonalChatRuntime::new(self.ledger(), installation, principal).unwrap()
        }
    }

    impl Drop for PersonalFixture {
        fn drop(&mut self) {
            for (name, value) in &self.previous {
                if let Some(value) = value {
                    std::env::set_var(name, value);
                } else {
                    std::env::remove_var(name);
                }
            }
            let _ = std::fs::remove_dir_all(&self.root);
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
        assert!(fixture
            .ledger()
            .get_public_session_binding(PERSONAL_SESSION)
            .unwrap()
            .is_none());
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

    #[test]
    fn personal_runtime_refuses_a_public_workspace_binding() {
        let fixture = PersonalFixture::new();
        let runtime = fixture.runtime(PERSONAL_INSTALLATION, PERSONAL_PRINCIPAL);
        let public = SessionRuntimeReference::new_managed(
            PROVIDER,
            "workspace-native",
            Some("fixture-workspace".into()),
            None,
        )
        .unwrap();
        fixture.ledger().register_session_binding(&public).unwrap();
        assert_eq!(
            runtime.reconcile(&public.session_id).unwrap_err(),
            "PERSONAL_CHAT_SESSION_UNAVAILABLE"
        );
        assert_eq!(
            runtime
                .send(&public.session_id, "fixture", "request")
                .unwrap_err(),
            "PERSONAL_CHAT_SESSION_UNAVAILABLE"
        );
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
