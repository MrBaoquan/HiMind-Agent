//! Per-invocation capability broker for plugin backend processes.
//!
//! Plugins can consume capabilities declared in their manifest, but never
//! receive the Agent endpoint, provider keys, or arbitrary Gateway access.

use base64::Engine;
use serde_json::{json, Value};
use std::error::Error;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::capability::plugin::external_capability_matches;
use crate::capability::types::next_request_id;

pub(crate) const BROKER_URL_ENV: &str = "HIMIND_CAPABILITY_BROKER_URL";
pub(crate) const BROKER_TOKEN_ENV: &str = "HIMIND_CAPABILITY_BROKER_TOKEN";
const MAX_REQUESTS: usize = 256;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CHAIN_DEPTH: usize = 8;

#[derive(Debug, Clone)]
pub(crate) struct ApprovedWrite {
    pub capability: String,
    pub provider: String,
    pub version: String,
    pub provider_path: String,
    pub contract: Value,
    pub input: Value,
}

impl ApprovedWrite {
    pub(crate) fn matches(
        &self,
        capability: &str,
        provider: &crate::capability::plugin::PluginRegistryItem,
        contract: &crate::capability::plugin::PluginCapabilityManifest,
        input: &Value,
    ) -> bool {
        self.capability == capability
            && self.provider == provider.id
            && self.version == provider.version
            && self.provider_path == provider.path
            && serde_json::to_value(contract).is_ok_and(|value| value == self.contract)
            && self.input == *input
    }
}

pub(crate) type Dispatcher =
    Arc<dyn Fn(&str, Value, &str) -> Result<Value, String> + Send + Sync + 'static>;

struct SessionState {
    plugin_id: String,
    parent_capability: String,
    parent_request_id: String,
    token: String,
    deadline: Instant,
    dependencies: Vec<String>,
    capability_chain: Vec<String>,
    dispatch: Dispatcher,
}

pub(crate) struct CapabilityBrokerSession {
    pub url: String,
    pub token: String,
    stop: Arc<AtomicBool>,
    address: std::net::SocketAddr,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for CapabilityBrokerSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.address);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn record_audit(
    session: &SessionState,
    call_id: &str,
    child: &str,
    result: &str,
    reason: &str,
    elapsed_ms: u128,
) {
    crate::app::crash::record_event(
        "info",
        &format!(
            "plugin capability broker: plugin={} parent_request_id={} call_id={} parent={} child={child} result={result} reason={reason} elapsed_ms={elapsed_ms}",
            session.plugin_id,
            session.parent_request_id,
            call_id,
            session.parent_capability,
        ),
    );
}

impl CapabilityBrokerSession {
    pub(crate) fn start(
        plugin_id: &str,
        parent_capability: &str,
        parent_request_id: &str,
        dependencies: &[String],
        capability_chain: Vec<String>,
        timeout: Duration,
        dispatch: Dispatcher,
    ) -> Result<Option<Self>, Box<dyn Error>> {
        if dependencies.is_empty() {
            return Ok(None);
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let token = random_token();
        let session = Arc::new(SessionState {
            plugin_id: plugin_id.to_string(),
            parent_capability: parent_capability.to_string(),
            parent_request_id: parent_request_id.to_string(),
            token: token.clone(),
            deadline: Instant::now() + timeout.min(Duration::from_secs(600)),
            dependencies: dependencies.to_vec(),
            capability_chain,
            dispatch,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop);
        let session_for_thread = Arc::clone(&session);
        let handle = thread::spawn(move || {
            let mut accepted = 0_usize;
            while !stop_for_thread.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stream.set_nonblocking(false).is_err() {
                            continue;
                        }
                        if accepted >= MAX_REQUESTS {
                            let _ = write_json(
                                stream,
                                429,
                                json!({"error":"capability_request_limit"}),
                            );
                            continue;
                        }
                        accepted += 1;
                        if let Err(error) = handle_connection(stream, &session_for_thread) {
                            eprintln!("capability broker request failed: {error:?}");
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Some(Self {
            url: format!("http://{address}/invoke"),
            token,
            stop,
            address,
            handle: Some(handle),
        }))
    }
}

fn handle_connection(mut stream: TcpStream, session: &SessionState) -> Result<(), Box<dyn Error>> {
    let request_started = Instant::now();
    let call_id = next_request_id();
    let (method, path, authorization, body) = read_http_request(&mut stream)?;
    if Instant::now() > session.deadline {
        record_audit(
            session,
            &call_id,
            "",
            "denied",
            "session_expired",
            request_started.elapsed().as_millis(),
        );
        let _ = write_json(
            stream,
            401,
            json!({"error":"capability_broker_session_expired","request_id":call_id}),
        );
        return Ok(());
    }
    if method != "POST" || path != "/invoke" {
        let _ = write_json(stream, 404, json!({"error":"not_found"}));
        return Ok(());
    }
    if authorization.as_deref() != Some(format!("Bearer {}", session.token).as_str()) {
        record_audit(
            session,
            &call_id,
            "",
            "denied",
            "invalid_token",
            request_started.elapsed().as_millis(),
        );
        let _ = write_json(
            stream,
            401,
            json!({"error":"invalid_capability_broker_token","request_id":call_id}),
        );
        return Ok(());
    }
    let parsed: Value = serde_json::from_slice(&body)?;
    let capability = parsed
        .get("capability")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if capability.is_empty() {
        let _ = write_json(
            stream,
            400,
            json!({"error":"capability_required","request_id":call_id}),
        );
        return Ok(());
    }
    if !session
        .dependencies
        .iter()
        .any(|pattern| external_capability_matches(pattern, capability))
    {
        record_audit(
            session,
            &call_id,
            capability,
            "denied",
            "undeclared_capability",
            request_started.elapsed().as_millis(),
        );
        let _ = write_json(
            stream,
            403,
            json!({"error":"undeclared_capability","request_id":call_id}),
        );
        return Ok(());
    }
    if session
        .capability_chain
        .iter()
        .any(|item| item == capability)
    {
        record_audit(
            session,
            &call_id,
            capability,
            "denied",
            "capability_cycle",
            request_started.elapsed().as_millis(),
        );
        let _ = write_json(
            stream,
            403,
            json!({"error":"capability_cycle","request_id":call_id}),
        );
        return Ok(());
    }
    if session.capability_chain.len() >= MAX_CHAIN_DEPTH {
        record_audit(
            session,
            &call_id,
            capability,
            "denied",
            "capability_depth_exceeded",
            request_started.elapsed().as_millis(),
        );
        let _ = write_json(
            stream,
            403,
            json!({"error":"capability_depth_exceeded","request_id":call_id}),
        );
        return Ok(());
    }
    let input = parsed.get("input").cloned().unwrap_or_else(|| json!({}));
    let dispatch_started = Instant::now();
    match (session.dispatch)(capability, input, &call_id) {
        Ok(result) => {
            let response =
                json!({"capability": capability, "request_id": call_id, "result": result});
            let bytes = serde_json::to_vec(&response)?;
            if bytes.len() > MAX_RESPONSE_BYTES {
                record_audit(
                    session,
                    &call_id,
                    capability,
                    "failed",
                    "response_too_large",
                    dispatch_started.elapsed().as_millis(),
                );
                let _ = write_json(
                    stream,
                    500,
                    json!({"error":"capability_response_too_large","request_id":call_id}),
                );
            } else {
                record_audit(
                    session,
                    &call_id,
                    capability,
                    "allowed",
                    "",
                    dispatch_started.elapsed().as_millis(),
                );
                let _ = write_json(stream, 200, response);
            }
        }
        Err(message) => {
            record_audit(
                session,
                &call_id,
                capability,
                "failed",
                "dispatch_error",
                dispatch_started.elapsed().as_millis(),
            );
            let message = message.chars().take(4096).collect::<String>();
            let _ = write_json(
                stream,
                409,
                json!({
                    "error":"capability_failed",
                    "code":"dispatch_error",
                    "request_id":call_id,
                    "message":format!("{message} (request_id={call_id})")
                }),
            );
        }
    }
    Ok(())
}

fn read_http_request(
    stream: &mut TcpStream,
) -> Result<(String, String, Option<String>, Vec<u8>), Box<dyn Error>> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end;
    loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err("capability broker request ended before headers".into());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_REQUEST_BYTES {
            return Err("capability broker request too large".into());
        }
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            header_end = position + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&buffer[..header_end]);
    let mut lines = headers.lines();
    let first = lines.next().unwrap_or_default();
    let mut first_parts = first.split_whitespace();
    let method = first_parts.next().unwrap_or_default().to_string();
    let path = first_parts.next().unwrap_or_default().to_string();
    let mut authorization = None;
    let mut content_length = 0_usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("authorization") {
                authorization = Some(value.trim().to_string());
            } else if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    if content_length > MAX_REQUEST_BYTES {
        return Err("capability broker body too large".into());
    }
    while buffer.len() < header_end + content_length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_REQUEST_BYTES {
            return Err("capability broker request too large".into());
        }
    }
    let body_end = (header_end + content_length).min(buffer.len());
    Ok((
        method,
        path,
        authorization,
        buffer[header_end..body_end].to_vec(),
    ))
}

fn write_json(mut stream: TcpStream, status: u16, body: Value) -> Result<(), Box<dyn Error>> {
    let body = serde_json::to_vec(&body)?;
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        429 => "Too Many Requests",
        _ => "Error",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn post(url: &str, token: &str, body: Value) -> (u16, Value) {
        let address = url
            .trim_start_matches("http://")
            .trim_end_matches("/invoke");
        let mut stream = TcpStream::connect(address).unwrap();
        let body = serde_json::to_vec(&body).unwrap();
        write!(
            stream,
            "POST /invoke HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(&body).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let text = String::from_utf8_lossy(&response);
        let status = text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let body = text
            .split("\r\n\r\n")
            .nth(1)
            .and_then(|value| serde_json::from_str(value).ok())
            .unwrap_or(Value::Null);
        (status, body)
    }

    #[test]
    fn plugin_ai_broker_invokes_public_gateway_without_management_access() {
        let _guard = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("himind-plugin-ai-broker-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway = crate::capability::service::CapabilityGateway::new(
            options,
            Arc::new(Mutex::new(crate::store::types::LocalWorkerStatus::default())),
        );
        let dispatch: Dispatcher = Arc::new(move |capability, input, call_id| {
            let mut context = crate::capability::types::InvocationContext::new(
                crate::capability::types::InvocationSource::Plugin,
                "plugin:ai-test",
            );
            context.request_id = format!("parent-test:{call_id}");
            gateway
                .invoke(&context, capability, input)
                .map_err(|error| error.to_string())
        });
        let session = CapabilityBrokerSession::start(
            "com.test.ai-selection",
            "visual.fixture",
            "parent-test",
            &["media.route.plan".into(), "media.provider.catalog".into()],
            vec!["visual.fixture".into()],
            Duration::from_secs(30),
            dispatch,
        )
        .unwrap()
        .unwrap();
        let (status, body) = post(
            &session.url,
            &session.token,
            json!({"capability":"media.route.plan","input":{"capability":"media.image.generate","selection":{"mode":"agent_default"}}}),
        );
        assert_eq!(status, 200, "{body}");
        assert!(body["request_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("inv_")));
        assert_eq!(body["result"]["billable"], false);
        let (status, body) = post(
            &session.url,
            &session.token,
            json!({"capability":"media.provider.catalog","input":{"capability":"audio.speech","ready_only":true}}),
        );
        assert_eq!(status, 200, "{body}");
        assert!(body["result"]["providers"].is_array());
        let (status, _) = post(
            &session.url,
            &session.token,
            json!({"capability":"ai.service.list","input":{}}),
        );
        assert_eq!(status, 403);
        let (status, _) = post(
            &session.url,
            &session.token,
            json!({"capability":"media.image.generate","input":{"prompt":"cat"}}),
        );
        assert_eq!(status, 403);
        drop(session);
        match previous {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn broker_allows_declared_and_rejects_undeclared_or_cycles() {
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_for_dispatch = Arc::clone(&seen);
        let dispatch: Dispatcher = Arc::new(move |capability, input, call_id| {
            seen_for_dispatch
                .lock()
                .unwrap()
                .push((capability.to_string(), call_id.to_string()));
            Ok(json!({"echo": input, "capability": capability}))
        });
        let session = CapabilityBrokerSession::start(
            "com.test.plugin",
            "audio.speech",
            "parent-audio-test",
            &["media.audio.speech".to_string()],
            vec!["audio.speech".to_string()],
            Duration::from_secs(30),
            dispatch,
        )
        .unwrap()
        .unwrap();

        let (status, body) = post(
            &session.url,
            &session.token,
            json!({"capability":"media.audio.speech","input":{"text":"hello"}}),
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["result"]["echo"]["text"], "hello");
        let first_call = seen.lock().unwrap()[0].1.clone();
        assert_eq!(body["request_id"], first_call);
        assert_eq!(seen.lock().unwrap().len(), 1);

        let (status, body) = post(
            &session.url,
            &session.token,
            json!({"capability":"media.video.generate","input":{}}),
        );
        assert_eq!(status, 403, "{body}");
        assert_eq!(body["error"], "undeclared_capability");
    }

    #[test]
    fn broker_accepts_large_model_payloads_within_local_http_limit() {
        let dispatch: Dispatcher = Arc::new(|_, input, _| {
            Ok(
                json!({"accepted": true, "bytes": input["prompt"].as_str().map(str::len).unwrap_or(0)}),
            )
        });
        let session = CapabilityBrokerSession::start(
            "com.test.plugin",
            "creative.ai-draft.plan",
            "parent-creative-test",
            &["media.text.generate".to_string()],
            vec!["creative.ai-draft.plan".to_string()],
            Duration::from_secs(30),
            dispatch,
        )
        .unwrap()
        .unwrap();
        let (status, body) = post(
            &session.url,
            &session.token,
            json!({"capability":"media.text.generate","input":{"prompt":"x".repeat(128 * 1024)}}),
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["result"]["accepted"], true);
        assert_eq!(body["result"]["bytes"], 128 * 1024);
    }

    #[test]
    fn broker_dispatch_failures_include_unique_correlation_ids() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_for_dispatch = Arc::clone(&seen);
        let dispatch: Dispatcher = Arc::new(move |_, _, call_id| {
            seen_for_dispatch.lock().unwrap().push(call_id.to_string());
            Err("downstream capability unavailable".into())
        });
        let session = CapabilityBrokerSession::start(
            "com.test.plugin",
            "artifact.register",
            "parent-artifact-register",
            &["media-library.asset.get".into()],
            vec!["artifact.register".into()],
            Duration::from_secs(30),
            dispatch,
        )
        .unwrap()
        .unwrap();

        let request = json!({
            "capability":"media-library.asset.get",
            "input":{"asset_id":"asset-test"}
        });
        let (status, first) = post(&session.url, &session.token, request.clone());
        let (repeated_status, repeated) = post(&session.url, &session.token, request);

        assert_eq!(status, 409, "{first}");
        assert_eq!(repeated_status, 409, "{repeated}");
        assert_eq!(first["code"], "dispatch_error");
        assert_eq!(first["error"], "capability_failed");
        let first_request_id = first["request_id"].as_str().unwrap();
        assert_eq!(
            first["message"].as_str().unwrap(),
            format!("downstream capability unavailable (request_id={first_request_id})")
        );
        assert_ne!(first["request_id"], repeated["request_id"]);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                first["request_id"].as_str().unwrap().to_string(),
                repeated["request_id"].as_str().unwrap().to_string(),
            ]
        );
    }

    #[test]
    fn broker_rejects_capability_cycles() {
        let dispatch: Dispatcher = Arc::new(|_, _, _| Ok(json!({"ok":true})));
        let session = CapabilityBrokerSession::start(
            "com.test.plugin",
            "audio.speech",
            "parent-cycle-test",
            &["audio.*".to_string()],
            vec!["audio.speech".to_string()],
            Duration::from_secs(30),
            dispatch,
        )
        .unwrap()
        .unwrap();
        let (status, body) = post(
            &session.url,
            &session.token,
            json!({"capability":"audio.speech","input":{}}),
        );
        assert_eq!(status, 403, "{body}");
        assert_eq!(body["error"], "capability_cycle");
    }
}
