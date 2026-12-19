use crate::mcp_ipc::{
    read_frame, write_frame, ServiceEvent, ServiceFrame, ServiceScope, IPC_PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use std::error::Error;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

const MAX_BRIDGE_FRAME_BYTES: usize = 4 * 1024 * 1024;

pub(crate) fn run(
    profile: &str,
    state_path: &Path,
    agent_home: &Path,
) -> Result<(), Box<dyn Error>> {
    let scope = ServiceScope::for_current_user(profile, state_path)?;
    let runtime_dir = scope.runtime_dir(agent_home);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    run_bridge_io(&scope, &runtime_dir, &mut reader, &mut writer)
}

pub(crate) fn run_bridge_io<R: BufRead, W: Write>(
    scope: &ServiceScope,
    runtime_dir: &Path,
    reader: &mut R,
    writer: &mut W,
) -> Result<(), Box<dyn Error>> {
    type Link = (
        crate::mcp_pipe::PipeStream,
        BufReader<crate::mcp_pipe::PipeStream>,
        String,
    );
    let connect = || -> Result<Link, Box<dyn Error>> {
        let discovery = wait_for_discovery(runtime_dir)?;
        if discovery.protocol_version != IPC_PROTOCOL_VERSION {
            return Err(format!(
                "MCP bridge/service protocol mismatch: bridge={} service={}",
                IPC_PROTOCOL_VERSION, discovery.protocol_version
            )
            .into());
        }
        if discovery.profile != scope.profile() || discovery.state_hash != scope.state_hash() {
            return Err("MCP bridge discovered a service from a different scope".into());
        }
        let mut pipe = crate::mcp_pipe::connect(&discovery.endpoint).map_err(|error| {
            format!(
                "MCP service pipe is unavailable at {}: {error}",
                discovery.endpoint
            )
        })?;
        let mut pipe_reader = BufReader::new(pipe.try_clone()?);
        let mut bridge_client =
            json!({"name":"himind-agent-mcp-bridge","version":env!("CARGO_PKG_VERSION")});
        if let (Ok(id), Ok(workspace)) = (
            std::env::var("HIMIND_RUNTIME_WORKSPACE_LEASE"),
            std::env::var("HIMIND_RUNTIME_LEASE_WORKSPACE"),
        ) {
            bridge_client["runtime_lease"] = json!({"lease_id":id,"workspace_root":workspace});
        }
        write_frame(
            &mut pipe,
            &ServiceFrame::Hello {
                protocol_version: IPC_PROTOCOL_VERSION,
                token: discovery.token,
                profile: discovery.profile,
                state_hash: discovery.state_hash,
                client: bridge_client,
            },
        )?;
        let session_id = match read_frame::<ServiceEvent, _>(&mut pipe_reader)? {
            Some(ServiceEvent::HelloOk {
                protocol_version,
                session_id,
                ..
            }) if protocol_version == IPC_PROTOCOL_VERSION => session_id,
            Some(ServiceEvent::Error { code, message, .. }) => {
                return Err(
                    format!("MCP service rejected bridge handshake ({code}): {message}").into(),
                )
            }
            Some(event) => {
                return Err(format!("unexpected MCP service handshake event: {event:?}").into())
            }
            None => return Err("MCP service closed during bridge handshake".into()),
        };

        Ok((pipe, pipe_reader, session_id))
    };
    let mut link = Some(connect()?);
    let mut startup: Vec<Value> = Vec::new();
    let mut request_no = 0u64;
    let mut exchange = |link: &mut Link,
                        req: &Value,
                        restoring: bool,
                        writer: &mut W|
     -> Result<Option<Value>, Box<dyn Error>> {
        let (pipe, input, session) = link;
        request_no = request_no.wrapping_add(1);
        write_frame(
            pipe,
            &ServiceFrame::Mcp {
                session_id: session.clone(),
                request_id: request_no,
                payload: req.clone(),
            },
        )?;
        if req.get("id").is_none() {
            return Ok(None);
        }
        loop {
            match read_frame::<ServiceEvent, _>(input)? {
                Some(ServiceEvent::Mcp {
                    request_id,
                    payload,
                    session_id,
                }) if request_id == request_no && session_id == *session => {
                    return Ok(Some(payload))
                }
                Some(
                    ServiceEvent::Progress { payload, .. }
                    | ServiceEvent::Notification { payload, .. },
                ) => {
                    if !restoring {
                        write_json_line(writer, &payload)?
                    }
                }
                Some(ServiceEvent::Error {
                    request_id,
                    code,
                    message,
                    ..
                }) if request_id == Some(request_no) => {
                    return Ok(Some(
                        json!({"jsonrpc":"2.0","id":req["id"],"error":{"code":-32000,"message":format!("{code}: {message}")}}),
                    ))
                }
                None => return Err("MCP service closed".into()),
                _ => return Err("unexpected MCP response".into()),
            }
        }
    };

    while let Some(line) = read_bounded_line(reader, MAX_BRIDGE_FRAME_BYTES)? {
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(error) => {
                write_json_line(
                    writer,
                    &json!({
                        "jsonrpc":"2.0",
                        "id":null,
                        "error":{"code":-32700,"message":error.to_string()}
                    }),
                )?;
                continue;
            }
        };
        let started = std::time::Instant::now();
        let safe = replayable(&request);
        let mut outcome = None;
        let mut reason = "transport_closed";
        for _ in 0..if safe { 2 } else { 1 } {
            if link.is_none() {
                let Ok(mut fresh) = connect() else {
                    reason = "connect_failed";
                    continue;
                };
                if !startup
                    .iter()
                    .all(|init| match exchange(&mut fresh, init, true, writer) {
                        Ok(Some(msg)) => {
                            msg.get("error").is_none()
                                && msg.pointer("/result/isError") != Some(&Value::Bool(true))
                        }
                        Ok(None) => true,
                        Err(_) => false,
                    })
                {
                    reason = "restore_failed";
                    continue;
                }
                link = Some(fresh);
            }
            match exchange(link.as_mut().unwrap(), &request, false, writer) {
                Ok(reply) => {
                    outcome = Some(reply);
                    break;
                }
                Err(_) => {
                    link = None;
                    reason = "response_lost";
                }
            }
        }
        if let Some(reply) = outcome {
            if reply.as_ref().is_none_or(|r| {
                r.get("error").is_none() && r.pointer("/result/isError") != Some(&Value::Bool(true))
            }) {
                match request["method"].as_str() {
                    Some("initialize") => {
                        startup.clear();
                        startup.push(request.clone())
                    }
                    Some("notifications/initialized") if startup.len() == 1 => {
                        startup.push(request.clone())
                    }
                    Some("tools/call")
                        if request.pointer("/params/name").and_then(Value::as_str)
                            == Some("system.capability.activate")
                            && startup.len() < 34
                            && line.len() < 65536 =>
                    {
                        startup.push(request.clone())
                    }
                    _ => {}
                }
            }
            if let Some(reply) = reply {
                write_json_line(writer, &reply)?
            }
        } else if let Some(id) = request.get("id") {
            write_json_line(
                writer,
                &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32001,
                "message":if safe {"MCP bridge unavailable after reconnect"}else{"MCP result unknown; check job status before retrying"},
                "data":{"source":"mcp_bridge","reason":reason,"retryable":safe,"elapsed_ms":started.elapsed().as_millis(),"request_id":id}}}),
            )?;
        }
    }
    if let Some((mut pipe, _, session_id)) = link {
        let _ = write_frame(&mut pipe, &ServiceFrame::Close { session_id });
    }
    Ok(())
}

// Provider annotations are not a guarantee of replay safety. Only known reads qualify.
fn replayable(req: &Value) -> bool {
    match req["method"].as_str() {
        Some("initialize" | "ping" | "tools/list" | "notifications/initialized") => true,
        Some("tools/call") => {
            let mut name = req.pointer("/params/name").and_then(Value::as_str);
            if name == Some("system.capability.invoke") {
                name = req.pointer("/params/arguments/id").and_then(Value::as_str)
            }
            matches!(
                name,
                Some(
                    "system.health"
                        | "system.capability.describe"
                        | "system.capability.search"
                        | "media.cover.template.list"
                        | "media.workbench.project.context"
                        | "media.workbench.render.status"
                        | "media.workbench.project.get"
                        | "media.workbench.project.list"
                        | "media.workbench.artifact.read"
                        | "media.toolkit.job.status"
                )
            )
        }
        _ => false,
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn only_known_reads_may_repeat() {
        let request = |id: &str| json!({"method":"tools/call","params":{"name":"system.capability.invoke","arguments":{"id":id}}});
        assert!(replayable(&request("media.cover.template.list")));
        assert!(replayable(&request("media.workbench.render.status")));
        assert!(replayable(&json!({"method":"tools/list"})));
        for id in [
            "media.workbench.render.start",
            "extension.plugin.candidate.activate",
            "third.party.list",
            "system.capability.invoke",
        ] {
            assert!(!replayable(&request(id)))
        }
        assert!(!replayable(&json!({"method":"tools/call"})));
    }
}

fn wait_for_discovery(
    runtime_dir: &Path,
) -> Result<crate::mcp_ipc::ServiceDiscovery, Box<dyn Error>> {
    for _ in 0..80 {
        if let Some(discovery) = crate::mcp_ipc::read_live_discovery(runtime_dir) {
            return Ok(discovery);
        }
        thread::sleep(Duration::from_millis(25));
    }
    Err(format!(
        "HiMind MCP service is not available at {}",
        runtime_dir.display()
    )
    .into())
}

fn write_json_line(writer: &mut impl Write, value: &Value) -> Result<(), Box<dyn Error>> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn read_bounded_line<R: BufRead>(reader: &mut R, limit: usize) -> io::Result<Option<String>> {
    let mut bytes = Vec::with_capacity(8192.min(limit));
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return if bytes.is_empty() {
                Ok(None)
            } else {
                String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
            };
        }
        let take = buffer
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|index| index + 1)
            .unwrap_or(buffer.len());
        if bytes.len().saturating_add(take) > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("MCP request exceeds {limit} bytes"),
            ));
        }
        bytes.extend_from_slice(&buffer[..take]);
        reader.consume(take);
        if bytes.last() == Some(&b'\n') {
            return String::from_utf8(bytes)
                .map(Some)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
        }
    }
}
