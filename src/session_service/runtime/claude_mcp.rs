//! Private, turn-scoped MCP endpoint used by the owned Claude Code process.
use super::claude_files::Scope;
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const READ: &str = "mcp__himind_scope__read_file";
const REPLACE: &str = "mcp__himind_scope__replace_file";
const TOKEN_ENV: &str = "HIMIND_CLAUDE_TOOL_TOKEN";
const PENDING: u8 = 0;
const ACTIVE: u8 = 1;
const REVOKED: u8 = 2;

/// Close admission immediately, then drain any file operation that had
/// already acquired a permit. The permit also covers its durable result.
struct FileAuthority {
    phase: AtomicU8,
    in_flight: Mutex<()>,
}

impl FileAuthority {
    fn pending() -> Self {
        Self {
            phase: AtomicU8::new(PENDING),
            in_flight: Mutex::new(()),
        }
    }

    fn phase(&self) -> u8 {
        self.phase.load(Ordering::Acquire)
    }

    fn activate(&self) {
        let _ = self
            .phase
            .compare_exchange(PENDING, ACTIVE, Ordering::AcqRel, Ordering::Acquire);
    }

    fn permit(&self) -> Option<MutexGuard<'_, ()>> {
        if self.phase() != ACTIVE {
            return None;
        }
        let guard = self.in_flight.lock().ok()?;
        (self.phase() == ACTIVE).then_some(guard)
    }

    fn revoke(&self) {
        self.phase.store(REVOKED, Ordering::Release);
        // Even a poisoned mutex must be acquired before returning. Poison
        // leaves the phase revoked and the worker cannot admit another call.
        drop(self.in_flight.lock());
    }
}

pub(super) struct Bridge {
    endpoint: String,
    token: String,
    tools: &'static [&'static str],
    state: Arc<FileAuthority>,
    worker: Option<JoinHandle<()>>,
    // Only the bridge owner releases the lease. A revoked worker may exit
    // before the native process is reaped.
    _lease: Option<crate::workspace_lease::RuntimeLeaseGuard>,
}

impl Bridge {
    pub(super) fn start(
        mut scope: Scope,
        record: impl Fn(&str, &str, Value) -> Result<(), String> + Send + 'static,
    ) -> Result<Self, String> {
        let unavailable = "CLAUDE_FILE_TOOLS_UNAVAILABLE";
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| unavailable)?;
        listener.set_nonblocking(true).map_err(|_| unavailable)?;
        let endpoint = format!(
            "http://{}/mcp",
            listener.local_addr().map_err(|_| unavailable)?
        );
        let mut secret = [0_u8; 32];
        rand::RngCore::try_fill_bytes(&mut rand::rngs::OsRng, &mut secret)
            .map_err(|_| unavailable)?;
        let token = secret
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let expected = format!("Bearer {token}");
        let tools = if scope.writable() {
            &[READ, REPLACE][..]
        } else {
            &[READ][..]
        };
        let lease = scope.take_runtime_lease();
        let state = Arc::new(FileAuthority::pending());
        let status = state.clone();
        let worker = thread::Builder::new()
            .spawn(move || {
                let mut calls = 0;
                while status.phase() != REVOKED {
                    match listener.accept() {
                        Ok((mut stream, peer)) if peer.ip().is_loopback() => {
                            let _ = respond(
                                &mut stream,
                                &expected,
                                &status,
                                &mut scope,
                                &mut calls,
                                &record,
                            );
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(12));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|_| unavailable)?;
        Ok(Self {
            endpoint,
            token,
            tools,
            state,
            worker: Some(worker),
            _lease: lease,
        })
    }

    pub(super) fn config(&self) -> String {
        json!({"mcpServers":{"himind_scope":{"type":"http","url":self.endpoint,
            "headers":{"Authorization":"Bearer \u{24}{HIMIND_CLAUDE_TOOL_TOKEN}"}}}})
        .to_string()
    }

    pub(super) fn configure(&self, command: &mut Command) {
        command
            .env(TOKEN_ENV, &self.token)
            .arg("--allowedTools")
            .arg(self.tools.join(","));
    }

    pub(super) fn tools(&self) -> &[&str] {
        self.tools
    }
    pub(super) fn activate(&self) {
        self.state.activate();
    }
    pub(super) fn revoke(&self) {
        self.state.revoke();
    }

    pub(super) fn revoke_on_drop(&self) -> impl Drop + '_ {
        struct Revoke<'a>(&'a Bridge);
        impl Drop for Revoke<'_> {
            fn drop(&mut self) {
                self.0.revoke();
            }
        }
        Revoke(self)
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.revoke();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn respond(
    stream: &mut TcpStream,
    expected: &str,
    state: &FileAuthority,
    scope: &mut Scope,
    calls: &mut u32,
    record: &impl Fn(&str, &str, Value) -> Result<(), String>,
) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let Some(body) = read_request(stream, expected)? else {
        return reply(stream, "403 Forbidden", None);
    };
    if state.phase() == REVOKED {
        return reply(stream, "403 Forbidden", None);
    }
    let request: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return reply(stream, "400 Bad Request", None),
    };
    if request["jsonrpc"] != "2.0" {
        return reply(stream, "400 Bad Request", None);
    }
    let method = request["method"].as_str().unwrap_or_default();
    let Some(id) = request
        .get("id")
        .filter(|value| value.is_string() || value.is_number())
    else {
        return if matches!(
            method,
            "notifications/initialized" | "notifications/cancelled"
        ) {
            reply(stream, "202 Accepted", None)
        } else {
            reply(stream, "400 Bad Request", None)
        };
    };
    let params = &request["params"];
    let result = match method {
        "initialize" => {
            let version = match params["protocolVersion"].as_str() {
                Some(v @ ("2025-03-26" | "2025-06-18" | "2025-11-25")) => v,
                _ => "2025-03-26",
            };
            json!({"protocolVersion":version,"serverInfo":{"name":"HiMind turn files","version":"1.0"},"capabilities":{"tools":{}}})
        }
        "ping" => json!({}),
        "tools/list" => {
            let names: Vec<_> = scope.names().collect();
            let file = json!({"type":"string","enum":names});
            let mut tools = vec![
                json!({"name":"read_file","description":"Read one file explicitly selected by the user for this turn.",
                "inputSchema":{"type":"object","properties":{"path":file},"required":["path"],"additionalProperties":false}}),
            ];
            if scope.writable() {
                tools.push(json!({"name":"replace_file","description":"Replace one selected file using the SHA-256 from read_file.",
                    "inputSchema":{"type":"object","properties":{"path":file,"expected_sha256":{"type":"string"},
                        "content":{"type":"string"}},"required":["path","expected_sha256","content"],"additionalProperties":false}}));
            }
            json!({"tools":tools})
        }
        "tools/call" => {
            // The wire reader must first durably confirm delivery. A fast
            // tool call can reach this listener before its stdout event.
            let deadline = Instant::now() + Duration::from_secs(2);
            while state.phase() == PENDING && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if state.phase() != ACTIVE || *calls >= 32 {
                tool_error("CLAUDE_FILE_TOOLS_UNAVAILABLE")
            } else {
                *calls += 1;
                perform(
                    scope,
                    state,
                    params,
                    &format!("claude-file-{calls}"),
                    record,
                )
            }
        }
        _ => {
            return reply(
                stream,
                "200 OK",
                Some(json!({"jsonrpc":"2.0","id":id,
            "error":{"code":-32601,"message":"Method not found"}})),
            )
        }
    };
    reply(
        stream,
        "200 OK",
        Some(json!({"jsonrpc":"2.0","id":id,"result":result})),
    )
}

fn perform(
    scope: &mut Scope,
    state: &FileAuthority,
    params: &Value,
    activity: &str,
    record: &impl Fn(&str, &str, Value) -> Result<(), String>,
) -> Value {
    let tool = params["name"].as_str().unwrap_or_default();
    let Some(args) = params["arguments"].as_object() else {
        return tool_error("CLAUDE_FILE_SELECTION_INVALID");
    };
    let path = args.get("path").and_then(Value::as_str).unwrap_or_default();
    if !scope.names().any(|name| name == path) {
        return tool_error("CLAUDE_FILE_NOT_GRANTED");
    }
    let label = match tool {
        "read_file" if args.len() == 1 => "读取文件",
        "replace_file" if args.len() == 3 && scope.writable() => "修改文件",
        _ => return tool_error("CLAUDE_FILE_WRITE_DENIED"),
    };
    let mut payload =
        json!({"activity_id":activity,"label":format!("{label} · {path}"),"path":path});
    let Some(_permit) = state.permit() else {
        return tool_error("CLAUDE_FILE_TOOLS_UNAVAILABLE");
    };
    if record("tool.started", activity, payload.clone()).is_err() {
        return tool_error("CLAUDE_LEDGER_UNAVAILABLE");
    }
    let result = if state.phase() != ACTIVE {
        Err("CLAUDE_FILE_TOOLS_UNAVAILABLE")
    } else if tool == "read_file" {
        scope
            .read(path)
            .map(|(content, sha256)| json!({"content":content,"sha256":sha256}))
    } else {
        match (
            args.get("expected_sha256").and_then(Value::as_str),
            args.get("content").and_then(Value::as_str),
        ) {
            (Some(expected), Some(content)) => {
                scope.replace(path, expected, content).map(|change| {
                    payload["before_sha256"] = json!(expected);
                    payload["after_sha256"] = json!(change.sha256);
                    payload["changed"] = json!(change.changed);
                    payload["review"] = change.review;
                    json!({"sha256":change.sha256,"changed":change.changed})
                })
            }
            _ => Err("CLAUDE_FILE_CONTENT_INVALID"),
        }
    };
    payload["outcome"] = json!(match &result {
        Ok(_) => "succeeded",
        Err("CLAUDE_FILE_WRITE_OUTCOME_UNKNOWN") => "unknown",
        Err(_) => "failed",
    });
    if record("tool.completed", activity, payload).is_err() {
        return tool_error("CLAUDE_LEDGER_UNAVAILABLE");
    }
    match result {
        Ok(value) => json!({"content":[{"type":"text","text":value.to_string()}]}),
        Err(error) => tool_error(error),
    }
}

fn tool_error(code: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":code}]})
}

fn read_request(stream: &mut TcpStream, expected: &str) -> io::Result<Option<Vec<u8>>> {
    const MAX_HEADER: usize = 8192;
    const MAX_BODY: usize = 128 * 1024;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid MCP request");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut received = Vec::new();
    let mut buffer = [0; 4096];
    let mut read = |received: &mut Vec<u8>| -> io::Result<()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(invalid());
        }
        stream.set_read_timeout(Some(remaining))?;
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Err(invalid());
        }
        received.extend_from_slice(&buffer[..count]);
        Ok(())
    };
    let header_end = loop {
        read(&mut received)?;
        if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
            if end <= MAX_HEADER {
                break end;
            }
            return Err(invalid());
        }
        if received.len() > MAX_HEADER {
            return Err(invalid());
        }
    };
    let header = std::str::from_utf8(&received[..header_end]).map_err(|_| invalid())?;
    let mut lines = header.split("\r\n");
    if lines.next() != Some("POST /mcp HTTP/1.1") {
        return Ok(None);
    }
    let mut authorization = None;
    let mut length = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("authorization") {
            if authorization.replace(value).is_some() {
                return Ok(None);
            }
        } else if name.eq_ignore_ascii_case("content-length") {
            if length
                .replace(value.parse::<usize>().map_err(|_| invalid())?)
                .is_some()
            {
                return Err(invalid());
            }
        } else if name.eq_ignore_ascii_case("origin")
            || name.eq_ignore_ascii_case("transfer-encoding")
        {
            return Ok(None);
        }
    }
    let Some(auth) = authorization else {
        return Ok(None);
    };
    if auth.len() != expected.len()
        || auth
            .bytes()
            .zip(expected.bytes())
            .fold(0, |acc, (a, b)| acc | (a ^ b))
            != 0
    {
        return Ok(None);
    }
    let size = length
        .filter(|size| (1..=MAX_BODY).contains(size))
        .ok_or_else(invalid)?;
    let start = header_end + 4;
    let end = start + size;
    while received.len() < end {
        read(&mut received)?;
    }
    if received.len() != end {
        return Err(invalid());
    }
    Ok(Some(received.split_off(start)))
}

fn reply(stream: &mut TcpStream, status: &str, value: Option<Value>) -> io::Result<()> {
    let body = value.map(|value| value.to_string()).unwrap_or_default();
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(body.as_bytes())
}

#[cfg(all(test, windows))]
mod tests {
    use super::super::claude_files::Grant;
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn revocation_denies_new_calls_and_drains_an_in_flight_call() {
        use std::sync::mpsc::{self, TryRecvError};

        let state = FileAuthority::pending();
        assert!(state.permit().is_none());
        state.activate();
        let in_flight = state.permit().expect("active operation");
        let (done, revoked) = mpsc::channel();

        thread::scope(|scope| {
            scope.spawn(|| {
                state.revoke();
                done.send(()).unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(3);
            while state.phase() != REVOKED && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            // Release the permit before asserting so a failure cannot hang
            // the scoped worker. Record observations while it is still held.
            let closed = state.phase() == REVOKED;
            let drained_early = revoked.try_recv() != Err(TryRecvError::Empty);
            let denied = closed && state.permit().is_none();
            drop(in_flight);
            assert!(closed && denied && !drained_early);
            revoked.recv_timeout(Duration::from_secs(3)).unwrap();
        });

        state.activate();
        assert!(state.permit().is_none());
    }

    #[test]
    fn revoked_listener_cannot_release_the_owner_write_lease() {
        use crate::workspace_lease::RuntimeLeaseGuard;

        let root = std::env::temp_dir().join(format!("himind-mcp-lease-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("file.txt");
        std::fs::write(&path, "fixture\n").unwrap();
        let scope = Scope::open(
            &root,
            &Grant {
                files: vec![path],
                writable: true,
            },
            "first-turn",
        )
        .unwrap();
        let mut bridge = Bridge::start(scope, |_, _, _| Ok(())).unwrap();
        bridge.revoke();
        bridge.worker.take().unwrap().join().unwrap();
        assert!(RuntimeLeaseGuard::acquire(&root, "new-owner", 60).is_err());

        drop(bridge);
        let replacement = RuntimeLeaseGuard::acquire(&root, "new-owner", 60).unwrap();
        drop(replacement);
        std::fs::remove_file(root.join("file.txt")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn durable_tool_results_only_contain_evidence_after_a_verified_write() {
        let root =
            std::env::temp_dir().join(format!("himind-mcp-review-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("fixture.py");
        std::fs::write(&path, "VALUE = 1\n").unwrap();
        let mut scope = Scope::open(
            &root,
            &Grant {
                files: vec![path.clone()],
                writable: true,
            },
            "review",
        )
        .unwrap();
        let state = FileAuthority::pending();
        state.activate();
        let events = RefCell::new(Vec::<Value>::new());
        let record = |kind: &str, activity: &str, payload: Value| {
            events
                .borrow_mut()
                .push(json!({"kind":kind,"activity":activity,"payload":payload}));
            Ok(())
        };
        let read = perform(
            &mut scope,
            &state,
            &json!({"name":"read_file","arguments":{"path":"fixture.py"}}),
            "read",
            &record,
        );
        let text: Value =
            serde_json::from_str(read["content"][0]["text"].as_str().unwrap()).unwrap();
        let expected = text["sha256"].as_str().unwrap();
        assert!(events.borrow()[1]["payload"].get("review").is_none());
        let denied = perform(
            &mut scope,
            &state,
            &json!({"name":"replace_file","arguments":{
            "path":"fixture.py","expected_sha256":"stale","content":"VALUE = 2\n"}}),
            "stale",
            &record,
        );
        assert_eq!(denied["isError"], true);
        assert!(events.borrow()[3]["payload"].get("review").is_none());
        let params = json!({"name":"replace_file","arguments":{
            "path":"fixture.py","expected_sha256":expected,"content":"VALUE = 2\n"}});
        let refused = perform(&mut scope, &state, &params, "ledger-refused", &|_, _, _| {
            Err("offline".into())
        });
        assert_eq!(refused["isError"], true);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "VALUE = 1\n");
        let written = perform(&mut scope, &state, &params, "actual-write", &record);
        assert!(written.get("isError").is_none());
        let captured = events.borrow();
        assert_eq!(captured.len(), 6);
        assert_eq!(captured[4]["activity"], "actual-write");
        assert_eq!(captured[5]["activity"], "actual-write");
        assert_eq!(captured[5]["payload"]["review"]["origin"], "host_file_tool");
        assert_eq!(
            captured[5]["payload"]["review"]["check"]["sha256"],
            captured[5]["payload"]["after_sha256"]
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "VALUE = 2\n");
        drop(captured);
        drop(scope);
        std::fs::remove_dir_all(root).unwrap();
    }
}
