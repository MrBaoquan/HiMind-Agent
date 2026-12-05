//! The synchronous gateway's single wire boundary. One scope owns all attempts.
//! No implicit redirects or transport retries may bypass this boundary.

use super::connection_control::Lifetime;
use super::request_policy::{AttemptBudget, FailureClass, RetryAfter, StopReason};
use super::request_trace::{self, Decision, Handle as TraceHandle, Trace};
use crate::store::ai_route_health::{Outcome, RoutePermit};
use std::cell::RefCell;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone)]
struct RequestContext {
    lifetime: Arc<Lifetime>,
    started: Instant,
    delivery: Arc<super::downstream::State>,
    budget: Arc<Mutex<AttemptBudget>>,
    seed: u64,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    pending_route: Arc<Mutex<Option<(String, RoutePermit)>>>,
    request_id: Arc<str>,
    trace: Arc<TraceHandle>,
    destination: Option<Arc<super::persistence::Destination>>,
}

impl RequestContext {
    fn trace(&self, operation: impl FnOnce(&mut Trace)) {
        // Diagnostics never wait for a contended or poisoned observer lock.
        self.trace.update(operation);
    }

    fn with_budget<T>(
        &self,
        operation: impl FnOnce(&mut AttemptBudget) -> Result<T, StopReason>,
    ) -> Result<T, UpstreamError> {
        if self.delivery.failed() {
            return Err(UpstreamError::Downstream);
        }
        if let Some(reason) = self.lifetime.reason() {
            return Err(UpstreamError::Stopped(reason));
        }
        let mut budget = self.budget.lock().map_err(|_| UpstreamError::Unavailable)?;
        if self.cancelled.load(Ordering::Acquire) {
            budget.cancel();
        }
        operation(&mut budget).map_err(UpstreamError::Stopped)
    }
}

thread_local! {
    static CURRENT: RefCell<Option<RequestContext>> = const { RefCell::new(None) };
}

/// The gateway handles a connection synchronously on one dedicated thread.
/// Restore the previous scope on every return/unwind, never reset within loops.
pub(super) struct RequestScope {
    previous: Option<RequestContext>,
    _thread_affinity: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl RequestScope {
    #[cfg(test)]
    pub(super) fn enter(started: Instant, limit: Duration, max_attempts: usize) -> Self {
        Self::enter_with_cancellation(
            started,
            limit,
            max_attempts,
            Arc::new(AtomicBool::new(false)),
        )
    }

    #[cfg(test)]
    pub(super) fn enter_with_cancellation(
        started: Instant,
        limit: Duration,
        max_attempts: usize,
        cancelled: Arc<AtomicBool>,
    ) -> Self {
        Self::enter_with_destination(
            started,
            limit,
            max_attempts,
            cancelled,
            super::persistence::Destination::capture(),
        )
    }

    #[cfg(test)]
    pub(super) fn enter_with_destination(
        started: Instant,
        limit: Duration,
        max_attempts: usize,
        cancelled: Arc<AtomicBool>,
        destination: Option<Arc<super::persistence::Destination>>,
    ) -> Self {
        Self::enter_with_lifetime(
            Arc::new(Lifetime::new(started, limit, cancelled)),
            max_attempts,
            destination,
        )
    }

    pub(super) fn enter_with_lifetime(
        lifetime: Arc<Lifetime>,
        max_attempts: usize,
        destination: Option<Arc<super::persistence::Destination>>,
    ) -> Self {
        let started = lifetime.started;
        let limit = lifetime.limit;
        let cancelled = Arc::clone(&lifetime.cancelled);
        let trace = Trace::new(started);
        let request_id = Arc::<str>::from(trace.request_id());
        let context = RequestContext {
            lifetime: Arc::clone(&lifetime),
            started,
            delivery: Arc::new(super::downstream::State::default()),
            budget: Arc::new(Mutex::new(AttemptBudget::new(started, limit, max_attempts))),
            seed: rand::random(),
            deadline: lifetime.deadline,
            cancelled,
            pending_route: Arc::new(Mutex::new(None)),
            request_id,
            trace: Arc::new(TraceHandle::new(trace)),
            destination,
        };
        Self {
            previous: CURRENT.with(|current| current.replace(Some(context))),
            _thread_affinity: std::marker::PhantomData,
        }
    }
}

impl Drop for RequestScope {
    fn drop(&mut self) {
        let context = CURRENT.with(|current| current.replace(self.previous.take()));
        if let Some(context) = context {
            let stopped = context.lifetime.reason();
            context.trace(|trace| trace.finish(stopped, std::thread::panicking()));
            let mut snapshot = context
                .trace
                .final_snapshot(context.started, &context.request_id);
            // These facts do not depend on a healthy or available collector.
            let (status, upstream_status) = context.delivery.statuses();
            if let Some(status) = status {
                snapshot.result(status);
            }
            snapshot.delivery(context.delivery.snapshot(), upstream_status);
            snapshot.finish(stopped, std::thread::panicking());
            if let Some(sample) = snapshot.conversation_sample() {
                super::persistence::conversation_timing(context.destination.clone(), sample);
            }
            super::persistence::trace(context.destination, Some(snapshot));
        }
    }
}

#[derive(Debug)]
pub(super) enum UpstreamError {
    Transport(reqwest::Error),
    Stopped(StopReason),
    MissingScope,
    Downstream,
    Unavailable,
    CircuitUnavailable,
    ServiceBusy(super::service_admission::Denied),
    PayloadTooLarge(usize),
}

impl From<reqwest::Error> for UpstreamError {
    fn from(error: reqwest::Error) -> Self {
        match super::transport_dns::local_failure(&error) {
            Some(super::transport_dns::LocalFailure::Capacity) => {
                Self::ServiceBusy(super::service_admission::Denied::Capacity)
            }
            Some(super::transport_dns::LocalFailure::Unavailable) => Self::Unavailable,
            None => Self::Transport(error),
        }
    }
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Transport errors may contain credential-bearing URLs. Only typed
        // categories cross this boundary, including when existing callers log.
        match self {
            Self::Transport(error) if error.is_timeout() => formatter.write_str("upstream_timeout"),
            Self::Transport(_) => formatter.write_str("upstream_transport"),
            Self::Stopped(reason) => write!(formatter, "request_stopped:{reason:?}"),
            Self::MissingScope => formatter.write_str("request_scope_missing"),
            Self::Downstream => formatter.write_str("downstream_failed"),
            Self::Unavailable => formatter.write_str("request_budget_unavailable"),
            Self::CircuitUnavailable => formatter.write_str("route_circuit_unavailable"),
            Self::ServiceBusy(reason) => write!(formatter, "service_admission_busy:{reason:?}"),
            Self::PayloadTooLarge(_) => formatter.write_str("request_payload_too_large"),
        }
    }
}

impl UpstreamError {
    fn trace_error(&self) -> request_trace::Error {
        use request_trace::Error;
        match self {
            Self::Transport(error) => Error::Transport(if error.is_timeout() {
                FailureClass::Timeout
            } else {
                FailureClass::Network
            }),
            Self::Stopped(reason) => Error::Stopped(*reason),
            Self::MissingScope => Error::MissingScope,
            Self::Downstream => Error::Downstream,
            Self::Unavailable => Error::Unavailable,
            Self::CircuitUnavailable => Error::CircuitUnavailable,
            Self::ServiceBusy(reason) => Error::ServiceBusy(*reason),
            Self::PayloadTooLarge(_) => Error::PayloadTooLarge,
        }
    }

    pub(super) fn failure_class(&self) -> Option<FailureClass> {
        match self {
            Self::Transport(error) if error.is_timeout() => Some(FailureClass::Timeout),
            Self::Transport(_) => Some(FailureClass::Network),
            _ => None,
        }
    }

    pub(super) fn permits_failover(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

fn context() -> Result<RequestContext, UpstreamError> {
    CURRENT.with(|current| current.borrow().clone().ok_or(UpstreamError::MissingScope))
}

pub(super) fn persistence_destination() -> Option<Arc<super::persistence::Destination>> {
    match context() {
        Ok(context) => context.destination,
        Err(_) => None,
    }
}

pub(super) fn request_id() -> String {
    context()
        .map(|context| context.request_id.to_string())
        .unwrap_or_default()
}

pub(super) fn trace_route(identity: &str, cooling: bool) {
    if let Ok(context) = context() {
        context.trace(|trace| trace.route(identity, cooling));
    }
}

pub(super) fn trace_content(protocol: &str, event_kind: &str, value: &serde_json::Value) {
    if let Ok(context) = context() {
        context.trace(|trace| trace.content(protocol, event_kind, value));
    }
}

pub(super) fn observe_conversation(observation: super::conversation_timing::Observation) {
    if let Ok(context) = context() {
        context.trace(|trace| trace.observe_conversation(observation));
    }
}

pub(super) fn trace_buffered_complete() {
    if let Ok(context) = context() {
        context.trace(Trace::buffered_complete);
    }
}

pub(super) fn delivery_state() -> Option<Arc<super::downstream::State>> {
    context().ok().map(|context| context.delivery)
}

pub(super) fn trace_result(status: u16) {
    if let Ok(context) = context() {
        context.delivery.result(status);
        context.trace(|trace| trace.result(status));
    }
}

/// A request can hold one selected successful response. Replacement drops the
/// old lease outside the pending lock, preserving lock order on every exit.
pub(super) fn defer_route_outcome(key: String, permit: RoutePermit) -> Result<(), UpstreamError> {
    let context = context()?;
    let old = context
        .pending_route
        .lock()
        .map_err(|_| UpstreamError::Unavailable)?
        .replace((key, permit));
    drop(old);
    Ok(())
}

pub(super) fn finish_route_outcome(key: &str, status: u16) {
    let Ok(context) = context() else {
        return;
    };
    let pending = {
        let Ok(mut slot) = context.pending_route.lock() else {
            return;
        };
        if slot.as_ref().is_none_or(|(identity, _)| identity != key) {
            return;
        }
        slot.take()
    };
    if let Some((_, permit)) = pending {
        let outcome = if context.delivery.failed()
            || context.cancelled.load(Ordering::Acquire)
            || Instant::now() >= context.deadline
        {
            Outcome::Abandoned
        } else if (200..300).contains(&status) {
            Outcome::Healthy
        } else {
            Outcome::Failure(
                FailureClass::Transient
                    .cooldown(None)
                    .expect("body failure cooldown"),
            )
        };
        permit.finish(outcome);
    }
}

/// Client delivery failure is not evidence against the provider. Scope drop
/// also abandons any unfinished response (including unwinding/early returns).
pub(super) fn abandon_route_outcome() {
    let Ok(context) = context() else {
        return;
    };
    let pending = context
        .pending_route
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    drop(pending);
}

pub(super) fn fail_route_outcome() {
    let Ok(context) = context() else {
        return;
    };
    let key = context
        .pending_route
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|(key, _)| key.clone()));
    if let Some(key) = key {
        finish_route_outcome(&key, 502);
    }
}

pub(super) fn acquire_service(
    service: &str,
    credential: &str,
) -> Result<super::service_admission::Permit, UpstreamError> {
    use super::service_admission::{self, Denied};
    let context = context()?;
    context.with_budget(|budget| budget.remaining_at(Instant::now()))?;
    let (result, observation) =
        service_admission::observe(service, credential, context.deadline, &context.cancelled);
    context.trace(|trace| {
        trace.admission(
            observation.queued,
            observation.wait,
            match &result {
                Ok(_) => request_trace::Admission::Admitted,
                Err(reason) => request_trace::Admission::Denied(*reason),
            },
        )
    });
    result.map_err(|reason| match reason {
        Denied::Cancelled => UpstreamError::Stopped(StopReason::Cancelled),
        Denied::Deadline => UpstreamError::Stopped(StopReason::Deadline),
        _ => UpstreamError::ServiceBusy(reason),
    })
}

pub(super) fn retry_seed() -> u64 {
    CURRENT.with(|current| current.borrow().as_ref().map_or(0, |context| context.seed))
}

pub(super) fn permits_retry_wait(delay: Duration) -> Result<(), UpstreamError> {
    let context = context()?;
    let result = context.with_budget(|budget| budget.permits_wait_at(Instant::now(), delay));
    context.trace(|trace| {
        trace.event(Decision::RetryWait {
            delay_ms: request_trace::millis(delay),
            permitted: result.is_ok(),
        })
    });
    result
}

pub(super) fn remaining_time() -> Result<Duration, UpstreamError> {
    context()?.with_budget(|budget| budget.remaining_at(Instant::now()))
}

pub(super) fn remaining_read_timeout() -> io::Result<Duration> {
    remaining_time().map_err(|error| {
        let kind = match error {
            UpstreamError::Stopped(StopReason::Cancelled) | UpstreamError::Downstream => {
                io::ErrorKind::ConnectionAborted
            }
            UpstreamError::Stopped(StopReason::Deadline) => io::ErrorKind::TimedOut,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, error.to_string())
    })
}

/// Apply the original deadline only while resolving control-plane data. Usage
/// finalization must still record a timed-out request; it is a separate concern.
pub(super) fn registry_lock_scope(
) -> Result<crate::store::atomic_file::LockWaitScope, UpstreamError> {
    let context = context()?;
    context.with_budget(|budget| budget.remaining_at(Instant::now()))?;
    Ok(crate::store::atomic_file::LockWaitScope::enter(
        context.deadline,
        context.cancelled,
    ))
}

pub(super) fn send_request(
    request: reqwest::RequestBuilder,
) -> Result<UpstreamResponse, UpstreamError> {
    let context = context()?;
    let permit = match context.with_budget(|budget| budget.admit_at(Instant::now())) {
        Ok(permit) => permit,
        Err(error) => {
            context.trace(|trace| {
                trace.event(Decision::Stopped {
                    error: error.trace_error(),
                })
            });
            return Err(error);
        }
    };
    context.trace(|trace| trace.attempt(permit.number));
    let result: Result<UpstreamResponse, UpstreamError> = (|| {
        // RequestBuilder::timeout replaces the client timeout. Retain the test
        // transport timeout and never grant a fresh 600 seconds to another send.
        let timeout = permit.timeout.min(super::upstream_request_timeout());
        let response = super::transport_runtime::run(
            async move { request.timeout(timeout).send().await },
            context.deadline,
            &context.cancelled,
        );
        // A local cancellation/deadline wins a simultaneous transport error, so it
        // cannot cool a provider or authorize another vendor's request.
        context.with_budget(|budget| budget.remaining_at(Instant::now()))?;
        let response = response.map_err(|error| match error {
            super::transport_runtime::WaitError::Stopped(reason) => UpstreamError::Stopped(reason),
            super::transport_runtime::WaitError::Busy => {
                UpstreamError::ServiceBusy(super::service_admission::Denied::Capacity)
            }
            super::transport_runtime::WaitError::Unavailable => UpstreamError::Unavailable,
        })??;
        context.delivery.upstream(response.status().as_u16());
        Ok(UpstreamResponse {
            status: response.status(),
            headers: response.headers().clone(),
            response: Some(response),
            deadline: context.deadline,
            chunk: Vec::new(),
            chunk_position: 0,
            budget: Arc::clone(&context.budget),
            cancelled: Arc::clone(&context.cancelled),
            trace: Arc::clone(&context.trace),
            attempt_number: permit.number,
            buffered_error: None,
            buffered_position: 0,
            error_complete: false,
            _service_permit: None,
        })
    })();
    context.trace(|trace| {
        trace.headers(
            permit.number,
            result
                .as_ref()
                .map(|response| response.status().as_u16())
                .map_err(UpstreamError::trace_error),
        )
    });
    result
}

#[derive(Debug)]
pub(super) struct UpstreamResponse {
    response: Option<reqwest::Response>,
    status: reqwest::StatusCode,
    headers: reqwest::header::HeaderMap,
    deadline: Instant,
    chunk: Vec<u8>,
    chunk_position: usize,
    budget: Arc<Mutex<AttemptBudget>>,
    cancelled: Arc<AtomicBool>,
    buffered_error: Option<Vec<u8>>,
    buffered_position: usize,
    error_complete: bool,
    trace: Arc<TraceHandle>,
    attempt_number: usize,
    _service_permit: Option<super::service_admission::Permit>,
}

impl UpstreamResponse {
    fn abort_transport(&mut self) {
        // Drop the actual HTTP response before releasing service occupancy.
        self.response.take();
        self.chunk.clear();
        self.chunk_position = 0;
        self._service_permit.take();
    }

    pub(super) fn hold_service_permit(&mut self, permit: super::service_admission::Permit) {
        self._service_permit = Some(permit);
    }

    pub(super) fn status(&self) -> reqwest::StatusCode {
        self.status
    }

    pub(super) fn headers(&self) -> &reqwest::header::HeaderMap {
        &self.headers
    }

    pub(super) fn retry_after(&self) -> Option<RetryAfter> {
        let values = self.headers().get_all(reqwest::header::RETRY_AFTER);
        let mut values = values.iter();
        let first = values.next()?;
        if values.next().is_some() {
            // Ambiguous repeated hints cannot authorize a short retry.
            return Some(RetryAfter {
                delay: Duration::MAX,
            });
        }
        match first.to_str() {
            Ok(value) => RetryAfter::parse(value, SystemTime::now()),
            Err(_) => Some(RetryAfter {
                delay: Duration::MAX,
            }),
        }
    }

    pub(super) fn failure_class(&mut self) -> Option<FailureClass> {
        if self.status().is_success() {
            return None;
        }
        if self.buffered_error.is_none() {
            let mut body = Vec::new();
            self.error_complete = self
                .by_ref()
                .take(super::ERROR_BODY_LIMIT as u64 + 1)
                .read_to_end(&mut body)
                .is_ok();
            self.buffered_error = Some(body);
            // Only the bounded diagnostic prefix can reach downstream callers.
            // Stop the actual error wire before a route switch releases its slot;
            // Take may have stopped before EOF on a large/stalled error page.
            self.abort_transport();
        }
        let body = if self.error_complete {
            self.buffered_error.as_deref().unwrap_or_default()
        } else {
            &[]
        };
        let class = FailureClass::from_http(self.status().as_u16(), body);
        self.trace
            .update(|trace| trace.classification(self.attempt_number, class));
        class
    }

    #[cfg(test)]
    pub(super) fn text(mut self) -> io::Result<String> {
        let mut text = String::new();
        self.read_to_string(&mut text)?;
        Ok(text)
    }

    pub(super) fn buffered_failure_body(&mut self) -> &[u8] {
        self.failure_class();
        if self.error_complete {
            self.buffered_error.as_deref().unwrap_or_default()
        } else {
            &[]
        }
    }
}

// Cancellation is permanent: Read::read_to_end retries Interrupted forever.
// Return ConnectionAborted so every standard Read combinator terminates.
impl Read for UpstreamResponse {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let ready = (|| {
            let mut budget = self
                .budget
                .lock()
                .map_err(|_| io::Error::other("request_budget_unavailable"))?;
            if self.cancelled.load(Ordering::Acquire) {
                budget.cancel();
            }
            if self.status.is_success() {
                // Even a failed/empty first read permanently closes replay.
                budget.mark_response_body_started();
            }
            budget
                .remaining_at(Instant::now())
                .map(|_| ())
                .map_err(|reason| {
                    io::Error::new(
                        if reason == StopReason::Cancelled {
                            io::ErrorKind::ConnectionAborted
                        } else {
                            io::ErrorKind::TimedOut
                        },
                        "request_budget_stopped",
                    )
                })
        })();
        if let Err(error) = ready {
            self.abort_transport();
            return Err(error);
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        if let Some(body) = &self.buffered_error {
            if self.buffered_position < body.len() {
                let count = buffer.len().min(body.len() - self.buffered_position);
                buffer[..count]
                    .copy_from_slice(&body[self.buffered_position..self.buffered_position + count]);
                self.buffered_position += count;
                return Ok(count);
            }
        }
        loop {
            if self.chunk_position < self.chunk.len() {
                let count = buffer.len().min(self.chunk.len() - self.chunk_position);
                buffer[..count]
                    .copy_from_slice(&self.chunk[self.chunk_position..self.chunk_position + count]);
                self.chunk_position += count;
                return Ok(count);
            }
            self.chunk.clear();
            self.chunk_position = 0;
            let Some(response) = self.response.as_mut() else {
                return Ok(0);
            };
            let next =
                super::transport_runtime::run(response.chunk(), self.deadline, &self.cancelled);
            match next {
                Ok(Ok(Some(bytes))) => {
                    self.trace
                        .update(|trace| trace.body_bytes(self.attempt_number, bytes.len()));
                    self.chunk.extend_from_slice(&bytes);
                }
                Ok(Ok(None)) => {
                    self.abort_transport();
                    return Ok(0);
                }
                Ok(Err(error)) => {
                    self.abort_transport();
                    return Err(io::Error::new(
                        if error.is_timeout() {
                            io::ErrorKind::TimedOut
                        } else {
                            io::ErrorKind::Other
                        },
                        error,
                    ));
                }
                Err(error) => {
                    // Executor congestion/failure is local, never evidence of
                    // provider failure when the caller settles a body outcome.
                    if matches!(
                        error,
                        super::transport_runtime::WaitError::Busy
                            | super::transport_runtime::WaitError::Unavailable
                    ) {
                        self.cancelled.store(true, Ordering::Release);
                    }
                    self.abort_transport();
                    let kind = if matches!(
                        error,
                        super::transport_runtime::WaitError::Stopped(StopReason::Deadline)
                    ) {
                        io::ErrorKind::TimedOut
                    } else {
                        io::ErrorKind::ConnectionAborted
                    };
                    return Err(io::Error::new(kind, "request_transport_stopped"));
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "request_runtime_tests.rs"]
mod tests;
