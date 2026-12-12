//! Shared Codex transport for Workflow and claimed AgentRun. Never reads personal config.
use crate::runtime::codex_native_events;
use crate::runtime::process;
use serde_json::Value;
use std::{
    error::Error,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
const RUNTIME_OUTPUT_LIMIT: usize = 64 * 1024;
#[cfg(all(test, windows))]
thread_local! {
    pub(crate) static AFTER_ROOT_EXIT: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct CodexOutcome {
    pub text: String,
    pub session_id: String,
    pub usage: Option<crate::agent_core_contracts::LocalRunUsage>,
    pub version: String,
    pub usage_receipt: Value,
    pub execution_provenance: Option<Value>,
}
pub(crate) fn execute(
    command: &mut Command,
    prompt: &str,
    result_path: &std::path::Path,
    timeout_seconds: u64,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    shutdown_limit: std::time::Duration,
    run_id: &str,
    resume_session: &str,
) -> Result<CodexOutcome, Box<dyn Error>> {
    if is_canceled()? {
        return Err("Codex execution was canceled before launch".into());
    }
    let meter = crate::runtime::codex_usage::Meter::begin(
        &crate::runtime::codex_usage::default_root(),
        run_id,
        resume_session,
    )?;
    if let Some(receipt) = meter.receipt()? {
        return Err(Box::new(crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
            message:"Codex receipt recovered; prior business completion is unknown; refusing duplicate provider execution".into(),
            report:None,usage:crate::runtime::codex_usage::increment(&receipt),
            provenance:Some(serde_json::json!({"provider":"personal.codex","receipt_recovery_only":true,"usage_receipt":receipt})),
        }));
    }
    process::remove_file_if_present(result_path);
    command.stdin(Stdio::from(
        process::prompt_input(prompt)
            .map_err(|e| format!("Codex input preparation failed: {e}"))?,
    ));
    let journal = std::sync::Arc::new(std::sync::Mutex::new(codex_native_events::Journal::begin(
        &crate::runtime::codex_usage::default_root(),
        run_id,
        resume_session,
    )?));
    let (mut child, tree) = crate::runtime::owned_tree::OwnedTree::spawn(command)
        .map_err(|e| format!("Codex owned process launch failed: {e}"))?;
    // Host launch facts only: never serialize prompt arguments or environment.
    // This is a historical direct-child observation, not a live process sample.
    let host_process = serde_json::json!({
        "schema_version":"native_host_process.v1", "source":"host_owned_spawn",
        "executor_identity":run_id, "pid":child.id(), "parent_pid":std::process::id(),
        "launched_program":command.get_program().to_string_lossy(),
        "observed_at":chrono::Utc::now().to_rfc3339(),
        "live_now_proven":false, "descendant_tree_proven":false,
    });
    let completion = std::sync::Arc::new(std::sync::Mutex::new(CodexCompletion::default()));
    let observed = completion.clone();
    let observed_journal = journal.clone();
    let output_progress = std::sync::Arc::new(AtomicU64::new(0));
    let observed_progress = output_progress.clone();
    let stdout = child.stdout.take().map(|pipe| {
        process::capture_runtime_output_typed(pipe, true, move |reader| {
            // Parse and validate outside the completion mutex. Large tool records
            // cannot block the supervisor's cancellation/timeout checks on this lock.
            let mut digest = codex_native_events::DigestReader::new(reader);
            let event = CodexProtocolEvent::read(&mut digest)?;
            let observation = event.native_observation(digest.finish());
            observed_journal
                .lock()
                .map_err(|_| process::CaptureIssue::new(process::CaptureFailureKind::ObserverLock))?
                .append(observation)
                .map_err(|_| {
                    process::CaptureIssue::new(process::CaptureFailureKind::ObserverRejected)
                })?;
            observed
                .lock()
                .map(|mut state| state.observe_event(event))
                .map_err(|_| {
                    process::CaptureIssue::new(process::CaptureFailureKind::ObserverLock)
                })?;
            observed_progress.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
    });
    let stderr = child
        .stderr
        .take()
        .map(|pipe| process::capture_runtime_output(pipe, false, |_| true));
    let result = (|| -> Result<CodexOutcome, Box<dyn Error>> {
        let started = std::time::Instant::now();
        let timeout = bounded_codex_timeout(
            timeout_seconds,
            std::env::var("HIMIND_CODEX_TIMEOUT_SECONDS")
                .ok()
                .as_deref(),
        );
        let status = loop {
            // Cancellation has precedence over an exit/final observed on the
            // same poll. A cancellation-read error also cleans up the child.
            match is_canceled() {
                Ok(false) => {}
                result => {
                    tree.terminate(&mut child)?;
                    result?;
                    return Err("Codex workflow runtime execution was canceled".into());
                }
            }
            if let Some(status) = child.try_wait()? {
                break Ok(status);
            }
            let terminal_at = completion
                .lock()
                .map_err(|_| "Codex completion lock poisoned")?
                .terminal_at;
            if terminal_at.is_some_and(|at| at.elapsed() >= shutdown_limit) {
                tree.terminate(&mut child)?;
                break Err(
                    "Codex reported a terminal turn but did not exit within the shutdown deadline"
                        .to_string(),
                );
            }
            if started.elapsed() >= std::time::Duration::from_secs(timeout) {
                tree.terminate(&mut child)?;
                break Err(format!("Codex workflow runtime execution exceeded {timeout} seconds and was terminated"));
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        #[cfg(all(test, windows))]
        if status.is_ok() {
            AFTER_ROOT_EXIT.with(|hook| {
                if let Some(hook) = hook.borrow_mut().as_mut() {
                    hook();
                }
            });
        }
        // Give the readers a short grace before querying whether the owned
        // Job still has a descendant that may hold an inherited pipe.
        let drain_started = std::time::Instant::now();
        while status.is_ok()
            && (stdout.as_ref().is_some_and(|p| !p.finished())
                || stderr.as_ref().is_some_and(|p| !p.finished()))
        {
            if is_canceled()? {
                return Err("Codex workflow runtime execution was canceled".into());
            }
            if drain_started.elapsed() >= std::time::Duration::from_millis(500) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let clean_before_cleanup = !stdout.as_ref().is_some_and(|p| !p.finished())
            && !stderr.as_ref().is_some_and(|p| !p.finished());
        // Query before cleanup: EOF caused by killing a surviving writer must
        // not turn an incomplete provider shutdown into business success.
        let surviving_members = if status.is_ok() {
            tree.has_active_processes()
        } else {
            Ok(false)
        };
        drop(tree);
        // A cleanly exited tree can leave complete records buffered in the
        // pipe. While durable progress continues, use the remaining execution
        // budget to read them. Retain the short deadline when a writer may
        // still be alive or the reader stops making progress.
        let drain_limit = if status.as_ref().is_ok_and(|status| status.success())
            && matches!(&surviving_members, Ok(false))
        {
            Duration::from_secs(timeout)
                .saturating_sub(started.elapsed())
                .max(Duration::from_secs(2))
        } else {
            Duration::from_secs(2)
        };
        let mut last_progress = (output_progress.load(Ordering::Relaxed), drain_started);
        while stdout.as_ref().is_some_and(|p| !p.finished())
            || stderr.as_ref().is_some_and(|p| !p.finished())
        {
            if is_canceled()? {
                return Err("Codex workflow runtime execution was canceled".into());
            }
            let count = output_progress.load(Ordering::Relaxed);
            if count != last_progress.0 {
                last_progress = (count, Instant::now());
            }
            if drain_started.elapsed() >= drain_limit
                || last_progress.1.elapsed() >= Duration::from_secs(2)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if is_canceled()? {
            return Err("Codex workflow runtime execution was canceled".into());
        }
        let stdout = stdout.map(|p| p.finish()).transpose();
        let stderr = stderr.map(|p| p.finish()).transpose();
        // Capture text stays in memory. Persist a fixed category only; this
        // is diagnostic evidence, never proof that provider execution is safe to retry.
        let stderr_class = match &stderr {
            Ok(Some(text)) => codex_stderr_class(text),
            Ok(None) => "not_captured",
            Err(_) => "capture_failed",
        };
        let stderr_diagnostic = stderr
            .as_ref()
            .ok()
            .and_then(Option::as_deref)
            .map(codex_stderr_diagnostic);
        // Snapshot fixed event kinds and booleans only. Never include the CLI
        // error message, prompt, raw output, credentials or final text.
        let diagnostics = completion
            .lock()
            .map_err(|_| "Codex completion lock poisoned")?
            .diagnostics();
        let exit_code = status.as_ref().ok().and_then(|status| status.code());
        let failure = |message: String| -> Box<dyn Error> {
            // Retain a complete negative report as evidence, never as success.
            let report = read_codex_final(&result_path)
                .ok()
                .and_then(|text| {
                    let raw = text.trim();
                    crate::workflow::parse_runtime_payload(raw)
                })
                .filter(|report| report.get("passed").and_then(Value::as_bool) == Some(false));
            Box::new(crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
                provenance: completion.lock().ok().map(|state| {
                    serde_json::json!({
                        "provider":"personal.codex","session_id":state.session_id,
                        "exit_code":exit_code,
                        "cost_status":"unknown","model_source":"personal_cli_config",
                        "completion":state.completed,"failed":state.failed,
                        "stderr_class":stderr_class,
                        "stderr_diagnostic":stderr_diagnostic,
                    })
                }),
                message: format!("{message} ({diagnostics}; stderr_class={stderr_class})"),
                report,
                usage: completion.lock().ok().and_then(|state| state.usage.clone()),
            })
        };
        let status = status.map_err(&failure)?;
        if !status.success() {
            return Err(failure(format!(
                "Codex runtime step failed (exit={})",
                status.code().unwrap_or(-1)
            )));
        }
        if surviving_members
            .map_err(|e| failure(format!("Codex owned shutdown could not be verified: {e}")))?
            && !clean_before_cleanup
        {
            return Err(failure("Codex output drain deadline cannot establish clean EOF: owned descendants survived root exit and were terminated".into()));
        }
        // Both pipes must reach EOF cleanly. A surviving writer or truncated
        // capture cannot be accepted merely because the root exited zero.
        stdout.map_err(|e| failure(format!("Codex stdout: {e}")))?;
        stderr.map_err(|e| failure(format!("Codex stderr: {e}")))?;
        let text = read_codex_final(&result_path).map_err(|e| failure(e.to_string()))?;
        let state = completion
            .lock()
            .map_err(|_| "Codex completion lock poisoned")?;
        if state.session_id.is_empty()
            || state.failed
            || !state.completed
            || state.final_message.as_deref().map(str::trim) != Some(text.trim())
        {
            drop(state);
            return Err(failure(
                "Codex final file is not bound to a complete agent_message and turn.completed"
                    .into(),
            ));
        }
        // Preserve passed=false in the output. Mission/verification policy
        // decides its business meaning; it is never replaced with true.
        if is_canceled()? {
            return Err("Codex workflow runtime execution was canceled".into());
        }
        Ok(CodexOutcome {
            text: text.trim().to_owned(),
            session_id: state.session_id.clone(),
            usage: None,
            version: String::new(),
            usage_receipt: Value::Null,
            execution_provenance: None,
        })
    })();
    if result.is_err() && child.try_wait().ok().flatten().is_none() {
        // The closure has already dropped its owned Job, including on early
        // error. Reap only this retained root handle; never run an unbounded
        // PID-enumerating external command after the runtime deadline.
        let _ = child.kill();
        let _ = child.wait();
    }
    let result = result.map_err(|error| {
        if error.is::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>() {
            return error;
        }
        // Cancellation and pipe/discovery errors can occur before the normal
        // terminal branch; retain any already observed session/token snapshot.
        let state = completion.lock().ok();
        Box::new(crate::runtime::deepseek_harness::WorkflowRuntimeFailure {
            message: error.to_string(),
            report: None,
            usage: state.as_ref().and_then(|state| state.usage.clone()),
            provenance: state.as_ref().map(|state| {
                serde_json::json!({
                    "provider":"personal.codex","session_id":state.session_id,
                    "exit_code":child.try_wait().ok().flatten().and_then(|status|status.code()),
                    "cost_status":"unknown","model_source":"personal_cli_config",
                })
            }),
        }) as Box<dyn Error>
    });
    let state = completion
        .lock()
        .map_err(|_| "Codex usage completion lock poisoned")?;
    let receipt = meter.settle(&state.session_id, state.raw_usage.as_ref())?;
    let usage = crate::runtime::codex_usage::increment(&receipt);
    let native_events = journal
        .lock()
        .map_err(|_| "Codex native event journal lock poisoned")?
        .summary();
    result
        .map(|mut outcome| {
            outcome.usage = usage.clone();
            outcome.usage_receipt = receipt.clone();
            outcome.execution_provenance =
                Some(serde_json::json!({"native_events":native_events.clone(),"host_process":host_process.clone()}));
            outcome
        })
        .map_err(|error| {
            let message = error.to_string();
            if let Ok(mut failure) =
                error.downcast::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>()
            {
                failure.usage = usage;
                let provenance = failure
                    .provenance
                    .get_or_insert_with(|| serde_json::json!({}));
                provenance["usage_receipt"] = receipt;
                provenance["native_events"] = native_events;
                provenance["host_process"] = host_process;
                failure as Box<dyn Error>
            } else {
                message.into()
            }
        })
}

fn bounded_codex_timeout(requested: u64, environment: Option<&str>) -> u64 {
    environment
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(|seconds| seconds.min(requested))
        .unwrap_or(requested)
}

#[derive(Default)]
pub(crate) struct CodexCompletion {
    pub(crate) final_message: Option<String>,
    pub(crate) completed: bool,
    pub(crate) terminal_at: Option<std::time::Instant>,
    pub(crate) failed: bool,
    pub(crate) error_notifications: u64,
    pub(crate) terminal_event: Option<&'static str>,
    pub(crate) error_class: Option<&'static str>,
    session_id: String,
    usage: Option<crate::agent_core_contracts::LocalRunUsage>,
    raw_usage: Option<crate::runtime::codex_usage::Counters>,
}

// Deserialize only control fields. serde skips tool output with IgnoredAny, so
// a multi-megabyte aggregated_output is validated without copying it into Value.
#[derive(serde::Deserialize)]
pub(crate) struct CodexProtocolEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, deserialize_with = "deserialize_protocol_optional_object")]
    item: Option<CodexProtocolItem>,
    message: Option<String>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    usage: Option<CodexTokenUsage>,
    #[serde(default, deserialize_with = "deserialize_protocol_optional_object")]
    error: Option<CodexProtocolError>,
}

fn deserialize_protocol_object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a protocol JSON object")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_map(Object(std::marker::PhantomData))
}

fn deserialize_protocol_optional_object<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    struct Optional<T>(std::marker::PhantomData<T>);
    impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for Optional<T> {
        type Value = Option<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an optional protocol JSON object")
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            deserialize_protocol_object(d).map(Some)
        }
    }
    deserializer.deserialize_option(Optional(std::marker::PhantomData))
}

impl CodexProtocolEvent {
    pub(crate) fn read(reader: &mut dyn std::io::Read) -> Result<Self, process::CaptureIssue> {
        let mut deserializer = serde_json::Deserializer::from_reader(reader);
        let event =
            deserialize_protocol_object(&mut deserializer).map_err(process::CaptureIssue::json)?;
        deserializer.end().map_err(process::CaptureIssue::json)?;
        Ok(event)
    }

    fn native_observation(
        &self,
        record: codex_native_events::ContentDigest,
    ) -> codex_native_events::Observation {
        let item = self.item.as_ref();
        codex_native_events::Observation {
            event_kind: codex_native_events::EventKind::from_protocol(&self.kind),
            item_kind: item.map(|item| codex_native_events::ItemKind::from_protocol(&item.kind)),
            status: item
                .and_then(|item| item.status.as_deref())
                .map(codex_native_events::ItemStatus::from_protocol),
            native_thread_id: codex_native_events::native_identifier(self.thread_id.as_deref()),
            native_turn_id: codex_native_events::native_identifier(self.turn_id.as_deref()),
            native_item_id: codex_native_events::native_identifier(
                item.and_then(|item| item.id.as_deref()),
            ),
            exit_code: item.and_then(|item| item.exit_code),
            command: item.and_then(|item| item.command.clone()),
            record,
        }
    }
}

#[derive(serde::Deserialize)]
struct CodexProtocolItem {
    #[serde(rename = "type")]
    kind: String,
    phase: Option<String>,
    text: Option<String>,
    id: Option<String>,
    status: Option<String>,
    exit_code: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_command_digest")]
    command: Option<codex_native_events::ContentDigest>,
}

fn deserialize_command_digest<'de, D>(
    deserializer: D,
) -> Result<Option<codex_native_events::ContentDigest>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let command = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    command
        .map(|command| {
            if command.len() > RUNTIME_OUTPUT_LIMIT {
                return Err(serde::de::Error::custom(
                    "native command exceeds metadata input limit",
                ));
            }
            Ok(codex_native_events::ContentDigest::of(command.as_bytes()))
        })
        .transpose()
}

#[derive(serde::Deserialize)]
struct CodexProtocolError {
    message: Option<String>,
}

pub(crate) fn codex_error_class(message: &str) -> &'static str {
    // Persist fixed categories only: upstream messages can contain credentials,
    // prompts and URLs. Never forward their arbitrary text to runtime events.
    let message = message.to_ascii_lowercase();
    let status = |code| {
        message.contains(&format!("status {code}")) || message.contains(&format!("http {code}"))
    };
    if status(503) {
        "upstream_service_unavailable"
    } else if status(502) || status(504) {
        "upstream_gateway_error"
    } else if status(429) || message.contains("rate limit") {
        "rate_limited"
    } else if status(401) || status(403) || message.contains("unauthorized") {
        "authentication_or_access"
    } else if message.contains("stream") {
        "response_stream"
    } else if message.contains("connect") || message.contains("network") {
        "connection"
    } else {
        "unclassified"
    }
}

// Deliberately return fixed labels only. Never store stderr, unknown field
// names, request URLs, prompts or credentials in persisted runtime evidence.
fn codex_stderr_class(stderr: &str) -> &'static str {
    let stderr = stderr.trim().to_ascii_lowercase();
    if stderr.is_empty() {
        "empty"
    } else if stderr.contains("error loading config")
        || stderr.contains("unknown config key")
        || (stderr.contains("unknown field") && stderr.contains("config"))
        || (stderr.contains("strict-config")
            && (stderr.contains("unrecognized") || stderr.contains("unknown")))
    {
        "configuration"
    } else if stderr.contains("unexpected argument") || stderr.contains("unrecognized subcommand") {
        "cli_arguments"
    } else if stderr.contains("no prompt provided") {
        "stdin_empty"
    } else if stderr.contains("failed to read prompt from stdin") {
        "stdin_read"
    } else if stderr.contains("failed to read output schema file")
        || (stderr.contains("output schema file") && stderr.contains("is not valid json"))
    {
        "output_schema"
    } else if stderr.contains("failed to open last message file") {
        "output_file"
    } else if stderr.contains("failed to initialize in-process app-server client") {
        "app_server_startup"
    } else if stderr.contains("windows sandbox")
        || stderr.contains("sandbox setup")
        || stderr.contains("sandbox is not configured")
    {
        "sandbox_setup"
    } else {
        codex_error_class(&stderr)
    }
}

fn codex_stderr_diagnostic(stderr: &str) -> Value {
    use sha2::Digest;
    // Fingerprint only the bounded text returned by the capture layer, not the
    // raw stream. This lets local no-inference diagnostics identify the same
    // failure without retaining arbitrary private stderr or authorizing retry.
    serde_json::json!({
        "capture_scope":"bounded_utf8_text",
        "bytes":stderr.len(),
        "sha256":format!("{:x}", sha2::Sha256::digest(stderr.as_bytes())),
    })
}

impl CodexCompletion {
    #[cfg(test)]
    pub(crate) fn observe(&mut self, line: &[u8]) {
        assert!(self.observe_reader(&mut &line[..]));
    }

    pub(crate) fn observe_reader(&mut self, reader: &mut dyn std::io::Read) -> bool {
        let Ok(event) = CodexProtocolEvent::read(reader) else {
            return false;
        };
        self.observe_event(event);
        true
    }

    fn observe_event(&mut self, event: CodexProtocolEvent) {
        match event.kind.as_str() {
            "thread.started" => {
                if let Some(id) = event.thread_id.filter(|id| {
                    !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
                }) {
                    self.session_id = id;
                } else {
                    self.failed = true;
                }
            }
            "turn.started" => {
                // One CLI exec is one turn. A second turn after a terminal
                // signal cannot erase failure or replace the completed final.
                if self.completed || self.terminal_at.is_some() {
                    self.failed = true;
                } else {
                    self.final_message = None;
                }
            }
            "item.completed"
                if event
                    .item
                    .as_ref()
                    .is_some_and(|item| item.kind == "agent_message") =>
            {
                let item = event.item.unwrap();
                if !self.completed
                    && self.terminal_at.is_none()
                    && item
                        .phase
                        .as_deref()
                        .is_none_or(|phase| phase == "final_answer")
                {
                    self.final_message = item.text.filter(|text| {
                        !text.trim().is_empty() && text.len() <= RUNTIME_OUTPUT_LIMIT
                    });
                }
            }
            "turn.completed" => {
                if self.completed {
                    self.failed = true;
                }
                self.raw_usage = event
                    .usage
                    .map(|usage| crate::runtime::codex_usage::Counters {
                        input_tokens: usage.input_tokens,
                        output_tokens: usage.output_tokens,
                        cached_input_tokens: usage.cached_input_tokens,
                        reasoning_output_tokens: usage.reasoning_output_tokens,
                    });
                self.completed = true;
                // Only a completed turn already bound to its agent final starts
                // shutdown. A bare completion cannot borrow a later message.
                if !self.failed && self.final_message.is_some() {
                    self.terminal_at.get_or_insert_with(std::time::Instant::now);
                    self.terminal_event.get_or_insert("turn.completed");
                }
            }
            "turn.failed" => {
                self.failed = true;
                self.terminal_at.get_or_insert_with(std::time::Instant::now);
                self.terminal_event = Some("turn.failed");
                if let Some(message) = event.error.and_then(|error| error.message) {
                    self.error_class = Some(codex_error_class(&message));
                }
            }
            // Codex emits type:error while reconnecting, before continuing the
            // same turn. Its message is diagnostic, not a terminal protocol
            // signal. Do not store arbitrary text (it may contain secrets).
            "error" => {
                self.error_notifications = self.error_notifications.saturating_add(1);
                if let Some(message) = event.message {
                    self.error_class = Some(codex_error_class(&message));
                }
            }
            _ => {}
        }
    }

    pub(crate) fn diagnostics(&self) -> String {
        format!("cli_error_event={}; error_notifications={}; terminal_event={}; completed={}; final_observed={}; failed={}; error_class={}",
            if self.error_notifications == 0 { "none" } else { "error" }, self.error_notifications,
            self.terminal_event.unwrap_or("none"), self.completed, self.final_message.is_some(), self.failed, self.error_class.unwrap_or("none"))
    }
}

#[derive(serde::Deserialize)]
struct CodexTokenUsage {
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: Option<u64>,
    reasoning_output_tokens: Option<u64>,
}

fn read_codex_final(path: &std::path::Path) -> Result<String, Box<dyn Error>> {
    if std::fs::metadata(path)?.len() > RUNTIME_OUTPUT_LIMIT as u64 {
        return Err("Codex final file exceeded the output limit".into());
    }
    let text = std::fs::read_to_string(path)?;
    if text.trim().is_empty() {
        return Err("Codex final file is empty".into());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_environment_timeout_can_only_shorten_the_admitted_budget() {
        for (environment, expected) in [
            (None, 30),
            (Some("5"), 5),
            (Some("300"), 30),
            (Some("0"), 30),
            (Some("invalid"), 30),
        ] {
            assert_eq!(bounded_codex_timeout(30, environment), expected);
        }
        assert_eq!(bounded_codex_timeout(0, Some("300")), 0);
    }

    #[test]
    fn native_codex_protocol_projection_preserves_tool_exit_and_hashes_private_command() {
        let raw=br#"{"type":"item.completed","thread_id":"thread-1","turn_id":"turn-1","item":{"id":"item_1","type":"command_execution","command":"node --test --private=fixture-private-secret","aggregated_output":"fixture-private-output","status":"completed","exit_code":7},"private":"fixture-private-field"}"#;
        let mut input = raw.as_slice();
        let mut digest = codex_native_events::DigestReader::new(&mut input);
        let event = CodexProtocolEvent::read(&mut digest).unwrap();
        let observation = event.native_observation(digest.finish());
        assert_eq!(observation.exit_code, Some(7));
        assert_eq!(
            observation.item_kind,
            Some(codex_native_events::ItemKind::CommandExecution)
        );
        assert_eq!(
            observation.command,
            Some(codex_native_events::ContentDigest::of(
                b"node --test --private=fixture-private-secret"
            ))
        );
        assert_eq!(
            observation.record,
            codex_native_events::ContentDigest::of(raw)
        );
        let stored = serde_json::to_string(&observation).unwrap();
        assert!(!stored.contains("fixture-private"));
        assert_eq!(observation.native_item_id.as_deref(), Some("item_1"));
    }

    #[test]
    fn native_codex_protocol_projection_maps_unknown_labels_without_raw_text() {
        let raw=br#"{"type":"fixture-private-kind","item":{"type":"fixture-private-tool","status":"fixture-private-status","id":"bad secret"}}"#;
        let event = CodexProtocolEvent::read(&mut raw.as_slice()).unwrap();
        let observation = event.native_observation(codex_native_events::ContentDigest::of(raw));
        assert_eq!(
            observation.event_kind,
            codex_native_events::EventKind::Other
        );
        assert_eq!(
            observation.item_kind,
            Some(codex_native_events::ItemKind::Other)
        );
        assert_eq!(observation.native_item_id, None);
        assert!(!serde_json::to_string(&observation)
            .unwrap()
            .contains("private"));
    }

    #[test]
    fn native_tool_item_events_never_settle_the_host_workflow_step() {
        // RuntimeEventType::ToolCompleted/Error are outer Runner facts used by
        // uncertain-delivery reconciliation. Native item completion is only an
        // observation; it must never masquerade as an entire attempt's result.
        let mut completion = CodexCompletion::default();
        for raw in [
            r#"{"type":"item.completed","item":{"type":"command_execution","exit_code":0}}"#,
            r#"{"type":"item.completed","item":{"type":"command_execution","exit_code":7}}"#,
            r#"{"type":"item.completed","item":{"type":"error","text":"fixture error"}}"#,
            r#"{"type":"error","message":"fixture transient error"}"#,
        ] {
            let event = CodexProtocolEvent::read(&mut raw.as_bytes()).unwrap();
            completion.observe_event(event);
            assert!(!completion.completed);
            assert!(completion.terminal_at.is_none());
            assert!(!completion.failed);
        }
    }

    #[test]
    fn codex_stderr_reports_fixed_categories_without_private_text() {
        for (stderr, expected) in [
            ("", "empty"),
            (
                "Error loading configuration: unknown field private-secret",
                "configuration",
            ),
            (
                "strict-config rejected unknown private-secret",
                "configuration",
            ),
            ("error: unexpected argument private-secret", "cli_arguments"),
            ("No prompt provided via stdin.", "stdin_empty"),
            (
                "Failed to read prompt from stdin: private-secret",
                "stdin_read",
            ),
            (
                "Failed to read output schema file private-secret",
                "output_schema",
            ),
            (
                "Output schema file private-secret is not valid JSON",
                "output_schema",
            ),
            (
                "Failed to open last message file private-secret",
                "output_file",
            ),
            (
                "failed to initialize in-process app-server client: private-secret",
                "app_server_startup",
            ),
            (
                "Windows sandbox setup failed private-secret",
                "sandbox_setup",
            ),
            ("HTTP 401 private-secret", "authentication_or_access"),
            ("HTTP 503 private-secret", "upstream_service_unavailable"),
            ("private-secret", "unclassified"),
        ] {
            let class = codex_stderr_class(stderr);
            assert_eq!(class, expected);
            assert!(!class.contains("private-secret"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn codex_stderr_child_failure_is_persisted_without_raw_text_or_redelivery() {
        let _lock = crate::store::paths::test_env_lock();
        for (case, expected) in [
            ("stderr_config_failure", "configuration"),
            ("stderr_auth_failure", "authentication_or_access"),
            ("stderr_stdin_failure", "stdin_empty"),
            ("stderr_schema_failure", "output_schema"),
            ("stderr_output_failure", "output_file"),
            ("stderr_unknown_failure", "unclassified"),
            ("stderr_empty_failure", "empty"),
        ] {
            let env = process::codex_test_support::Environment::new();
            env.case(&serde_json::json!({(case): true}));
            let result_path = env.root.join("final.txt");
            let mut invoke = || {
                let mut command =
                    process::hidden_command(std::env::var_os("HIMIND_CODEX_EXECUTABLE").unwrap());
                command
                    .current_dir(&env.root)
                    .arg("exec")
                    .arg("-o")
                    .arg(&result_path)
                    .arg("-")
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                execute(
                    &mut command,
                    "private-prompt",
                    &result_path,
                    5,
                    &|| Ok(false),
                    std::time::Duration::from_millis(250),
                    "stderr-diagnostic-once",
                    "",
                )
            };
            let error = invoke().err().expect("fixture must fail");
            let error = error
                .downcast::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>()
                .expect("transport must retain runtime provenance");
            let provenance = error.provenance.as_ref().unwrap();
            assert_eq!(provenance["stderr_class"], expected);
            assert_eq!(provenance["exit_code"], 1);
            assert_eq!(provenance["session_id"], "");
            assert_eq!(provenance["completion"], false);
            let diagnostic = &provenance["stderr_diagnostic"];
            assert_eq!(diagnostic["capture_scope"], "bounded_utf8_text");
            let fingerprint = diagnostic["sha256"].as_str().unwrap();
            assert_eq!(fingerprint.len(), 64);
            assert!(fingerprint.bytes().all(|b| b.is_ascii_hexdigit()));
            assert_eq!(
                diagnostic["bytes"].as_u64().unwrap() == 0,
                expected == "empty"
            );
            if case == "stderr_stdin_failure" {
                assert_eq!(diagnostic["bytes"], 30);
                assert_eq!(
                    fingerprint,
                    "9d207bb1613f71b10fdfdc9e0bcc9c191d8f6d7084780e5d21c86e2e7af396d4"
                );
            }
            let persisted = format!(
                "{} {}",
                error.message,
                serde_json::to_string(provenance).unwrap()
            );
            assert!(!persisted.contains("fixture-private-secret"));
            assert!(!persisted.contains("private-prompt"));
            assert!(!result_path.exists());
            // Diagnostics must not turn an uncertain failed attempt into a
            // retry. The durable receipt still blocks a second child call.
            let replay = invoke().err().expect("same run must not redeliver");
            assert!(replay
                .to_string()
                .contains("refusing duplicate provider execution"));
            assert_eq!(
                std::fs::read_to_string(env.root.join("provider.invocations"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
        }
    }

    #[test]
    fn codex_parser_reports_fixed_failure_categories_without_private_text() {
        use crate::runtime::process::CaptureFailureKind;
        for (line, expected) in [
            (
                r#"{"type":"turn.completed","ignored": invalid}"#,
                CaptureFailureKind::JsonSyntax,
            ),
            (
                r#"{"type":"turn.completed","item":"fixture-private-secret"}"#,
                CaptureFailureKind::JsonSchema,
            ),
            (r#"{"type":"turn.completed""#, CaptureFailureKind::JsonEof),
        ] {
            let issue = match CodexProtocolEvent::read(&mut line.as_bytes()) {
                Ok(_) => panic!("invalid record accepted"),
                Err(issue) => issue,
            };
            assert_eq!(issue.kind, expected);
            assert!(!issue.to_string().contains("fixture-private-secret"));
        }
        assert!(CodexProtocolEvent::read(&mut br#"{"type":"turn.completed"}"#.as_slice()).is_ok());
    }
}
