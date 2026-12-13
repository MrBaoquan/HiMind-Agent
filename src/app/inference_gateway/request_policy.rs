//! Pure request/recovery policy. The caller owns I/O and supplies monotonic time.
//!
//! A budget belongs to one logical request, not to a retry or compatibility loop.
//! Retrying before client output does not prove that the provider did no work or
//! charged nothing. These limits bound amplification; they do not promise that
//! requests are idempotent. A consumed successful body closes the replay gate.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) const DEFAULT_MAX_ATTEMPTS: usize = 8;
pub(super) const DEFAULT_REQUEST_LIMIT: Duration = Duration::from_secs(600);
const ERROR_CLASSIFICATION_LIMIT: usize = 16 * 1024;
const RETRY_AFTER_HEADER_LIMIT: usize = 128;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_COOLDOWN: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FailureClass {
    Authentication,
    Forbidden,
    RateLimited,
    Quota,
    /// Set only when a known finite compatibility rewrite is available.
    Compatibility,
    InvalidRequest,
    Transient,
    Network,
    Timeout,
    Cancelled,
    Other,
}

impl FailureClass {
    /// Inspect only bounded, structured error codes. Arbitrary messages, prompt
    /// echoes, URLs and untrusted prose are never used to infer account quota.
    pub(super) fn from_http(status: u16, body: &[u8]) -> Option<Self> {
        if (200..300).contains(&status) {
            return None;
        }
        let payload = (body.len() <= ERROR_CLASSIFICATION_LIMIT)
            .then(|| serde_json::from_slice::<serde_json::Value>(body).ok())
            .flatten();
        let fields = ["/error/code", "/error/type", "/code", "/type"];
        let codes: Vec<&str> = payload
            .as_ref()
            .map(|value| {
                fields
                    .iter()
                    .filter_map(|field| value.pointer(field).and_then(serde_json::Value::as_str))
                    .filter(|code| code.len() <= 96 && code.is_ascii())
                    .collect()
            })
            .unwrap_or_default();
        if status == 401 {
            return Some(Self::Authentication);
        }
        if status == 402
            || ((400..600).contains(&status)
                && codes.iter().any(|code| {
                    matches!(
                        *code,
                        "insufficient_quota"
                            | "billing_hard_limit_reached"
                            | "credit_balance_too_low"
                    )
                }))
        {
            return Some(Self::Quota);
        }
        if status == 403 {
            return Some(
                if codes.iter().any(|code| {
                    matches!(
                        *code,
                        "invalid_api_key" | "invalid_credentials" | "authentication_error"
                    )
                }) {
                    Self::Authentication
                } else {
                    Self::Forbidden
                },
            );
        }
        Some(match status {
            429 => Self::RateLimited,
            408 | 504 => Self::Timeout,
            500 | 502 | 503 => Self::Transient,
            400 | 422 => Self::InvalidRequest,
            _ => Self::Other,
        })
    }

    pub(super) fn permits_same_route_retry(self) -> bool {
        matches!(self, Self::Transient | Self::RateLimited)
    }

    pub(super) fn permits_failover(self) -> bool {
        matches!(
            self,
            Self::Authentication
                | Self::Forbidden
                | Self::RateLimited
                | Self::Quota
                | Self::Transient
                | Self::Network
                | Self::Timeout
        )
    }

    pub(super) fn cooldown(self, hint: Option<RetryAfter>) -> Option<Duration> {
        let base = match self {
            Self::Authentication => Duration::from_secs(5 * 60),
            Self::Quota => MAX_COOLDOWN,
            Self::RateLimited => Duration::from_secs(30),
            Self::Transient | Self::Network => Duration::from_secs(2),
            Self::Timeout => Duration::from_secs(5),
            // An application-level refusal proves the route answered. Keep it
            // eligible so a denied request does not become a local 503 outage.
            Self::Forbidden => return None,
            _ => return None,
        };
        Some(
            base.max(hint.map(|hint| hint.delay).unwrap_or_default())
                .min(MAX_COOLDOWN),
        )
    }
}

pub(super) fn diagnostic_error_code(body: &[u8]) -> Option<String> {
    diagnostic_error_field(body, &["/error/code", "/code"])
}

pub(super) fn diagnostic_error_type(body: &[u8]) -> Option<String> {
    diagnostic_error_field(body, &["/error/type", "/type"])
}

fn diagnostic_error_field(body: &[u8], fields: &[&str]) -> Option<String> {
    if body.len() > ERROR_CLASSIFICATION_LIMIT {
        return None;
    }
    let payload = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    fields
        .iter()
        .filter_map(|field| payload.pointer(field).and_then(serde_json::Value::as_str))
        .find(|value| {
            !value.is_empty()
                && value.len() <= 96
                && value.is_ascii()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        })
        .map(str::to_owned)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StopReason {
    Cancelled,
    ResponseBodyStarted,
    Deadline,
    AttemptLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AttemptPermit {
    pub number: usize,
    pub timeout: Duration,
}

#[derive(Debug)]
pub(super) struct AttemptBudget {
    started: Instant,
    time_limit: Duration,
    max_attempts: usize,
    attempts: usize,
    cancelled: bool,
    response_body_started: bool,
}

impl AttemptBudget {
    pub(super) fn new(started: Instant, time_limit: Duration, max_attempts: usize) -> Self {
        Self {
            started,
            time_limit,
            max_attempts,
            attempts: 0,
            cancelled: false,
            response_body_started: false,
        }
    }

    pub(super) fn attempts(&self) -> usize {
        self.attempts
    }

    pub(super) fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub(super) fn mark_response_body_started(&mut self) {
        self.response_body_started = true;
    }

    /// A successful body can still be read within the original deadline. The
    /// replay gate is checked separately whenever another send is requested.
    pub(super) fn remaining_at(&self, now: Instant) -> Result<Duration, StopReason> {
        if self.cancelled {
            return Err(StopReason::Cancelled);
        }
        let elapsed = now
            .checked_duration_since(self.started)
            .ok_or(StopReason::Deadline)?;
        self.time_limit
            .checked_sub(elapsed)
            .filter(|remaining| !remaining.is_zero())
            .ok_or(StopReason::Deadline)
    }

    fn preflight_at(&self, now: Instant) -> Result<Duration, StopReason> {
        let remaining = self.remaining_at(now)?;
        if self.response_body_started {
            return Err(StopReason::ResponseBodyStarted);
        }
        if self.attempts >= self.max_attempts {
            return Err(StopReason::AttemptLimit);
        }
        Ok(remaining)
    }

    /// Call at the actual send boundary, sharing this instance across every
    /// compatibility stage, same-route retry and candidate switch.
    pub(super) fn admit_at(&mut self, now: Instant) -> Result<AttemptPermit, StopReason> {
        let timeout = self.preflight_at(now)?;
        self.attempts += 1;
        Ok(AttemptPermit {
            number: self.attempts,
            timeout,
        })
    }

    /// Check before sleeping; waking at the deadline leaves no time to send.
    /// This does not reserve a new attempt or extend the original deadline.
    pub(super) fn permits_wait_at(&self, now: Instant, delay: Duration) -> Result<(), StopReason> {
        if delay >= self.preflight_at(now)? {
            return Err(StopReason::Deadline);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RetryAfter {
    pub delay: Duration,
}

impl RetryAfter {
    /// Accept integer delay-seconds and an IMF/RFC2822 HTTP date. Keep long
    /// hints long: clamping them and retrying early would violate the hint.
    pub(super) fn parse(value: &str, now: SystemTime) -> Option<Self> {
        if value.len() > RETRY_AFTER_HEADER_LIMIT {
            // Overlong hints are not parsed. Conservatively suppress a local
            // retry rather than turning an enormous delay into a short wait.
            return Some(Self {
                delay: Duration::from_secs(u64::MAX),
            });
        }
        if !value.is_ascii() {
            return None;
        }
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        let delay = if value.bytes().all(|byte| byte.is_ascii_digit()) {
            // An overflowing positive value remains a long wait, never an
            // ignored hint that accidentally permits an immediate retry.
            let seconds = value.bytes().fold(0_u64, |value, digit| {
                value
                    .saturating_mul(10)
                    .saturating_add(u64::from(digit - b'0'))
            });
            Duration::from_secs(seconds)
        } else {
            let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
            let seconds = u64::try_from(date.timestamp()).ok()?;
            let reset = UNIX_EPOCH.checked_add(Duration::from_secs(seconds))?;
            reset.duration_since(now).unwrap_or_default()
        };
        Some(Self { delay })
    }
}

/// The seed is chosen once per logical request by the I/O caller. Deterministic
/// mixing here makes wait bounds reproducible without sleeping in unit tests.
pub(super) fn retry_delay(
    class: FailureClass,
    failed_attempt: usize,
    hint: Option<RetryAfter>,
    seed: u64,
) -> Option<Duration> {
    // A rate limit without an explicit short reset time is not permission to
    // repeat the same request. Let the caller fail over or return the 429.
    if !class.permits_same_route_retry()
        || (class == FailureClass::RateLimited && hint.is_none())
        || hint.is_some_and(|hint| hint.delay > MAX_RETRY_DELAY)
    {
        return None;
    }
    let exponent = failed_attempt.saturating_sub(1).min(4) as u32;
    let base_ms = (250_u64 << exponent).min(4_000);
    let mixed = seed
        .wrapping_add((failed_attempt as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        .rotate_left(17);
    let jitter_ms = mixed % (base_ms / 4 + 1);
    let delay = Duration::from_millis(base_ms + jitter_ms)
        .max(hint.map(|hint| hint.delay).unwrap_or_default());
    Some(delay.min(MAX_RETRY_DELAY))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(start: Instant) -> AttemptBudget {
        AttemptBudget::new(start, Duration::from_secs(10), 3)
    }

    #[test]
    fn statuses_have_distinct_recovery_semantics() {
        for (status, class) in [
            (401, FailureClass::Authentication),
            (403, FailureClass::Forbidden),
            (402, FailureClass::Quota),
            (429, FailureClass::RateLimited),
            (408, FailureClass::Timeout),
            (504, FailureClass::Timeout),
            (500, FailureClass::Transient),
            (502, FailureClass::Transient),
            (503, FailureClass::Transient),
            (400, FailureClass::InvalidRequest),
            (422, FailureClass::InvalidRequest),
            (501, FailureClass::Other),
        ] {
            assert_eq!(FailureClass::from_http(status, b"{}"), Some(class));
        }
        for code in [
            "invalid_api_key",
            "invalid_credentials",
            "authentication_error",
        ] {
            let body = serde_json::json!({"error":{"code":code}}).to_string();
            assert_eq!(
                FailureClass::from_http(403, body.as_bytes()),
                Some(FailureClass::Authentication)
            );
        }
        let quota_body = br#"{"error":{"code":"insufficient_quota"}}"#;
        assert_eq!(
            FailureClass::from_http(403, quota_body),
            Some(FailureClass::Quota)
        );
    }

    #[test]
    fn only_bounded_structured_quota_codes_change_rate_classification() {
        for code in [
            "insufficient_quota",
            "billing_hard_limit_reached",
            "credit_balance_too_low",
        ] {
            let body = serde_json::json!({"error":{"code":code}}).to_string();
            assert_eq!(
                FailureClass::from_http(429, body.as_bytes()),
                Some(FailureClass::Quota)
            );
        }
        let body = br#"{"error":{"type":"insufficient_quota","code":"generic"}}"#;
        assert_eq!(
            FailureClass::from_http(429, body),
            Some(FailureClass::Quota)
        );
        assert_eq!(
            FailureClass::from_http(500, body),
            Some(FailureClass::Quota)
        );
        assert_eq!(
            FailureClass::from_http(401, body),
            Some(FailureClass::Authentication)
        );
    }

    #[test]
    fn messages_prompts_nested_metadata_and_success_do_not_claim_quota() {
        for body in [
            br#"{"error":{"message":"insufficient_quota"}}"#.as_slice(),
            br#"{"prompt":"billing_hard_limit_reached"}"#,
            br#"{"metadata":{"code":"insufficient_quota"}}"#,
            br#"{"error":{"code":429}}"#,
            b"not-json",
        ] {
            assert_eq!(
                FailureClass::from_http(429, body),
                Some(FailureClass::RateLimited)
            );
        }
        assert_eq!(
            FailureClass::from_http(200, br#"{"code":"insufficient_quota"}"#),
            None
        );
        let oversized = serde_json::json!({"error":{"code":"insufficient_quota"},"message":"x".repeat(ERROR_CLASSIFICATION_LIMIT)}).to_string();
        assert_eq!(
            FailureClass::from_http(429, oversized.as_bytes()),
            Some(FailureClass::RateLimited)
        );
    }

    #[test]
    fn auth_quota_compatibility_invalid_and_cancelled_are_not_same_route_retries() {
        for class in [
            FailureClass::Authentication,
            FailureClass::Forbidden,
            FailureClass::Quota,
            FailureClass::Compatibility,
            FailureClass::InvalidRequest,
            FailureClass::Cancelled,
            FailureClass::Other,
            FailureClass::Network,
            FailureClass::Timeout,
        ] {
            assert_eq!(retry_delay(class, 1, None, 1), None);
        }
        assert!(FailureClass::Authentication.permits_failover());
        assert!(FailureClass::Quota.permits_failover());
        assert!(!FailureClass::Cancelled.permits_failover());
        assert!(!FailureClass::InvalidRequest.permits_failover());
    }

    #[test]
    fn transient_rate_and_auth_have_different_bounded_cooldowns() {
        assert_eq!(
            FailureClass::Transient.cooldown(None),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            FailureClass::RateLimited.cooldown(None),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            FailureClass::Authentication.cooldown(None),
            Some(Duration::from_secs(300))
        );
        assert_eq!(FailureClass::Forbidden.cooldown(None), None);
        assert_eq!(FailureClass::Quota.cooldown(None), Some(MAX_COOLDOWN));
        let long = Some(RetryAfter {
            delay: Duration::from_secs(u64::MAX),
        });
        assert_eq!(FailureClass::Transient.cooldown(long), Some(MAX_COOLDOWN));
        for class in [
            FailureClass::Compatibility,
            FailureClass::InvalidRequest,
            FailureClass::Cancelled,
            FailureClass::Other,
        ] {
            assert_eq!(class.cooldown(long), None);
        }
    }

    #[test]
    fn one_counter_bounds_nested_compatibility_retry_and_failover_loops() {
        let start = Instant::now();
        let mut budget = AttemptBudget::new(start, DEFAULT_REQUEST_LIMIT, DEFAULT_MAX_ATTEMPTS);
        let mut sends = 0;
        'request: for _compatibility in 0..4 {
            for _route in 0..4 {
                for _retry in 0..2 {
                    match budget.admit_at(start) {
                        Ok(permit) => {
                            sends += 1;
                            assert_eq!(permit.number, sends);
                        }
                        Err(StopReason::AttemptLimit) => break 'request,
                        other => panic!("unexpected admission {other:?}"),
                    }
                }
            }
        }
        assert_eq!(sends, 8);
        assert_eq!(budget.attempts(), 8);
    }

    #[test]
    fn subsequent_attempt_uses_remaining_original_deadline() {
        let start = Instant::now();
        let mut budget = budget(start);
        assert_eq!(
            budget.admit_at(start).unwrap().timeout,
            Duration::from_secs(10)
        );
        assert_eq!(
            budget
                .admit_at(start + Duration::from_secs(9))
                .unwrap()
                .timeout,
            Duration::from_secs(1)
        );
        assert_eq!(
            budget.admit_at(start + Duration::from_secs(10)),
            Err(StopReason::Deadline)
        );
        assert_eq!(budget.attempts(), 2);
    }

    #[test]
    fn resolution_and_normalization_can_exhaust_budget_before_first_send() {
        let start = Instant::now();
        let mut budget = budget(start);
        assert_eq!(
            budget.admit_at(start + Duration::from_secs(11)),
            Err(StopReason::Deadline)
        );
        assert_eq!(budget.attempts(), 0);
    }

    #[test]
    fn wait_cannot_reach_deadline_or_outlive_attempt_budget() {
        let start = Instant::now();
        let mut budget = budget(start);
        let late = start + Duration::from_secs(9);
        assert_eq!(
            budget.permits_wait_at(late, Duration::from_secs(1)),
            Err(StopReason::Deadline)
        );
        assert_eq!(
            budget.permits_wait_at(late, Duration::from_millis(999)),
            Ok(())
        );
        for _ in 0..3 {
            budget.admit_at(start).unwrap();
        }
        assert_eq!(
            budget.permits_wait_at(start, Duration::ZERO),
            Err(StopReason::AttemptLimit)
        );
        assert_eq!(budget.attempts(), 3);
    }

    #[test]
    fn cancellation_blocks_wait_and_send_without_consuming_an_attempt() {
        let start = Instant::now();
        let mut budget = budget(start);
        budget.cancel();
        budget.cancel();
        assert_eq!(budget.admit_at(start), Err(StopReason::Cancelled));
        assert_eq!(
            budget.permits_wait_at(start, Duration::ZERO),
            Err(StopReason::Cancelled)
        );
        assert_eq!(budget.remaining_at(start), Err(StopReason::Cancelled));
        assert_eq!(budget.attempts(), 0);
    }

    #[test]
    fn consumed_success_body_closes_replay_gate_permanently() {
        let start = Instant::now();
        let mut budget = budget(start);
        budget.admit_at(start).unwrap();
        budget.mark_response_body_started();
        budget.mark_response_body_started();
        assert_eq!(budget.admit_at(start), Err(StopReason::ResponseBodyStarted));
        assert_eq!(
            budget.permits_wait_at(start, Duration::ZERO),
            Err(StopReason::ResponseBodyStarted)
        );
        assert_eq!(budget.remaining_at(start), Ok(Duration::from_secs(10)));
        assert_eq!(budget.attempts(), 1);
    }

    #[test]
    fn zero_limits_and_invalid_injected_time_fail_closed() {
        let start = Instant::now();
        assert_eq!(
            AttemptBudget::new(start, Duration::ZERO, 3).admit_at(start),
            Err(StopReason::Deadline)
        );
        assert_eq!(
            AttemptBudget::new(start, Duration::from_secs(1), 0).admit_at(start),
            Err(StopReason::AttemptLimit)
        );
        assert_eq!(
            budget(start + Duration::from_secs(1)).admit_at(start),
            Err(StopReason::Deadline)
        );
    }

    #[test]
    fn integer_retry_after_and_overflow_keep_their_meaning() {
        assert_eq!(
            RetryAfter::parse(" 3 ", UNIX_EPOCH).unwrap().delay,
            Duration::from_secs(3)
        );
        assert_eq!(
            RetryAfter::parse("0", UNIX_EPOCH).unwrap().delay,
            Duration::ZERO
        );
        let enormous = RetryAfter::parse(&"9".repeat(100), UNIX_EPOCH).unwrap();
        assert_eq!(enormous.delay, Duration::from_secs(u64::MAX));
        assert_eq!(
            retry_delay(FailureClass::RateLimited, 1, Some(enormous), 1),
            None
        );
    }

    #[test]
    fn http_date_hint_uses_injected_wall_clock_and_past_dates_do_not_underflow() {
        let seconds = chrono::DateTime::parse_from_rfc3339("2026-11-25T00:00:00Z")
            .unwrap()
            .timestamp() as u64;
        let now = UNIX_EPOCH + Duration::from_secs(seconds);
        assert_eq!(
            RetryAfter::parse("Wed, 25 Nov 2026 00:00:03 GMT", now)
                .unwrap()
                .delay,
            Duration::from_secs(3)
        );
        assert_eq!(
            RetryAfter::parse(
                "Wed, 25 Nov 2026 00:00:00 GMT",
                now + Duration::from_secs(1)
            )
            .unwrap()
            .delay,
            Duration::ZERO
        );
    }

    #[test]
    fn malformed_hints_are_ignored_but_oversized_hints_suppress_early_retry() {
        for value in [
            "",
            " ",
            "-1",
            "+1",
            "1.5",
            "NaN",
            "inf",
            "1, 2",
            "invalid date",
            "一秒",
        ] {
            assert_eq!(RetryAfter::parse(value, UNIX_EPOCH), None, "{value}");
        }
        let oversized =
            RetryAfter::parse(&"9".repeat(RETRY_AFTER_HEADER_LIMIT + 1), UNIX_EPOCH).unwrap();
        assert_eq!(
            retry_delay(FailureClass::RateLimited, 1, Some(oversized), 1),
            None
        );
    }

    #[test]
    fn rate_limit_without_valid_retry_after_never_retries_same_route() {
        for hint in [None, RetryAfter::parse("invalid", UNIX_EPOCH)] {
            for attempt in [1, 2, usize::MAX] {
                assert_eq!(
                    retry_delay(FailureClass::RateLimited, attempt, hint, 7),
                    None
                );
            }
        }
        assert!(FailureClass::RateLimited.permits_failover());
        assert!(retry_delay(FailureClass::Transient, 1, None, 7).is_some());
    }

    #[test]
    fn rate_limit_only_retries_with_valid_short_reset_and_never_early() {
        for seconds in [0, 1, 3, 5] {
            let hint = RetryAfter::parse(&seconds.to_string(), UNIX_EPOCH).unwrap();
            let delay = retry_delay(FailureClass::RateLimited, 1, Some(hint), 7).unwrap();
            assert!(delay >= hint.delay && delay <= MAX_RETRY_DELAY);
        }
        let long = RetryAfter::parse("6", UNIX_EPOCH).unwrap();
        assert_eq!(
            retry_delay(FailureClass::RateLimited, 1, Some(long), 7),
            None
        );
    }

    #[test]
    fn long_hint_is_not_shortened_into_an_early_same_route_retry() {
        for seconds in [6, 30, 900, u64::MAX] {
            let hint = Some(RetryAfter {
                delay: Duration::from_secs(seconds),
            });
            assert_eq!(retry_delay(FailureClass::Transient, 1, hint, 1), None);
            assert!(FailureClass::Transient.cooldown(hint).unwrap() <= MAX_COOLDOWN);
        }
        let hint = Some(RetryAfter {
            delay: Duration::from_secs(3),
        });
        assert_eq!(
            retry_delay(FailureClass::RateLimited, 1, hint, 1),
            Some(Duration::from_secs(3))
        );
    }

    #[test]
    fn backoff_is_bounded_reproducible_and_spreads_short_retries() {
        let mut delays = std::collections::BTreeSet::new();
        for seed in 0..64 {
            let delay = retry_delay(FailureClass::Transient, 1, None, seed).unwrap();
            assert!(delay >= Duration::from_millis(250) && delay <= Duration::from_millis(312));
            assert_eq!(
                Some(delay),
                retry_delay(FailureClass::Transient, 1, None, seed)
            );
            delays.insert(delay);
            for attempt in [0, 1, 2, 4, 8, usize::MAX] {
                assert!(
                    retry_delay(FailureClass::Transient, attempt, None, seed).unwrap()
                        <= MAX_RETRY_DELAY
                );
            }
        }
        assert!(delays.len() > 1);
    }
}
