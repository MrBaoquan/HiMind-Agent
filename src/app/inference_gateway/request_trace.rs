//! Bounded, payload-free facts for one logical gateway request. An admitted
//! attempt is not proof that a provider received or charged for a request.
use super::request_policy::{FailureClass, StopReason, DEFAULT_MAX_ATTEMPTS};
use super::service_admission::Denied;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const MAX_EVENTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct RouteKey(String);

impl RouteKey {
    pub(super) fn new(identity: &str) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"gateway-trace-route-v1\0");
        hash.update((identity.len() as u64).to_le_bytes());
        hash.update(identity.as_bytes());
        Self(format!("{:x}", hash.finalize()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "reason", rename_all = "snake_case")]
pub(super) enum Error {
    Transport(FailureClass),
    Stopped(StopReason),
    ServiceBusy(Denied),
    MissingScope,
    Downstream,
    Unavailable,
    CircuitUnavailable,
    PayloadTooLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "reason", rename_all = "snake_case")]
pub(super) enum Admission {
    Admitted,
    Denied(Denied),
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Decision {
    RouteSelected {
        route: RouteKey,
    },
    RouteCooling {
        route: RouteKey,
    },
    ServiceAdmission {
        route: Option<RouteKey>,
        queued: bool,
        wait_ms: u64,
        result: Admission,
    },
    RetryWait {
        delay_ms: u64,
        permitted: bool,
    },
    Stopped {
        error: Error,
    },
}

#[derive(Debug, Clone, Serialize)]
struct Event {
    at_ms: u64,
    #[serde(flatten)]
    decision: Decision,
}

#[derive(Debug, Clone, Serialize)]
struct Attempt {
    number: usize,
    route: Option<RouteKey>,
    admitted_ms: u64,
    headers_elapsed_ms: Option<u64>,
    status: Option<u16>,
    http_failure: Option<FailureClass>,
    error: Option<Error>,
    body_bytes_received: u64,
    first_body_byte_elapsed_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Unrecorded,
    Completed,
    Rejected,
    DeliveryFailed,
    Cancelled,
    Deadline,
    Panicked,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Trace {
    schema: u8,
    request_id: String,
    #[serde(skip)]
    started: Instant,
    #[serde(skip)]
    selected: Option<RouteKey>,
    attempts: Vec<Attempt>,
    events: Vec<Event>,
    omitted_attempts: u64,
    omitted_events: u64,
    status: Option<u16>,
    last_upstream_status: Option<u16>,
    downstream: super::downstream::Snapshot,
    outcome: Outcome,
    elapsed_ms: u64,
    collection_losses: u64,
    first_upstream_body_byte_ms: Option<u64>,
    ttft_ms: Option<u64>,
    buffered_response_complete_ms: Option<u64>,
    #[serde(skip)]
    conversation: Option<super::conversation_timing::Observation>,
}

pub(super) fn millis(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

impl Trace {
    pub(super) fn new(started: Instant) -> Self {
        Self::with_id(started, super::new_request_id())
    }

    fn with_id(started: Instant, request_id: String) -> Self {
        Self {
            schema: 1,
            request_id,
            started,
            selected: None,
            attempts: Vec::with_capacity(DEFAULT_MAX_ATTEMPTS),
            events: Vec::with_capacity(MAX_EVENTS),
            omitted_attempts: 0,
            omitted_events: 0,
            status: None,
            last_upstream_status: None,
            downstream: super::downstream::Snapshot::default(),
            outcome: Outcome::Unrecorded,
            elapsed_ms: 0,
            collection_losses: 0,
            first_upstream_body_byte_ms: None,
            ttft_ms: None,
            buffered_response_complete_ms: None,
            conversation: None,
        }
    }

    pub(super) fn collection_losses(&self) -> u64 {
        self.collection_losses
    }

    pub(super) fn request_id(&self) -> String {
        self.request_id.clone()
    }

    pub(super) fn observe_conversation(
        &mut self,
        observation: super::conversation_timing::Observation,
    ) {
        self.conversation = Some(observation);
    }

    pub(super) fn conversation_sample(&self) -> Option<super::conversation_timing::Sample> {
        if self.outcome != Outcome::Completed
            || self.status != Some(200)
            || self.collection_losses > 0
            || self.omitted_attempts > 0
        {
            return None;
        }
        let [attempt] = self.attempts.as_slice() else {
            return None;
        };
        if attempt.status != Some(200) || attempt.error.is_some() {
            return None;
        }
        self.conversation
            .as_ref()?
            .finish(&self.request_id, attempt.admitted_ms)
    }

    pub(super) fn route(&mut self, identity: &str, cooling: bool) {
        let route = RouteKey::new(identity);
        if cooling {
            self.event(Decision::RouteCooling { route });
        } else {
            self.selected = Some(route.clone());
            self.event(Decision::RouteSelected { route });
        }
    }

    pub(super) fn admission(&mut self, queued: bool, wait: Duration, result: Admission) {
        self.event(Decision::ServiceAdmission {
            route: self.selected.clone(),
            queued,
            wait_ms: millis(wait),
            result,
        });
    }

    pub(super) fn event(&mut self, decision: Decision) {
        if self.events.len() < MAX_EVENTS {
            self.events.push(Event {
                at_ms: millis(self.started.elapsed()),
                decision,
            });
        } else {
            self.omitted_events = self.omitted_events.saturating_add(1);
        }
    }

    pub(super) fn attempt(&mut self, number: usize) {
        if self.attempts.len() < DEFAULT_MAX_ATTEMPTS {
            self.attempts.push(Attempt {
                number,
                route: self.selected.clone(),
                admitted_ms: millis(self.started.elapsed()),
                headers_elapsed_ms: None,
                status: None,
                http_failure: None,
                error: None,
                body_bytes_received: 0,
                first_body_byte_elapsed_ms: None,
            });
        } else {
            self.omitted_attempts = self.omitted_attempts.saturating_add(1);
        }
    }

    pub(super) fn headers(&mut self, number: usize, result: Result<u16, Error>) {
        if let Some(attempt) = self.attempts.iter_mut().find(|item| item.number == number) {
            attempt.headers_elapsed_ms =
                Some(millis(self.started.elapsed()).saturating_sub(attempt.admitted_ms));
            match result {
                Ok(status) => {
                    attempt.status = Some(status);
                    attempt.http_failure = FailureClass::from_http(status, &[]);
                }
                Err(error) => attempt.error = Some(error),
            }
        }
    }

    pub(super) fn classification(&mut self, number: usize, failure: Option<FailureClass>) {
        if let Some(attempt) = self.attempts.iter_mut().find(|item| item.number == number) {
            attempt.http_failure = failure;
        }
    }

    pub(super) fn result(&mut self, status: u16) {
        self.status = Some(status);
        self.outcome = if self.downstream.failure.is_some() {
            Outcome::DeliveryFailed
        } else if status < 400 {
            Outcome::Completed
        } else {
            Outcome::Rejected
        };
    }

    pub(super) fn delivery(
        &mut self,
        facts: super::downstream::Snapshot,
        upstream_status: Option<u16>,
    ) {
        self.last_upstream_status = upstream_status;
        self.downstream = facts;
        if self.downstream.failure.is_some() {
            self.outcome = Outcome::DeliveryFailed;
        }
    }

    pub(super) fn finish(&mut self, stopped: Option<StopReason>, panicked: bool) {
        self.elapsed_ms = millis(self.started.elapsed());
        if panicked {
            self.outcome = Outcome::Panicked;
        } else {
            match stopped {
                Some(StopReason::Cancelled) => self.outcome = Outcome::Cancelled,
                Some(StopReason::Deadline) => self.outcome = Outcome::Deadline,
                _ => (),
            }
        }
    }
}

#[cfg(test)]
#[path = "request_trace_tests.rs"]
mod tests;

/// One bounded record shared with its response reader. A failed observer lock
/// never delays forwarding; atomic losses make incomplete collection explicit.
#[derive(Debug)]
pub(super) struct Handle {
    value: std::sync::Mutex<Trace>,
    losses: std::sync::atomic::AtomicU64,
}

impl Handle {
    pub(super) fn new(trace: Trace) -> Self {
        Self {
            value: std::sync::Mutex::new(trace),
            losses: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn lose(&self) {
        use std::sync::atomic::Ordering;
        let mut current = self.losses.load(Ordering::Relaxed);
        loop {
            match self.losses.compare_exchange_weak(
                current,
                current.saturating_add(1),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    pub(super) fn update(&self, operation: impl FnOnce(&mut Trace)) {
        match self.value.try_lock() {
            Ok(mut trace) => operation(&mut trace),
            Err(_) => self.lose(),
        }
    }

    pub(super) fn final_snapshot(&self, started: Instant, request_id: &str) -> Trace {
        self.snapshot().unwrap_or_else(|| {
            // Keep a minimal authoritative record without waiting for collection.
            self.lose();
            let mut trace = Trace::with_id(started, request_id.to_string());
            trace.collection_losses = self.losses.load(std::sync::atomic::Ordering::Relaxed);
            trace
        })
    }

    pub(super) fn snapshot(&self) -> Option<Trace> {
        let mut trace = match self.value.try_lock() {
            Ok(trace) => trace.clone(),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner().clone(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        trace.collection_losses = self.losses.load(std::sync::atomic::Ordering::Relaxed);
        Some(trace)
    }
}

/// Content is recognized only after the existing relay has accepted a complete
/// JSON SSE event. Headers, arbitrary chunks, role/usage/keepalive and terminal
/// snapshots are not token arrival. Nothing from `value` is retained.
fn has_content_delta(protocol: &str, event_kind: &str, value: &serde_json::Value) -> bool {
    use serde_json::Value;
    fn nonempty(value: Option<&Value>) -> bool {
        value
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    }
    fn function(value: Option<&Value>) -> bool {
        value.is_some_and(|value| nonempty(value.get("name")) || nonempty(value.get("arguments")))
    }
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    if value.get("error").is_some()
        || matches!(kind, "error" | "response.failed" | "response.incomplete")
    {
        return false;
    }
    if protocol != "openai-chat" && !event_kind.is_empty() && event_kind != kind {
        return false;
    }
    match protocol {
        "openai-chat" => value
            .get("choices")
            .and_then(Value::as_array)
            .is_some_and(|choices| {
                choices.iter().any(|choice| {
                    let delta = &choice["delta"];
                    nonempty(delta.get("content"))
                        || function(delta.get("function_call"))
                        || delta
                            .get("tool_calls")
                            .and_then(Value::as_array)
                            .is_some_and(|calls| {
                                calls.iter().any(|call| function(call.get("function")))
                            })
                })
            }),
        "openai-responses" => match kind {
            "response.output_text.delta"
            | "response.function_call_arguments.delta"
            | "response.refusal.delta" => nonempty(value.get("delta")),
            "response.output_item.added" => {
                value["item"]["type"] == "function_call" && nonempty(value["item"].get("name"))
            }
            _ => false,
        },
        "anthropic" => match kind {
            "content_block_start" => match value["content_block"]["type"].as_str() {
                Some("text") => nonempty(value["content_block"].get("text")),
                Some("tool_use") => nonempty(value["content_block"].get("name")),
                _ => false,
            },
            "content_block_delta" => match value["delta"]["type"].as_str() {
                Some("text_delta") => nonempty(value["delta"].get("text")),
                Some("input_json_delta") => nonempty(value["delta"].get("partial_json")),
                _ => false,
            },
            _ => false,
        },
        _ => false,
    }
}

impl Trace {
    pub(super) fn body_bytes(&mut self, number: usize, count: usize) {
        if count == 0 {
            return;
        }
        let now = millis(self.started.elapsed());
        self.first_upstream_body_byte_ms.get_or_insert(now);
        if let Some(attempt) = self.attempts.iter_mut().find(|item| item.number == number) {
            attempt.body_bytes_received = attempt.body_bytes_received.saturating_add(count as u64);
            attempt
                .first_body_byte_elapsed_ms
                .get_or_insert(now.saturating_sub(attempt.admitted_ms));
        }
    }

    pub(super) fn content(&mut self, protocol: &str, event_kind: &str, value: &serde_json::Value) {
        let now = millis(self.started.elapsed());
        if self.ttft_ms.is_none() && has_content_delta(protocol, event_kind, value) {
            self.ttft_ms = Some(now);
        }
        if let Some(observation) = &mut self.conversation {
            observation.event(event_kind, value, now);
        }
    }

    pub(super) fn buffered_complete(&mut self) {
        self.buffered_response_complete_ms
            .get_or_insert_with(|| millis(self.started.elapsed()));
    }
}
