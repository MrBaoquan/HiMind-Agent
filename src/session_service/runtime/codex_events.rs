//! Safe, stable projection of public Codex app-server notifications and history.
//! This base projection excludes reasoning, commands, arguments and command
//! output. The controller may attach bounded local reviews to completed items.
use super::events::{native_item_id, SessionRuntimeEvent};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) const CONTEXT_USAGE_EVENT: &str = "context.usage";
pub(crate) const COMPACTION_STARTED: &str = "context.compaction.started";
pub(crate) const COMPACTION_COMPLETED: &str = "context.compaction.completed";
pub(super) const MAX_UNIX_MILLIS: i64 = 253_402_300_799_999;

fn text(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn safe_model_label(value: &str) -> bool {
    value.len() <= 80
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        && !value.starts_with("sk-")
}

pub(crate) fn valid_failure(value: &Value) -> bool {
    let Some(fields) = value.as_object() else {
        return false;
    };
    let status = value["http_status"].as_u64();
    match value["kind"].as_str() {
        Some("model_unavailable") => {
            fields.len() == 1
                || status == Some(404)
                    && match fields.get("model") {
                        Some(model) => {
                            fields.len() == 3 && model.as_str().is_some_and(safe_model_label)
                        }
                        None => fields.len() == 2,
                    }
        }
        Some("route_not_found") => fields.len() == 2 && status == Some(404),
        Some("image_input_unsupported") => {
            (fields.len() == 1 && !fields.contains_key("http_status"))
                || (fields.len() == 2 && status.is_some_and(|code| matches!(code, 400 | 415 | 422)))
        }
        Some("http_error") => {
            fields.len() == 2 && status.is_some_and(|code| (400..=599).contains(&code))
        }
        _ => false,
    }
}

fn turn_failure(error: &Value) -> Option<Value> {
    // Persist only a typed HTTP code and a validated model identifier.
    // The native message/additionalDetails can include URLs, tokens and input.
    let message = error["message"].as_str().unwrap_or_default();
    let http_status = error["codexErrorInfo"]["httpConnectionFailed"]["httpStatusCode"]
        .as_u64()
        .or_else(|| {
            error["codexErrorInfo"]["responseStreamConnectionFailed"]["httpStatusCode"].as_u64()
        })
        .or_else(|| {
            message
                .strip_prefix("unexpected status ")
                .and_then(|part| part.split_whitespace().next()?.parse().ok())
        })
        .filter(|code| (400..=599).contains(code));
    let native_error = message.find('{').and_then(|start| {
        serde_json::Deserializer::from_str(&message[start..])
            .into_iter::<Value>()
            .next()?
            .ok()
    });
    if native_error.as_ref().is_some_and(|error| {
        super::codex_images::definite_rejection(http_status.map(|status| status as u16), error)
    }) {
        // Some Codex versions retain the structured error body without the
        // HTTP status. Preserve that distinction in the ledger.
        return Some(match http_status {
            Some(status) => json!({"kind":"image_input_unsupported","http_status":status}),
            None => json!({"kind":"image_input_unsupported"}),
        });
    }
    let model_not_found = error["codexErrorInfo"].as_str() == Some("modelNotFound");
    let Some(http_status) = http_status else {
        return model_not_found.then(|| json!({"kind":"model_unavailable"}));
    };
    if http_status == 404
        && message.contains(crate::session_service::service_routes::UPSTREAM_NOT_FOUND)
    {
        return Some(json!({"kind":"route_not_found","http_status":404}));
    }
    let model = (http_status == 404)
        .then(|| {
            let (_, rest) = message.split_once("Model \"")?;
            let (identifier, rest) = rest.split_once('"')?;
            rest.starts_with(" is not supported").then_some(identifier)
        })
        .flatten();
    Some(match model {
        Some(model) if safe_model_label(model) => {
            json!({"kind":"model_unavailable","http_status":http_status,"model":model})
        }
        Some(_) => json!({"kind":"model_unavailable","http_status":http_status}),
        None if model_not_found && http_status == 404 => {
            json!({"kind":"model_unavailable","http_status":http_status})
        }
        None => json!({"kind":"http_error","http_status":http_status}),
    })
}

pub(super) fn observation(
    native: &str,
    turn: &str,
    kind: &str,
    identity: &str,
    payload: Value,
) -> Result<SessionRuntimeEvent, String> {
    let event = SessionRuntimeEvent {
        runtime_provider: crate::runtime::PROVIDER_CODEX.into(),
        provider_session_id: native.into(),
        provider_event_id: event_id(native, turn, kind, identity)?,
        provider_sequence: None,
        turn_id: Some(turn.into()),
        event_type: kind.into(),
        occurred_at_ms: None,
        payload,
    };
    event.validate()?;
    Ok(event)
}

pub(super) fn event_id(
    native: &str,
    turn: &str,
    kind: &str,
    identity: &str,
) -> Result<String, String> {
    let source = serde_json::to_vec(&json!([native, turn, kind, identity]))
        .map_err(|_| "CODEX_EVENT_INVALID")?;
    Ok(format!("codex-{:x}", Sha256::digest(source)))
}

pub(super) fn project(message: &Value) -> Result<Option<SessionRuntimeEvent>, String> {
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !matches!(
        method,
        "turn/started"
            | "turn/completed"
            | "item/started"
            | "item/completed"
            | "turn/plan/updated"
            | "thread/tokenUsage/updated"
    ) {
        return Ok(None);
    }
    let params = message.get("params").ok_or("CODEX_EVENT_INVALID")?;
    let native = params
        .get("threadId")
        .and_then(Value::as_str)
        .ok_or("CODEX_EVENT_INVALID")?;
    let turn = params
        .get("turnId")
        .and_then(Value::as_str)
        .or_else(|| {
            params
                .get("turn")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
        })
        .ok_or("CODEX_EVENT_INVALID")?;
    if method == "turn/plan/updated" {
        // Keep snapshots atomic: a partial list could misrepresent progress.
        let Some(entries) = params["plan"].as_array().filter(|rows| rows.len() <= 64) else {
            return Ok(None);
        };
        let mut plan = Vec::with_capacity(entries.len());
        for entry in entries {
            let Some(step) = entry["step"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(None);
            };
            let Some(status @ ("pending" | "inProgress" | "completed")) = entry["status"].as_str()
            else {
                return Ok(None);
            };
            plan.push(json!({"step":text(step, 512),"status":status}));
        }
        let payload = json!({"plan":plan});
        let identity = payload.to_string();
        return observation(native, turn, "plan.updated", &identity, payload).map(Some);
    }
    if method == "thread/tokenUsage/updated" {
        let usage = &params["tokenUsage"];
        let bounded_tokens = |value: &Value| {
            value
                .as_u64()
                .filter(|number| *number <= 9_007_199_254_740_991)
        };
        let Some(used) = bounded_tokens(&usage["last"]["totalTokens"]) else {
            return Ok(None);
        };
        let window = bounded_tokens(&usage["modelContextWindow"]).filter(|number| *number > 0);
        let payload = json!({"used_tokens":used,"window_tokens":window});
        let identity = payload.to_string();
        return observation(native, turn, CONTEXT_USAGE_EVENT, &identity, payload).map(Some);
    }
    let mut content = String::new();
    let mut label = String::new();
    let mut outcome = String::new();
    let mut request_id = None;
    let mut delivery_evidence = None;
    let mut payload_activity_id = None;
    let mut assistant_phase = None;
    let mut image_count = 0_u64;
    let (kind, identity) = match method {
        "turn/started" => ("turn.started", turn),
        "turn/completed" => {
            let kind = match params["turn"]["status"].as_str() {
                Some("completed") => {
                    outcome = "succeeded".into();
                    "turn.completed"
                }
                Some("interrupted") => {
                    outcome = "canceled".into();
                    "turn.canceled"
                }
                Some("failed") => {
                    outcome = "failed".into();
                    "turn.failed"
                }
                _ => return Err("CODEX_EVENT_INVALID".into()),
            };
            (kind, turn)
        }
        _ => {
            let item = params.get("item").ok_or("CODEX_EVENT_INVALID")?;
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .ok_or("CODEX_EVENT_INVALID")?;
            let item_type = item
                .get("type")
                .and_then(Value::as_str)
                .ok_or("CODEX_EVENT_INVALID")?;
            let completed = method == "item/completed";
            let kind = match item_type {
                "contextCompaction" if completed => COMPACTION_COMPLETED,
                "contextCompaction" => COMPACTION_STARTED,
                "userMessage" if completed => {
                    let parts = item.get("content").and_then(Value::as_array);
                    let mut visible_content = String::new();
                    for part in parts.into_iter().flatten() {
                        match part.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(text) = part.get("text").and_then(Value::as_str)
                                    .map(crate::session_service::conversation_skills::visible_codex_text)
                                    .filter(|text| !text.is_empty())
                                {
                                    if !visible_content.is_empty() {
                                        visible_content.push('\n');
                                    }
                                    visible_content.push_str(text);
                                }
                            }
                            Some("skill") => {
                                if let Some(name) = part
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .filter(|name| super::codex_skills::valid_skill_name(name))
                                {
                                    if !visible_content.is_empty()
                                        && !visible_content
                                            .chars()
                                            .last()
                                            .is_some_and(char::is_whitespace)
                                    {
                                        visible_content.push(' ');
                                    }
                                    visible_content.push('$');
                                    visible_content.push_str(name);
                                }
                            }
                            _ => {}
                        }
                    }
                    content = visible_content;
                    request_id = item.get("clientId").and_then(Value::as_str).filter(|id| {
                        !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
                    });
                    delivery_evidence = request_id.map(|_| "local_dispatch");
                    image_count = parts.map_or(0, |parts| {
                        parts
                            .iter()
                            .filter(|part| {
                                part.get("type").and_then(Value::as_str) == Some("image")
                            })
                            .count()
                            .min(4) as u64
                    });
                    "message.user"
                }
                "agentMessage" if completed => {
                    assistant_phase = match item["phase"].as_str() {
                        phase @ Some("commentary" | "final_answer") => phase,
                        Some(_) => return Ok(None),
                        None => None,
                    };
                    content = item
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or("CODEX_EVENT_INVALID")?
                        .into();
                    "message.assistant"
                }
                "commandExecution" | "fileChange" | "mcpToolCall" | "dynamicToolCall"
                | "webSearch" => {
                    label = match item_type {
                        "commandExecution" => "执行命令",
                        "fileChange" => "文件变更",
                        "webSearch" => "搜索",
                        "mcpToolCall" => "工具调用",
                        _ => "工具调用",
                    }
                    .into();
                    if item_type == "mcpToolCall" {
                        let server = item["server"]
                            .as_str()
                            .filter(|value| super::codex_skills::valid_skill_name(value));
                        let tool = item["tool"]
                            .as_str()
                            .filter(|value| super::codex_skills::valid_skill_name(value));
                        if let (Some(server), Some(tool)) = (server, tool) {
                            label = format!("{server} / {tool}");
                        }
                    }
                    if completed {
                        outcome = match item.get("status").and_then(Value::as_str) {
                            Some("failed" | "declined") => "failed",
                            Some("completed") => "succeeded",
                            _ => "",
                        }
                        .into();
                        if item_type == "commandExecution"
                            && item
                                .get("exitCode")
                                .and_then(Value::as_i64)
                                .is_some_and(|code| code != 0)
                        {
                            outcome = "failed".into();
                        }
                        "tool.completed"
                    } else {
                        "tool.started"
                    }
                }
                _ => return Ok(None),
            };
            if matches!(kind, "tool.started" | "tool.completed") {
                payload_activity_id = native_item_id(id);
            }
            (kind, id)
        }
    };
    let mut payload =
        json!({"content":text(&content,64*1024),"label":text(&label,240),"outcome":outcome});
    if let Some(phase) = assistant_phase {
        payload["assistant_phase"] = json!(phase);
    }
    if kind == "turn.failed" {
        if let Some(diagnostic) = turn_failure(&params["turn"]["error"]) {
            payload["failure"] = diagnostic;
        }
    }
    if image_count > 0 {
        // Native rollout payloads can contain image URLs or data URIs. Persist
        // only their count in the managed ledger.
        payload["image_count"] = json!(image_count);
    }
    if let Some(activity_id) = payload_activity_id {
        payload["activity_id"] = json!(activity_id);
    }
    if let Some(request_id) = request_id {
        payload["request_id"] = json!(request_id);
    }
    if let Some(evidence) = delivery_evidence {
        payload["delivery_evidence"] = json!(evidence);
    }
    let mut event = observation(native, turn, kind, identity, payload)?;
    let native_turn = &params["turn"];
    let seconds = |value: &Value| {
        value
            .as_i64()
            .filter(|time| (1..=MAX_UNIX_MILLIS / 1000).contains(time))
            .map(|time| time * 1000)
    };
    event.occurred_at_ms = match method {
        "turn/started" => seconds(&native_turn["startedAt"]),
        "turn/completed" => seconds(&native_turn["completedAt"]),
        "item/completed" if matches!(kind, "message.user" | "message.assistant") => params["item"]
            ["completedAtMs"]
            .as_i64()
            .filter(|time| (1..=MAX_UNIX_MILLIS).contains(time)),
        _ => None,
    };
    if method == "turn/completed" {
        if let Some(duration) = native_turn["durationMs"]
            .as_i64()
            .filter(|value| (1..=MAX_UNIX_MILLIS).contains(value))
        {
            let boundaries = seconds(&native_turn["startedAt"]).zip(event.occurred_at_ms);
            if boundaries
                .is_none_or(|(start, end)| end >= start && (end - start).abs_diff(duration) < 1000)
            {
                event.payload["turn_duration_ms"] = json!(duration);
            }
        }
    }
    Ok(Some(event))
}

pub(super) fn history(thread: &Value) -> Result<Vec<SessionRuntimeEvent>, String> {
    let native = thread
        .get("id")
        .and_then(Value::as_str)
        .ok_or("CODEX_THREAD_INVALID")?;
    let turns = thread
        .get("turns")
        .and_then(Value::as_array)
        .ok_or("CODEX_THREAD_INVALID")?;
    let mut events = Vec::new();
    for turn in turns {
        let id = turn
            .get("id")
            .and_then(Value::as_str)
            .ok_or("CODEX_THREAD_INVALID")?;
        let turn_request_id = turn
            .get("items")
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .rev()
                    .find(|item| item.get("type").and_then(Value::as_str) == Some("userMessage"))
            })
            .and_then(|item| item.get("clientId"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control));
        if let Some(event) = project(
            &json!({"method":"turn/started","params":{"threadId":native,"turn":{"id":id,"startedAt":turn["startedAt"]}}}),
        )? {
            events.push(event);
        }
        for item in turn
            .get("items")
            .and_then(Value::as_array)
            .ok_or("CODEX_THREAD_INVALID")?
        {
            for method in ["item/started", "item/completed"] {
                if method == "item/completed" {
                    let kind = item.get("type").and_then(Value::as_str).unwrap_or_default();
                    if (kind == "agentMessage" && turn["status"] == "inProgress")
                        || (kind == "contextCompaction" && turn["status"] != "completed")
                    {
                        continue;
                    }
                    if matches!(
                        kind,
                        "commandExecution" | "fileChange" | "mcpToolCall" | "dynamicToolCall"
                    ) && !matches!(
                        item.get("status").and_then(Value::as_str),
                        Some("completed" | "failed" | "declined")
                    ) {
                        continue;
                    }
                }
                if let Some(event) = project(
                    &json!({"method":method,"params":{"threadId":native,"turnId":id,"item":item}}),
                )? {
                    events.push(event);
                }
            }
        }
        if turn.get("status").and_then(Value::as_str) != Some("inProgress") {
            if let Some(mut event) = project(
                &json!({"method":"turn/completed","params":{"threadId":native,"turn":turn}}),
            )? {
                if let Some(request_id) = turn_request_id {
                    event.payload["request_id"] = json!(request_id);
                    event.payload["origin"] = json!("native_prompt_response");
                }
                events.push(event);
            }
        }
        if events.len() > 10_000 {
            return Err("CODEX_HISTORY_BUDGET_EXCEEDED".into());
        }
    }
    Ok(events)
}

pub(super) fn snapshot(thread: &Value) -> Result<Value, String> {
    let events = history(thread)?;
    let mut messages:Vec<_>=events.into_iter().filter(|e|matches!(e.event_type.as_str(),"message.user"|"message.assistant"))
        .map(|e|json!({"id":e.provider_event_id,"turn_id":e.turn_id,"role":if e.event_type=="message.user"{"user"}else{"assistant"},"content":e.payload["content"]})).collect();
    let truncated = messages.len() > 200;
    if truncated {
        messages.drain(..messages.len() - 200);
    }
    let active: Vec<_> = thread["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|turn| turn["status"] == "inProgress")
        .filter_map(|turn| turn["id"].as_str())
        .collect();
    if active.len() > 1 {
        return Err("CODEX_THREAD_STATE_INVALID".into());
    }
    Ok(json!({"messages":messages,"truncated":truncated,"active_turn_id":active.first()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_failure_projection_discards_urls_and_credentials() {
        for model in [
            "https://fixture.invalid/token",
            "sk-fixture-token",
            "gpt-6-luna",
        ] {
            let error = json!({
                "message":format!("unexpected status 404 Not Found: Model \"{model}\" is not supported by any configured account in this group"),
                "additionalDetails":"private input and bearer token"
            });
            let diagnostic = turn_failure(&error).unwrap();
            assert!(valid_failure(&diagnostic));
            assert_eq!(diagnostic["kind"], "model_unavailable");
            if model == "gpt-6-luna" {
                assert_eq!(diagnostic["model"], model);
            } else {
                assert!(diagnostic.get("model").is_none());
            }
            assert!(!diagnostic.to_string().contains("private"));
        }
    }

    #[test]
    fn native_model_not_found_preserves_reason_without_inventing_http_status() {
        let event = project(&json!({"method":"turn/completed","params":{
            "threadId":"thread-1","turn":{"id":"turn-1","status":"failed","error":{
                "message":"Model unavailable at https://private.invalid",
                "additionalDetails":"private fixture",
                "codexErrorInfo":"modelNotFound"
            }}
        }}))
        .unwrap()
        .unwrap();
        let diagnostic = &event.payload["failure"];
        assert_eq!(*diagnostic, json!({"kind":"model_unavailable"}));
        assert!(valid_failure(diagnostic));
        assert!(!valid_failure(
            &json!({"kind":"model_unavailable","http_status":null})
        ));
    }

    #[test]
    fn conversation_service_404_preserves_upstream_status_without_route_credentials() {
        let diagnostic = turn_failure(&json!({
            "message": format!("unexpected status 404 Not Found: {}, url: http://127.0.0.1:1234/v1/responses",
                crate::session_service::service_routes::UPSTREAM_NOT_FOUND),
            "additionalDetails":"private fixture"
        })).unwrap();
        assert_eq!(
            diagnostic,
            json!({"kind":"route_not_found","http_status":404})
        );
        assert!(valid_failure(&diagnostic));
    }

    #[test]
    fn context_usage_records_latest_window_without_cumulative_or_private_fields() {
        let mut frame = json!({"method":"thread/tokenUsage/updated","params":{
            "threadId":"thread-1","turnId":"turn-1",
            "tokenUsage":{"last":{"totalTokens":9000},"total":{"totalTokens":91000},"modelContextWindow":128000}
        }});
        let event = project(&frame).unwrap().unwrap();
        assert_eq!(event.event_type, CONTEXT_USAGE_EVENT);
        assert_eq!(
            event.payload,
            json!({"used_tokens":9000,"window_tokens":128000})
        );
        assert_eq!(
            project(&frame).unwrap().unwrap().provider_event_id,
            event.provider_event_id
        );
        frame["params"]["tokenUsage"]["modelContextWindow"] = Value::Null;
        let next = project(&frame).unwrap().unwrap();
        assert_eq!(next.payload["window_tokens"], Value::Null);
        assert_ne!(next.provider_event_id, event.provider_event_id);
        frame["params"]["tokenUsage"]["last"]["totalTokens"] = json!(-1);
        assert!(project(&frame).unwrap().is_none());
    }

    #[test]
    fn notification_and_snapshot_events_have_identical_safe_identity_without_private_fields() {
        let item = json!({"type":"agentMessage","id":"item-1","text":"visible answer","phase":"final_answer","private":"DO_NOT_STORE"});
        let notification = json!({"method":"item/completed","params":{"threadId":"native-1","turnId":"turn-1","item":item,"completedAtMs":1234}});
        let live = project(&notification).unwrap().unwrap();
        assert_eq!(live.payload["assistant_phase"], "final_answer");
        let mut legacy = live.clone();
        legacy
            .payload
            .as_object_mut()
            .unwrap()
            .remove("assistant_phase");
        assert!(legacy.matches_replay(&live));
        assert!(live.matches_replay(&legacy));
        let mut commentary = live.clone();
        commentary.payload["assistant_phase"] = json!("commentary");
        assert!(!live.matches_replay(&commentary));
        let thread = json!({"id":"native-1","turns":[{"id":"turn-1","status":"completed","items":[
            {"type":"reasoning","id":"reason-1","text":"PRIVATE_REASONING"},
            {"type":"commandExecution","id":"cmd-1","command":"PRIVATE_COMMAND","aggregatedOutput":"PRIVATE_OUTPUT","status":"completed","exitCode":0},
            {"type":"userMessage","id":"user-1","clientId":"hm-client-1","content":[{"type":"text","text":"hello"}]},item
        ]}]});
        let events = history(&thread).unwrap();
        assert!(events.contains(&live));
        assert_eq!(
            events
                .iter()
                .find(|e| e.event_type == "message.user")
                .unwrap()
                .payload["request_id"],
            "hm-client-1"
        );
        let saved = serde_json::to_string(&events).unwrap();
        for private in [
            "DO_NOT_STORE",
            "PRIVATE_REASONING",
            "PRIVATE_COMMAND",
            "PRIVATE_OUTPUT",
        ] {
            assert!(!saved.contains(private));
        }
        let snapshot = snapshot(&thread).unwrap();
        assert_eq!(snapshot["messages"].as_array().unwrap().len(), 2);
        assert!(snapshot["active_turn_id"].is_null());
        assert!(project(
            &json!({"method":"item/agentMessage/delta","params":{"delta":"cursorless"}})
        )
        .unwrap()
        .is_none());
        assert_eq!(project(&json!({"method":"turn/completed","params":{"threadId":"native-1","turn":{"id":"turn-1","status":"interrupted"}}})).unwrap().unwrap().event_type,"turn.canceled");
    }

    #[test]
    fn native_message_and_turn_times_match_live_history_and_preserve_legacy_replay() {
        let item = json!({"type":"agentMessage","id":"answer","text":"answer","completedAtMs":1_796_000_048_040_i64});
        let turn = json!({"id":"turn","status":"completed","startedAt":1_796_000_000_i64,
            "completedAt":1_796_000_048_i64,"durationMs":48_120, "items":[item]});
        let live =
            project(&json!({"method":"turn/completed","params":{"threadId":"native","turn":turn}}))
                .unwrap()
                .unwrap();
        let projected = history(&json!({"id":"native","turns":[turn]})).unwrap();
        assert_eq!(projected[0].occurred_at_ms, Some(1_796_000_000_000));
        assert_eq!(projected[1].occurred_at_ms, Some(1_796_000_048_040));
        assert_eq!(live.occurred_at_ms, Some(1_796_000_048_000));
        assert_eq!(live.payload["turn_duration_ms"], 48_120);
        assert_eq!(projected[2], live);
        let legacy = project(&json!({"method":"turn/completed","params":{"threadId":"native","turn":{"id":"turn","status":"completed"}}})).unwrap().unwrap();
        assert!(legacy.matches_replay(&live));
        assert!(live.matches_replay(&legacy));
        let mut inconsistent = turn;
        inconsistent["durationMs"] = json!(360_000);
        let invalid = project(
            &json!({"method":"turn/completed","params":{"threadId":"native","turn":inconsistent}}),
        )
        .unwrap()
        .unwrap();
        assert!(invalid.payload["turn_duration_ms"].is_null());
        let mut conflict = live.clone();
        conflict.payload["turn_duration_ms"] = json!(48_110);
        assert!(!live.matches_replay(&conflict));
    }

    #[test]
    fn active_snapshot_does_not_commit_partial_assistant_text_or_unfinished_tool_results() {
        let thread = json!({"id":"native-1","turns":[{"id":"turn-1","status":"inProgress","items":[
            {"type":"agentMessage","id":"message-1","text":"partial"},
            {"type":"commandExecution","id":"cmd-1","status":"inProgress","command":"PRIVATE"}
        ]}]});
        let events = history(&thread).unwrap();
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|e| !matches!(
            e.event_type.as_str(),
            "message.assistant" | "tool.completed" | "turn.completed"
        )));
        assert_eq!(snapshot(&thread).unwrap()["active_turn_id"], "turn-1");
    }

    #[test]
    fn only_explicit_image_modality_rejection_gets_recovery_code() {
        for (status, code, message, expected) in [
            (
                400,
                "unsupported_modality",
                "This model does not support image input.",
                "image_input_unsupported",
            ),
            (
                422,
                "image_input_not_supported",
                "credential-like payload omitted",
                "image_input_unsupported",
            ),
            (
                400,
                "invalid_image_format",
                "Invalid image format.",
                "http_error",
            ),
            (
                429,
                "image_input_not_supported",
                "Rate limit reached.",
                "http_error",
            ),
            (504, "timeout", "Timed out submitting image.", "http_error"),
        ] {
            let error = json!({"error":{"code":code,"message":message}});
            let diagnostic = turn_failure(&json!({
                "message":format!("unexpected status {status} Error: {error}, url: https://private.invalid/?secret=key")
            })).unwrap();
            assert_eq!(diagnostic, json!({"kind":expected,"http_status":status}));
            assert!(valid_failure(&diagnostic));
        }
        let body = json!({"type":"error","error":{"code":"himind_image_input_unsupported",
            "message":crate::session_service::service_routes::IMAGE_NOT_SUPPORTED}});
        let diagnostic =
            turn_failure(&json!({"message":body.to_string(),"codexErrorInfo":"other"})).unwrap();
        assert_eq!(diagnostic, json!({"kind":"image_input_unsupported"}));
        assert!(valid_failure(&diagnostic));
        let direct = json!({"error":{"code":"unsupported_modality","message":"This model does not support image input."}});
        assert_eq!(
            turn_failure(&json!({"message":direct.to_string(),"codexErrorInfo":"other"})),
            Some(diagnostic)
        );
    }

    #[test]
    fn plan_updates_only_keep_public_steps_and_distinguish_progress() {
        let mut frame = json!({"method":"turn/plan/updated","params":{
            "threadId":"native","turnId":"turn-1","explanation":"PRIVATE","plan":[
                {"step":"Read","status":"completed","command":"PRIVATE"},
                {"step":"Edit","status":"inProgress"},
                {"step":"Test","status":"pending"}
            ]
        }});
        let event = project(&frame).unwrap().unwrap();
        assert_eq!(event.event_type, "plan.updated");
        assert_eq!(event.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(
            event.payload,
            json!({"plan":[
                {"step":"Read","status":"completed"},
                {"step":"Edit","status":"inProgress"},
                {"step":"Test","status":"pending"}
            ]})
        );
        assert_eq!(project(&frame).unwrap().unwrap(), event);
        frame["params"]["plan"][1]["status"] = json!("completed");
        let next = project(&frame).unwrap().unwrap();
        assert_ne!(event.provider_event_id, next.provider_event_id);
        frame["params"]["plan"][1]["status"] = json!("unknown");
        assert!(project(&frame).unwrap().is_none());
    }

    #[test]
    fn user_image_events_keep_count_without_persisting_pixels() {
        let pixels = "data:image/png;base64,PRIVATE_TEST_PIXELS";
        let notification = json!({"method":"item/completed","params":{"threadId":"native-1","turnId":"turn-image","item":{
            "type":"userMessage","id":"user-image","clientId":"hm-image-1","content":[
                {"type":"text","text":"What is in this picture?"},
                {"type":"image","url":pixels}
            ]
        }}});
        let event = project(&notification).unwrap().unwrap();
        assert_eq!(event.event_type, "message.user");
        assert_eq!(event.payload["content"], "What is in this picture?");
        assert_eq!(event.payload["image_count"], 1);
        let saved = serde_json::to_string(&event).unwrap();
        assert!(!saved.contains(pixels));
        assert!(!saved.contains("base64"));
    }

    #[test]
    fn user_skill_events_keep_the_skill_token_without_persisting_its_path() {
        let notification = json!({"method":"item/completed","params":{"threadId":"native-1","turnId":"turn-skill","item":{
            "type":"userMessage","id":"user-skill","clientId":"hm-skill-1","content":[
                {"type":"text","text":"Review this "},
                {"type":"skill","name":"review","path":"C:/private/.agents/skills/review/SKILL.md"}
            ]
        }}});
        let event = project(&notification).unwrap().unwrap();
        assert_eq!(event.payload["content"], "Review this $review");
        assert!(!serde_json::to_string(&event)
            .unwrap()
            .contains("C:/private"));
    }
}
