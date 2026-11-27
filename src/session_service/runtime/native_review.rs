//! Bounded local evidence from completed native tools. Never used for upload
//! or as input to another executor. A command receipt does not imply test success.
use super::control::SessionRuntimeReference;
use super::dsh_review::{ordinary_relative, relative_path};
use super::events::{native_item_id, SessionRuntimeEvent};
use crate::store::local_runs::LocalRunLedger;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const COMMAND_BYTES: usize = 2048;
const DETAIL_BYTES: usize = 8192;
const MAX_CHANGES: usize = 8;
const MAX_SOURCE_BYTES: usize = 524_288;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DshCall {
    version: u8,
    command: String,
    step: u64,
    truncated: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ResultReview {
    CommandResult {
        version: u8,
        origin: String,
        cwd: Option<String>,
        command: String,
        output: String,
        exit_code: Option<i64>,
        truncated: bool,
    },
    NativePatch {
        version: u8,
        origin: String,
        changes: Vec<Change>,
        truncated: bool,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Change {
    path: String,
    operation: String,
    diff: String,
}

fn safe_text(text: &str, limit: usize) -> bool {
    text.len() <= limit
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}

fn display_text(raw: &str, limit: usize, truncated: &mut bool) -> String {
    let mut bytes = raw.len().min(MAX_SOURCE_BYTES);
    while !raw.is_char_boundary(bytes) {
        bytes -= 1;
    }
    *truncated |= bytes < raw.len();
    let plain: String = raw[..bytes]
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let safe = crate::approval::manager::redact_message(&plain);
    let mut bytes = safe.len().min(limit);
    while !safe.is_char_boundary(bytes) {
        bytes -= 1;
    }
    *truncated |= bytes < safe.len();
    safe[..bytes].into()
}

fn cwd(workspace: &str, raw: &str) -> Option<String> {
    let root = workspace.trim_end_matches(['/', '\\']);
    let path = raw.replace('\\', "/");
    let root = root.replace('\\', "/");
    let equal = if root.as_bytes().get(1) == Some(&b':') {
        root.eq_ignore_ascii_case(path.trim_end_matches('/'))
    } else {
        root == path.trim_end_matches('/')
    };
    if equal || raw == "." {
        return Some(".".into());
    }
    relative_path(&root, raw)
}

pub(super) fn valid_dsh_call(value: &Value) -> bool {
    serde_json::from_value::<DshCall>(value.clone()).is_ok_and(|call| {
        call.version == 1
            && call.step <= 9_007_199_254_740_991
            && !call.command.trim().is_empty()
            && safe_text(&call.command, COMMAND_BYTES)
    })
}

pub(super) fn valid_result(value: &Value, provider: &str, outcome: &str) -> bool {
    let Ok(review) = serde_json::from_value::<ResultReview>(value.clone()) else {
        return false;
    };
    match review {
        ResultReview::CommandResult {
            version,
            origin,
            cwd,
            command,
            output,
            exit_code,
            ..
        } => {
            version == 1
                && matches!(outcome, "succeeded" | "failed" | "")
                && match provider {
                    crate::runtime::PROVIDER_CODEX => origin == "codex" && cwd.is_some(),
                    crate::runtime::PROVIDER_BUILTIN => origin == "dsh" && exit_code.is_none(),
                    "personal.claude" => origin == "claude" && cwd.is_none() && exit_code.is_none(),
                    _ => false,
                }
                && cwd
                    .as_deref()
                    .is_none_or(|p| p == "." || ordinary_relative(p))
                && !command.trim().is_empty()
                && safe_text(&command, COMMAND_BYTES)
                && safe_text(&output, DETAIL_BYTES)
                && exit_code.is_none_or(|code| {
                    i32::try_from(code).is_ok() && (code == 0 || outcome == "failed")
                })
        }
        ResultReview::NativePatch {
            version,
            origin,
            changes,
            ..
        } => {
            version == 1
                && provider == crate::runtime::PROVIDER_CODEX
                && origin == "codex"
                && outcome == "succeeded"
                && !changes.is_empty()
                && changes.len() <= MAX_CHANGES
                && changes
                    .iter()
                    .map(|change| change.diff.len())
                    .sum::<usize>()
                    <= DETAIL_BYTES
                && changes.iter().all(|change| {
                    ordinary_relative(&change.path)
                        && matches!(change.operation.as_str(), "add" | "update" | "delete")
                        && safe_text(&change.diff, DETAIL_BYTES)
                })
        }
    }
}

pub(super) fn claude_command(command: &str, content: &Value, outcome: &str) -> Option<Value> {
    let mut truncated = false;
    let output = if let Some(text) = content.as_str() {
        text.to_string()
    } else if let Some(blocks) = content.as_array() {
        truncated = blocks.iter().any(|v| v["type"] != "text");
        blocks
            .iter()
            .filter(|v| v["type"] == "text")
            .filter_map(|v| v["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        return None;
    };
    let value = serde_json::to_value(ResultReview::CommandResult {
        version: 1,
        origin: "claude".into(),
        cwd: None,
        command: display_text(command, COMMAND_BYTES, &mut truncated),
        output: display_text(&output, DETAIL_BYTES, &mut truncated),
        // CLI tool_result is not a structured shell exit-code receipt.
        exit_code: None,
        truncated,
    })
    .ok()?;
    valid_result(&value, "personal.claude", outcome).then_some(value)
}

pub(super) fn codex(workspace: &str, raw: &Value, event: &mut SessionRuntimeEvent) {
    if raw["method"] != "item/completed" || event.event_type != "tool.completed" {
        return;
    }
    let item = &raw["params"]["item"];
    let outcome = event.payload["outcome"].as_str().unwrap_or_default();
    let mut truncated = false;
    let review = match item["type"].as_str() {
        Some("commandExecution")
            if matches!(item["status"].as_str(), Some("completed" | "failed")) =>
        {
            let (Some(command), Some(cwd)) = (
                item["command"].as_str(),
                item["cwd"].as_str().and_then(|path| cwd(workspace, path)),
            ) else {
                return;
            };
            let exit_code = item["exitCode"]
                .as_i64()
                .filter(|code| i32::try_from(*code).is_ok());
            let output = item["aggregatedOutput"].as_str().unwrap_or_default();
            ResultReview::CommandResult {
                version: 1,
                origin: "codex".into(),
                cwd: Some(cwd),
                command: display_text(command, COMMAND_BYTES, &mut truncated),
                output: display_text(output, DETAIL_BYTES, &mut truncated),
                exit_code,
                truncated,
            }
        }
        Some("fileChange") if outcome == "succeeded" && item["status"] == "completed" => {
            let Some(source) = item["changes"]
                .as_array()
                .filter(|changes| !changes.is_empty() && changes.len() <= 64)
            else {
                return;
            };
            let mut changes = Vec::new();
            let mut remaining = DETAIL_BYTES;
            for file in source {
                let Some(path) = file["path"]
                    .as_str()
                    .and_then(|path| relative_path(workspace, path))
                else {
                    return;
                };
                let Some(operation @ ("add" | "update" | "delete")) = file["kind"]["type"].as_str()
                else {
                    return;
                };
                let Some(diff) = file["diff"].as_str() else {
                    return;
                };
                if !file["kind"]["move_path"].is_null() || !file["kind"]["movePath"].is_null() {
                    return;
                }
                if changes.len() >= MAX_CHANGES || remaining == 0 {
                    truncated = true;
                    continue;
                }
                let diff = display_text(diff, remaining, &mut truncated);
                remaining -= diff.len();
                changes.push(Change {
                    path,
                    operation: operation.into(),
                    diff,
                });
            }
            ResultReview::NativePatch {
                version: 1,
                origin: "codex".into(),
                changes,
                truncated,
            }
        }
        _ => return,
    };
    attach(event, review);
}

pub(super) fn dsh_command(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    raw: &Value,
    event: &mut SessionRuntimeEvent,
) {
    let frame = raw.get("payload").unwrap_or(raw);
    if reference.runtime_provider != crate::runtime::PROVIDER_BUILTIN
        || reference.provider_session_id != event.provider_session_id
        || frame["type"] != "session/event"
        || frame["sessionId"] != reference.provider_session_id
    {
        return;
    }
    let source = &frame["event"];
    let data = &source["data"];
    let (Some(workspace), Some(turn), Some(step), Some(activity)) = (
        reference.workspace_ref.as_deref(),
        data["turn"].as_u64(),
        data["step"]
            .as_u64()
            .filter(|v| *v <= 9_007_199_254_740_991),
        event.payload["activity_id"]
            .as_str()
            .and_then(native_item_id),
    ) else {
        return;
    };
    if event.turn_id.as_deref() != Some(format!("turn-{turn}").as_str()) {
        return;
    }
    if source["type"] == "tool/call"
        && event.event_type == "tool.started"
        && data["name"] == "pwsh"
        && data["callId"] == activity
    {
        let args = if let Some(text) = data["arguments"].as_str() {
            if text.len() > MAX_SOURCE_BYTES {
                return;
            }
            let Ok(value) = serde_json::from_str(text) else {
                return;
            };
            value
        } else {
            data["arguments"].clone()
        };
        if !args["run_in_background"].is_null() && args["run_in_background"] != false {
            return;
        }
        let Some(command) = args["command"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
        else {
            return;
        };
        let mut truncated = false;
        let call = json!(DshCall {
            version: 1,
            command: display_text(command, COMMAND_BYTES, &mut truncated),
            step,
            truncated
        });
        if valid_dsh_call(&call) {
            event.payload["native_command"] = call;
        }
        return;
    }
    if source["type"] != "tool/result"
        || event.event_type != "tool.completed"
        || data["message"]["toolCallId"] != activity
    {
        return;
    }
    let Ok(Some(start)) = ledger.paired_native_tool_start(
        reference,
        event.turn_id.as_deref().unwrap_or_default(),
        activity,
    ) else {
        return;
    };
    if start.payload["label"] != "pwsh"
        || start
            .provider_sequence
            .zip(event.provider_sequence)
            .is_none_or(|(a, b)| a >= b)
        || !valid_dsh_call(&start.payload["native_command"])
    {
        return;
    }
    let Ok(call) = serde_json::from_value::<DshCall>(start.payload["native_command"].clone())
    else {
        return;
    };
    if call.step != step {
        return;
    }
    let Some(blocks) = data["message"]["content"]
        .as_array()
        .filter(|blocks| !blocks.is_empty() && blocks.len() <= 16)
    else {
        return;
    };
    let mut truncated = call.truncated;
    let mut output = String::new();
    for block in blocks {
        let Some(text) = block["text"].as_str().filter(|_| block["type"] == "text") else {
            return;
        };
        if !output.is_empty() && output.len() < DETAIL_BYTES {
            output.push('\n');
        }
        let limit = DETAIL_BYTES - output.len();
        output.push_str(&display_text(text, limit, &mut truncated));
    }
    let reported = data["meta"]["cwd"].as_str();
    let cwd = reported.and_then(|path| cwd(workspace, path));
    if reported.is_some() && cwd.is_none() {
        return;
    }
    attach(
        event,
        ResultReview::CommandResult {
            version: 1,
            origin: "dsh".into(),
            cwd,
            command: call.command,
            output,
            exit_code: None,
            truncated,
        },
    );
}

fn attach(event: &mut SessionRuntimeEvent, review: ResultReview) {
    let value = json!(review);
    if valid_result(
        &value,
        &event.runtime_provider,
        event.payload["outcome"].as_str().unwrap_or_default(),
    ) {
        event.payload["review"] = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::builtin::{interactive_event_projector, BuiltinAIEventProjector};

    #[test]
    fn codex_records_only_completed_in_scope_native_results() {
        let mut raw = json!({
            "method":"item/completed",
            "params":{"threadId":"native","turnId":"test-turn","item":{
                "type":"fileChange","status":"completed","id":"patch-1",
                "changes":[{"path":"C:\\fixture\\src\\合成.cjs","kind":{"type":"update","move_path":null},
                    "diff":"@@ -1 +1 @@\r\n-before\r\n+after\r\n"}]}}
        });
        let plain = super::super::codex_events::project(&raw).unwrap().unwrap();
        let mut rich = plain.clone();
        codex("C:/fixture", &raw, &mut rich);
        assert_eq!(rich.payload["review"]["changes"][0]["path"], "src/合成.cjs");
        assert_eq!(
            rich.payload["review"]["changes"][0]["diff"],
            "@@ -1 +1 @@\n-before\n+after\n"
        );
        assert!(plain.matches_replay(&rich));
        assert!(!rich.payload.to_string().contains("C:\\\\fixture"));
        raw["params"]["item"]["changes"][0]["path"] = json!("C:/fixture-old/private");
        let mut outside = plain.clone();
        codex("C:/fixture", &raw, &mut outside);
        assert_eq!(outside, plain);

        raw["params"]["item"] = json!({"type":"commandExecution","status":"failed","id":"command-1",
            "cwd":"C:\\fixture", "command":"node --check fixture.cjs","exitCode":7,
            "aggregatedOutput":"syntax error\r\npassword=sample-secret"});
        let mut failure = super::super::codex_events::project(&raw).unwrap().unwrap();
        codex("C:/fixture", &raw, &mut failure);
        assert_eq!(failure.payload["outcome"], "failed");
        assert_eq!(failure.payload["review"]["exit_code"], 7);
        assert_eq!(
            failure.payload["review"]["output"],
            "syntax error\npassword=[REDACTED]"
        );
    }

    #[test]
    fn dsh_pairs_actual_native_output_without_inventing_exit_status() {
        let work = std::env::temp_dir().join(format!(
            "himind-native-review-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(work.join("ledger.sqlite3"));
        let reference = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_BUILTIN,
            "native",
            Some("C:/fixture".into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let frame = |seq, kind, data| {
            json!({"type":"session/event","sessionId":"native",
            "event":{"seq":seq,"time":1000+seq,"type":kind,"data":data}})
        };
        let observe = |raw: &Value, projector: &mut BuiltinAIEventProjector| {
            // The exact native wire shape is used so pairing and projection are exercised.
            super::super::dsh::observed_event_in(
                &ledger,
                &reference,
                raw,
                &projector.project(raw).unwrap(),
            )
        };
        let mut projector = interactive_event_projector();
        projector
            .project(&frame(0, "turn/start", json!({"turn":3})))
            .unwrap();
        let start = frame(
            1,
            "tool/call",
            json!({"turn":3,"step":2,"callId":"call-1","name":"pwsh",
            "arguments":"{\"command\":\"node --check fixture.cjs\",\"run_in_background\":false}"}),
        );
        let start_event = observe(&start, &mut projector);
        ledger.append_session_event(&start_event).unwrap();
        let mut result = frame(
            2,
            "tool/result",
            json!({"turn":3,"step":2,
            "message":{"isError":false,"toolCallId":"call-1","content":[{"type":"text","text":"marker\r\n[exit code: 7]"}]},
            "meta":{"cwd":"C:\\fixture"}}),
        );
        let projection = projector.project(&result).unwrap();
        let rich = super::super::dsh::observed_event_in(&ledger, &reference, &result, &projection);
        assert_eq!(
            rich.payload["review"],
            json!({"version":1,"kind":"command_result","origin":"dsh",
            "cwd":".","command":"node --check fixture.cjs","output":"marker\n[exit code: 7]","exit_code":null,"truncated":false})
        );
        let plain = super::super::dsh::observed_event(&result, &projection);
        assert!(plain.matches_replay(&rich));
        assert!(!serde_json::to_string(&projection)
            .unwrap()
            .contains("marker"));
        result["event"]["data"]["step"] = json!(4);
        assert!(
            super::super::dsh::observed_event_in(&ledger, &reference, &result, &projection)
                .payload
                .get("review")
                .is_none()
        );
    }
}
