use super::super::{service_admission, GatewayBinding, InferenceGateway, RequestRead};
use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    (client, listener.accept().unwrap().0)
}

fn until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "connection cancellation did not settle"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn accept(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false).unwrap();
                return socket;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "fixture upstream was never contacted"
                );
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("fixture accept failed: {error}"),
        }
    }
}

#[test]
fn connection_registry_is_bounded_and_reclaims_finished_owners() {
    let mut registry = Connections::new();
    let mut owners = Vec::new();
    let mut clients = Vec::new();
    for _ in 0..super::super::MAX_CONNECTIONS {
        let (client, socket) = pair();
        clients.push(client);
        owners.push(registry.track(&socket).unwrap().unwrap());
    }
    let (_client, socket) = pair();
    assert!(registry.track(&socket).unwrap().is_none());
    assert_eq!(registry.entries.len(), super::super::MAX_CONNECTIONS);
    let flag = Arc::clone(&owners.pop().unwrap().cancelled);
    registry.sweep();
    assert!(!flag.load(Ordering::Acquire));
    let replacement = registry.track(&socket).unwrap().unwrap();
    assert_eq!(registry.entries.len(), super::super::MAX_CONNECTIONS);
    assert!(registry.track(&socket).unwrap().is_none());
    drop(registry);
    assert!(owners
        .iter()
        .all(|owner| owner.cancelled.load(Ordering::Acquire)));
    assert!(replacement.cancelled.load(Ordering::Acquire));
}

#[test]
fn connection_weak_observer_does_not_leak_dropped_closure_or_panicking_handler() {
    let mut registry = Connections::new();
    let (_client, socket) = pair();
    let owner = registry.track(&socket).unwrap().unwrap();
    let unspawned = move || drop(owner);
    drop(unspawned);
    registry.sweep();
    assert!(registry.entries.is_empty());
    let owner = registry.track(&socket).unwrap().unwrap();
    assert!(thread::spawn(move || {
        let _owner = owner;
        panic!("fixture unwind");
    })
    .join()
    .is_err());
    registry.sweep();
    assert!(registry.entries.is_empty());
}

#[test]
fn connection_registry_drop_wakes_blocked_inbound_read() {
    let (_client, mut socket) = pair();
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut registry = Connections::new();
    let owner = registry.track(&socket).unwrap().unwrap();
    let flag = Arc::clone(&owner.cancelled);
    let (ready, pending) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _scope = super::super::request_runtime::RequestScope::enter_with_lifetime(
            Arc::clone(&owner.lifetime),
            8,
            None,
        );
        let mut wire = super::super::downstream::Wire::new(&mut socket);
        ready.send(()).unwrap();
        let result = wire.read(&mut [0u8; 1]);
        assert!(
            matches!(result, Ok(0))
                || result.as_ref().is_err_and(|error| matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                )),
            "guarded read did not stop on cancellation: {result:?}"
        );
        assert!(flag.load(Ordering::Acquire));
    });
    pending.recv_timeout(Duration::from_secs(1)).unwrap();
    thread::sleep(Duration::from_millis(100));
    assert!(
        !worker.is_finished(),
        "fixture must actually wait for input before cancellation"
    );
    let stopped = Instant::now();
    drop(registry);
    worker.join().unwrap();
    assert!(
        stopped.elapsed() < Duration::from_millis(750),
        "guarded read ignored cancellation"
    );
}

struct Upstream {
    address: std::net::SocketAddr,
    ready: Receiver<()>,
    closed: Receiver<()>,
    release: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl Upstream {
    fn start(body: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (ready, observed) = mpsc::channel();
        let (closed, closure) = mpsc::channel();
        let (release, hold) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut socket = accept(&listener);
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            assert!(matches!(
                super::super::read_request(&mut socket).unwrap(),
                RequestRead::Request(_, _)
            ));
            if body {
                socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 1000\r\nconnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"begun\"}}]}\n\n").unwrap();
                socket.flush().unwrap();
            }
            ready.send(()).unwrap();
            match socket.read(&mut [0u8; 1]) {
                Ok(0) => (),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::BrokenPipe
                    ) =>
                {
                    ()
                }
                result => panic!("upstream was not closed: {result:?}"),
            }
            closed.send(()).unwrap();
            // Keep this listener alive while checking no retry/fallback occurred.
            hold.recv_timeout(Duration::from_secs(4)).unwrap();
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        });
        Self {
            address,
            ready: observed,
            closed: closure,
            release,
            worker: Some(worker),
        }
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        let _ = self.release.send(());
        if let Some(worker) = self.worker.take() {
            let joined = worker.join();
            if !thread::panicking() {
                joined.unwrap();
            }
        }
    }
}

fn binding(address: std::net::SocketAddr) -> GatewayBinding {
    GatewayBinding {
        id: format!("connection-cancel:{address}"),
        client: format!("cancel:{address}"),
        service: format!("cancel:{address}"),
        profile_id: "connection-cancel".into(),
        entry_protocol: "openai-chat".into(),
        exposed_model: "connection-model".into(),
        models: vec!["connection-model".into()],
        default_model: "connection-model".into(),
        upstream_model: "connection-model".into(),
        is_default: true,
        protocol: "openai-chat".into(),
        base_url: format!("http://{address}"),
        api_key: "fixture-key".into(),
        token: "fixture-connection-token".into(),
        allow_legacy_tokenless: false,
        platform_metered: false,
    }
}

fn gateway(primary: &GatewayBinding, fallback_address: std::net::SocketAddr) -> InferenceGateway {
    let primary = primary.clone();
    let mut fallback = primary.clone();
    fallback.id.push_str(":fallback");
    fallback.service.push_str(":fallback");
    fallback.base_url = format!("http://{fallback_address}");
    InferenceGateway::start(
        Some(0),
        Box::new(move || Ok(vec![primary.clone(), fallback.clone()])),
        false,
    )
    .unwrap()
}

fn request(gateway: &InferenceGateway, streaming: bool) -> TcpStream {
    let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let body = serde_json::json!({"model":"connection-model", "messages":[{"role":"user","content":"fixture"}], "stream":streaming}).to_string();
    write!(client, "POST /v1/chat/completions HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer fixture-connection-token\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
    client
}

fn assert_released(primary: &GatewayBinding, fallback: &TcpListener) {
    until(|| service_admission::counts(&primary.service, &primary.api_key) == Some((0, 0)));
    assert!(crate::store::ai_route_health::is_healthy(
        &super::super::route_health_identity(primary)
    ));
    assert_eq!(
        fallback.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn gateway_stop_cancels_actual_pending_headers_and_body_without_provider_penalty() {
    for body in [false, true] {
        let upstream = Upstream::start(body);
        let primary = binding(upstream.address);
        let fallback = TcpListener::bind("127.0.0.1:0").unwrap();
        fallback.set_nonblocking(true).unwrap();
        let mut gateway = gateway(&primary, fallback.local_addr().unwrap());
        let mut client = request(&gateway, body);
        upstream.ready.recv_timeout(Duration::from_secs(3)).unwrap();
        if body {
            first_content(&mut client);
        }
        assert_eq!(
            service_admission::counts(&primary.service, &primary.api_key),
            Some((1, 0))
        );
        gateway.stop();
        upstream
            .closed
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|error| panic!("body={body} remote close not observed: {error}"));
        assert_released(&primary, &fallback);
    }
}

// A real abortive close, using the locked SDK bindings rather than mock flags.
#[cfg(windows)]
fn reset(client: TcpStream) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{setsockopt, LINGER, SOL_SOCKET, SO_LINGER};
    let linger = LINGER {
        l_onoff: 1,
        l_linger: 0,
    };
    // SAFETY: live socket and correctly sized readable LINGER with the SDK ABI.
    let result = unsafe {
        setsockopt(
            client.as_raw_socket() as _,
            SOL_SOCKET,
            SO_LINGER,
            &linger as *const _ as *const u8,
            std::mem::size_of::<LINGER>() as i32,
        )
    };
    assert_eq!(result, 0);
    drop(client);
}

#[cfg(windows)]
#[test]
fn gateway_actual_client_reset_cancels_pending_headers_and_body_without_replay() {
    for body in [false, true] {
        let upstream = Upstream::start(body);
        let primary = binding(upstream.address);
        let fallback = TcpListener::bind("127.0.0.1:0").unwrap();
        fallback.set_nonblocking(true).unwrap();
        let mut gateway = gateway(&primary, fallback.local_addr().unwrap());
        let mut client = request(&gateway, body);
        upstream.ready.recv_timeout(Duration::from_secs(3)).unwrap();
        if body {
            first_content(&mut client);
        }
        reset(client);
        // Observe before stop, so listener shutdown cannot make this pass.
        upstream
            .closed
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|error| panic!("body={body} remote close not observed: {error}"));
        assert_released(&primary, &fallback);
        gateway.stop();
    }
}

#[cfg(windows)]
#[test]
fn gateway_actual_reset_removes_service_waiter_without_upstream_send() {
    let primary_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    primary_listener.set_nonblocking(true).unwrap();
    let primary = binding(primary_listener.local_addr().unwrap());
    let stop = AtomicBool::new(false);
    let permits: Vec<_> = (0..4)
        .map(|_| {
            service_admission::acquire(
                &primary.service,
                &primary.api_key,
                Instant::now() + Duration::from_secs(5),
                &stop,
            )
            .unwrap()
        })
        .collect();
    let fallback = TcpListener::bind("127.0.0.1:0").unwrap();
    fallback.set_nonblocking(true).unwrap();
    let mut gateway = gateway(&primary, fallback.local_addr().unwrap());
    let client = request(&gateway, false);
    until(|| service_admission::counts(&primary.service, &primary.api_key) == Some((4, 1)));
    let cancelled_at = Instant::now();
    reset(client);
    until(|| service_admission::counts(&primary.service, &primary.api_key) == Some((4, 0)));
    assert!(
        cancelled_at.elapsed() < Duration::from_millis(400),
        "normal 500ms queue expiry must not impersonate cancellation"
    );
    assert_eq!(
        primary_listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(crate::store::ai_route_health::is_healthy(
        &super::super::route_health_identity(&primary)
    ));
    assert_eq!(
        fallback.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(permits);
    assert_released(&primary, &fallback);
    gateway.stop();
}

#[test]
fn gateway_client_write_half_close_still_receives_complete_response() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let primary = binding(listener.local_addr().unwrap());
    let (ready, observed) = mpsc::channel();
    let (release, hold) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut socket = accept(&listener);
        socket
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        assert!(matches!(
            super::super::read_request(&mut socket).unwrap(),
            RequestRead::Request(_, _)
        ));
        ready.send(()).unwrap();
        hold.recv_timeout(Duration::from_secs(3)).unwrap();
        let body = r#"{"id":"half-close","choices":[{"message":{"role":"assistant","content":"complete"},"finish_reason":"stop"}]}"#;
        write!(socket, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
    });
    let fallback = TcpListener::bind("127.0.0.1:0").unwrap();
    fallback.set_nonblocking(true).unwrap();
    let mut gateway = gateway(&primary, fallback.local_addr().unwrap());
    let mut client = request(&gateway, false);
    client.shutdown(Shutdown::Write).unwrap();
    observed.recv_timeout(Duration::from_secs(3)).unwrap();
    // Let the real accept-thread monitor sweep over this FIN several times.
    thread::sleep(Duration::from_millis(100));
    release.send(()).unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("complete"), "{response}");
    worker.join().unwrap();
    assert_released(&primary, &fallback);
    gateway.stop();
}

fn first_content(client: &mut TcpStream) {
    let mut response = Vec::new();
    while !response.windows(5).any(|window| window == b"begun") {
        let mut buffer = [0u8; 512];
        let count = client.read(&mut buffer).unwrap();
        assert!(count > 0, "gateway closed before first content");
        response.extend_from_slice(&buffer[..count]);
        assert!(response.len() < 8192);
    }
    assert!(response.starts_with(b"HTTP/1.1 200"));
}

#[cfg(windows)]
#[test]
fn connection_windows_poll_distinguishes_reset_fin_and_unread_ingress_without_consuming() {
    for aborted in [false, true] {
        let (mut client, mut socket) = pair();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut registry = Connections::new();
        let owner = registry.track(&socket).unwrap().unwrap();
        client.write_all(b"x").unwrap();
        registry.sweep();
        assert!(!owner.cancelled.load(Ordering::Acquire));
        let mut byte = [0u8; 1];
        socket.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"x", "monitor consumed HTTP ingress");
        if aborted {
            // Unread ingress does not conceal a real reset either.
            client.write_all(b"y").unwrap();
            reset(client);
            until(|| {
                registry.sweep();
                owner.cancelled.load(Ordering::Acquire)
            });
        } else {
            client.shutdown(Shutdown::Write).unwrap();
            for _ in 0..5 {
                registry.sweep();
                assert!(!owner.cancelled.load(Ordering::Acquire));
                thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(socket.read(&mut byte).unwrap(), 0);
        }
    }
}

#[path = "connection_deadline_tests.rs"]
mod deadline_tests;
