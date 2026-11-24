//! Claude Code owns its model routing and login. The parent owns the process,
//! the workspace, the single input UUID and every durable projection.
use super::events::native_item_id;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) const MAX_FRAME: usize = 1024 * 1024;

pub(super) fn executable() -> Result<PathBuf, String> {
    // Windows npm exposes a .cmd shim. Launch the native image directly so
    // prompts and paths never pass through a command interpreter.
    #[cfg(windows)]
    if let Some(roaming) = std::env::var_os("APPDATA") {
        let bundled = PathBuf::from(roaming)
            .join("npm/node_modules/@anthropic-ai/claude-code/bin/claude.exe");
        if bundled.is_file() {
            return Ok(bundled);
        }
    }
    // Search the user's PATH, excluding relative entries (including the
    // project directory). Never select an executable provided by a request.
    let name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| "CLAUDE_RUNTIME_UNAVAILABLE".into())
}

pub(super) fn command(
    executable: &Path,
    workspace: &Path,
    session: &str,
    resume: bool,
    bridge: Option<&super::claude_mcp::Bridge>,
) -> Command {
    let mut command = crate::runtime::process::hidden_command(executable);
    let config = bridge
        .map(|bridge| bridge.config())
        .unwrap_or_else(|| r#"{"mcpServers":{}}"#.into());
    command.current_dir(workspace).args([
        "--print",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--replay-user-messages",
        "--permission-mode",
        "dontAsk",
        // The installed user's configured authentication route only works
        // with user settings. Never load repository or local settings here.
        "--setting-sources",
        "user",
        "--strict-mcp-config",
        "--mcp-config",
        &config,
        "--settings",
        r#"{"disableAllHooks":true}"#,
        "--no-chrome",
        "--disable-slash-commands",
        // Enable native file tools only when the host grant is wired.
        "--tools",
        "",
        if resume { "--resume" } else { "--session-id" },
        session,
    ]);
    crate::runtime::process::remove_himind_secret_environment(&mut command);
    command
}

fn hex_uuid(bytes: &[u8]) -> String {
    let s = bytes
        .iter()
        .take(16)
        .map(|n| format!("{n:02x}"))
        .collect::<String>();
    format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..32]
    )
}

pub(super) fn session_uuid() -> Result<String, String> {
    use rand::RngCore;
    let mut bytes = [0; 16];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| "CLAUDE_SESSION_ID_UNAVAILABLE")?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(hex_uuid(&bytes))
}

// Stable across host recovery. This is an identity for evidence, never a
// promise that Claude will de-duplicate a replay (the host does not resend).
pub(super) fn request_uuid(request_id: &str) -> String {
    let mut bytes = Sha256::digest(request_id.as_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    hex_uuid(&bytes)
}

pub(super) fn message(session: &str, request: &str, content: &str) -> Value {
    json!({"type":"user","uuid":request,"session_id":session,"parent_tool_use_id":null,
        "message":{"role":"user","content":[{"type":"text","text":content}]}})
}

pub(super) fn interrupt(request: &str) -> Value {
    json!({"type":"control_request","request_id":request,"request":{"subtype":"interrupt"}})
}

#[derive(Debug, PartialEq)]
pub(super) enum Frame<'a> {
    Ready,
    Delivered,
    ResponseStarted,
    Delta(&'a str),
    Message(&'a str, String),
    AuthenticationFailed,
    StopReceipt(&'a str, bool),
    Result { ok: bool, execution_error: bool },
    Other,
}

#[cfg(test)]
fn decode<'a>(row: &'a Value, session: &str, message_uuid: &str) -> Result<Frame<'a>, String> {
    decode_scoped(row, session, message_uuid, &[])
}

pub(super) fn decode_scoped<'a>(
    row: &'a Value,
    session: &str,
    message_uuid: &str,
    allowed_tools: &[&str],
) -> Result<Frame<'a>, String> {
    let kind = row["type"].as_str().ok_or("CLAUDE_FRAME_INVALID")?;
    if matches!(
        kind,
        "user" | "assistant" | "result" | "stream_event" | "system"
    ) && row["session_id"].as_str() != Some(session)
    {
        return Err("CLAUDE_SESSION_MISMATCH".into());
    }
    match kind {
        "system" if row["subtype"] == "init" => {
            if !row["tools"].as_array().is_some_and(|tools| {
                tools.len() == allowed_tools.len()
                    && allowed_tools
                        .iter()
                        .all(|name| tools.iter().any(|tool| tool == name))
            }) || !row["mcp_servers"].as_array().is_some_and(|servers| {
                if allowed_tools.is_empty() {
                    servers.is_empty()
                } else {
                    servers.len() == 1
                        && servers[0]["name"] == "himind_scope"
                        && servers[0]["status"] == "connected"
                }
            }) {
                return Err("CLAUDE_SCOPE_MISMATCH".into());
            }
            Ok(Frame::Ready)
        }
        "user"
            if row["isReplay"] == true
                && row["uuid"].as_str() == Some(message_uuid)
                && row["parent_tool_use_id"].is_null() =>
        {
            Ok(Frame::Delivered)
        }
        "assistant" => {
            if !row["parent_tool_use_id"].is_null() {
                return Ok(Frame::Other);
            }
            let id = row["uuid"]
                .as_str()
                .and_then(native_item_id)
                .ok_or("CLAUDE_FRAME_INVALID")?;
            let blocks = row["message"]["content"]
                .as_array()
                .ok_or("CLAUDE_FRAME_INVALID")?;
            if blocks.iter().any(|block| {
                block["type"] == "tool_use"
                    && !block["name"]
                        .as_str()
                        .is_some_and(|name| allowed_tools.contains(&name))
            }) {
                return Err("CLAUDE_SCOPE_MISMATCH".into());
            }
            if row["error"] == "authentication_failed" {
                return Ok(Frame::AuthenticationFailed);
            }
            if row.get("error").is_some_and(|error| !error.is_null()) {
                return Ok(Frame::Other);
            }
            let text = blocks
                .iter()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if text.trim().is_empty() {
                return Ok(Frame::Other);
            }
            Ok(Frame::Message(id, text.chars().take(32_000).collect()))
        }
        "stream_event"
            if row["parent_tool_use_id"].is_null()
                && row["event"]["type"] == "message_start"
                && row["event"]["message"]["role"] == "assistant"
                && row["event"]["message"]["id"]
                    .as_str()
                    .and_then(native_item_id)
                    .is_some() =>
        {
            Ok(Frame::ResponseStarted)
        }
        "stream_event"
            if row["parent_tool_use_id"].is_null()
                && row["event"]["delta"]["type"] == "text_delta" =>
        {
            Ok(row["event"]["delta"]["text"]
                .as_str()
                .map_or(Frame::Other, Frame::Delta))
        }
        "control_response" => {
            let id = row["response"]["request_id"]
                .as_str()
                .and_then(native_item_id)
                .ok_or("CLAUDE_FRAME_INVALID")?;
            Ok(Frame::StopReceipt(
                id,
                row["response"]["subtype"] == "success",
            ))
        }
        "result" => {
            let error = row["is_error"].as_bool().ok_or("CLAUDE_FRAME_INVALID")?;
            Ok(Frame::Result {
                ok: row["subtype"] == "success" && !error,
                execution_error: row["subtype"] == "error_during_execution" && error,
            })
        }
        _ => Ok(Frame::Other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_process_options_load_user_route_without_user_mcp_or_tools() {
        let process = command(
            Path::new("claude"),
            Path::new("fixture"),
            "session",
            true,
            None,
        );
        assert_eq!(process.get_current_dir(), Some(Path::new("fixture")));
        let args: Vec<_> = process
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--setting-sources", "user"]));
        assert!(args.windows(2).any(|pair| pair == ["--tools", ""]));
        assert!(args.windows(2).any(|pair| pair == ["--resume", "session"]));
        assert!(args.contains(&"--strict-mcp-config"));
    }

    #[test]
    fn only_the_exact_replayed_user_uuid_proves_delivery() {
        let id = request_uuid("provider-request-one");
        let mut row = message("session", &id, "test");
        assert_eq!(decode(&row, "session", &id), Ok(Frame::Other));
        row["isReplay"] = json!(true);
        assert_eq!(decode(&row, "session", &id), Ok(Frame::Delivered));
        assert_eq!(
            decode(&row, "session", &request_uuid("second")),
            Ok(Frame::Other)
        );
        assert_eq!(
            decode(&row, "other", &id).unwrap_err(),
            "CLAUDE_SESSION_MISMATCH"
        );
    }

    #[test]
    fn native_top_level_response_can_precede_the_replay_receipt() {
        let mut row = json!({"type":"stream_event","session_id":"session","parent_tool_use_id":null,
            "event":{"type":"message_start","message":{"role":"assistant","id":"msg_1"}}});
        assert_eq!(
            decode(&row, "session", "request"),
            Ok(Frame::ResponseStarted)
        );
        row["parent_tool_use_id"] = json!("other-tool");
        assert_eq!(decode(&row, "session", "request"), Ok(Frame::Other));
    }

    #[test]
    fn a_native_error_after_the_stop_receipt_remains_distinct_from_completion() {
        let request = session_uuid().unwrap();
        let stop = interrupt(&request);
        assert_eq!(stop["request"]["subtype"], "interrupt");
        let ack = json!({"type":"control_response","response":{"subtype":"success","request_id":request}});
        assert_eq!(
            decode(&ack, "session", "message"),
            Ok(Frame::StopReceipt(&request, true))
        );
        let end = json!({"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"session"});
        assert_eq!(
            decode(&end, "session", "message"),
            Ok(Frame::Result {
                ok: false,
                execution_error: true
            })
        );
    }

    #[test]
    fn scope_and_raw_tool_output_are_not_projected() {
        let init = json!({"type":"system","subtype":"init","session_id":"session","tools":["Read"],"mcp_servers":[]});
        assert_eq!(
            decode(&init, "session", "message").unwrap_err(),
            "CLAUDE_SCOPE_MISMATCH"
        );
        let tool_output = json!({"type":"user","session_id":"session","message":{"content":[{"type":"tool_result","content":"private"}]}});
        assert_eq!(decode(&tool_output, "session", "message"), Ok(Frame::Other));
        let failed = json!({"type":"assistant","session_id":"session","uuid":"reply","error":"authentication_failed","message":{"content":[{"type":"text","text":"private"}]}});
        assert_eq!(
            decode(&failed, "session", "message"),
            Ok(Frame::AuthenticationFailed)
        );
    }
}
