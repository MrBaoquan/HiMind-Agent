//! Desktop-owned subscriptions; no browser traffic or control-plane login required.
use super::control::SessionRuntimeReference;
use crate::app::builtin_ai_proxy::BuiltinAiProxyControl;
use crate::store::local_runs::LocalRunLedger;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

const STREAM_ID: &str = "managed-session-events";
const PREVIEW_STREAM_ID: &str = "managed-session-preview";
const MAX_SUBSCRIPTIONS: usize = 32;
const ACTIVE_REPLAY_INTERVAL: Duration = Duration::from_secs(12);

// Keep the replay/stream algorithm independently testable after retirement of
// the embedded transport. Production still delegates to its rejecting control;
// only tests provide a loopback HTTP/WebSocket implementation.
trait SessionEventTransport: Clone + Send + Sync + 'static {
    fn read_session_event_page(&self, request: Value) -> Result<Value, String>;
    fn open_session_event_socket(&self) -> Result<WebSocket<std::net::TcpStream>, String>;
}

impl SessionEventTransport for BuiltinAiProxyControl {
    fn read_session_event_page(&self, request: Value) -> Result<Value, String> {
        BuiltinAiProxyControl::read_session_event_page(self, request)
    }

    fn open_session_event_socket(&self) -> Result<WebSocket<std::net::TcpStream>, String> {
        BuiltinAiProxyControl::open_session_event_socket(self)
    }
}

pub(crate) struct ManagedSubscriptions {
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ManagedSubscriptions {
    pub(crate) fn start(control: BuiltinAiProxyControl, workspace: String) -> Self {
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let worker = thread::spawn(move || {
            let mut workers: HashMap<String, JoinHandle<()>> = HashMap::new();
            while !stop.load(Ordering::Acquire) {
                workers.retain(|_, worker| !worker.is_finished());
                if let Ok(ledger) = LocalRunLedger::open_default_best_effort() {
                    let mut offset = 0;
                    while let Ok((bindings, total)) = ledger.list_session_bindings(200, offset) {
                        for reference in bindings {
                            if workers.contains_key(&reference.session_id)
                                || reference.runtime_provider != crate::runtime::PROVIDER_BUILTIN
                                || !same_workspace(reference.workspace_ref.as_deref(), &workspace)
                            {
                                continue;
                            }
                            if workers.len() >= MAX_SUBSCRIPTIONS {
                                let _ = ledger.set_session_stream_state(
                                    &reference.session_id,
                                    "capacity_limited",
                                );
                                continue;
                            }
                            let control = control.clone();
                            let ledger = ledger.clone();
                            let stop = stop.clone();
                            workers.insert(
                                reference.session_id.clone(),
                                thread::spawn(move || {
                                    retry_subscription(&ledger, &reference, &control, &stop);
                                }),
                            );
                        }
                        offset += 200;
                        if offset as u64 >= total
                            || offset >= 10_000
                            || stop.load(Ordering::Acquire)
                        {
                            break;
                        }
                    }
                }
                wait_or_stop(&stop, Duration::from_secs(2));
            }
            for (_, worker) in workers {
                let _ = worker.join();
            }
        });
        Self {
            shutdown,
            worker: Some(worker),
        }
    }

    pub(crate) fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for ManagedSubscriptions {
    fn drop(&mut self) {
        self.stop();
    }
}

fn same_workspace(candidate: Option<&str>, workspace: &str) -> bool {
    let Some(candidate) = candidate else {
        return false;
    };
    match (
        crate::workspace_registry::normalize_path(candidate),
        crate::workspace_registry::normalize_path(workspace),
    ) {
        (Ok(candidate), Ok(workspace)) => {
            crate::workspace_registry::paths_equal(&candidate, &workspace)
        }
        _ => false,
    }
}

fn wait_or_stop(stop: &AtomicBool, duration: Duration) {
    let deadline = Instant::now() + duration;
    while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

fn retry_subscription(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    control: &BuiltinAiProxyControl,
    stop: &AtomicBool,
) {
    let mut failures = 0u32;
    while !stop.load(Ordering::Acquire) {
        let _ = ledger.set_session_stream_state(&reference.session_id, "connecting");
        if let Err(error) = subscribe_once(ledger, reference, control, stop) {
            if matches!(
                error.as_str(),
                "SESSION_BINDING_CHANGED" | "SESSION_NOT_FOUND"
            ) {
                break;
            }
            if !stop.load(Ordering::Acquire) {
                eprintln!(
                    "受管会话订阅需重连（session={}）：{error}",
                    reference.session_id
                );
            }
        }
        failures = failures.saturating_add(1);
        let _ = ledger.set_session_stream_state(&reference.session_id, "retrying");
        wait_or_stop(stop, Duration::from_secs((1u64 << failures.min(4)).min(15)));
    }
    let _ = ledger.set_session_stream_state(&reference.session_id, "stopped");
}

fn read_item(
    socket: &mut WebSocket<std::net::TcpStream>,
    stop: &AtomicBool,
    deadline: Option<Instant>,
) -> Result<Value, String> {
    read_item_with_tick(socket, stop, deadline, || Ok(()))
}

fn read_item_with_tick(
    socket: &mut WebSocket<std::net::TcpStream>,
    stop: &AtomicBool,
    deadline: Option<Instant>,
    mut tick: impl FnMut() -> Result<(), String>,
) -> Result<Value, String> {
    loop {
        tick()?;
        if stop.load(Ordering::Acquire) {
            return Err("SESSION_STREAM_STOPPED".into());
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err("SESSION_STREAM_READY_TIMEOUT".into());
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                let frame: Value =
                    serde_json::from_str(&text).map_err(|_| "SESSION_STREAM_FRAME_INVALID")?;
                if frame.get("streamId").and_then(Value::as_str) != Some(STREAM_ID) {
                    return Err("SESSION_STREAM_FRAME_INVALID".into());
                }
                match frame.get("type").and_then(Value::as_str) {
                    Some("item") => {
                        return frame
                            .get("value")
                            .cloned()
                            .ok_or_else(|| "SESSION_STREAM_FRAME_INVALID".into())
                    }
                    Some("error") => return Err("SESSION_STREAM_PROVIDER_REJECTED".into()),
                    Some("end") => return Err("SESSION_STREAM_ENDED".into()),
                    _ => return Err("SESSION_STREAM_FRAME_INVALID".into()),
                }
            }
            Ok(Message::Ping(_)) => {
                socket.flush().map_err(|_| "SESSION_STREAM_CLOSED")?;
            }
            Ok(Message::Pong(_)) => {}
            Ok(Message::Close(_)) => return Err("SESSION_STREAM_CLOSED".into()),
            Ok(_) => return Err("SESSION_STREAM_FRAME_INVALID".into()),
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return Err("SESSION_STREAM_CLOSED".into()),
        }
    }
}

struct ActivePreview {
    turn: String,
    stop: Arc<AtomicBool>,
}

impl Drop for ActivePreview {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // The read has a short timeout; don't wait on a network handshake in
        // the durable subscription. A later turn uses a different identity.
    }
}

fn follow_preview<T: SessionEventTransport>(
    control: &T,
    reference: &SessionRuntimeReference,
    turn: &str,
    stop: &AtomicBool,
) -> Result<(), String> {
    let diagnostic = std::env::var_os("HIMIND_SESSION_STREAM_DIAGNOSTICS").is_some();
    if diagnostic {
        eprintln!("managed DSH preview follow started: {turn}");
    }
    let mut socket = control.open_session_event_socket()?;
    socket
        .send(Message::Text(
            json!({"type":"open","streamId":PREVIEW_STREAM_ID,"endpoint":"session/follow",
                "payload":{"args":{"request":{"address":{"kind":"session","sessionId":reference.provider_session_id},
                    "assistantStream":true,"maxMessages":1}}}})
                .to_string().into(),
        ))
        .map_err(|_| "SESSION_PREVIEW_OPEN_FAILED")?;
    let mut preview = super::preview::DshFollow::for_turn(&reference.session_id, turn);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut opened = false;
    let mut reported_text = false;
    let mut reported_start = false;
    while !stop.load(Ordering::Acquire) && (opened || Instant::now() < deadline) {
        match socket.read() {
            Ok(Message::Text(text)) => {
                let frame: Value =
                    serde_json::from_str(&text).map_err(|_| "SESSION_PREVIEW_FRAME_INVALID")?;
                if frame["streamId"] != PREVIEW_STREAM_ID || frame["type"] != "item" {
                    return Err("SESSION_PREVIEW_STREAM_ENDED".into());
                }
                if !opened && frame["value"]["type"] != "snapshot" {
                    return Err("SESSION_PREVIEW_FRAME_INVALID".into());
                }
                if diagnostic && !opened {
                    let opening = &frame["value"]["assistantStream"];
                    eprintln!(
                        "managed DSH preview baseline: {turn} revision={} attempt={}",
                        opening["revision"].as_u64().is_some(),
                        opening["activeAttempt"].is_object()
                    );
                }
                opened = true;
                if !stop.load(Ordering::Acquire) {
                    preview.observe(&frame);
                    if diagnostic && frame["value"]["type"] == "assistant-stream" {
                        let delta = &frame["value"]["frame"];
                        if !reported_start && delta["type"] == "start" {
                            reported_start = true;
                            eprintln!(
                                "managed DSH preview attempt: {turn} native_turn={:?}",
                                delta["turn"].as_u64()
                            );
                        }
                        if !reported_text && delta["chunk"]["type"] == "text-delta" {
                            reported_text = true;
                            eprintln!(
                                "managed DSH preview first text: {turn} cached={}",
                                super::preview::snapshot(&reference.session_id).is_some()
                            );
                        }
                    }
                }
            }
            Ok(Message::Ping(_)) => socket.flush().map_err(|_| "SESSION_PREVIEW_STREAM_ENDED")?,
            Ok(Message::Pong(_)) => {}
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            _ => return Err("SESSION_PREVIEW_STREAM_ENDED".into()),
        }
    }
    let _ = socket.close(None);
    if !opened && !stop.load(Ordering::Acquire) {
        return Err("SESSION_PREVIEW_OPEN_TIMEOUT".into());
    }
    Ok(())
}

fn update_active_preview<T: SessionEventTransport>(
    current: &mut Option<ActivePreview>,
    control: &T,
    reference: &SessionRuntimeReference,
    turn: &str,
) {
    if current.as_ref().map(|item| item.turn.as_str()) == Some(turn) {
        return;
    }
    *current = None;
    if turn.is_empty() {
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let control = control.clone();
    let reference = reference.clone();
    let turn = turn.to_string();
    let watched = turn.clone();
    if thread::Builder::new()
        .name("himind-dsh-preview".into())
        .spawn(move || {
            if let Err(error) = follow_preview(&control, &reference, &watched, &stop_flag) {
                if !stop_flag.load(Ordering::Acquire) {
                    eprintln!(
                        "受管会话实时预览不可用（session={}）：{error}",
                        reference.session_id
                    );
                }
            }
        })
        .is_ok()
    {
        *current = Some(ActivePreview { turn, stop });
    }
}

fn subscribe_once<T: SessionEventTransport>(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    control: &T,
    stop: &AtomicBool,
) -> Result<(), String> {
    subscribe_with_interval(ledger, reference, control, stop, ACTIVE_REPLAY_INTERVAL)
}

fn subscribe_with_interval<T: SessionEventTransport>(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    control: &T,
    stop: &AtomicBool,
    active_replay_interval: Duration,
) -> Result<(), String> {
    let mut socket = control.open_session_event_socket()?;
    socket.send(Message::Text(json!({"type":"open","streamId":STREAM_ID,"endpoint":"session/observeEvent",
        "payload":{"args":{"request":{"address":{"kind":"session","sessionId":reference.provider_session_id}}}}
    }).to_string().into())).map_err(|_| "SESSION_STREAM_OPEN_FAILED")?;
    let result = (|| {
        let ready = read_item(
            &mut socket,
            stop,
            Some(Instant::now() + Duration::from_secs(10)),
        )?;
        if ready != json!({"type":"ready"}) {
            return Err("SESSION_STREAM_READY_INVALID".into());
        }
        ledger
            .set_session_stream_state(&reference.session_id, "replaying")
            .map_err(|e| e.to_string())?;
        // Readiness is not existence. Only a validated passive history read
        // establishes the baseline; live frames are queued on the socket meanwhile.
        let mut recovered = super::replay::recover_with(ledger, reference, |request| {
            if stop.load(Ordering::Acquire) {
                return Err("SESSION_STREAM_STOPPED".into());
            }
            control.read_session_event_page(request)
        })?;
        ledger
            .set_session_stream_state(&reference.session_id, "live")
            .map_err(|e| e.to_string())?;
        let mut preview = None;
        let mut active = recovered
            .projector
            .current_turn(&reference.provider_session_id);
        update_active_preview(&mut preview, control, reference, &active);
        let mut last_heartbeat = Instant::now();
        let mut last_progress = Instant::now();
        loop {
            let item = read_item_with_tick(&mut socket, stop, None, || {
                if last_heartbeat.elapsed() >= Duration::from_secs(5) {
                    if ledger
                        .get_session_binding(&reference.session_id)
                        .map_err(|e| e.to_string())?
                        .as_ref()
                        != Some(reference)
                    {
                        return Err("SESSION_BINDING_CHANGED".into());
                    }
                    ledger
                        .set_session_stream_state(&reference.session_id, "live")
                        .map_err(|e| e.to_string())?;
                    last_heartbeat = Instant::now();
                }
                if !active.is_empty() && last_progress.elapsed() >= active_replay_interval {
                    recovered = super::replay::recover_with(ledger, reference, |request| {
                        if stop.load(Ordering::Acquire) {
                            return Err("SESSION_STREAM_STOPPED".into());
                        }
                        control.read_session_event_page(request)
                    })?;
                    active = recovered
                        .projector
                        .current_turn(&reference.provider_session_id);
                    update_active_preview(&mut preview, control, reference, &active);
                    last_progress = Instant::now();
                }
                Ok(())
            })?;
            let event = item.get("event").ok_or("SESSION_STREAM_FRAME_INVALID")?;
            let sequence = event
                .get("seq")
                .and_then(Value::as_i64)
                .filter(|v| (0..=9_007_199_254_740_991).contains(v))
                .ok_or("SESSION_STREAM_FRAME_INVALID")?;
            if item.get("type").and_then(Value::as_str) != Some("event")
                || event.get("type").and_then(Value::as_str).is_none()
                || event.get("data").is_none()
                || event
                    .get("time")
                    .and_then(Value::as_i64)
                    .is_none_or(|v| v < 0)
            {
                return Err("SESSION_STREAM_FRAME_INVALID".into());
            }
            if sequence <= recovered.through_sequence {
                continue;
            }
            if sequence != recovered.through_sequence + 1 {
                return Err("SESSION_STREAM_SEQUENCE_GAP".into());
            }
            let frame = json!({"type":"session/event","sessionId":reference.provider_session_id,"event":event});
            let observation = recovered
                .projector
                .project(&frame)
                .map(|event| super::dsh::observed_event_in(ledger, reference, &frame, &event));
            ledger
                .commit_session_checkpoint(
                    reference,
                    Some(recovered.through_sequence),
                    sequence,
                    &recovered
                        .projector
                        .checkpoint(&reference.provider_session_id)?,
                    observation.as_ref(),
                )
                .map_err(|e| e.to_string())?;
            recovered.through_sequence = sequence;
            last_progress = Instant::now();
            if observation
                .as_ref()
                .is_some_and(|event| event.event_type.starts_with("turn."))
            {
                active = recovered
                    .projector
                    .current_turn(&reference.provider_session_id);
                update_active_preview(&mut preview, control, reference, &active);
            }
        }
    })();
    let _ = socket.send(Message::Text(
        json!({"type":"cancel","streamId":STREAM_ID})
            .to_string()
            .into(),
    ));
    let _ = socket.close(None);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use tungstenite::client::IntoClientRequest;

    #[derive(Clone)]
    struct FixtureTransport {
        address: SocketAddr,
    }

    impl SessionEventTransport for FixtureTransport {
        fn read_session_event_page(&self, request: Value) -> Result<Value, String> {
            reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .map_err(|error| error.to_string())?
                .post(format!("http://{}/api/session/events", self.address))
                .header("Cookie", "himind_ai_session=stream-fixture")
                .json(&json!({"payload":{"args":{"request":request}}}))
                .send()
                .and_then(reqwest::blocking::Response::error_for_status)
                .and_then(reqwest::blocking::Response::json)
                .map_err(|error| error.to_string())
        }

        fn open_session_event_socket(&self) -> Result<WebSocket<TcpStream>, String> {
            let stream = TcpStream::connect(self.address).map_err(|error| error.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .map_err(|error| error.to_string())?;
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .map_err(|error| error.to_string())?;
            let mut request = format!("ws://{}/api/remote.mux", self.address)
                .into_client_request()
                .map_err(|error| error.to_string())?;
            request.headers_mut().insert(
                "Cookie",
                "himind_ai_session=stream-fixture".parse().unwrap(),
            );
            let (socket, _) =
                tungstenite::client(request, stream).map_err(|error| error.to_string())?;
            socket
                .get_ref()
                .set_read_timeout(Some(Duration::from_millis(100)))
                .map_err(|error| error.to_string())?;
            Ok(socket)
        }
    }

    #[test]
    fn production_transport_stays_retired_without_opening_the_fixture_connection() {
        assert_eq!(
            SessionEventTransport::read_session_event_page(&BuiltinAiProxyControl, json!({}))
                .unwrap_err(),
            "BUILTIN_DSH_RETIRED"
        );
        assert_eq!(
            SessionEventTransport::open_session_event_socket(&BuiltinAiProxyControl).unwrap_err(),
            "BUILTIN_DSH_RETIRED"
        );
    }

    fn accept(listener: &TcpListener) -> TcpStream {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match listener.accept() {
                Ok((socket, _)) => {
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    socket
                        .set_write_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    return socket;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "fixture accept timeout");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture accept: {error}"),
            }
        }
    }

    fn setup() -> (
        LocalRunLedger,
        SessionRuntimeReference,
        TcpListener,
        FixtureTransport,
    ) {
        let root = std::env::temp_dir().join(format!(
            "himind-stream-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let reference = SessionRuntimeReference::new_managed(
            "himind.builtin",
            "native-live",
            Some("C:/fixture workspace".into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let control = FixtureTransport {
            address: listener.local_addr().unwrap(),
        };
        (ledger, reference, listener, control)
    }

    fn ws(listener: &TcpListener) -> WebSocket<TcpStream> {
        let mut socket = tungstenite::accept_hdr(
            accept(listener),
            |request: &tungstenite::handshake::server::Request,
             response: tungstenite::handshake::server::Response| {
                assert_eq!(request.uri().path(), "/api/remote.mux");
                assert_eq!(
                    request.headers().get("cookie").unwrap(),
                    "himind_ai_session=stream-fixture"
                );
                Ok(response)
            },
        )
        .unwrap();
        let open = socket.read().unwrap().into_text().unwrap();
        let open: Value = serde_json::from_str(&open).unwrap();
        assert_eq!(
            open,
            json!({"type":"open","streamId":STREAM_ID,"endpoint":"session/observeEvent",
            "payload":{"args":{"request":{"address":{"kind":"session","sessionId":"native-live"}}}}})
        );
        item(&mut socket, json!({"type":"ready"}));
        socket
    }

    fn item(socket: &mut WebSocket<TcpStream>, value: Value) {
        socket
            .send(Message::Text(
                json!({"type":"item","streamId":STREAM_ID,"value":value})
                    .to_string()
                    .into(),
            ))
            .unwrap();
    }

    fn reject_preview(listener: &TcpListener) {
        let mut socket = tungstenite::accept(accept(listener)).unwrap();
        let frame: Value =
            serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(
            frame,
            json!({"type":"open","streamId":PREVIEW_STREAM_ID,"endpoint":"session/follow",
            "payload":{"args":{"request":{"address":{"kind":"session","sessionId":"native-live"},
                "assistantStream":true,"maxMessages":1}}}})
        );
        socket
            .send(Message::Text(
                json!({"type":"error","streamId":PREVIEW_STREAM_ID})
                    .to_string()
                    .into(),
            ))
            .unwrap();
    }

    fn event(seq: i64, kind: &str, data: Value) -> Value {
        json!({"type":"event","event":{"seq":seq,"type":kind,"time":1000+seq,"data":data}})
    }

    fn history(listener: &TcpListener, cut: i64, records: Vec<Value>) {
        let mut socket = accept(listener);
        let mut bytes = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let count = socket.read(&mut buf).unwrap();
            assert_ne!(count, 0);
            bytes.extend_from_slice(&buf[..count]);
            assert!(bytes.len() < 64 * 1024);
            let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let header = String::from_utf8_lossy(&bytes[..end]);
            let length: usize = header
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().unwrap())
                })
                .unwrap();
            if bytes.len() < end + 4 + length {
                continue;
            }
            assert!(header.starts_with("POST /api/session/events HTTP/1.1"));
            assert!(header
                .to_lowercase()
                .contains("cookie: himind_ai_session=stream-fixture"));
            let body: Value = serde_json::from_slice(&bytes[end + 4..end + 4 + length]).unwrap();
            assert_eq!(
                body["payload"]["args"]["request"]["address"]["sessionId"],
                "native-live"
            );
            assert!(body["payload"]["args"]["request"].get("activate").is_none());
            break;
        }
        let body =
            json!({"result":{"ok":true,"value":{"cursor":cut,"records":records,"hasMore":false}}})
                .to_string();
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
    }

    #[test]
    fn independent_socket_replays_then_drains_buffered_events_and_repairs_gap_on_reconnect() {
        let (ledger, reference, listener, control) = setup();
        let server = thread::spawn(move || {
            let start = event(0, "turn/start", json!({"turn":9}));
            let call = event(
                1,
                "tool/call",
                json!({"callId":"c","name":"safe label","arguments":{"private":"NEVER_STORE"}}),
            );
            let result = event(
                2,
                "tool/result",
                json!({"message":{"role":"tool","toolCallId":"c","source":{"kind":"tool","callId":"c"},"content":[{"type":"text","text":"ignored"}]}}),
            );
            let end = event(
                3,
                "turn/end",
                json!({"turn":9,"reason":{"kind":"completed"}}),
            );
            let mut socket = ws(&listener);
            // Live frame arrives while HTTP baseline is still being read.
            item(&mut socket, result.clone());
            socket.send(Message::Ping(vec![1, 2, 3].into())).unwrap();
            history(&listener, 1, vec![start.clone(), call.clone()]);
            reject_preview(&listener);
            item(&mut socket, event(4, "turn/start", json!({"turn":10})));
            loop {
                let frame = socket.read().unwrap();
                if let Message::Text(text) = frame {
                    assert_eq!(
                        serde_json::from_str::<Value>(&text).unwrap()["type"],
                        "cancel"
                    );
                    break;
                }
            }
            drop(socket);
            let mut socket = ws(&listener);
            history(&listener, 3, vec![start, call, result, end]);
            item(&mut socket, event(4, "turn/start", json!({"turn":10})));
            reject_preview(&listener);
            item(
                &mut socket,
                event(
                    6,
                    "turn/end",
                    json!({"turn":10,"reason":{"kind":"completed"}}),
                ),
            );
            let _ = socket.read();
        });
        let stop = AtomicBool::new(false);
        assert_eq!(
            subscribe_once(&ledger, &reference, &control, &stop).unwrap_err(),
            "SESSION_STREAM_SEQUENCE_GAP"
        );
        assert_eq!(
            ledger
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0
                .len(),
            3
        );
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            subscribe_once(&reopened, &reference, &control, &stop).unwrap_err(),
            "SESSION_STREAM_SEQUENCE_GAP"
        );
        let records = reopened
            .list_session_events(&reference.session_id, 0, 200)
            .unwrap()
            .0;
        assert_eq!(records.len(), 5);
        assert_eq!(records[1].event.payload["label"], "safe label");
        assert_eq!(records[2].event.payload["label"], "");
        assert_eq!(records[1].event.payload["activity_id"], "c");
        assert_eq!(records[2].event.payload["activity_id"], "c");
        assert_eq!(records[4].event.turn_id.as_deref(), Some("turn-10"));
        assert!(!serde_json::to_string(&records)
            .unwrap()
            .contains("NEVER_STORE"));
        server.join().unwrap();
    }

    #[test]
    fn independent_idle_read_stops_and_cancels_its_own_stream() {
        let (ledger, reference, listener, control) = setup();
        let (ready_sender, ready_receiver) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let mut socket = ws(&listener);
            history(&listener, -1, vec![]);
            ready_sender.send(()).unwrap();
            let message = socket.read().unwrap().into_text().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&message).unwrap(),
                json!({"type":"cancel","streamId":STREAM_ID})
            );
        });
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker =
            thread::spawn(move || subscribe_once(&ledger, &reference, &control, &worker_stop));
        ready_receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        let started = Instant::now();
        stop.store(true, Ordering::Release);
        assert_eq!(
            worker.join().unwrap().unwrap_err(),
            "SESSION_STREAM_STOPPED"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        server.join().unwrap();
        assert!(same_workspace(
            Some("C:/fixture workspace"),
            "c:/fixture workspace"
        ));
        assert!(!same_workspace(Some("C:/other"), "C:/fixture workspace"));
    }

    #[test]
    fn active_turn_recovers_silent_terminal_without_preview_or_socket_restart() {
        let (ledger, reference, listener, control) = setup();
        let (done, finished) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let mut socket = ws(&listener);
            history(&listener, -1, vec![]);
            let start = event(0, "turn/start", json!({"turn":9}));
            let finish = event(
                1,
                "turn/end",
                json!({"turn":9,"reason":{"kind":"completed"}}),
            );
            item(&mut socket, start.clone());
            reject_preview(&listener);
            history(&listener, 1, vec![start, finish]);
            done.send(()).unwrap();
            let frame: Value =
                serde_json::from_str(&socket.read().unwrap().into_text().unwrap()).unwrap();
            assert_eq!(frame, json!({"type":"cancel","streamId":STREAM_ID}));
        });
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let reader = ledger.clone();
        let session = reference.session_id.clone();
        let worker = thread::spawn(move || {
            subscribe_with_interval(
                &ledger,
                &reference,
                &control,
                &worker_stop,
                Duration::from_millis(700),
            )
        });
        finished.recv_timeout(Duration::from_secs(5)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        let recovered = loop {
            let rows = reader.list_session_events(&session, 0, 10).unwrap().0;
            if rows.len() == 2 || Instant::now() >= deadline {
                break rows;
            }
            thread::sleep(Duration::from_millis(20));
        };
        stop.store(true, Ordering::Release);
        assert_eq!(
            worker.join().unwrap().unwrap_err(),
            "SESSION_STREAM_STOPPED"
        );
        server.join().unwrap();
        assert_eq!(recovered.len(), 2);
        assert_eq!(recovered[1].event.event_type, "turn.completed");
        assert_eq!(recovered[1].event.turn_id.as_deref(), Some("turn-9"));
        assert!(super::super::preview::snapshot(&session).is_none());
    }

    #[test]
    fn stream_frames_reject_other_streams_binary_and_provider_errors() {
        for frame in [
            Message::Binary(vec![1].into()),
            Message::Text(
                json!({"type":"item","streamId":"other","value":{"type":"ready"}})
                    .to_string()
                    .into(),
            ),
            Message::Text(
                json!({"type":"error","streamId":STREAM_ID,"error":{"message":"PRIVATE_ERROR"}})
                    .to_string()
                    .into(),
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (server, _) = listener.accept().unwrap();
            let mut sender =
                WebSocket::from_raw_socket(server, tungstenite::protocol::Role::Server, None);
            let mut receiver =
                WebSocket::from_raw_socket(client, tungstenite::protocol::Role::Client, None);
            sender.send(frame).unwrap();
            let error = read_item(&mut receiver, &AtomicBool::new(false), None).unwrap_err();
            assert!(!error.contains("PRIVATE_ERROR"));
        }
    }
}
