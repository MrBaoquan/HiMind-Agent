use super::*;
use crate::app::inference_gateway::{
    read_error_body, read_request, send_responses_with_compatibility_fallback,
    send_with_route_failover, send_with_transient_retry, upstream_client, GatewayBinding,
    ResponsesFallbackFailure,
};
use std::collections::VecDeque;
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};

struct Reply {
    status: u16,
    body: String,
    headers: String,
    delay: Duration,
    declared_length: Option<usize>,
}

impl Reply {
    fn new(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.into(),
            headers: String::new(),
            delay: Duration::ZERO,
            declared_length: None,
        }
    }
}

struct Upstream {
    url: String,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Upstream {
    fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Some(thread::spawn({
            let count = Arc::clone(&count);
            let stop = Arc::clone(&stop);
            move || {
                let mut replies = VecDeque::from(replies);
                let deadline = Instant::now() + Duration::from_secs(10);
                while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
                    let (mut socket, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(error) => panic!("fixture accept: {error}"),
                    };
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    read_request(&mut socket).unwrap();
                    count.fetch_add(1, Ordering::SeqCst);
                    let reply = replies
                        .pop_front()
                        .unwrap_or_else(|| Reply::new(500, "extra"));
                    thread::sleep(reply.delay);
                    let _ = write!(
                        socket,
                        "HTTP/1.1 {} Fixture\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{}\r\n{}",
                        reply.status,
                        reply.declared_length.unwrap_or(reply.body.len()),
                        reply.headers,
                        reply.body
                    );
                }
            }
        }));
        Self {
            url,
            count,
            stop,
            worker,
        }
    }

    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.worker.take().unwrap().join().unwrap();
    }
}

fn binding(url: &str, index: usize) -> GatewayBinding {
    GatewayBinding {
        id: format!("runtime-{index}"),
        client: "runtime-fixture".into(),
        service: format!("runtime-{index}"),
        profile_id: String::new(),
        entry_protocol: "openai-responses".into(),
        exposed_model: "fixture".into(),
        models: vec!["fixture".into()],
        default_model: "fixture".into(),
        upstream_model: "fixture".into(),
        is_default: true,
        protocol: "openai-responses".into(),
        base_url: url.into(),
        api_key: "fixture-only".into(),
        token: "fixture-only".into(),
        allow_legacy_tokenless: false,
        platform_metered: false,
    }
}

#[test]
fn wire_scope_is_required_and_no_http_is_sent_when_absent() {
    let upstream = Upstream::start(vec![]);
    let client = upstream_client(&upstream.url).unwrap();
    let result = send_request(client.post(&upstream.url));
    assert!(matches!(result, Err(UpstreamError::MissingScope)));
    assert_eq!(upstream.count(), 0);
}

#[test]
fn wire_attempt_limit_spans_compatibility_retry_and_route_failover() {
    let mut replies = vec![Reply::new(
        400,
        r#"{"error":{"message":"Unsupported reasoning item in input"}}"#,
    )];
    replies.extend((0..12).map(|_| Reply::new(500, "{}")));
    let upstream = Upstream::start(replies);
    let client = upstream_client(&upstream.url).unwrap();
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let candidates = (0..4)
        .map(|i| binding(&upstream.url, i))
        .collect::<Vec<_>>();
    let active = std::cell::Cell::new(0);
    let payload = br#"{"input":[{"type":"reasoning","summary":[]}]}"#;
    let response = send_with_route_failover(&candidates, &active, &mut |candidate| {
        send_responses_with_compatibility_fallback(candidate, payload, &mut |body| {
            send_request(client.post(&candidate.base_url).body(body.to_vec()))
        })
        .map(|outcome| outcome.response)
        .map_err(|error| match error {
            ResponsesFallbackFailure::Upstream(error) => error,
            other => panic!("unexpected fixture failure: {other:?}"),
        })
    })
    .unwrap();
    assert_eq!(response.status().as_u16(), 500);
    assert!(matches!(
        send_request(client.post(&upstream.url)),
        Err(UpstreamError::Stopped(StopReason::AttemptLimit))
    ));
    assert_eq!(
        upstream.count(),
        8,
        "ninth HTTP request must not reach upstream"
    );
    assert_eq!(context().unwrap().budget.lock().unwrap().attempts(), 8);
}

#[test]
fn wire_redirects_never_repeat_post_or_contact_location() {
    for status in [307, 308] {
        let destination = Upstream::start(vec![Reply::new(200, "{}")]);
        let mut redirect = Reply::new(status, "{}");
        redirect.headers = format!("location: {}/redirected\r\n", destination.url);
        let source = Upstream::start(vec![redirect]);
        let client = upstream_client(&source.url).unwrap();
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
        let response = send_request(client.post(&source.url).body("{}")).unwrap();
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(source.count(), 1);
        assert_eq!(destination.count(), 0);
        assert_eq!(context().unwrap().budget.lock().unwrap().attempts(), 1);
    }
}

#[test]
fn wire_success_first_read_closes_replay_even_for_eof_or_read_error() {
    for truncated in [false, true] {
        let mut reply = Reply::new(200, "");
        if truncated {
            reply.declared_length = Some(12);
        }
        let upstream = Upstream::start(vec![reply]);
        let client = upstream_client(&upstream.url).unwrap();
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
        let mut response = send_request(client.post(&upstream.url).body("{}")).unwrap();
        let read = response.read(&mut [0u8; 1]);
        assert!(if truncated {
            read.is_err()
        } else {
            read.unwrap() == 0
        });
        let result = send_request(client.post(&upstream.url).body("{}"));
        assert!(matches!(
            result,
            Err(UpstreamError::Stopped(StopReason::ResponseBodyStarted))
        ));
        assert_eq!(upstream.count(), 1);
    }
}

#[test]
fn wire_classified_error_body_is_preserved_for_the_client() {
    let body = r#"{"error":{"code":"insufficient_quota","message":"fixture"}}"#;
    let upstream = Upstream::start(vec![Reply::new(429, body)]);
    let client = upstream_client(&upstream.url).unwrap();
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let mut response = send_request(client.post(&upstream.url).body("{}")).unwrap();
    assert_eq!(response.failure_class(), Some(FailureClass::Quota));
    assert_eq!(response.failure_class(), Some(FailureClass::Quota));
    assert_eq!(read_error_body(response), body.as_bytes());
    assert_eq!(upstream.count(), 1);
}

#[test]
fn wire_rate_limit_only_retries_with_one_valid_short_hint() {
    for (headers, expected) in [
        ("", 1),
        ("retry-after: invalid\r\n", 1),
        ("retry-after: 6\r\n", 1),
        ("retry-after: 0\r\nretry-after: 1\r\n", 1),
        ("retry-after: 0\r\n", 2),
    ] {
        let mut reply = Reply::new(429, "{}");
        reply.headers = headers.into();
        let upstream = Upstream::start(vec![reply, Reply::new(200, "{}")]);
        let client = upstream_client(&upstream.url).unwrap();
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
        let mut send = || send_request(client.post(&upstream.url).body("{}"));
        let response = send_with_transient_retry(&binding(&upstream.url, 0), &mut send).unwrap();
        assert_eq!(
            response.status().as_u16(),
            if expected == 1 { 429 } else { 200 }
        );
        assert_eq!(upstream.count(), expected, "hint {headers:?}");
    }
}

#[test]
fn wire_retry_wait_cannot_extend_deadline_or_discard_original_response() {
    let upstream = Upstream::start(vec![Reply::new(500, "{\"error\":\"fixture\"}")]);
    let client = upstream_client(&upstream.url).unwrap();
    let _scope = RequestScope::enter(Instant::now(), Duration::from_millis(150), 8);
    let mut send = || send_request(client.post(&upstream.url).body("{}"));
    let response = send_with_transient_retry(&binding(&upstream.url, 0), &mut send).unwrap();
    assert_eq!(response.status().as_u16(), 500);
    assert_eq!(read_error_body(response), b"{\"error\":\"fixture\"}");
    assert_eq!(upstream.count(), 1);
}

#[test]
fn wire_later_attempt_only_gets_remaining_original_time() {
    let mut first = Reply::new(500, "{}");
    first.delay = Duration::from_millis(140);
    let mut second = Reply::new(200, "{}");
    second.delay = Duration::from_millis(650);
    let upstream = Upstream::start(vec![first, second]);
    let client = upstream_client(&upstream.url).unwrap();
    let start = Instant::now();
    let _scope = RequestScope::enter(start, Duration::from_millis(450), 8);
    let first = send_request(client.post(&upstream.url).body("{}")).unwrap();
    assert_eq!(read_error_body(first), b"{}");
    let result = send_request(client.post(&upstream.url).body("{}"));
    assert!(match result {
        Err(UpstreamError::Transport(error)) => error.is_timeout(),
        Err(UpstreamError::Stopped(StopReason::Deadline)) => true,
        _ => false,
    });
    assert!(
        start.elapsed() < Duration::from_millis(650),
        "budget reset on second send"
    );
    assert_eq!(upstream.count(), 2);
}

#[test]
fn wire_expired_or_cancelled_scope_reaches_no_upstream() {
    let upstream = Upstream::start(vec![]);
    let client = upstream_client(&upstream.url).unwrap();
    {
        let _scope = RequestScope::enter(
            Instant::now() - Duration::from_secs(2),
            Duration::from_secs(1),
            8,
        );
        assert!(matches!(
            send_request(client.post(&upstream.url)),
            Err(UpstreamError::Stopped(StopReason::Deadline))
        ));
    }
    {
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(1), 8);
        context().unwrap().cancelled.store(true, Ordering::Release);
        assert!(matches!(
            send_request(client.post(&upstream.url)),
            Err(UpstreamError::Stopped(StopReason::Cancelled))
        ));
    }
    assert_eq!(upstream.count(), 0);
}

struct TestTimeout(u64);

impl TestTimeout {
    fn enter(milliseconds: u64) -> Self {
        Self(super::super::TEST_UPSTREAM_TIMEOUT_MS.swap(milliseconds, Ordering::SeqCst))
    }
}

impl Drop for TestTimeout {
    fn drop(&mut self) {
        super::super::TEST_UPSTREAM_TIMEOUT_MS.store(self.0, Ordering::SeqCst);
    }
}

#[test]
fn real_gateway_registry_lock_wait_uses_request_deadline() {
    use crate::app::inference_gateway::InferenceGateway;
    let _env = crate::store::paths::test_env_lock();
    let home = DeliveryHome::new();
    let path = std::env::temp_dir().join(format!(
        "gateway-resolver-lock-{}-{}.json",
        std::process::id(),
        rand::random::<u64>()
    ));
    let owner = crate::store::atomic_file::lock(&path).unwrap();
    let upstream = Upstream::start(vec![]);
    let configured = binding(&upstream.url, 0);
    let resolutions = Arc::new(AtomicUsize::new(0));
    let resolver_path = path.clone();
    let observed = Arc::clone(&resolutions);
    let _timeout = TestTimeout::enter(180);
    let mut gateway = InferenceGateway::start(
        Some(0),
        Box::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            let _lease = crate::store::atomic_file::lock(&resolver_path)
                .map_err(|_| "fixture lock timed out".to_string())?;
            Ok(vec![configured.clone()])
        }),
        false,
    )
    .unwrap();
    let start = Instant::now();
    let mut client = std::net::TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(client,"POST /v1/responses HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer fixture-only\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{{}}").unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(
        response.is_empty(),
        "expired budget must not emit a new503: {response}"
    );
    assert!(start.elapsed() < Duration::from_millis(900));
    let trace = home
        .wait_records("logs/ai-gateway-traces.jsonl", 1)
        .pop()
        .unwrap()["trace"]
        .clone();
    assert_eq!(trace["outcome"], "deadline");
    assert_eq!(trace["status"], 503);
    assert!(trace["last_upstream_status"].is_null());
    assert!(trace["attempts"].as_array().unwrap().is_empty());
    assert_eq!(trace["downstream"]["bytes_accepted"], 0);
    assert_eq!(trace["downstream"]["failure"]["kind"], "timeout");
    assert_eq!(resolutions.load(Ordering::SeqCst), 1);
    assert_eq!(upstream.count(), 0);
    gateway.stop();
    drop(owner);
    std::fs::remove_file(crate::store::atomic_file::lock_path(&path)).unwrap();
}

#[test]
fn real_gateway_slow_partial_body_cannot_reset_inbound_deadline() {
    use crate::app::inference_gateway::InferenceGateway;
    let resolutions = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&resolutions);
    let _timeout = TestTimeout::enter(240);
    let mut gateway = InferenceGateway::start(
        Some(0),
        Box::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }),
        false,
    )
    .unwrap();
    let start = Instant::now();
    let mut client = std::net::TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client.write_all(b"P").unwrap();
    thread::sleep(Duration::from_millis(100));
    client.write_all(b"OST /v1/responses HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{").unwrap();
    let mut response = Vec::new();
    if let Err(error) = client.read_to_end(&mut response) {
        assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    }
    assert!(response.is_empty());
    assert!(start.elapsed() < Duration::from_millis(900));
    assert_eq!(resolutions.load(Ordering::SeqCst), 0);
    gateway.stop();
}

#[test]
fn wire_circuit_cooling_skips_send_and_rotated_credential_has_fresh_admission() {
    use crate::store::ai_route_health::{admit, Outcome};
    let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
    let client = upstream_client(&upstream.url).unwrap();
    let first = binding(&upstream.url, 0);
    let key = super::super::route_health_identity(&first);
    admit(&key)
        .unwrap()
        .finish(Outcome::Failure(Duration::from_secs(30)));
    let mut rotated = first.clone();
    rotated.api_key = "rotated-fixture-key".into();
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let active = std::cell::Cell::new(0);
    let response = send_with_route_failover(&[first, rotated.clone()], &active, &mut |candidate| {
        send_request(client.post(&candidate.base_url))
    })
    .unwrap();
    assert_eq!(active.get(), 1);
    assert_eq!(upstream.count(), 1);
    assert_eq!(super::super::read_success_body(response).unwrap(), b"{}");
    finish_route_outcome(&super::super::route_health_identity(&rotated), 200);
}

#[test]
fn wire_candidate_local_retry_finishes_before_its_circuit_is_settled() {
    let upstream = Upstream::start(vec![Reply::new(500, "{}"), Reply::new(200, "{}")]);
    let client = upstream_client(&upstream.url).unwrap();
    let configured = binding(&upstream.url, 0);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let active = std::cell::Cell::new(0);
    let response = send_with_route_failover(
        std::slice::from_ref(&configured),
        &active,
        &mut |candidate| {
            send_with_transient_retry(candidate, &mut || {
                send_request(client.post(&candidate.base_url))
            })
        },
    )
    .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(upstream.count(), 2);
    super::super::read_success_body(response).unwrap();
    finish_route_outcome(&super::super::route_health_identity(&configured), 200);
    assert!(crate::store::ai_route_health::is_healthy(
        &super::super::route_health_identity(&configured)
    ));
}

#[test]
fn wire_last_http_rejection_survives_later_circuit_denial() {
    use crate::store::ai_route_health::{admit, Outcome};
    let upstream = Upstream::start(vec![Reply::new(403, "{\"error\":\"fixture-original\"}")]);
    let client = upstream_client(&upstream.url).unwrap();
    let candidates = vec![binding(&upstream.url, 0), binding(&upstream.url, 1)];
    admit(&super::super::route_health_identity(&candidates[1]))
        .unwrap()
        .finish(Outcome::Failure(Duration::from_secs(30)));
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let active = std::cell::Cell::new(99);
    let response = send_with_route_failover(&candidates, &active, &mut |candidate| {
        send_request(client.post(&candidate.base_url))
    })
    .unwrap();
    assert_eq!(response.status().as_u16(), 403);
    assert_eq!(active.get(), 0);
    assert_eq!(
        read_error_body(response),
        b"{\"error\":\"fixture-original\"}"
    );
    assert_eq!(upstream.count(), 1);
}

#[test]
fn wire_all_circuits_denied_return_safe_503_without_any_http_send() {
    use crate::store::ai_route_health::{admit, Outcome};
    let upstream = Upstream::start(vec![]);
    let configured = binding(&upstream.url, 0);
    admit(&super::super::route_health_identity(&configured))
        .unwrap()
        .finish(Outcome::Failure(Duration::from_secs(30)));
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let result = send_with_route_failover(&[configured], &std::cell::Cell::new(0), &mut |_| {
        panic!("denied circuit reached sender")
    });
    let error = result.unwrap_err();
    assert!(matches!(error, UpstreamError::CircuitUnavailable));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut receiver = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut writer, _) = listener.accept().unwrap();
    super::super::write_upstream_failure(&mut writer, &error);
    drop(writer);
    let mut response = String::new();
    receiver.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    assert!(response.contains("himind_gateway_routes_unavailable"));
    assert!(!response.contains("fixture-only"));
    assert_eq!(upstream.count(), 0);
    assert_eq!(context().unwrap().budget.lock().unwrap().attempts(), 0);
}

#[test]
fn wire_success_headers_pin_single_probe_until_complete_validated_body() {
    use crate::store::ai_route_health::{admit, is_healthy, AdmissionDenied, Outcome};
    let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
    let client = upstream_client(&upstream.url).unwrap();
    let configured = binding(&upstream.url, 0);
    let key = super::super::route_health_identity(&configured);
    admit(&key)
        .unwrap()
        .finish(Outcome::Failure(Duration::ZERO));
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let response =
        send_with_route_failover(&[configured], &std::cell::Cell::new(0), &mut |candidate| {
            send_request(client.post(&candidate.base_url))
        })
        .unwrap();
    assert!(
        !is_healthy(&key),
        "headers must not close a half-open circuit"
    );
    assert!(matches!(admit(&key), Err(AdmissionDenied::ProbeBusy)));
    super::super::read_success_body(response).unwrap();
    assert!(
        !is_healthy(&key),
        "body completion still requires protocol outcome"
    );
    finish_route_outcome(&key, 200);
    assert!(is_healthy(&key));
    assert_eq!(upstream.count(), 1);
}

#[test]
fn wire_invalid_success_body_reopens_probe_without_replay() {
    use crate::store::ai_route_health::{admit, AdmissionDenied, Outcome};
    for (body, declared) in [("{", Some(8)), ("not-json", None), ("{\"error\":{}}", None)] {
        let mut reply = Reply::new(200, body);
        reply.declared_length = declared;
        let upstream = Upstream::start(vec![reply]);
        let client = upstream_client(&upstream.url).unwrap();
        let configured = binding(&upstream.url, 0);
        let key = super::super::route_health_identity(&configured);
        admit(&key)
            .unwrap()
            .finish(Outcome::Failure(Duration::ZERO));
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
        let response =
            send_with_route_failover(&[configured], &std::cell::Cell::new(0), &mut |candidate| {
                send_request(client.post(&candidate.base_url))
            })
            .unwrap();
        assert!(super::super::read_success_body(response).is_err());
        finish_route_outcome(&key, 502);
        assert!(matches!(admit(&key), Err(AdmissionDenied::Cooling)));
        assert!(matches!(
            send_request(client.post(&upstream.url)),
            Err(UpstreamError::Stopped(StopReason::ResponseBodyStarted))
        ));
        assert_eq!(upstream.count(), 1);
    }
}

#[test]
fn wire_scope_drop_releases_unfinished_probe_and_preserves_parent_scope() {
    use crate::store::ai_route_health::{admit, AdmissionDenied, Outcome};
    let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
    let client = upstream_client(&upstream.url).unwrap();
    let configured = binding(&upstream.url, 0);
    let key = super::super::route_health_identity(&configured);
    admit(&key)
        .unwrap()
        .finish(Outcome::Failure(Duration::ZERO));
    let _parent = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let parent = context().unwrap().budget;
    {
        let _child = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
        let response =
            send_with_route_failover(&[configured], &std::cell::Cell::new(0), &mut |candidate| {
                send_request(client.post(&candidate.base_url))
            })
            .unwrap();
        drop(response);
        assert!(matches!(admit(&key), Err(AdmissionDenied::ProbeBusy)));
    }
    assert!(matches!(admit(&key), Err(AdmissionDenied::Cooling)));
    assert!(Arc::ptr_eq(&parent, &context().unwrap().budget));
}

#[test]
fn wire_cancel_and_client_delivery_failure_do_not_punish_closed_provider() {
    use crate::store::ai_route_health::is_healthy;
    for cancel in [false, true] {
        let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
        let client = upstream_client(&upstream.url).unwrap();
        let configured = binding(&upstream.url, 0);
        let key = super::super::route_health_identity(&configured);
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
        let response =
            send_with_route_failover(&[configured], &std::cell::Cell::new(0), &mut |candidate| {
                send_request(client.post(&candidate.base_url))
            })
            .unwrap();
        drop(response);
        if cancel {
            context().unwrap().cancelled.store(true, Ordering::Release);
        } else {
            abandon_route_outcome();
        }
        finish_route_outcome(&key, 502);
        assert!(is_healthy(&key));
        assert_eq!(upstream.count(), 1);
    }
}

#[test]
fn wire_old_completed_body_cannot_clear_newer_concurrent_failure() {
    use crate::store::ai_route_health::{admit, is_healthy, Outcome};
    let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
    let client = upstream_client(&upstream.url).unwrap();
    let configured = binding(&upstream.url, 0);
    let key = super::super::route_health_identity(&configured);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let response =
        send_with_route_failover(&[configured], &std::cell::Cell::new(0), &mut |candidate| {
            send_request(client.post(&candidate.base_url))
        })
        .unwrap();
    admit(&key)
        .unwrap()
        .finish(Outcome::Failure(Duration::from_secs(30)));
    super::super::read_success_body(response).unwrap();
    finish_route_outcome(&key, 200);
    assert!(!is_healthy(&key));
}

#[test]
fn wire_protocol_failure_finishes_pending_probe_as_failed() {
    use crate::store::ai_route_health::{admit, AdmissionDenied, Outcome};
    let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
    let client = upstream_client(&upstream.url).unwrap();
    let configured = binding(&upstream.url, 0);
    let key = super::super::route_health_identity(&configured);
    admit(&key)
        .unwrap()
        .finish(Outcome::Failure(Duration::ZERO));
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let response =
        send_with_route_failover(&[configured], &std::cell::Cell::new(0), &mut |candidate| {
            send_request(client.post(&candidate.base_url))
        })
        .unwrap();
    super::super::read_success_body(response).unwrap();
    fail_route_outcome();
    assert!(matches!(admit(&key), Err(AdmissionDenied::Cooling)));
}

#[test]
fn wire_direct_details_keep_only_last_http_body_and_survive_later_circuit_denial() {
    use super::super::{send_with_route_failover_details, ResponsesFallbackOutcome};
    use crate::store::ai_route_health::{admit, Outcome};
    let first = Upstream::start(vec![Reply::new(403, "first rejection")]);
    let mut last_reply = Reply::new(403, "last rejection");
    last_reply.headers = "x-fixture-result: last-http\r\n".into();
    let last = Upstream::start(vec![last_reply]);
    let denied = Upstream::start(vec![]);
    let candidates = vec![
        binding(&first.url, 0),
        binding(&last.url, 1),
        binding(&denied.url, 2),
    ];
    admit(&super::super::route_health_identity(&candidates[2]))
        .unwrap()
        .finish(Outcome::Failure(Duration::from_secs(30)));
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let active = std::cell::Cell::new(99);
    let outcome = send_with_route_failover_details(&candidates, &active, &mut |candidate| {
        let response =
            send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))?;
        Ok(ResponsesFallbackOutcome {
            response,
            namespace_tools: Default::default(),
            preapplied: 0,
            body: Some(candidate.id.as_bytes().to_vec()),
            applied: if candidate.id == candidates[0].id {
                vec!["reasoning_history"]
            } else {
                vec!["tool_history"]
            },
        })
    })
    .unwrap();
    assert_eq!(active.get(), 1);
    assert_eq!(outcome.body.as_deref(), Some(candidates[1].id.as_bytes()));
    assert_eq!(outcome.applied, ["tool_history"]);
    assert_eq!(outcome.response.status().as_u16(), 403);
    assert_eq!(
        outcome.response.headers().get("x-fixture-result").unwrap(),
        "last-http"
    );
    assert_eq!(read_error_body(outcome.response), b"last rejection");
    assert_eq!((first.count(), last.count(), denied.count()), (1, 1, 0));
}

#[test]
fn wire_direct_final_success_without_fallback_does_not_inherit_earlier_details() {
    use super::super::{send_with_route_failover_details, ResponsesFallbackOutcome};
    let first = Upstream::start(vec![Reply::new(403, "first rejection")]);
    let last = Upstream::start(vec![Reply::new(200, "{}")]);
    let candidates = vec![binding(&first.url, 0), binding(&last.url, 1)];
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let active = std::cell::Cell::new(99);
    let outcome = send_with_route_failover_details(&candidates, &active, &mut |candidate| {
        let response =
            send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))?;
        let changed = candidate.id == candidates[0].id;
        Ok(ResponsesFallbackOutcome {
            response,
            namespace_tools: Default::default(),
            preapplied: 0,
            body: changed.then(|| b"old degraded request".to_vec()),
            applied: if changed {
                vec!["reasoning_history"]
            } else {
                Vec::new()
            },
        })
    })
    .unwrap();
    assert_eq!(active.get(), 1);
    assert!(outcome.body.is_none());
    assert!(outcome.applied.is_empty());
    assert_eq!(
        super::super::read_success_body(outcome.response).unwrap(),
        b"{}"
    );
    finish_route_outcome(&super::super::route_health_identity(&candidates[1]), 200);
    assert_eq!((first.count(), last.count()), (1, 1));
}

#[test]
fn wire_service_success_headers_retain_slots_until_response_drop_without_paid_fallback() {
    use super::super::service_admission;
    let upstream = Upstream::start((0..5).map(|_| Reply::new(200, "{}")).collect());
    let fallback = Upstream::start(vec![]);
    let candidates = vec![binding(&upstream.url, 6201), binding(&fallback.url, 6202)];
    let primary = &candidates[0];
    let key = super::super::route_health_identity(primary);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let active = std::cell::Cell::new(99);
    let mut send = |candidate: &GatewayBinding| {
        send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))
    };
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(send_with_route_failover(&candidates, &active, &mut send).unwrap());
    }
    assert_eq!(
        service_admission::counts(&primary.service, &primary.api_key),
        Some((4, 0))
    );
    assert!(matches!(
        send_with_route_failover(&candidates, &active, &mut send),
        Err(UpstreamError::ServiceBusy(
            service_admission::Denied::WaitTimeout
        ))
    ));
    assert_eq!((upstream.count(), fallback.count()), (4, 0));
    assert!(crate::store::ai_route_health::is_healthy(&key));
    assert_eq!(context().unwrap().budget.lock().unwrap().attempts(), 4);
    drop(held.pop());
    let last = send_with_route_failover(&candidates, &active, &mut send).unwrap();
    assert_eq!(upstream.count(), 5);
    drop(held);
    assert_eq!(
        service_admission::counts(&primary.service, &primary.api_key),
        Some((1, 0))
    );
    assert_eq!(last.text().unwrap(), "{}");
    assert_eq!(
        service_admission::counts(&primary.service, &primary.api_key),
        Some((0, 0))
    );
}

#[test]
fn wire_service_model_client_and_protocol_aliases_share_occupancy_but_rotated_credentials_do_not() {
    use super::super::service_admission;
    let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
    let original = binding(&upstream.url, 6203);
    let held: Vec<_> = (0..4)
        .map(|_| {
            service_admission::acquire(
                &original.service,
                &original.api_key,
                Instant::now() + Duration::from_secs(5),
                &AtomicBool::new(false),
            )
            .unwrap()
        })
        .collect();
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
    let active = std::cell::Cell::new(0);
    let mut alias = original.clone();
    alias.client = "different-client".into();
    alias.upstream_model = "different-model".into();
    alias.protocol = "openai-chat".into();
    let mut sends = 0;
    assert!(matches!(
        send_with_route_failover(&[alias.clone()], &active, &mut |_| {
            sends += 1;
            unreachable!("busy alias must not send")
        }),
        Err(UpstreamError::ServiceBusy(_))
    ));
    assert_eq!(sends, 0);
    alias.api_key = "rotated-fixture-only".into();
    let response = send_with_route_failover(&[alias], &active, &mut |candidate| {
        send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))
    })
    .unwrap();
    assert_eq!(response.text().unwrap(), "{}");
    assert_eq!(upstream.count(), 1);
    drop(held);
    assert_eq!(
        service_admission::counts(&original.service, &original.api_key),
        Some((0, 0))
    );
}

#[test]
fn wire_service_wait_cancellation_and_deadline_send_nothing_and_leave_health_unchanged() {
    use super::super::service_admission;
    for cancel in [true, false] {
        let upstream = Upstream::start(vec![]);
        let primary = binding(&upstream.url, if cancel { 6204 } else { 6205 });
        let held: Vec<_> = (0..4)
            .map(|_| {
                service_admission::acquire(
                    &primary.service,
                    &primary.api_key,
                    Instant::now() + Duration::from_secs(5),
                    &AtomicBool::new(false),
                )
                .unwrap()
            })
            .collect();
        let _scope = RequestScope::enter(
            Instant::now(),
            if cancel {
                Duration::from_secs(3)
            } else {
                Duration::from_millis(40)
            },
            8,
        );
        let flag = Arc::clone(&context().unwrap().cancelled);
        let worker = cancel.then(|| {
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(30));
                flag.store(true, Ordering::Release);
            })
        });
        let active = std::cell::Cell::new(99);
        let result = send_with_route_failover(&[primary.clone()], &active, &mut |_| {
            panic!("waiting request must not send")
        });
        if let Some(worker) = worker {
            worker.join().unwrap();
        }
        assert!(
            matches!(result, Err(UpstreamError::Stopped(reason)) if reason == if cancel {StopReason::Cancelled} else {StopReason::Deadline})
        );
        assert_eq!(upstream.count(), 0);
        assert_eq!(context().unwrap().budget.lock().unwrap().attempts(), 0);
        assert_eq!(
            service_admission::counts(&primary.service, &primary.api_key),
            Some((4, 0))
        );
        assert!(crate::store::ai_route_health::is_healthy(
            &super::super::route_health_identity(&primary)
        ));
        drop(held);
    }
}

#[test]
fn wire_service_one_slot_spans_compatibility_and_transient_retries() {
    use super::super::service_admission;
    for compatibility in [true, false] {
        let upstream = Upstream::start(vec![
            if compatibility {
                Reply::new(
                    400,
                    r#"{"error":{"message":"Unsupported reasoning item in input"}}"#,
                )
            } else {
                Reply::new(500, "{}")
            },
            Reply::new(200, "{}"),
        ]);
        let candidate = binding(&upstream.url, if compatibility { 6206 } else { 6207 });
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(5), 8);
        let active = std::cell::Cell::new(99);
        let response = send_with_route_failover(&[candidate.clone()], &active, &mut |binding| {
            let mut send = |body: &[u8]| {
                assert_eq!(
                    service_admission::counts(&binding.service, &binding.api_key),
                    Some((1, 0))
                );
                send_request(
                    upstream_client(&binding.base_url)?
                        .post(&binding.base_url)
                        .body(body.to_vec()),
                )
            };
            if compatibility {
                send_responses_with_compatibility_fallback(
                    binding,
                    br#"{"input":[{"type":"reasoning","summary":[]}]}"#,
                    &mut send,
                )
                .map(|outcome| outcome.response)
                .map_err(|error| match error {
                    ResponsesFallbackFailure::Upstream(error) => error,
                    other => panic!("unexpected fixture failure: {other:?}"),
                })
            } else {
                send_with_transient_retry(binding, &mut || send(b"{}"))
            }
        })
        .unwrap();
        assert_eq!(upstream.count(), 2);
        assert_eq!(
            service_admission::counts(&candidate.service, &candidate.api_key),
            Some((1, 0))
        );
        drop(response);
        assert_eq!(
            service_admission::counts(&candidate.service, &candidate.api_key),
            Some((0, 0))
        );
    }
}

#[test]
fn wire_service_cooling_candidate_skips_queue_and_probe_is_not_reserved_while_waiting() {
    use super::super::service_admission;
    use crate::store::ai_route_health::{admit, is_healthy, Outcome};
    let upstream = Upstream::start(vec![]);
    let candidate = binding(&upstream.url, 6208);
    let key = super::super::route_health_identity(&candidate);
    let held: Vec<_> = (0..4)
        .map(|_| {
            service_admission::acquire(
                &candidate.service,
                &candidate.api_key,
                Instant::now() + Duration::from_secs(5),
                &AtomicBool::new(false),
            )
            .unwrap()
        })
        .collect();
    admit(&key)
        .unwrap()
        .finish(Outcome::Failure(Duration::from_secs(30)));
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
    let active = std::cell::Cell::new(99);
    assert!(matches!(
        send_with_route_failover(&[candidate.clone()], &active, &mut |_| panic!(
            "cooling route"
        )),
        Err(UpstreamError::CircuitUnavailable)
    ));
    assert_eq!(
        service_admission::counts(&candidate.service, &candidate.api_key),
        Some((4, 0))
    );
    let mut candidate = candidate.clone();
    candidate.upstream_model = "immediately-expired-probe".into();
    let key = super::super::route_health_identity(&candidate);
    admit(&key)
        .unwrap()
        .finish(Outcome::Failure(Duration::ZERO));
    let observer = thread::spawn({
        let key = key.clone();
        let candidate = candidate.clone();
        move || {
            let until = Instant::now() + Duration::from_secs(2);
            while service_admission::counts(&candidate.service, &candidate.api_key) != Some((4, 1))
            {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(1));
            }
            let probe = admit(&key).expect("queue must not reserve a half-open probe");
            probe.finish(Outcome::Healthy);
        }
    });
    assert!(matches!(
        send_with_route_failover(&[candidate.clone()], &active, &mut |_| panic!("still busy")),
        Err(UpstreamError::ServiceBusy(_))
    ));
    observer.join().unwrap();
    assert!(is_healthy(&key));
    assert_eq!(upstream.count(), 0);
    drop(held);
}

#[test]
fn wire_service_local_busy_maps_to_safe_503_without_leaking_identity() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let (mut server, _) = listener.accept().unwrap();
    let error = UpstreamError::ServiceBusy(super::super::service_admission::Denied::Full);
    assert!(!error.permits_failover());
    assert_eq!(error.failure_class(), None);
    assert!(matches!(
        super::super::write_upstream_failure(&mut server, &error),
        super::super::GatewayError::Answered
    ));
    drop(server);
    let mut reply = String::new();
    client.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 503"));
    assert!(reply.contains("himind_gateway_service_busy"));
    assert!(!reply.contains("Full") && !reply.contains("fixture-only"));
}

struct StalledWire {
    url: String,
    ready: Option<std::sync::mpsc::Receiver<()>>,
    worker: Option<JoinHandle<()>>,
}
impl StalledWire {
    fn start(status: Option<u16>) -> Self {
        Self::with_prefix(status, 0)
    }
    fn with_prefix(status: Option<u16>, prefix: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (ready, observed) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < until);
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => panic!("accept: {e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            read_request(&mut socket).unwrap();
            if let Some(status) = status {
                write!(socket, "HTTP/1.1 {status} Fixture\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", prefix + 1000).unwrap();
                if prefix > 0 {
                    socket.write_all(&vec![b'x'; prefix]).unwrap();
                }
                socket.flush().unwrap();
            }
            ready.send(()).unwrap();
            // No bytes/headers arrive to complete the client future. Only actual
            // client transport cancellation can close/reset this connection.
            match socket.read(&mut [0u8; 1]) {
                Ok(0) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::BrokenPipe
                    ) =>
                {
                    ()
                }
                result => panic!("upstream transport remained open: {result:?}"),
            }
        });
        Self {
            url,
            ready: Some(observed),
            worker: Some(worker),
        }
    }
    fn finish(mut self) {
        self.worker.take().unwrap().join().unwrap();
    }
}
impl Drop for StalledWire {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[test]
fn wire_cancelling_pending_headers_closes_remote_and_does_not_penalize_or_failover() {
    let mut upstream = StalledWire::start(None);
    let fallback = Upstream::start(vec![]);
    let candidate = binding(&upstream.url, 6401);
    let key = super::super::route_health_identity(&candidate);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(4), 8);
    let flag = Arc::clone(&context().unwrap().cancelled);
    let ready = upstream.ready.take().unwrap();
    let worker = thread::spawn(move || {
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        flag.store(true, Ordering::Release);
    });
    let active = std::cell::Cell::new(99);
    let result = send_with_route_failover(
        &[candidate.clone(), binding(&fallback.url, 6402)],
        &active,
        &mut |candidate| {
            send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))
        },
    );
    worker.join().unwrap();
    assert!(matches!(
        result,
        Err(UpstreamError::Stopped(StopReason::Cancelled))
    ));
    assert_eq!(fallback.count(), 0);
    assert_eq!(context().unwrap().budget.lock().unwrap().attempts(), 1);
    assert!(crate::store::ai_route_health::is_healthy(&key));
    assert_eq!(
        super::super::service_admission::counts(&candidate.service, &candidate.api_key),
        Some((0, 0))
    );
    upstream.finish();
}

#[test]
fn wire_deadline_pending_headers_closes_remote_without_provider_penalty() {
    let upstream = StalledWire::start(None);
    let candidate = binding(&upstream.url, 6403);
    let key = super::super::route_health_identity(&candidate);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_millis(250), 8);
    let result =
        send_with_route_failover(&[candidate], &std::cell::Cell::new(99), &mut |candidate| {
            send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))
        });
    assert!(matches!(
        result,
        Err(UpstreamError::Stopped(StopReason::Deadline))
    ));
    assert!(crate::store::ai_route_health::is_healthy(&key));
    upstream.finish();
}

#[test]
fn wire_cancelling_pending_success_or_error_chunk_closes_remote_before_response_drop() {
    for status in [200, 500] {
        let upstream = StalledWire::start(Some(status));
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(4), 8);
        let mut response =
            send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url)).unwrap();
        let flag = Arc::clone(&context().unwrap().cancelled);
        let pending = super::super::transport_runtime::pending_count();
        let worker = thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(2);
            while super::super::transport_runtime::pending_count() == pending {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(1));
            }
            flag.store(true, Ordering::Release);
        });
        if status == 200 {
            let error = response.read(&mut [0u8; 1]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
            assert!(matches!(
                context()
                    .unwrap()
                    .budget
                    .lock()
                    .unwrap()
                    .admit_at(Instant::now()),
                Err(StopReason::ResponseBodyStarted)
            ));
        } else {
            assert_eq!(response.failure_class(), Some(FailureClass::Transient));
            assert!(!response.error_complete);
        }
        worker.join().unwrap();
        // Keep response alive: closure must result from aborting the reader,
        // rather than this test dropping its response object.
        upstream.finish();
        assert_eq!(response.status().as_u16(), status);
        assert!(response.response.is_none());
        drop(response);
    }
}

#[test]
fn wire_deadline_during_success_body_closes_remote_and_abandons_health() {
    let upstream = StalledWire::start(Some(200));
    let candidate = binding(&upstream.url, 6404);
    let key = super::super::route_health_identity(&candidate);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_millis(250), 8);
    let mut response = send_with_route_failover(
        &[candidate.clone()],
        &std::cell::Cell::new(0),
        &mut |candidate| {
            send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))
        },
    )
    .unwrap();
    assert_eq!(
        response.read(&mut [0u8; 1]).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    fail_route_outcome();
    assert!(crate::store::ai_route_health::is_healthy(&key));
    assert_eq!(
        super::super::service_admission::counts(&candidate.service, &candidate.api_key),
        Some((0, 0))
    );
    upstream.finish();
}

#[test]
fn wire_async_chunk_adapter_preserves_small_reads_status_headers_and_error_replay() {
    for status in [200, 403] {
        let upstream = Upstream::start(vec![Reply::new(status, "chunk-adapter")]);
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
        let mut response =
            send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url)).unwrap();
        if status == 403 {
            assert_eq!(response.failure_class(), Some(FailureClass::Forbidden));
        }
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(
            response.headers().get("content-type").unwrap(),
            "application/json"
        );
        let mut actual = Vec::new();
        let mut tiny = [0u8; 2];
        loop {
            let count = response.read(&mut tiny).unwrap();
            if count == 0 {
                break;
            }
            actual.extend_from_slice(&tiny[..count]);
        }
        assert_eq!(actual, b"chunk-adapter");
        assert_eq!(upstream.count(), 1);
    }
}

#[test]
fn forbidden_route_fails_over_without_opening_the_health_circuit() {
    let primary = Upstream::start(vec![Reply::new(
        403,
        r#"{"error":{"code":"access_denied"}}"#,
    )]);
    let fallback = Upstream::start(vec![Reply::new(200, "fallback-response")]);
    let primary_binding = binding(&primary.url, 6411);
    let fallback_binding = binding(&fallback.url, 6412);
    let primary_identity = super::super::route_health_identity(&primary_binding);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(4), 8);
    let active = std::cell::Cell::new(0);

    let response = send_with_route_failover(
        &[primary_binding, fallback_binding],
        &active,
        &mut |candidate| {
            send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))
        },
    )
    .unwrap();

    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(active.get(), 1);
    assert_eq!(primary.count(), 1);
    assert_eq!(fallback.count(), 1);
    assert!(crate::store::ai_route_health::is_healthy(&primary_identity));
    drop(response);
}

#[test]
fn wire_cancelled_read_to_end_is_terminal_and_does_not_spin() {
    // A bounded wrapper turns a regression into a prompt failure, rather than
    // allowing std::io's automatic Interrupted retry to hang the test process.
    struct BoundedReads<'a> {
        response: &'a mut UpstreamResponse,
        reads: usize,
    }
    impl Read for BoundedReads<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            if self.reads > 2 {
                return Err(io::Error::other("cancel_read_retried"));
            }
            self.response.read(buffer)
        }
    }
    for status in [200, 500] {
        let upstream = Upstream::start(vec![Reply::new(status, "{}")]);
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
        let mut response =
            send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url)).unwrap();
        context().unwrap().cancelled.store(true, Ordering::Release);
        let mut bounded = BoundedReads {
            response: &mut response,
            reads: 0,
        };
        let error = bounded.read_to_end(&mut Vec::new()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(
            bounded.reads, 1,
            "permanent cancellation must not be retried"
        );
        assert!(response.response.is_none());
    }
}

#[test]
fn wire_oversized_retryable_error_closes_remote_before_service_slot_release() {
    use super::super::service_admission;
    use crate::store::ai_route_health::{admit, Outcome};
    let upstream = StalledWire::with_prefix(Some(500), super::super::ERROR_BODY_LIMIT + 1);
    let fallback = Upstream::start(vec![]);
    let primary = binding(&upstream.url, 6801);
    let cooling = binding(&fallback.url, 6802);
    admit(&super::super::route_health_identity(&cooling))
        .unwrap()
        .finish(Outcome::Failure(Duration::from_secs(30)));
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(4), 8);
    let active = std::cell::Cell::new(99);
    let mut response =
        send_with_route_failover(&[primary.clone(), cooling], &active, &mut |candidate| {
            send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))
        })
        .unwrap();
    assert_eq!(response.status().as_u16(), 500);
    assert_eq!(active.get(), 0);
    assert_eq!(fallback.count(), 0);
    assert_eq!(context().unwrap().budget.lock().unwrap().attempts(), 1);
    assert_eq!(
        service_admission::counts(&primary.service, &primary.api_key),
        Some((0, 0))
    );
    assert!(
        response.response.is_none(),
        "diagnostic-only response must not retain an uncounted wire"
    );
    // Keep the wrapper alive until the remote peer observes EOF/reset. The
    // unsent remainder prevents a normal complete-body EOF from proving this.
    upstream.finish();
    assert_eq!(
        response.headers().get("content-type").unwrap(),
        "application/json"
    );
    let raw = super::super::read_error_body(&mut response);
    assert_eq!(raw.len(), super::super::ERROR_BODY_LIMIT);
    assert!(raw.iter().all(|byte| *byte == b'x'));
    assert_eq!(response.failure_class(), Some(FailureClass::Transient));
}

#[test]
fn wire_dns_saturation_is_local_and_does_not_penalize_or_switch_provider() {
    use super::super::transport_dns;
    let fallback = Upstream::start(vec![]);
    let primary = binding("http://dns-capacity-fixture.invalid", 7101);
    let key = super::super::route_health_identity(&primary);
    let client = reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(transport_dns::saturated_for_test())
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
    let result = send_with_route_failover(
        &[primary.clone(), binding(&fallback.url, 7102)],
        &std::cell::Cell::new(99),
        &mut |candidate| send_request(client.post(&candidate.base_url)),
    );
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("saturated DNS was sent"),
    };
    assert!(matches!(
        error,
        UpstreamError::ServiceBusy(super::super::service_admission::Denied::Capacity)
    ));
    assert!(!error.permits_failover());
    assert_eq!(error.failure_class(), None);
    assert!(!error.to_string().contains("invalid"));
    assert_eq!(fallback.count(), 0);
    assert!(crate::store::ai_route_health::is_healthy(&key));
    assert_eq!(context().unwrap().budget.lock().unwrap().attempts(), 1);
    assert_eq!(
        super::super::service_admission::counts(&primary.service, &primary.api_key),
        Some((0, 0))
    );
}

#[test]
fn wire_gateway_shared_system_resolver_reaches_localhost_without_proxy() {
    use super::super::transport_dns;
    let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
    let url = upstream.url.replace("127.0.0.1", "localhost");
    let before = transport_dns::submitted_count();
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
    let response = send_request(upstream_client(&url).unwrap().post(&url)).unwrap();
    assert_eq!(response.text().unwrap(), "{}");
    assert_eq!(upstream.count(), 1);
    assert_eq!(transport_dns::submitted_count() - before, 1);
}

fn trace_snapshot() -> serde_json::Value {
    serde_json::to_value(context().unwrap().trace.snapshot().unwrap()).unwrap()
}

#[test]
fn trace_request_id_scope_restores_nested_unwind_and_is_thread_local() {
    assert!(super::super::current_request_id().is_empty());
    let outer = RequestScope::enter(Instant::now(), Duration::from_secs(2), 8);
    let id = super::super::current_request_id();
    assert_eq!(trace_snapshot()["request_id"], id);
    assert!(id.starts_with("req_himind_"));
    assert!(std::panic::catch_unwind(|| {
        let _inner = RequestScope::enter(Instant::now(), Duration::from_secs(1), 8);
        assert_ne!(super::super::current_request_id(), id);
        assert_eq!(
            trace_snapshot()["request_id"],
            super::super::current_request_id()
        );
        panic!("fixture unwind");
    })
    .is_err());
    assert_eq!(super::super::current_request_id(), id);
    let other = thread::spawn(|| {
        assert!(super::super::current_request_id().is_empty());
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(1), 8);
        super::super::current_request_id()
    })
    .join()
    .unwrap();
    assert_ne!(id, other);
    drop(outer);
    assert!(super::super::current_request_id().is_empty());
}

#[test]
fn trace_wire_failover_keeps_one_id_two_routes_and_refines_quota_without_payload() {
    let rejected = Upstream::start(vec![Reply::new(
        402,
        r#"{"error":{"code":"insufficient_quota","message":"PRIVATE-PROMPT"}}"#,
    )]);
    let accepted = Upstream::start(vec![Reply::new(200, "{}")]);
    let a = binding(&rejected.url, 7701);
    let b = binding(&accepted.url, 7702);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
    let id = super::super::current_request_id();
    let response = send_with_route_failover(
        &[a.clone(), b.clone()],
        &std::cell::Cell::new(99),
        &mut |candidate| {
            assert_eq!(super::super::current_request_id(), id);
            send_request(
                upstream_client(&candidate.base_url)?
                    .post(&candidate.base_url)
                    .body("PRIVATE-REQUEST"),
            )
        },
    )
    .unwrap();
    assert_eq!(response.text().unwrap(), "{}");
    let trace = trace_snapshot();
    let attempts = trace["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["number"], 1);
    assert_eq!(attempts[1]["number"], 2);
    assert_eq!(attempts[0]["status"], 402);
    assert_eq!(attempts[0]["http_failure"], "quota");
    assert_eq!(attempts[1]["status"], 200);
    assert_ne!(attempts[0]["route"], attempts[1]["route"]);
    assert!(attempts.iter().all(|a| a["headers_elapsed_ms"].is_u64()));
    let admissions: Vec<_> = trace["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "service_admission")
        .collect();
    assert_eq!(admissions.len(), 2);
    assert!(admissions
        .iter()
        .all(|e| e["queued"] == false && e["wait_ms"] == 0 && e["result"]["kind"] == "admitted"));
    assert_eq!((rejected.count(), accepted.count()), (1, 1));
    let json = trace.to_string();
    for raw in [
        &rejected.url,
        &accepted.url,
        &a.api_key,
        &a.token,
        "PRIVATE-PROMPT",
        "PRIVATE-REQUEST",
    ] {
        assert!(!json.contains(raw), "{json}");
    }
}

#[test]
fn trace_same_route_retry_uses_budget_ordinals_and_records_approved_backoff() {
    let upstream = Upstream::start(vec![Reply::new(500, "{}"), Reply::new(200, "{}")]);
    let candidate = binding(&upstream.url, 7703);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
    let response =
        send_with_route_failover(&[candidate], &std::cell::Cell::new(99), &mut |candidate| {
            send_with_transient_retry(candidate, &mut || {
                send_request(upstream_client(&candidate.base_url)?.post(&candidate.base_url))
            })
        })
        .unwrap();
    assert_eq!(response.text().unwrap(), "{}");
    let trace = trace_snapshot();
    let attempts = trace["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["route"], attempts[1]["route"]);
    assert_eq!(attempts[0]["number"], 1);
    assert_eq!(attempts[1]["number"], 2);
    assert_eq!(attempts[0]["http_failure"], "transient");
    let waits: Vec<_> = trace["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "retry_wait")
        .collect();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0]["permitted"], true);
    assert!(waits[0]["delay_ms"].as_u64().unwrap() <= 5000);
    assert_eq!(upstream.count(), 2);
}

#[test]
fn trace_pre_cancelled_request_keeps_stop_fact_without_admitted_attempt_or_wire() {
    let upstream = Upstream::start(vec![]);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(1), 8);
    context().unwrap().cancelled.store(true, Ordering::Release);
    let result = send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url));
    assert!(matches!(
        result,
        Err(UpstreamError::Stopped(StopReason::Cancelled))
    ));
    let trace = trace_snapshot();
    assert!(trace["attempts"].as_array().unwrap().is_empty());
    assert_eq!(trace["events"][0]["kind"], "stopped");
    assert_eq!(trace["events"][0]["error"]["reason"], "cancelled");
    assert_eq!(upstream.count(), 0);
}

#[test]
fn trace_wait_cancellation_has_real_queue_fact_and_no_attempt() {
    let upstream = Upstream::start(vec![]);
    let candidate = binding(&upstream.url, 7704);
    let idle = AtomicBool::new(false);
    let held: Vec<_> = (0..4)
        .map(|_| {
            super::super::service_admission::acquire(
                &candidate.service,
                &candidate.api_key,
                Instant::now() + Duration::from_secs(3),
                &idle,
            )
            .unwrap()
        })
        .collect();
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(2), 8);
    let flag = Arc::clone(&context().unwrap().cancelled);
    let service = candidate.service.clone();
    let credential = candidate.api_key.clone();
    let worker = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(1);
        while super::super::service_admission::counts(&service, &credential) != Some((4, 1)) {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(10));
        flag.store(true, Ordering::Release);
    });
    let result = send_with_route_failover(&[candidate], &std::cell::Cell::new(99), &mut |_| {
        panic!("must not send")
    });
    worker.join().unwrap();
    assert!(matches!(
        result,
        Err(UpstreamError::Stopped(StopReason::Cancelled))
    ));
    let trace = trace_snapshot();
    assert!(trace["attempts"].as_array().unwrap().is_empty());
    let queue = trace["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "service_admission")
        .unwrap();
    assert_eq!(queue["queued"], true);
    assert!(queue["wait_ms"].as_u64().unwrap() >= 10);
    assert_eq!(queue["result"]["kind"], "denied");
    assert_eq!(queue["result"]["reason"], "cancelled");
    assert_eq!(upstream.count(), 0);
    drop(held);
}

#[test]
fn observer_lock_faults_do_not_change_actual_wire_result_or_request_id() {
    for poison in [false, true] {
        let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
        let handle = Arc::clone(&context().unwrap().trace);
        let id = super::super::current_request_id();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let held = if poison {
            assert!(
                std::panic::catch_unwind(|| handle.update(|_| panic!("fixture poison"))).is_err()
            );
            None
        } else {
            let observer = Arc::clone(&handle);
            let worker = thread::spawn(move || {
                observer.update(|_| {
                    ready_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                })
            });
            ready_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            Some(worker)
        };
        let began = Instant::now();
        let response =
            send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url)).unwrap();
        assert_eq!(response.text().unwrap(), "{}");
        assert!(began.elapsed() < Duration::from_secs(1));
        assert_eq!(super::super::current_request_id(), id);
        if let Some(worker) = held {
            release_tx.send(()).unwrap();
            worker.join().unwrap();
        }
        let record = serde_json::to_value(handle.snapshot().unwrap()).unwrap();
        assert_eq!(record["request_id"], id);
        assert!(record["collection_losses"].as_u64().unwrap() >= 3);
        assert_eq!(upstream.count(), 1);
    }
}

fn trace_output_pair() -> (std::net::TcpStream, std::net::TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let reader = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    (reader, listener.accept().unwrap().0)
}

#[test]
fn actual_sse_wire_sets_ttft_only_after_complete_content_event_not_role_or_partial_chunk() {
    let chunks = [
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n: keepalive\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hel",
        "lo\"}}]}\n\n",
        "data: [DONE]\n\n",
    ];
    let sizes: Vec<_> = chunks
        .iter()
        .scan(0usize, |total, text| {
            *total += text.len();
            Some(*total)
        })
        .collect();
    let length = *sizes.last().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (advance, phases) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        let mut socket = listener.accept().unwrap().0;
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        read_request(&mut socket).unwrap();
        write!(socket, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n").unwrap();
        for chunk in chunks {
            socket.write_all(chunk.as_bytes()).unwrap();
            socket.flush().unwrap();
            phases.recv_timeout(Duration::from_secs(3)).unwrap();
            thread::sleep(Duration::from_millis(10));
        }
    });
    struct Observed {
        inner: UpstreamResponse,
        trace: Arc<request_trace::Handle>,
        received: usize,
        phase: usize,
        sizes: Vec<usize>,
        advance: std::sync::mpsc::Sender<()>,
    }
    impl Read for Observed {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.phase < self.sizes.len() && self.received >= self.sizes[self.phase] {
                let snapshot = serde_json::to_value(self.trace.snapshot().unwrap()).unwrap();
                assert!(snapshot["first_upstream_body_byte_ms"].is_u64());
                assert_eq!(
                    snapshot["ttft_ms"].is_u64(),
                    self.phase >= 2,
                    "phase={} {snapshot}",
                    self.phase
                );
                self.advance.send(()).unwrap();
                self.phase += 1;
            }
            let count = self.inner.read(buffer)?;
            self.received += count;
            Ok(count)
        }
    }
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(3), 8);
    let response = send_request(upstream_client(&url).unwrap().post(&url)).unwrap();
    let mut response = Observed {
        inner: response,
        trace: Arc::clone(&context().unwrap().trace),
        received: 0,
        phase: 0,
        sizes,
        advance,
    };
    let (mut client, mut output) = trace_output_pair();
    assert!(super::super::relay_stream(
        &mut output,
        &mut response,
        "trace-fixture",
        "openai-chat",
        |line| format!("{line}\n")
    ));
    assert_eq!(response.phase, 4);
    worker.join().unwrap();
    drop(output);
    let mut wire = String::new();
    client.read_to_string(&mut wire).unwrap();
    assert!(wire.contains("hello") && wire.contains("[DONE]"));
    let trace = trace_snapshot();
    assert!(
        trace["ttft_ms"].as_u64().unwrap()
            >= trace["first_upstream_body_byte_ms"].as_u64().unwrap() + 10
    );
    assert!(trace["buffered_response_complete_ms"].is_null());
    assert_eq!(trace["attempts"][0]["body_bytes_received"], length);
}

#[test]
fn rejected_or_unfinished_sse_event_never_sets_semantic_ttft() {
    for body in [
        "data: {\"choices\":[{\"delta\":{\"content\":\"unfinished\"}}]}\n",
        "data: {\"error\":{},\"choices\":[{\"delta\":{\"content\":\"rejected\"}}]}\n\n",
        "event: error\ndata: {\"choices\":[{\"delta\":{\"content\":\"rejected\"}}]}\n\n",
    ] {
        let upstream = Upstream::start(vec![Reply::new(200, body)]);
        let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(2), 8);
        let mut response =
            send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url)).unwrap();
        let (_client, mut output) = trace_output_pair();
        assert!(!super::super::relay_stream(
            &mut output,
            &mut response,
            "trace-fixture",
            "openai-chat",
            |line| format!("{line}\n")
        ));
        let trace = trace_snapshot();
        assert!(trace["first_upstream_body_byte_ms"].is_u64());
        assert!(trace["ttft_ms"].is_null());
        assert_eq!(upstream.count(), 1);
    }
}

#[test]
fn buffered_success_records_validation_completion_without_claiming_streaming_ttft() {
    let upstream = Upstream::start(vec![Reply::new(200, "{\"choices\":[]}")]);
    let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(2), 8);
    let response =
        send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url)).unwrap();
    assert!(super::super::read_success_body(response).is_ok());
    let trace = trace_snapshot();
    assert!(trace["first_upstream_body_byte_ms"].is_u64());
    assert!(trace["buffered_response_complete_ms"].is_u64());
    assert!(trace["ttft_ms"].is_null());
}

#[test]
fn poisoned_observer_persists_authoritative_cancel_deadline_and_panic_outcomes() {
    let _env = crate::store::paths::test_env_lock();
    let root = std::env::temp_dir().join(format!(
        "gateway-finalize-poison-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&root).unwrap();
    struct Restore {
        previous: Option<std::ffi::OsString>,
        root: std::path::PathBuf,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            super::super::persistence::flush_for_test();
            match self.previous.take() {
                Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                None => std::env::remove_var("HIMIND_AGENT_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
    let _restore = Restore {
        previous: std::env::var_os("HIMIND_AGENT_HOME"),
        root: root.clone(),
    };
    std::env::set_var("HIMIND_AGENT_HOME", &root);
    super::super::persistence::initialize();
    super::super::persistence::flush_for_test();
    let mut ids = Vec::new();
    for expected in ["cancelled", "deadline", "panicked"] {
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut id = String::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let started = if expected == "deadline" {
                Instant::now() - Duration::from_secs(2)
            } else {
                Instant::now()
            };
            let scope = RequestScope::enter_with_cancellation(
                started,
                Duration::from_secs(1),
                8,
                Arc::clone(&cancelled),
            );
            id = request_id();
            trace_result(200);
            let handle = Arc::clone(&context().unwrap().trace);
            assert!(std::panic::catch_unwind(
                || handle.update(|_| panic!("fixture collector poison"))
            )
            .is_err());
            if expected == "cancelled" {
                cancelled.store(true, Ordering::Release);
            }
            if expected == "panicked" {
                panic!("fixture request unwind");
            }
            drop(scope);
        }));
        assert_eq!(result.is_err(), expected == "panicked");
        super::super::persistence::flush_for_test();
        let text = std::fs::read_to_string(root.join("logs/ai-gateway-traces.jsonl")).unwrap();
        let envelope: serde_json::Value =
            serde_json::from_str(text.lines().last().unwrap()).unwrap();
        let record = &envelope["trace"];
        assert_eq!(record["request_id"], id);
        assert_eq!(record["status"], 200);
        assert_eq!(record["outcome"], expected);
        assert!(record["collection_losses"].as_u64().unwrap() >= 1);
        ids.push(id);
    }
    assert_ne!(ids[0], ids[1]);
    assert_ne!(ids[1], ids[2]);
    assert_eq!(request_id(), "");
}

// Downstream contracts use only isolated local HTTP fixtures and captured homes.
struct DeliveryHome {
    root: std::path::PathBuf,
    previous: Option<std::ffi::OsString>,
}
impl DeliveryHome {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "gateway-delivery-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        super::super::persistence::initialize();
        super::super::persistence::flush_for_test();
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        Self { root, previous }
    }
    fn wait_records(&self, relative: &str, count: usize) -> Vec<serde_json::Value> {
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            super::super::persistence::flush_for_test();
            let raw = std::fs::read_to_string(self.root.join(relative)).unwrap_or_default();
            let records: Vec<serde_json::Value> = raw
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            if records.len() >= count {
                return records;
            }
            assert!(
                Instant::now() < end,
                "pending trace producer did not finish"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn records(&self, relative: &str) -> Vec<serde_json::Value> {
        super::super::persistence::flush_for_test();
        std::fs::read_to_string(self.root.join(relative))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}
impl Drop for DeliveryHome {
    fn drop(&mut self) {
        super::super::persistence::flush_for_test();
        match self.previous.take() {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

fn delivery_body(protocol: &str) -> String {
    use serde_json::json;
    match protocol {
        "openai-chat" => json!({"id":"delivery-fixture","object":"chat.completion","model":"fixture","choices":[{"index":0,"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":11,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":3},"completion_tokens_details":{"reasoning_tokens":2}}}),
        "openai-responses" => json!({"id":"resp_delivery","object":"response","status":"completed","model":"fixture","output":[{"id":"msg_delivery","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"hello","annotations":[]}]}],"usage":{"input_tokens":11,"output_tokens":7,"input_tokens_details":{"cached_tokens":3},"output_tokens_details":{"reasoning_tokens":2}}}),
        "anthropic" => json!({"id":"msg_delivery","type":"message","role":"assistant","model":"fixture","content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn","usage":{"input_tokens":11,"output_tokens":7,"cache_read_input_tokens":3}}),
        _ => panic!("unknown fixture protocol"),
    }.to_string()
}

fn delivery_request(protocol: &str, streaming: bool) -> Vec<u8> {
    use serde_json::json;
    match protocol {
        "openai-responses" => json!({"model":"fixture","input":"hello","stream":streaming}),
        "anthropic" => json!({"model":"fixture","max_tokens":20,"messages":[{"role":"user","content":"hello"}],"stream":streaming}),
        _ => json!({"model":"fixture","messages":[{"role":"user","content":"hello"}],"stream":streaming}),
    }.to_string().into_bytes()
}

fn delivery_stream_upstream() -> Upstream {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&count);
    let stopped = Arc::clone(&stop);
    let worker = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(5);
        while !stopped.load(Ordering::Relaxed) && Instant::now() < until {
            let (mut socket, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            read_request(&mut socket).unwrap();
            observed.fetch_add(1, Ordering::SeqCst);
            // Usage accompanies the first classified content event. A failed
            // downstream flush must not erase these already observed numbers.
            let body = "data: {\"id\":\"stream_delivery\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            let _ = write!(socket,"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",body.len());
        }
    });
    Upstream {
        url,
        count,
        stop,
        worker: Some(worker),
    }
}

struct DeliverySink {
    fail_write: bool,
    calls: Arc<AtomicUsize>,
}
impl std::io::Write for DeliverySink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_write {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "fixture raw private prompt",
            ))
        } else {
            Ok(bytes.len())
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "fixture private credential",
        ))
    }
}

#[test]
fn buffered_delivery_failures_keep_usage_for_all_seven_protocol_routes_and_release_probe() {
    use crate::store::ai_route_health::{admit, is_healthy, Outcome};
    let _env = crate::store::paths::test_env_lock();
    let home = DeliveryHome::new();
    let routes = [
        ("openai-chat", "openai-chat"),
        ("openai-responses", "openai-responses"),
        ("anthropic", "anthropic"),
        ("anthropic", "openai-chat"),
        ("anthropic", "openai-responses"),
        ("openai-responses", "openai-chat"),
        ("openai-chat", "openai-responses"),
    ];
    let mut ids = Vec::new();
    for (index, (entry, source)) in routes.into_iter().enumerate() {
        for fail_write in [true, false] {
            let upstream = Upstream::start(vec![Reply::new(200, &delivery_body(source))]);
            let mut configured = binding(&upstream.url, 8900 + index * 2 + usize::from(fail_write));
            configured.protocol = source.into();
            configured.entry_protocol = entry.into();
            let key = super::super::route_health_identity(&configured);
            admit(&key)
                .unwrap()
                .finish(Outcome::Failure(Duration::ZERO));
            let began = Instant::now();
            let scope = RequestScope::enter(began, Duration::from_secs(4), 8);
            let id = request_id();
            ids.push(id.clone());
            let state = Arc::clone(&context().unwrap().delivery);
            let calls = Arc::new(AtomicUsize::new(0));
            let mut out = super::super::downstream::Recorder::new(
                DeliverySink {
                    fail_write,
                    calls: Arc::clone(&calls),
                },
                Some(Arc::clone(&state)),
            );
            let head = super::super::parse_head(
                "POST /v1/fixture HTTP/1.1\r\ncontent-type: application/json",
            )
            .unwrap();
            assert!(
                super::super::forward(
                    &mut out,
                    &configured,
                    &[configured.clone()],
                    &head,
                    &delivery_request(entry, false),
                    entry,
                    began
                )
                .is_ok(),
                "{entry}->{source}"
            );
            assert!(state.failed(), "{entry}->{source}");
            assert!(!context().unwrap().cancelled.load(Ordering::Acquire));
            assert!(!is_healthy(&key), "delivery must not close half-open probe");
            assert!(context().unwrap().pending_route.lock().unwrap().is_none());
            assert!(
                matches!(
                    admit(&key),
                    Err(crate::store::ai_route_health::AdmissionDenied::Cooling)
                ),
                "released probe retains the existing2s abandoned-probe delay, never ProbeBusy"
            );
            assert!(matches!(
                send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url)),
                Err(UpstreamError::Downstream)
            ));
            assert_eq!(upstream.count(), 1);
            let count = calls.load(Ordering::SeqCst);
            assert!(out.write_all(b"must not resume").is_err());
            assert!(out.flush().is_err());
            assert_eq!(calls.load(Ordering::SeqCst), count);
            drop(scope);
            let usage = home.records("data/ai-usage-local.jsonl").pop().unwrap();
            assert_eq!(usage["request_id"], id);
            assert_eq!(usage["input_tokens"], 11, "{entry}->{source}");
            assert_eq!(usage["output_tokens"], 7, "{entry}->{source}");
            assert_eq!(
                usage["usage_unreported"], false,
                "fully buffered usage remains observed"
            );
            let trace =
                home.records("logs/ai-gateway-traces.jsonl").pop().unwrap()["trace"].clone();
            assert_eq!(trace["request_id"], id);
            assert_eq!(trace["last_upstream_status"], 200);
            assert_eq!(trace["outcome"], "delivery_failed");
            assert_eq!(trace["downstream"]["failure"]["kind"], "broken_pipe");
            assert!(!trace.to_string().contains("private"));
        }
    }
    assert_eq!(home.records("data/ai-usage-local.jsonl").len(), 14);
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 14);
}

#[test]
fn streaming_flush_failure_keeps_observed_usage_and_never_replays_or_cools_provider() {
    let _env = crate::store::paths::test_env_lock();
    let home = DeliveryHome::new();
    let upstream = delivery_stream_upstream();
    let mut configured = binding(&upstream.url, 8990);
    configured.protocol = "openai-chat".into();
    configured.entry_protocol = "openai-chat".into();
    let began = Instant::now();
    let scope = RequestScope::enter(began, Duration::from_secs(4), 8);
    let state = Arc::clone(&context().unwrap().delivery);
    let mut out = super::super::downstream::Recorder::new(
        DeliverySink {
            fail_write: false,
            calls: Arc::new(AtomicUsize::new(0)),
        },
        Some(Arc::clone(&state)),
    );
    let head = super::super::parse_head(
        "POST /v1/chat/completions HTTP/1.1\r\ncontent-type: application/json",
    )
    .unwrap();
    super::super::forward(
        &mut out,
        &configured,
        &[configured.clone()],
        &head,
        &delivery_request("openai-chat", true),
        "openai-chat",
        began,
    )
    .unwrap();
    assert!(state.snapshot().bytes_accepted > 0);
    assert!(state.failed());
    assert!(crate::store::ai_route_health::is_healthy(
        &super::super::route_health_identity(&configured)
    ));
    assert!(matches!(
        send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url)),
        Err(UpstreamError::Downstream)
    ));
    assert_eq!(upstream.count(), 1);
    drop(scope);
    let usage = home.records("data/ai-usage-local.jsonl").pop().unwrap();
    assert_eq!(usage["input_tokens"], 11);
    assert_eq!(usage["output_tokens"], 7);
    assert_eq!(
        usage["usage_unreported"], true,
        "interrupted stream may have unseen usage"
    );
    assert_eq!(
        home.records("logs/ai-gateway-traces.jsonl")[0]["trace"]["outcome"],
        "delivery_failed"
    );
}

#[test]
fn actual_socket_write_failure_survives_held_and_poisoned_collectors_and_late_success() {
    let _env = crate::store::paths::test_env_lock();
    let home = DeliveryHome::new();
    for poison in [false, true] {
        let upstream = Upstream::start(vec![Reply::new(200, "{}")]);
        let scope = RequestScope::enter(Instant::now(), Duration::from_secs(4), 8);
        let id = request_id();
        assert_eq!(
            send_request(upstream_client(&upstream.url).unwrap().post(&upstream.url))
                .unwrap()
                .text()
                .unwrap(),
            "{}"
        );
        let observer = Arc::clone(&context().unwrap().trace);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let held = if poison {
            assert!(
                std::panic::catch_unwind(|| observer.update(|_| panic!("fixture poison"))).is_err()
            );
            None
        } else {
            let worker = thread::spawn(move || {
                observer.update(|_| {
                    ready_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                })
            });
            ready_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            Some(worker)
        };
        let (_client, mut socket) = trace_output_pair();
        socket.shutdown(std::net::Shutdown::Write).unwrap();
        let mut out = super::super::downstream::Wire::new(&mut socket);
        assert!(super::super::write_json_error(&mut out, 401, "fixture_rejected", "safe").is_err());
        trace_result(200); // A later completed tag cannot erase delivery failure.
        let began = Instant::now();
        drop(scope);
        assert!(began.elapsed() < Duration::from_millis(250));
        if let Some(worker) = held {
            release_tx.send(()).unwrap();
            worker.join().unwrap();
        }
        let trace = home.records("logs/ai-gateway-traces.jsonl").pop().unwrap()["trace"].clone();
        assert_eq!(trace["request_id"], id);
        assert_eq!(trace["status"], 200);
        assert_eq!(trace["last_upstream_status"], 200);
        assert_eq!(trace["outcome"], "delivery_failed");
        assert!(trace["downstream"]["failure"].is_object());
        assert!(trace["collection_losses"].as_u64().unwrap() > 0);
        assert_eq!(upstream.count(), 1);
    }
}

#[test]
fn socket_writer_uses_original_remaining_budget_before_any_output() {
    let _env = crate::store::paths::test_env_lock();
    let home = DeliveryHome::new();
    let scope = RequestScope::enter(
        Instant::now() - Duration::from_secs(2),
        Duration::from_secs(1),
        8,
    );
    let state = Arc::clone(&context().unwrap().delivery);
    let (_client, mut socket) = trace_output_pair();
    let mut out = super::super::downstream::Wire::new(&mut socket);
    assert_eq!(
        out.write_all(b"late").unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    assert_eq!(state.snapshot().write_calls, 0);
    assert_eq!(state.snapshot().bytes_accepted, 0);
    drop(scope);
    let trace = home.records("logs/ai-gateway-traces.jsonl").pop().unwrap()["trace"].clone();
    assert_eq!(trace["outcome"], "deadline");
    assert_eq!(trace["downstream"]["failure"]["operation"], "prepare");
}

#[test]
fn real_handler_tracks_guard_auth_and_model_responses_without_upstream_calls() {
    let _env = crate::store::paths::test_env_lock();
    let home = DeliveryHome::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let configured = binding("http://127.0.0.1:1", 8999);
    let gateway = super::super::InferenceGateway::start(
        None,
        Box::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(vec![configured.clone()])
        }),
        false,
    )
    .unwrap();
    for (extra, status) in [
        ("origin: https://untrusted.invalid\r\n", 403),
        ("", 401),
        ("authorization: Bearer fixture-only\r\n", 200),
    ] {
        let mut socket = std::net::TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "GET /v1/models HTTP/1.1\r\nhost: 127.0.0.1:{}\r\n{extra}\r\n",
            gateway.port()
        )
        .unwrap();
        let mut reply = String::new();
        socket.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with(&format!("HTTP/1.1 {status}")), "{reply}");
        let trace = home.records("logs/ai-gateway-traces.jsonl").pop().unwrap()["trace"].clone();
        assert_eq!(trace["status"], status);
        assert!(trace["last_upstream_status"].is_null());
        assert!(trace["attempts"].as_array().unwrap().is_empty());
        assert_eq!(
            trace["downstream"]["bytes_accepted"].as_u64().unwrap(),
            reply.len() as u64
        );
        assert_eq!(trace["downstream"]["flushes_succeeded"], 1);
        assert!(trace["downstream"]["failure"].is_null());
        assert_eq!(
            trace["outcome"],
            if status == 200 {
                "completed"
            } else {
                "rejected"
            }
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(home.records("logs/ai-gateway-traces.jsonl").len(), 3);
    drop(gateway);
}
