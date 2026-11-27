//! First delivery on one host-owned, independently attested App Server.
//! This is private to the candidate adapter; it never resumes a thread,
//! retries delivery, or executes an edit. Profile/launch attestation and
//! Mission/workspace authority are still required at the caller.
use super::{
    bounded_id, matches_thread, observe, persist_live_usage, seal_live_usage, Binding, Observation,
};
use crate::runtime::codex_candidate::sparse_edits::{self, Scope, WorkspaceBytes};
use crate::session_service::runtime::codex_rpc::CodexProcess;
use crate::store::local_runs::mission_proposals::{
    MissionProposalObservation, MissionProposalSendPermit, MissionProposalSentPermit,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Command;
use std::sync::{
    atomic::{AtomicU8, AtomicUsize, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

mod catalog;
#[cfg(windows)]
mod host;
#[cfg(windows)]
pub(in crate::runtime::codex_candidate) use host::HostLaunch;
mod policy;
mod qualification;

const ACK_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);
const MAX_PENDING: usize = 64;
const MAX_FRAME_BYTES: usize = 128 * 1024;
const MAX_FRAMES: usize = 16384;
// The reader must still route RPC replies while the owner is waiting for an ACK
// or checking authority. Bound the whole turn, not consumer scheduling latency.
const MAX_INGRESS_FRAMES: usize = MAX_FRAMES + MAX_PENDING;
const MAX_QUEUED_BYTES: usize = 16 * 1024 * 1024;
const MAX_INPUT_BYTES: usize = 128 * 1024;
const IDENTITY: &str = "CODEX_PROPOSAL_SEND_IDENTITY_MISMATCH";
const EVENT: &str = "CODEX_PROPOSAL_UNEXPECTED_LIVE_EVENT";
const DEADLINE: &str = "CODEX_PROPOSAL_SEND_DEADLINE";

#[derive(Clone, Copy)]
#[repr(u8)]
enum InboxRejection {
    FrameBudget = 1,
    ByteBudget = 2,
    ReceiverDisconnected = 3,
    FrameTooLarge = 4,
    Encoding = 5,
}

impl InboxRejection {
    fn code(self) -> &'static str {
        match self {
            Self::FrameBudget => "CODEX_PROPOSAL_INBOX_FRAME_BUDGET",
            Self::ByteBudget => "CODEX_PROPOSAL_INBOX_BYTE_BUDGET",
            Self::ReceiverDisconnected => "CODEX_PROPOSAL_INBOX_RECEIVER_DISCONNECTED",
            Self::FrameTooLarge => "CODEX_PROPOSAL_INBOX_FRAME_TOO_LARGE",
            Self::Encoding => "CODEX_PROPOSAL_INBOX_ENCODING",
        }
    }
}

#[derive(Default)]
struct InboxBudget {
    received_frames: AtomicUsize,
    queued_bytes: AtomicUsize,
    rejection: AtomicU8,
}

impl InboxBudget {
    fn failure(&self) -> Option<&'static str> {
        match self.rejection.load(Ordering::Acquire) {
            0 => None,
            1 => Some(InboxRejection::FrameBudget.code()),
            2 => Some(InboxRejection::ByteBudget.code()),
            3 => Some(InboxRejection::ReceiverDisconnected.code()),
            4 => Some(InboxRejection::FrameTooLarge.code()),
            5 => Some(InboxRejection::Encoding.code()),
            _ => Some(EVENT),
        }
    }

    fn reject(&self, reason: InboxRejection) -> &'static str {
        if self
            .rejection
            .compare_exchange(0, reason as u8, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            // Static classifications and counts only: never log frame contents.
            crate::app::crash::record_event(
                "warn",
                &format!(
                    "codex_proposal_inbox_rejected={}",
                    json!({"code":reason.code(),"received_frames":self.received_frames.load(Ordering::Acquire),
                    "queued_bytes":self.queued_bytes.load(Ordering::Acquire)})
                ),
            );
        }
        self.failure().unwrap_or(EVENT)
    }
}

struct QueuedNotification {
    event: Value,
    serialized_bytes: usize,
    budget: Arc<InboxBudget>,
}

impl QueuedNotification {
    fn into_event(mut self) -> Value {
        std::mem::take(&mut self.event)
    }
}

impl Drop for QueuedNotification {
    fn drop(&mut self) {
        let prior = self
            .budget
            .queued_bytes
            .fetch_sub(self.serialized_bytes, Ordering::AcqRel);
        debug_assert!(prior >= self.serialized_bytes);
    }
}

struct NotificationSender {
    sender: mpsc::Sender<QueuedNotification>,
    budget: Arc<InboxBudget>,
}

impl NotificationSender {
    fn frame_bytes(&self, event: &Value) -> Result<usize, &'static str> {
        let bytes = serde_json::to_vec(event)
            .map_err(|_| self.budget.reject(InboxRejection::Encoding))?
            .len();
        if bytes > MAX_FRAME_BYTES {
            return Err(self.budget.reject(InboxRejection::FrameTooLarge));
        }
        Ok(bytes)
    }

    fn push(&self, event: Value, serialized_bytes: usize) -> Result<(), &'static str> {
        if let Some(code) = self.budget.failure() {
            return Err(code);
        }
        if serialized_bytes > MAX_FRAME_BYTES {
            return Err(self.budget.reject(InboxRejection::FrameTooLarge));
        }
        if self.budget.received_frames.fetch_add(1, Ordering::AcqRel) >= MAX_INGRESS_FRAMES {
            return Err(self.budget.reject(InboxRejection::FrameBudget));
        }
        self.budget
            .queued_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |queued| {
                queued
                    .checked_add(serialized_bytes)
                    .filter(|total| *total <= MAX_QUEUED_BYTES)
            })
            .map_err(|_| self.budget.reject(InboxRejection::ByteBudget))?;
        self.sender
            .send(QueuedNotification {
                event,
                serialized_bytes,
                budget: Arc::clone(&self.budget),
            })
            .map_err(|error| {
                drop(error); // Release the unsent frame's exact byte charge.
                self.budget.reject(InboxRejection::ReceiverDisconnected)
            })
    }
}

struct NotificationInbox {
    receiver: mpsc::Receiver<QueuedNotification>,
    budget: Arc<InboxBudget>,
}

impl NotificationInbox {
    fn try_recv(&self) -> Result<Value, mpsc::TryRecvError> {
        self.receiver.try_recv().map(QueuedNotification::into_event)
    }

    fn recv_timeout(&self, timeout: Duration) -> Result<Value, mpsc::RecvTimeoutError> {
        self.receiver
            .recv_timeout(timeout)
            .map(QueuedNotification::into_event)
    }

    fn check(&self) -> Result<(), &'static str> {
        self.budget.failure().map_or(Ok(()), Err)
    }

    fn closed_code(&self) -> &'static str {
        self.budget
            .failure()
            .unwrap_or("CODEX_PROPOSAL_STREAM_DISCONNECTED")
    }
}

fn notification_inbox() -> (NotificationSender, NotificationInbox) {
    let (sender, receiver) = mpsc::channel();
    let budget = Arc::new(InboxBudget::default());
    (
        NotificationSender {
            sender,
            budget: Arc::clone(&budget),
        },
        NotificationInbox { receiver, budget },
    )
}

pub(crate) struct AttestedLaunch<'a> {
    pub workspace: &'a str,
    pub instance_id: &'a str,
    pub native_provider: &'a str,
    pub model: &'a str,
}

pub(crate) struct ProposalThread<'a> {
    launch: AttestedLaunch<'a>,
    process: CodexProcess,
    notifications: NotificationInbox,
    config_sha256: String,
    host_descriptor_sha256: Option<String>,
    command_policy: policy::CommandPolicy,
    notices: Arc<qualification::Notices>,
    thread_id: String,
    thread_metadata: Value,
    deadline: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SendFailure {
    NotSent(&'static str),
    Hold(&'static str),
}

pub(crate) struct LiveProposal<'a> {
    pub turn_id: String,
    pub answer: String,
    pub permit: MissionProposalSentPermit<'a>,
}

impl LiveProposal<'_> {
    /// Validate the live answer against the current full preimage. Persist
    /// all targets before any host receives a recipe for possible application.
    pub(in crate::runtime::codex_candidate) fn freeze_sparse(
        self,
        scope: &Scope,
        current: &WorkspaceBytes,
    ) -> Result<MissionProposalObservation, Box<dyn std::error::Error>> {
        let batch = scope
            .freeze(&self.answer, current)
            .map_err(|error| format!("CODEX_SPARSE_PROPOSAL_REJECTED: {error:?}"))?;
        self.permit.freeze_sparse(&self.turn_id, &batch)
    }
}

impl<'a> ProposalThread<'a> {
    /// The command is built and attested by the host. Verify native thread
    /// identity, model, provider and read-only policy on this same process.
    #[cfg(test)]
    pub(crate) fn prepare(
        command: &mut Command,
        launch: AttestedLaunch<'a>,
        timeout: Duration,
    ) -> Result<Self, &'static str> {
        let command_policy = policy::CommandPolicy::capture(command, launch.model)?;
        Self::prepare_qualified(command, launch, command_policy, None, timeout, &|| Ok(()))
    }

    fn prepare_qualified(
        command: &mut Command,
        launch: AttestedLaunch<'a>,
        command_policy: policy::CommandPolicy,
        host_descriptor_sha256: Option<&str>,
        timeout: Duration,
        before_thread: &dyn Fn() -> Result<(), &'static str>,
    ) -> Result<Self, &'static str> {
        if ![launch.instance_id, launch.native_provider, launch.model]
            .into_iter()
            .all(bounded_id)
            || timeout.is_zero()
        {
            return Err(IDENTITY);
        }
        let deadline = Instant::now().checked_add(timeout).ok_or(DEADLINE)?;
        let (writer, notifications) = notification_inbox();
        let notices = Arc::new(qualification::Notices::new(command_policy.qualification()));
        let observer_notices = Arc::clone(&notices);
        let mut process = CodexProcess::start_proposal(
            command,
            Arc::new(move |event| {
                let frame_bytes = writer.frame_bytes(&event).map_err(str::to_owned)?;
                if observer_notices.observe(&event)? {
                    return Ok(());
                }
                writer.push(event, frame_bytes).map_err(str::to_owned)
            }),
            remaining(deadline)?.min(ACK_TIMEOUT),
        )
        .map_err(|_| "CODEX_PROPOSAL_APP_SERVER_START_FAILED")?;
        let config_sha256 = policy::read(
            &process,
            &launch,
            &command_policy,
            remaining(deadline)?.min(ACK_TIMEOUT),
        )?;
        notices.check()?;
        // Before thread/start only qualified metadata is possible. An unknown
        // early event must not be deferred until after creating a thread.
        if !matches!(notifications.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            return Err(EVENT);
        }
        before_thread()?;
        notices.check()?;
        notices.begin_thread_start()?;
        let response = process.rpc.call_with_timeout(
            "thread/start",
            json!({"cwd":launch.workspace, "model":launch.model, "modelProvider":launch.native_provider,
                "sandbox":"read-only", "approvalPolicy":"never", "ephemeral":false,
                "environments":[], "selectedCapabilityRoots":[]}),
            remaining(deadline)?.min(ACK_TIMEOUT),
        ).map_err(|_| "CODEX_PROPOSAL_THREAD_START_FAILED")?;
        let thread_id = response
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .filter(|id| bounded_id(id))
            .ok_or(IDENTITY)?;
        notices.check()?;
        if !matches_thread(thread_id, launch.workspace, &response)
            || !has_empty_execution_environments(&response)
            || response
                .pointer("/thread/modelProvider")
                .and_then(Value::as_str)
                != Some(launch.native_provider)
            || response["modelProvider"].as_str() != Some(launch.native_provider)
            || response["model"].as_str() != Some(launch.model)
            || response["approvalPolicy"].as_str() != Some("never")
            || response.pointer("/sandbox/type").and_then(Value::as_str) != Some("readOnly")
            || response
                .pointer("/sandbox/networkAccess")
                .is_some_and(|v| v.as_bool() != Some(false))
            || !process.is_alive()
        {
            #[cfg(test)]
            eprintln!(
                "proposal_thread_identity_rejected={}",
                json!({
                    "thread_matches":matches_thread(thread_id, launch.workspace, &response),
                    "nested_provider_matches":response.pointer("/thread/modelProvider").and_then(Value::as_str)==Some(launch.native_provider),
                    "provider_matches":response["modelProvider"].as_str()==Some(launch.native_provider),
                    "model_matches":response["model"].as_str()==Some(launch.model),
                    "approval_never":response["approvalPolicy"].as_str()==Some("never"),
                    "sandbox_read_only":response.pointer("/sandbox/type").and_then(Value::as_str)==Some("readOnly"),
                    "network_not_enabled":response.pointer("/sandbox/networkAccess").is_none_or(|v|v.as_bool()==Some(false)),
                    "process_alive":process.is_alive(),
                    "transport":process.diagnostic_state(),
                })
            );
            return Err(IDENTITY);
        }
        notices.bind_started_thread(thread_id)?;
        let thread_id = thread_id.to_owned();
        let thread_metadata = json!({"thread":{"id":thread_id,"cwd":response["thread"]["cwd"]}});
        Ok(Self {
            launch,
            process,
            notifications,
            config_sha256,
            host_descriptor_sha256: host_descriptor_sha256.map(str::to_owned),
            command_policy,
            notices,
            thread_id,
            thread_metadata,
            deadline,
        })
    }

    pub(crate) fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub(crate) fn config_sha256(&self) -> &str {
        &self.config_sha256
    }

    /// This value and the permit are both consumed. After calling the
    /// adapter, all uncertain outcomes retain the durable reservation.
    pub(crate) fn send<'p>(
        mut self,
        permit: MissionProposalSendPermit<'p>,
        exact_input: &str,
        schema: &Value,
        canceled: &dyn Fn() -> bool,
    ) -> Result<LiveProposal<'p>, SendFailure> {
        let binding = permit.binding().clone();
        if binding.provider != "personal.codex"
            || binding.workspace_ref != self.launch.workspace
            || binding.instance_id != self.launch.instance_id
            || binding.native_provider_id != self.launch.native_provider
            || binding.native_config_sha256 != self.config_sha256
            || binding.host_descriptor_sha256 != self.host_descriptor_sha256
            || binding.model != self.launch.model
            || binding.native_session_id != self.thread_id
            || exact_input.is_empty()
            || exact_input.len() > MAX_INPUT_BYTES
            || !schema.is_object()
            || serde_json::to_vec(schema).map_or(true, |v| v.len() > MAX_FRAME_BYTES)
        {
            return Err(SendFailure::NotSent(IDENTITY));
        }
        // Native explicit-skill collection scans raw Text, including quoted
        // JSON and code blocks. Preserve the authorized bytes, but refuse a
        // possible $name before consuming the permit. `${value}` is not a
        // native skill mention and remains valid source context.
        if has_native_skill_mention_candidate(exact_input) {
            return Err(SendFailure::NotSent("CODEX_PROPOSAL_NATIVE_SKILL_MENTION"));
        }
        if let Some(scope) = &binding.scope_sha256 {
            if !sparse_edits::is_sparse_input(exact_input, scope)
                || schema != &sparse_edits::output_schema()
            {
                return Err(SendFailure::NotSent(
                    "CODEX_SPARSE_SCOPE_OR_SCHEMA_MISMATCH",
                ));
            }
        }
        // Recheck on the same connection before consuming the one-use permit.
        // No digest supplied by a Workflow or fixture can attest this process.
        if canceled() || !self.process.is_alive() {
            return Err(SendFailure::NotSent("CODEX_PROPOSAL_NOT_SENT"));
        }
        let current = policy::read(
            &self.process,
            &self.launch,
            &self.command_policy,
            remaining(self.deadline)
                .map_err(SendFailure::NotSent)?
                .min(ACK_TIMEOUT),
        )
        .map_err(SendFailure::NotSent)?;
        if current != self.config_sha256 {
            return Err(SendFailure::NotSent(policy::CONFIG_REJECTED));
        }
        let current_thread = self
            .process
            .rpc
            .call_with_timeout(
                "thread/read",
                json!({"threadId":self.thread_id,"includeTurns":false}),
                remaining(self.deadline)
                    .map_err(SendFailure::NotSent)?
                    .min(ACK_TIMEOUT),
            )
            .map_err(|_| SendFailure::NotSent("CODEX_PROPOSAL_ENVIRONMENTS_UNVERIFIED"))?;
        if !matches_thread(&self.thread_id, self.launch.workspace, &current_thread)
            || !has_empty_execution_environments(&current_thread)
        {
            return Err(SendFailure::NotSent(
                "CODEX_PROPOSAL_ENVIRONMENTS_UNVERIFIED",
            ));
        }
        self.notices.check().map_err(SendFailure::NotSent)?;
        let mut thread_started = false;
        for n in 0..=MAX_PENDING {
            match self.notifications.try_recv() {
                Ok(event) if n < MAX_PENDING => {
                    startup(&event, &self.thread_id, &mut thread_started).map_err(|code| {
                        diagnose_rejected_notification(code, &event, &self.thread_id, None);
                        SendFailure::NotSent(code)
                    })?;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                _ => return Err(SendFailure::NotSent(EVENT)),
            }
        }
        if canceled() || !self.process.is_alive() {
            return Err(SendFailure::NotSent("CODEX_PROPOSAL_NOT_SENT"));
        }
        // The authority callback can yield while the reader poisons notices.
        // Recheck after it, before entering the one-use send boundary.
        self.notices.check().map_err(SendFailure::NotSent)?;
        let (permit, ack) = permit
            .send_once(exact_input.as_bytes(), |bytes| {
                self.notices.check()?;
                if canceled() {
                    return Err("CODEX_PROPOSAL_CANCELED_BEFORE_SEND".into());
                }
                self.notices.check()?;
                let result = self.process.rpc.call_with_timeout(
                    "turn/start",
                    json!({"threadId":self.thread_id, "clientUserMessageId":binding.native_input_id,
                    "model":binding.model,"approvalPolicy":"never","environments":[],
                    "sandboxPolicy":{"type":"readOnly", "networkAccess":false},
                    "input":[{"type":"text","text":std::str::from_utf8(bytes)?,"text_elements":[]}],
                    "outputSchema": schema}),
                    remaining(self.deadline)?.min(ACK_TIMEOUT),
                )?;
                Ok(result)
            })
            .map_err(|_| SendFailure::Hold("CODEX_PROPOSAL_ACK_UNCERTAIN"))?;
        let turn_id = ack
            .pointer("/turn/id")
            .and_then(Value::as_str)
            .filter(|id| bounded_id(id))
            .ok_or(SendFailure::Hold("CODEX_PROPOSAL_ACK_INVALID"))?
            .to_owned();
        if ack.pointer("/turn/status").and_then(Value::as_str) != Some("inProgress")
            || !ack.pointer("/turn/error").is_none_or(Value::is_null)
        {
            return Err(SendFailure::Hold("CODEX_PROPOSAL_ACK_INVALID"));
        }
        permit
            .record_accepted_turn(&turn_id)
            .map_err(|_| SendFailure::Hold("CODEX_PROPOSAL_ACK_NOT_PERSISTED"))?;

        let wire_binding = Binding {
            thread_id: &self.thread_id,
            request_id: &binding.native_input_id,
            workspace: &binding.workspace_ref,
            accepted_turn_id: Some(&turn_id),
            input_sha256: &binding.input_sha256,
        };
        let mut live = LiveItems::default();
        let mut interrupted = false;
        let mut next_cancel_check = Instant::now() + POLL;
        for _ in 0..MAX_FRAMES {
            self.notifications.check().map_err(SendFailure::Hold)?;
            let deadline = remaining(self.deadline).map_err(SendFailure::Hold)?;
            // Check during both idle and busy streams. This connection owns
            // exactly one turn, and the stop is tagged with its persisted ACK.
            let now = Instant::now();
            if live.turn_started && !interrupted && now >= next_cancel_check {
                let cancel_requested = canceled();
                // Authority checks may yield. Give queued events a polling
                // interval after the check returns instead of checking again
                // for every frame when one check itself takes longer than POLL.
                next_cancel_check = Instant::now() + POLL;
                if cancel_requested {
                    if !self.process.is_alive() {
                        return Err(SendFailure::Hold(self.notifications.closed_code()));
                    }
                    self.process
                        .rpc
                        .call_with_timeout(
                            "turn/interrupt",
                            json!({"threadId":self.thread_id,"turnId":turn_id}),
                            deadline.min(ACK_TIMEOUT),
                        )
                        .map_err(|_| SendFailure::Hold("CODEX_PROPOSAL_INTERRUPT_UNCERTAIN"))?;
                    interrupted = true;
                }
            }
            let event = match self.notifications.recv_timeout(deadline.min(POLL)) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !self.process.is_alive() {
                        return Err(SendFailure::Hold(self.notifications.closed_code()));
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(SendFailure::Hold(self.notifications.closed_code()));
                }
            };
            if !live.turn_started && event["method"] != "turn/started" {
                startup(&event, &self.thread_id, &mut thread_started).map_err(|code| {
                    diagnose_rejected_notification(code, &event, &self.thread_id, Some(&turn_id));
                    SendFailure::Hold(code)
                })?;
                continue;
            }
            match live
                .accept(&event, &self.thread_id, &turn_id)
                .map_err(|code| {
                    diagnose_rejected_notification(code, &event, &self.thread_id, Some(&turn_id));
                    SendFailure::Hold(code)
                })? {
                Effect::Continue => {}
                Effect::Usage => persist_live_usage(&permit, &event).map_err(|_| {
                    let code = "CODEX_PROPOSAL_USAGE_NOT_PERSISTED";
                    diagnose_rejected_notification(code, &event, &self.thread_id, Some(&turn_id));
                    SendFailure::Hold(code)
                })?,
                Effect::Completed if !interrupted && !canceled() => {
                    self.notifications.check().map_err(SendFailure::Hold)?;
                    let terminal = &event["params"]["turn"];
                    let page = json!({"data":[{"id":turn_id,"status":terminal["status"],
                        "error":terminal["error"],"items":live.completed}]});
                    let Observation::Completed { proposal, .. } =
                        observe(&wire_binding, &self.thread_metadata, &page)
                            .map_err(SendFailure::Hold)?
                    else {
                        return Err(SendFailure::Hold(
                            "CODEX_PROPOSAL_NATIVE_TERMINAL_UNQUALIFIED",
                        ));
                    };
                    seal_live_usage(&permit, &event, proposal)
                        .map_err(|_| SendFailure::Hold("CODEX_PROPOSAL_USAGE_NOT_SEALED"))?;
                    return Ok(LiveProposal {
                        turn_id,
                        answer: proposal.into(),
                        permit,
                    });
                }
                Effect::Completed => return Err(SendFailure::Hold("CODEX_PROPOSAL_CANCELED")),
            }
        }
        Err(SendFailure::Hold("CODEX_PROPOSAL_EVENT_LIMIT"))
    }
}

fn has_native_skill_mention_candidate(text: &str) -> bool {
    // Necessary byte predicate shared by both text mention forms in pinned
    // upstream skills/src/mentions.rs. Conservatively keep environment names
    // rejected instead of copying native exception/selection heuristics.
    text.as_bytes().windows(2).any(|pair| {
        pair[0] == b'$' && (pair[1].is_ascii_alphanumeric() || b"_:-".contains(&pair[1]))
    })
}

fn has_empty_execution_environments(response: &Value) -> bool {
    response
        .pointer("/thread/environments")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
}

fn remaining(deadline: Instant) -> Result<Duration, &'static str> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|v| !v.is_zero())
        .ok_or(DEADLINE)
}

fn startup(event: &Value, thread: &str, started: &mut bool) -> Result<(), &'static str> {
    if event.get("id").is_some() || event.get("result").is_some() || event.get("error").is_some() {
        return Err(EVENT);
    }
    match event["method"].as_str() {
        Some("thread/status/changed") if event["params"]["threadId"] == thread => Ok(()),
        Some("thread/started") if !*started && event["params"]["thread"]["id"] == thread => {
            *started = true;
            Ok(())
        }
        _ => Err(EVENT),
    }
}

enum Effect {
    Continue,
    Usage,
    Completed,
}

fn advisory_notification_envelope(event: &Value) -> Result<(), &'static str> {
    let envelope = event.as_object().ok_or(EVENT)?;
    if envelope.contains_key("id")
        || envelope.contains_key("result")
        || envelope.contains_key("error")
        || event.get("jsonrpc").is_some_and(|value| value != "2.0")
        || serde_json::to_vec(event).map_or(true, |value| value.len() > MAX_FRAME_BYTES)
    {
        return Err(EVENT);
    }
    Ok(())
}

/// Keep a content-free diagnostic even when Runner must retain uncertain
/// delivery. Never log notification payloads, user text or reasoning content.
fn diagnose_rejected_notification(code: &str, event: &Value, thread: &str, turn: Option<&str>) {
    let method = event["method"]
        .as_str()
        .filter(|value| {
            value.len() <= 128
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/_-".contains(&b))
        })
        .unwrap_or("unclassified");
    let item_type = match event["params"]["item"]["type"].as_str() {
        Some("userMessage") => "userMessage",
        Some("reasoning") => "reasoning",
        Some("agentMessage") => "agentMessage",
        Some(_) => "other",
        None => "none",
    };
    eprintln!(
        "codex_proposal_notification_rejected={}",
        json!({
            "code":code, "method":method, "item_type":item_type,
            "thread_matches":event["params"]["threadId"] == thread,
            "turn_matches":turn.map(|turn| event["params"]["turnId"] == turn),
        })
    );
}

#[derive(Default)]
struct LiveItems {
    turn_started: bool,
    active: HashMap<String, String>,
    completed: Vec<Value>,
}

impl LiveItems {
    fn accept(&mut self, event: &Value, thread: &str, turn: &str) -> Result<Effect, &'static str> {
        #[cfg(test)]
        eprintln!(
            "codex_proposal_live_envelope={}",
            serde_json::json!({
                "method":event["method"], "thread_matches":event["params"]["threadId"] == thread,
                "turn_matches":event["params"]["turnId"] == turn,
                "item_type":event["params"]["item"]["type"],
                "parameter_keys":event["params"].as_object().map(|v| v.keys().collect::<Vec<_>>()),
            })
        );
        let params = &event["params"];
        let method = event["method"].as_str().ok_or(EVENT)?;
        if matches!(
            method,
            "account/rateLimits/updated" | "remoteControl/status/changed"
        ) {
            return Ok(Effect::Continue);
        }
        if params["threadId"] != thread {
            return Err(EVENT);
        }
        if method == "thread/status/changed" {
            return Ok(Effect::Continue);
        }
        if method == "turn/started" {
            if self.turn_started
                || params["turn"]["id"] != turn
                || params["turn"]["status"] != "inProgress"
            {
                return Err(EVENT);
            }
            self.turn_started = true;
            return Ok(Effect::Continue);
        }
        if !self.turn_started {
            return Err(EVENT);
        }
        if method == "thread/readState/changed" {
            advisory_notification_envelope(event)?;
            let state = params["readState"].as_object().ok_or(EVENT)?;
            if !state.get("revision").is_some_and(Value::is_string) {
                return Err(EVENT);
            }
            // Native read/unread metadata is advisory. A nullable/omitted
            // firstUnread is legal; a turn position must be our owned turn.
            if let Some(position) = state.get("firstUnread").filter(|value| !value.is_null()) {
                match position["type"].as_str() {
                    Some("threadStart") => {}
                    Some("turn") if position["turnId"] == turn => {}
                    _ => return Err(EVENT),
                }
            }
            return Ok(Effect::Continue);
        }
        if method == "turn/completed" {
            return if params["turn"]["id"] == turn && self.active.is_empty() {
                Ok(Effect::Completed)
            } else {
                Err(EVENT)
            };
        }
        if params["turnId"] != turn {
            return Err(EVENT);
        }
        match method {
            // The installed native schema defines metadata as any JsonValue,
            // including null. It is advisory data, never a verdict, permission,
            // usage counter, item or terminal. Identity and lifecycle checks
            // above still apply; malformed envelopes remain fail-closed.
            "turn/moderationMetadata" => {
                advisory_notification_envelope(event)?;
                if !params
                    .as_object()
                    .is_some_and(|params| params.contains_key("metadata"))
                {
                    return Err(EVENT);
                }
                Ok(Effect::Continue)
            }
            "thread/tokenUsage/updated" => Ok(Effect::Usage),
            "item/started" | "item/completed" => {
                let item = &params["item"];
                let id = item["id"]
                    .as_str()
                    .filter(|id| bounded_id(id))
                    .ok_or(EVENT)?;
                let kind = item["type"]
                    .as_str()
                    .filter(|v| matches!(*v, "userMessage" | "reasoning" | "agentMessage"))
                    .ok_or(EVENT)?;
                if method == "item/started" {
                    if self.completed.len() + self.active.len() >= super::MAX_ITEMS
                        || self.completed.iter().any(|item| item["id"] == id)
                        || self.active.insert(id.into(), kind.into()).is_some()
                    {
                        return Err(EVENT);
                    }
                } else {
                    if self.active.remove(id).as_deref() != Some(kind) {
                        return Err(EVENT);
                    }
                    self.completed.push(item.clone());
                }
                Ok(Effect::Continue)
            }
            "item/agentMessage/delta"
            | "item/reasoning/summaryTextDelta"
            | "item/reasoning/summaryPartAdded"
            | "item/reasoning/textDelta" => {
                let id = params["itemId"].as_str().ok_or(EVENT)?;
                let kind = if method == "item/agentMessage/delta" {
                    "agentMessage"
                } else {
                    "reasoning"
                };
                if self.active.get(id).map(String::as_str) != Some(kind) {
                    return Err(EVENT);
                }
                Ok(Effect::Continue)
            }
            _ => Err(EVENT),
        }
    }
}

#[cfg(test)]
mod tests;
