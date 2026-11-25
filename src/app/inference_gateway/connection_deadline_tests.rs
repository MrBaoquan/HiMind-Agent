use super::*;
use serde_json::Value;

struct TestLimit(u64);
impl TestLimit {
    fn enter(ms: u64) -> Self {
        Self(super::super::super::TEST_UPSTREAM_TIMEOUT_MS.swap(ms, Ordering::SeqCst))
    }
}
impl Drop for TestLimit {
    fn drop(&mut self) {
        super::super::super::TEST_UPSTREAM_TIMEOUT_MS.store(self.0, Ordering::SeqCst);
    }
}

struct Home {
    path: std::path::PathBuf,
    previous: Option<std::ffi::OsString>,
}
impl Home {
    fn new() -> Self {
        super::super::super::persistence::initialize();
        super::super::super::persistence::flush_for_test();
        let path = std::env::temp_dir().join(format!(
            "gateway-deadline-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &path);
        Self { path, previous }
    }
    fn records(&self, relative: &str, count: usize) -> Vec<Value> {
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            // Only drains producers already enqueued. Poll for the actual
            // expected record count after monitor shutdown, not EOF alone.
            super::super::super::persistence::flush_for_test();
            let raw = std::fs::read_to_string(self.path.join(relative)).unwrap_or_default();
            let records: Vec<Value> = raw
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            if records.len() >= count {
                return records;
            }
            assert!(
                Instant::now() < end,
                "missing {relative} records: expected{count}, got{}",
                records.len()
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn traces(&self, count: usize) -> Vec<Value> {
        self.records("logs/ai-gateway-traces.jsonl", count)
            .into_iter()
            .map(|record| record["trace"].clone())
            .collect()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        super::super::super::persistence::flush_for_test();
        match self.previous.take() {
            Some(previous) => std::env::set_var("HIMIND_AGENT_HOME", previous),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn empty_or_reset(socket: &mut TcpStream) {
    let mut bytes = Vec::new();
    let result = socket.read_to_end(&mut bytes);
    assert!(bytes.is_empty(), "unexpected fresh response after expiry");
    if let Err(error) = result {
        assert!(
            matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
            ),
            "{error}"
        );
    }
}

#[test]
fn first_stop_is_sticky_and_deadline_never_sets_cancellation_flag() {
    let flag = Arc::new(AtomicBool::new(false));
    let expired = Lifetime::new(
        Instant::now() - Duration::from_secs(2),
        Duration::from_secs(1),
        Arc::clone(&flag),
    );
    assert_eq!(expired.reason(), Some(StopReason::Deadline));
    expired.cancel();
    assert!(!flag.load(Ordering::Acquire));
    assert_eq!(expired.reason(), Some(StopReason::Deadline));
    // Even a late, independent transport-local flag cannot rewrite first stop.
    flag.store(true, Ordering::Release);
    assert_eq!(expired.reason(), Some(StopReason::Deadline));

    let live = Lifetime::new(
        Instant::now(),
        Duration::from_millis(40),
        Arc::new(AtomicBool::new(false)),
    );
    live.cancel();
    assert!(live.cancelled.load(Ordering::Acquire));
    thread::sleep(Duration::from_millis(60));
    assert_eq!(live.reason(), Some(StopReason::Cancelled));
}

#[test]
fn expiry_stops_guarded_read_but_retains_owner_until_handler_really_exits() {
    let (mut client, mut socket) = pair();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut registry = Connections::new();
    let accepted = Instant::now();
    let owner = registry
        .track_at(&socket, accepted, Duration::from_millis(80))
        .unwrap()
        .unwrap();
    let lifetime = Arc::clone(&owner.lifetime);
    let (done, observed) = mpsc::channel();
    let (release, hold) = mpsc::channel();
    let handler = thread::spawn(move || {
        let _owner = owner;
        let _scope = super::super::super::request_runtime::RequestScope::enter_with_lifetime(
            Arc::clone(&_owner.lifetime),
            8,
            None,
        );
        let mut wire = super::super::super::downstream::Wire::new(&mut socket);
        let result = wire.read(&mut [0; 1]);
        assert!(
            matches!(result, Ok(0))
                || result
                    .as_ref()
                    .is_err_and(|error| error.kind() == io::ErrorKind::TimedOut
                        && error.to_string() == "request_stopped:Deadline"),
            "guarded read did not stop at original deadline: {result:?}"
        );
        assert!(
            accepted.elapsed() < Duration::from_millis(750),
            "2s native safety timeout cannot impersonate guarded original 80ms deadline"
        );
        assert_eq!(_owner.lifetime.reason(), Some(StopReason::Deadline));
        assert!(!_owner.cancelled.load(Ordering::Acquire));
        done.send(()).unwrap();
        hold.recv_timeout(Duration::from_secs(2)).unwrap();
    });
    until(|| {
        registry.sweep();
        observed.try_recv().is_ok()
    });
    empty_or_reset(&mut client);
    registry.sweep();
    assert_eq!(registry.entries.len(), 1);
    assert!(
        !handler.is_finished(),
        "shutdown must not impersonate handler termination"
    );
    release.send(()).unwrap();
    handler.join().unwrap();
    registry.sweep();
    assert!(registry.entries.is_empty());
    drop(registry);
    assert_eq!(lifetime.reason(), Some(StopReason::Deadline));
    assert!(!lifetime.cancelled.load(Ordering::Acquire));
}

#[test]
fn delayed_real_handler_uses_exact_accept_deadline_without_fresh_budget() {
    let _env = crate::store::paths::test_env_lock();
    let home = Home::new();
    let (mut client, socket) = pair();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut registry = Connections::new();
    let accepted = Instant::now();
    let limit = Duration::from_millis(60);
    let owner = registry
        .track_at(&socket, accepted, limit)
        .unwrap()
        .unwrap();
    let lifetime = Arc::clone(&owner.lifetime);
    assert_eq!(lifetime.started, accepted);
    assert_eq!(lifetime.limit, limit);
    assert_eq!(lifetime.deadline, accepted + limit);
    client
        .write_all(
            b"GET /v1/models HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer fixture\r\n\r\n",
        )
        .unwrap();
    thread::sleep(Duration::from_millis(90));
    registry.sweep();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let resolver: super::super::super::BindingResolver = Arc::new(move || {
        observed.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    });
    let began = Instant::now();
    let result = super::super::super::handle_connection(
        socket,
        &resolver,
        Arc::clone(&lifetime),
        super::super::super::persistence::Destination::capture(),
    );
    assert!(result.is_err());
    assert!(began.elapsed() < Duration::from_millis(250));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    empty_or_reset(&mut client);
    drop(registry);
    assert_eq!(lifetime.reason(), Some(StopReason::Deadline));
    assert!(!owner.cancelled.load(Ordering::Acquire));
    drop(owner);
    let trace = home.traces(1).pop().unwrap();
    assert_eq!(trace["outcome"], "deadline");
    assert!(trace["elapsed_ms"].as_u64().unwrap() >= 60);
    assert!(trace["attempts"].as_array().unwrap().is_empty());
    assert_eq!(trace["downstream"]["bytes_accepted"], 0);
}

#[test]
fn real_stalled_header_body_and_trickled_ingress_expire_without_resolution() {
    let _env = crate::store::paths::test_env_lock();
    let home = Home::new();
    let _limit = TestLimit::enter(180);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let mut gateway = InferenceGateway::start(
        Some(0),
        Box::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }),
        false,
    )
    .unwrap();
    let inputs: [&[u8];3] = [b"P", b"POST /v1/responses HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/json\r\ncontent-length: 1000\r\n\r\n", b"POST /v1/responses HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/json\r\ncontent-length: 1000\r\n\r\n{"];
    let mut ids = Vec::new();
    for (index, input) in inputs.into_iter().enumerate() {
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let began = Instant::now();
        client.write_all(input).unwrap();
        let writer = if index == 2 {
            let mut trickle = client.try_clone().unwrap();
            Some(thread::spawn(move || {
                for _ in 0..12 {
                    thread::sleep(Duration::from_millis(25));
                    if trickle.write_all(b" ").is_err() {
                        break;
                    }
                }
            }))
        } else {
            None
        };
        empty_or_reset(&mut client);
        assert!(began.elapsed() < Duration::from_millis(900));
        if let Some(writer) = writer {
            writer.join().unwrap();
        }
        let trace = home.traces(index + 1).pop().unwrap();
        assert_eq!(trace["outcome"], "deadline");
        assert!(trace["attempts"].as_array().unwrap().is_empty());
        assert_eq!(trace["downstream"]["bytes_accepted"], 0);
        ids.push(trace["request_id"].as_str().unwrap().to_owned());
    }
    gateway.stop();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3);
}

// This gate holds real resolver closures until explicitly released, with a
// bounded watchdog so an assertion cannot strand test processes indefinitely.
struct Gate(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);
impl Gate {
    fn new() -> Self {
        Self(Arc::new((
            std::sync::Mutex::new(false),
            std::sync::Condvar::new(),
        )))
    }
    fn release(&self) {
        *self.0 .0.lock().unwrap() = true;
        self.0 .1.notify_all();
    }
}
impl Drop for Gate {
    fn drop(&mut self) {
        self.release();
    }
}

#[test]
fn expired_real_resolvers_keep_all32_slots_until_exit_and_overload_cannot_block_monitor() {
    let _env = crate::store::paths::test_env_lock();
    let home = Home::new();
    let _limit = TestLimit::enter(1200);
    let gate = Gate::new();
    let held = Arc::clone(&gate.0);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let mut gateway = InferenceGateway::start(
        Some(0),
        Box::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            let lock = held.0.lock().unwrap();
            let (_lock, timed) = held
                .1
                .wait_timeout_while(lock, Duration::from_secs(4), |released| !*released)
                .unwrap();
            assert!(!timed.timed_out(), "resolver fixture watchdog expired");
            Ok(Vec::new())
        }),
        false,
    )
    .unwrap();
    let mut clients = Vec::new();
    for _ in 0..super::super::super::MAX_CONNECTIONS {
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        client.write_all(b"GET /v1/models HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer fixture\r\n\r\n").unwrap();
        clients.push(client);
    }
    until(|| calls.load(Ordering::SeqCst) == 32);
    // No handler has returned: monitor expiry closes each peer while all32
    // actual closures remain in the resolver, not fake released slots.
    for client in &mut clients {
        empty_or_reset(client);
    }
    let mut rejected = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
    rejected
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let began = Instant::now();
    let mut reply = String::new();
    rejected.read_to_string(&mut reply).unwrap();
    assert!(began.elapsed() < Duration::from_millis(750));
    assert!(reply.starts_with("HTTP/1.1 503"), "{reply}");
    assert!(reply.contains("himind_gateway_busy"));
    assert!(reply.len() < 1024);
    assert_eq!(calls.load(Ordering::SeqCst), 32);
    let stopping = Instant::now();
    gateway.stop();
    assert!(stopping.elapsed() < Duration::from_millis(750));
    gate.release();
    let traces = home.traces(32);
    assert_eq!(traces.len(), 32);
    let mut ids = Vec::new();
    for trace in traces {
        assert_eq!(
            trace["outcome"], "deadline",
            "later registry Drop must not turn expiry into cancellation"
        );
        assert!(trace["attempts"].as_array().unwrap().is_empty());
        assert_eq!(trace["downstream"]["bytes_accepted"], 0);
        ids.push(trace["request_id"].as_str().unwrap().to_owned());
    }
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 32);
}

#[cfg(windows)]
fn socket_buffer(socket: &TcpStream, option: i32, bytes: i32) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{getsockopt, setsockopt, SOL_SOCKET};
    // SAFETY: correctly sized i32 input/output with a live socket and SDK ABI.
    assert_eq!(
        unsafe {
            setsockopt(
                socket.as_raw_socket() as _,
                SOL_SOCKET,
                option,
                &bytes as *const _ as *const u8,
                4,
            )
        },
        0
    );
    let mut actual = 0i32;
    let mut length = 4i32;
    assert_eq!(
        unsafe {
            getsockopt(
                socket.as_raw_socket() as _,
                SOL_SOCKET,
                option,
                &mut actual as *mut _ as *mut u8,
                &mut length,
            )
        },
        0
    );
    assert_eq!(length, 4);
    assert!(
        (1..=65536).contains(&actual),
        "uncontrolled socket buffer:{actual}"
    );
}

#[cfg(windows)]
#[test]
fn bounded_overload_response_never_waits_on_an_unread_full_socket() {
    use windows_sys::Win32::Networking::WinSock::{SO_RCVBUF, SO_SNDBUF};
    let response = overload_response();
    assert!(response.len() < 1024);
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.contains(&format!("content-length: {}", body.len())));
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap()["error"]["code"],
        "himind_gateway_busy"
    );
    let (client, mut socket) = pair();
    socket_buffer(&socket, SO_SNDBUF, 1024);
    socket_buffer(&client, SO_RCVBUF, 1024);
    socket.set_nonblocking(true).unwrap();
    let began = Instant::now();
    let mut total = 0usize;
    loop {
        assert!(began.elapsed() < Duration::from_secs(2));
        match socket.write(&[b'x'; 8192]) {
            Ok(n) => {
                assert!(n > 0);
                total += n;
                assert!(total < 16 * 1024 * 1024);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("{e}"),
        }
    }
    socket.set_nonblocking(false).unwrap(); // rejection must set its own mode.
    let began = Instant::now();
    reject_overload(socket);
    assert!(began.elapsed() < Duration::from_millis(250));
    drop(client);
}

#[cfg(windows)]
fn saturate_unread_socket(socket: &mut TcpStream) -> usize {
    // Buffer sizes set after connect do not prove backpressure on Windows
    // loopback. Establish actual sustained WouldBlock before starting the
    // handler lifetime. These fixture bytes are excluded from request metrics;
    // the peer never reads or parses this deliberately saturated connection.
    socket.set_nonblocking(true).unwrap();
    let setup = Instant::now();
    let mut blocked_since = None;
    let mut prefilled = 0usize;
    loop {
        assert!(
            setup.elapsed() < Duration::from_secs(2),
            "fixture did not saturate"
        );
        match socket.write(&[b'x'; 8192]) {
            Ok(n) => {
                assert!(n > 0);
                prefilled += n;
                assert!(prefilled < 16 * 1024 * 1024, "fixture buffer was unbounded");
                blocked_since = None;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let since = blocked_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(100) {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("fixture prefill failed: {error}"),
        }
    }
    socket.set_nonblocking(false).unwrap();
    assert!(prefilled > 0);
    prefilled
}

#[cfg(windows)]
#[test]
fn real_unread_buffered_output_expires_without_replay_or_provider_penalty() {
    use windows_sys::Win32::Networking::WinSock::{SO_RCVBUF, SO_SNDBUF};
    let _env = crate::store::paths::test_env_lock();
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let primary = binding(listener.local_addr().unwrap());
    let configured = primary.clone();
    let fallback = TcpListener::bind("127.0.0.1:0").unwrap();
    fallback.set_nonblocking(true).unwrap();
    let mut other = primary.clone();
    other.id.push_str(":fallback");
    other.service.push_str(":fallback");
    other.base_url = format!("http://{}", fallback.local_addr().unwrap());
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&count);
    let producer = thread::spawn(move || {
        let mut upstream = accept(&listener);
        upstream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        upstream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert!(matches!(
            super::super::super::read_request(&mut upstream).unwrap(),
            RequestRead::Request(_, _)
        ));
        observed.fetch_add(1, Ordering::SeqCst);
        let body=serde_json::json!({"id":"unread","choices":[{"message":{"role":"assistant","content":"x".repeat(4*1024*1024)},"finish_reason":"stop"}],"usage":{"prompt_tokens":11,"completion_tokens":7}}).to_string();
        write!(upstream,"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",body.len()).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    });
    let (mut client, mut socket) = pair();
    socket_buffer(&socket, SO_SNDBUF, 1024);
    socket_buffer(&client, SO_RCVBUF, 1024);
    let prefilled = saturate_unread_socket(&mut socket);
    let accepted = Instant::now();
    let mut registry = Connections::new();
    let owner = registry
        .track_at(&socket, accepted, Duration::from_millis(1500))
        .unwrap()
        .unwrap();
    let lifetime = Arc::clone(&owner.lifetime);
    let resolver: super::super::super::BindingResolver =
        Arc::new(move || Ok(vec![configured.clone(), other.clone()]));
    let destination = super::super::super::persistence::Destination::capture();
    let handler = thread::spawn(move || {
        let _owner = owner;
        let _ = super::super::super::handle_connection(
            socket,
            &resolver,
            Arc::clone(&_owner.lifetime),
            destination,
        );
    });
    let body=serde_json::json!({"model":"connection-model","messages":[{"role":"user","content":"fixture"}]}).to_string();
    write!(client,"POST /v1/chat/completions HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer fixture-connection-token\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",body.len()).unwrap();
    until(|| service_admission::counts(&primary.service, &primary.api_key) == Some((1, 0)));
    let end = accepted + Duration::from_secs(4);
    while !handler.is_finished() {
        registry.sweep();
        assert!(
            Instant::now() < end,
            "unread output outlived original deadline"
        );
        thread::sleep(Duration::from_millis(2));
    }
    handler.join().unwrap();
    drop(registry);
    // Capture at the original assertion instant before diagnostics can consume
    // time or turn a just-before-deadline result into an expired one.
    let observed_stop = lifetime.reason();
    let observed_elapsed = accepted.elapsed();
    let observed_trace = home.traces(1).pop().unwrap();
    let observed_usage = home.records("data/ai-usage-local.jsonl", 1).pop().unwrap();
    eprintln!(
        "UNREAD_OUTPUT_FIXTURE {}",
        serde_json::json!({
            "prefilled_bytes": prefilled,
            "elapsed_us": observed_elapsed.as_micros(),
            "limit_us": lifetime.limit.as_micros(),
            "stop_at_assertion": format!("{observed_stop:?}"),
            "cancelled": lifetime.cancelled.load(Ordering::Acquire),
            "trace": observed_trace, "usage": observed_usage,
        })
    );
    assert_eq!(observed_stop, Some(StopReason::Deadline));
    assert!(!lifetime.cancelled.load(Ordering::Acquire));
    let upstream = producer.join().unwrap();
    assert_eq!(
        upstream.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        fallback.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(
        service_admission::counts(&primary.service, &primary.api_key),
        Some((0, 0))
    );
    assert!(crate::store::ai_route_health::is_healthy(
        &super::super::super::route_health_identity(&primary)
    ));
    let trace = home.traces(1).pop().unwrap();
    assert_eq!(trace["outcome"], "deadline");
    assert_eq!(trace["last_upstream_status"], 200);
    assert_eq!(trace["attempts"].as_array().unwrap().len(), 1);
    let accepted_bytes = trace["downstream"]["bytes_accepted"].as_u64().unwrap();
    assert!(accepted_bytes < 4 * 1024 * 1024);
    assert!(observed_elapsed >= lifetime.limit);
    assert!(observed_elapsed < lifetime.limit + Duration::from_millis(750));
    assert!(trace["downstream"]["failure"].is_object());
    let usage = home.records("data/ai-usage-local.jsonl", 1).pop().unwrap();
    assert_eq!(usage["request_id"], trace["request_id"]);
    assert_eq!(usage["input_tokens"], 11);
    assert_eq!(usage["output_tokens"], 7);
    assert_eq!(usage["usage_unreported"], false);
    assert_eq!(usage["status"], "failure");
    drop(client);
}

#[cfg(windows)]
#[test]
fn registry_stop_cancels_pending_guarded_write_before_original_deadline() {
    use windows_sys::Win32::Networking::WinSock::{SO_RCVBUF, SO_SNDBUF};
    let (client, mut socket) = pair();
    socket_buffer(&socket, SO_SNDBUF, 1024);
    socket_buffer(&client, SO_RCVBUF, 1024);
    let _prefilled = saturate_unread_socket(&mut socket);
    let mut registry = Connections::new();
    let owner = registry
        .track_at(&socket, Instant::now(), Duration::from_secs(4))
        .unwrap()
        .unwrap();
    let lifetime = Arc::clone(&owner.lifetime);
    let (ready, pending) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _scope = super::super::super::request_runtime::RequestScope::enter_with_lifetime(
            Arc::clone(&owner.lifetime),
            8,
            None,
        );
        let state = super::super::super::request_runtime::delivery_state().unwrap();
        let mut wire = super::super::super::downstream::Wire::new(&mut socket);
        let bytes = vec![b'x'; 4 * 1024 * 1024];
        ready.send(()).unwrap();
        let result = wire.write_all(&bytes);
        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.kind() == io::ErrorKind::ConnectionAborted),
            "{result:?}"
        );
        state.snapshot()
    });
    pending.recv_timeout(Duration::from_secs(1)).unwrap();
    thread::sleep(Duration::from_millis(100));
    assert!(
        !worker.is_finished(),
        "fixture must prove output is waiting before stop"
    );
    let stopped = Instant::now();
    drop(registry);
    let facts = worker.join().unwrap();
    assert!(
        stopped.elapsed() < Duration::from_millis(750),
        "pending write ignored cancellation"
    );
    assert_eq!(lifetime.reason(), Some(StopReason::Cancelled));
    assert!(lifetime.cancelled.load(Ordering::Acquire));
    assert!(lifetime.started.elapsed() < lifetime.limit);
    assert!(facts.bytes_accepted < 4 * 1024 * 1024);
    let failure = serde_json::to_value(facts).unwrap();
    assert_eq!(failure["failure"]["operation"], "write");
    assert_eq!(failure["failure"]["kind"], "aborted");
    drop(client);
}
