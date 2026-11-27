//! DSH protocol adapter. Shared callers never construct DSH RPC envelopes.
use super::control::{SessionControlOutcome, SessionRuntimeAdapter, SessionRuntimeCommand};
use crate::app::builtin_ai_proxy::{runtime_result_value, unix_millis, BuiltinAiProxyControl};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

/// Store only the existing sanitized projection. Source ordering and time are
/// taken from the frame, never from the projector's process-local counters.
pub(crate) fn observed_event(
    raw: &Value,
    projected: &crate::runtime::builtin::BuiltinAIRuntimeEvent,
) -> super::events::SessionRuntimeEvent {
    let frame = raw.get("payload").unwrap_or(raw);
    let source = frame.get("event");
    let mut observation = super::events::SessionRuntimeEvent {
        runtime_provider: crate::runtime::PROVIDER_BUILTIN.into(),
        provider_session_id: projected.session_id.clone(),
        provider_event_id: projected.event_id.clone(),
        provider_sequence: source
            .and_then(|event| event.get("seq"))
            .and_then(Value::as_i64),
        turn_id: (!projected.turn_id.is_empty()).then(|| projected.turn_id.clone()),
        event_type: projected.event_type.clone(),
        occurred_at_ms: source
            .and_then(|event| event.get("time"))
            .and_then(Value::as_i64),
        payload: json!({
            "content": projected.content, "label": projected.label, "outcome": projected.outcome,
            "request_rpc_id": projected.request_rpc_id, "approval_id": projected.approval_id,
            "question": projected.question_payload,
        }),
    };
    if !projected.activity_id.is_empty() {
        observation.payload["activity_id"] = json!(projected.activity_id);
    }
    // Current DSH marks errors on the result message, not its first content
    // block. Keep this correction local; never attach fragments to an error.
    if projected.event_type == "tool.completed"
        && source.is_some_and(|event| {
            event["type"] == "tool/result" && event["data"]["message"]["isError"] == true
        })
        && observation.payload["outcome"] != "failed"
    {
        observation.payload["outcome"] = json!("failed");
        observation.payload["native_tool_error"] = json!(true);
    }
    if projected.event_type == "message.user" {
        if let Some(request_id) = source
            .and_then(|event| event.get("data"))
            .and_then(|data| data.get("source"))
            .and_then(|source| source.get("rpcId"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
        {
            observation.payload["request_id"] = json!(request_id);
        }
    }
    observation
}

/// Enrich only the local ledger projection. BuiltinAIRuntimeEvent remains the
/// existing sanitized upload contract and never contains file fragments.
pub(crate) fn observed_event_in(
    ledger: &crate::store::local_runs::LocalRunLedger,
    reference: &super::control::SessionRuntimeReference,
    raw: &Value,
    projected: &crate::runtime::builtin::BuiltinAIRuntimeEvent,
) -> super::events::SessionRuntimeEvent {
    let mut observation = observed_event(raw, projected);
    super::dsh_review::enrich(ledger, reference, raw, &mut observation);
    super::native_review::dsh_command(ledger, reference, raw, &mut observation);
    observation
}

trait DshControlTransport {
    fn call_runtime_api(&self, endpoint: &str, args: Value) -> Result<Value, String>;
    fn respond_runtime_request(&self, rpc_id: &str, value: Value) -> Result<Value, String>;
}

impl DshControlTransport for BuiltinAiProxyControl {
    fn call_runtime_api(&self, endpoint: &str, args: Value) -> Result<Value, String> {
        BuiltinAiProxyControl::call_runtime_api(self, endpoint, args)
    }

    fn respond_runtime_request(&self, rpc_id: &str, value: Value) -> Result<Value, String> {
        BuiltinAiProxyControl::respond_runtime_request(self, rpc_id, value)
    }
}

pub(crate) struct DshSessionAdapter<'a> {
    transport: &'a dyn DshControlTransport,
}

impl<'a> DshSessionAdapter<'a> {
    pub(crate) fn new(control: &'a BuiltinAiProxyControl) -> Self {
        Self { transport: control }
    }
}

impl SessionRuntimeAdapter for DshSessionAdapter<'_> {
    fn provider(&self) -> &str {
        crate::runtime::PROVIDER_BUILTIN
    }

    fn execute(&self, command: &SessionRuntimeCommand<'_>) -> SessionControlOutcome {
        // Retain existing DSH response/error classification at this boundary.
        match execute_control(self.transport, command) {
            ("succeeded", value, _) => SessionControlOutcome::Succeeded(value),
            ("unsupported", _, error) => SessionControlOutcome::Unsupported(error),
            ("defer", _, error) => SessionControlOutcome::Deferred(error),
            (_, _, error) => SessionControlOutcome::Failed(error),
        }
    }
}

fn execute_control(
    control: &dyn DshControlTransport,
    command: &SessionRuntimeCommand<'_>,
) -> (&'static str, Value, String) {
    if command.command_type == "approval.respond" || command.command_type == "question.respond" {
        let rpc_id = command
            .payload
            .get("rpc_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let value = match command.command_type {
            "approval.respond" => json!({
                "sessionId": command.session.provider_session_id,
                "approvalId": command.payload.get("approval_id").and_then(Value::as_str).unwrap_or_default(),
                "outcome": command.payload.get("outcome").and_then(Value::as_str).unwrap_or_default(),
            }),
            "question.respond" => json!({
                "sessionId": command.session.provider_session_id,
                "answer": command.payload.get("answer").cloned().unwrap_or_else(|| json!({"answers": []})),
            }),
            _ => json!({}),
        };
        return match control.respond_runtime_request(rpc_id, value) {
            Ok(response) => ("succeeded", response, String::new()),
            Err(error) if is_unsupported_error(&error) => ("unsupported", json!({}), error),
            Err(error) if is_transient_runtime_error(&error) => ("defer", json!({}), error),
            Err(error) => ("failed", json!({}), error),
        };
    }
    if command.command_type == "session.snapshot" {
        let (status, result, error) = match capture_runtime_snapshot(control, command) {
            Ok(response) => ("succeeded", response, String::new()),
            Err(error) if is_unsupported_error(&error) => ("unsupported", json!({}), error),
            Err(error) if is_transient_runtime_error(&error) => ("defer", json!({}), error),
            Err(error) => ("failed", json!({}), error),
        };
        return (status, result, error);
    }
    let (endpoint, args) = match map_runtime_command(command) {
        Ok(request) => request,
        Err(error) => return ("unsupported", json!({}), error),
    };
    match control.call_runtime_api(endpoint, args) {
        Ok(response) => {
            let result = response.get("result");
            if result
                .and_then(|value| value.get("ok"))
                .and_then(Value::as_bool)
                == Some(false)
            {
                let code = result
                    .and_then(|value| value.get("error"))
                    .and_then(|value| value.get("code"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let message = result
                    .and_then(|value| value.get("error"))
                    .and_then(|value| value.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("DSH 拒绝了远程会话命令")
                    .to_string();
                if is_unsupported_code(code) || is_unsupported_error(&message) {
                    return ("unsupported", json!({}), message);
                }
                return ("failed", json!({}), message);
            }
            if matches!(command.command_type, "message.inject" | "session.interrupt")
                && (result.and_then(|r| r.get("ok")).and_then(Value::as_bool) != Some(true)
                    || result
                        .and_then(|r| r.get("value"))
                        .and_then(|v| v.get("accepted"))
                        .and_then(Value::as_bool)
                        != Some(true))
            {
                return ("failed", json!({}), "SESSION_RUNTIME_ACK_INVALID".into());
            }
            ("succeeded", response, String::new())
        }
        Err(error) => {
            if is_unsupported_error(&error) {
                ("unsupported", json!({}), error)
            } else if is_transient_runtime_error(&error) {
                ("defer", json!({}), error)
            } else {
                ("failed", json!({}), error)
            }
        }
    }
}

/// Map a shared session command onto its DSH Remote endpoint plus the named
/// arguments that endpoint's descriptor declares.
fn map_runtime_command(
    command: &SessionRuntimeCommand<'_>,
) -> Result<(&'static str, Value), String> {
    match command.command_type {
        "message.inject" => {
            let content = command
                .payload
                .get("content")
                .and_then(Value::as_str)
                .filter(|content| !content.trim().is_empty());
            let Some(content) = content else {
                return Err("message.inject payload requires content".to_string());
            };
            Ok((
                "session/prompt",
                json!({
                    "request": {
                        "requestId": command.payload.get("request_id").and_then(Value::as_str).map(str::to_string).unwrap_or_else(next_runtime_request_id),
                        "sessionId": command.session.provider_session_id,
                        "mode": "queue",
                        "content": [{"type": "text", "text": content}]
                    }
                }),
            ))
        }
        "session.interrupt" if command.payload.get("expected_turn_id").is_some() => {
            Err("SESSION_TURN_INTERRUPT_UNSUPPORTED".into())
        }
        "session.interrupt" => Ok((
            "session/cancel",
            json!({"request": {"sessionId": command.session.provider_session_id}}),
        )),
        "approval.respond" | "question.respond" => Ok(("respond", Value::Null)),
        _ => Err("unsupported runtime command type".to_string()),
    }
}

/// Read one Session transcript.
///
/// DSH publishes history as `session/page`, which is boundary-addressed: the
/// caller must state the newest sequence it has seen. The list projection
/// already carries that sequence per Session, so resolve it first and then page
/// back from it instead of guessing a boundary.
fn capture_runtime_snapshot(
    control: &dyn DshControlTransport,
    command: &SessionRuntimeCommand<'_>,
) -> Result<Value, String> {
    let session_id = command.session.provider_session_id.as_str();
    let listed = control.call_runtime_api("session/list", json!({"_request": {}}))?;
    let list = runtime_result_value(&listed, "读取 DSH 会话列表")?;
    let through_seq = list
        .get("items")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("sessionId").and_then(Value::as_str) == Some(session_id))
        })
        .and_then(|item| item.get("projections"))
        .and_then(|projections| projections.get("asOfSeq"))
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("DSH 会话列表缺少 {session_id} 的序列位置"))?;
    control.call_runtime_api(
        "session/page",
        json!({
            "request": {
                "address": {"kind": "session", "sessionId": session_id},
                "throughSeq": through_seq,
                "maxMessages": 200
            }
        }),
    )
}

/// DSH accepts a queued prompt only with a client-issued request id.
fn next_runtime_request_id() -> String {
    static SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("himind-agent-{}-{sequence}", unix_millis())
}

fn is_unsupported_error(error: &str) -> bool {
    let value = error.to_ascii_lowercase();
    value.contains("unsupported")
        || value.contains("unknown method")
        || value.contains("method_not_found")
        || value.contains("http 404")
}

fn is_unsupported_code(code: &str) -> bool {
    matches!(
        code.trim().to_ascii_lowercase().as_str(),
        "method-not-found" | "method_not_found" | "unknown-method" | "unknown_method"
    )
}

fn is_transient_runtime_error(error: &str) -> bool {
    let value = error.to_ascii_lowercase();
    value.contains("请求失败")
        || value.contains("连接")
        || value.contains("timeout")
        || value.contains("timed out")
        || value.contains("connection")
}

#[cfg(test)]
mod tests {
    use super::super::control::{dispatch, SessionRuntimeReference};
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct Transport {
        calls: RefCell<Vec<(String, Value)>>,
        results: RefCell<VecDeque<Result<Value, String>>>,
    }

    impl Transport {
        fn returning(results: Vec<Result<Value, String>>) -> Self {
            Self {
                results: RefCell::new(results.into()),
                ..Default::default()
            }
        }

        fn reply(&self) -> Result<Value, String> {
            self.results
                .borrow_mut()
                .pop_front()
                .expect("unexpected transport call")
        }

        fn execute(&self, command_type: &str, payload: Value) -> SessionControlOutcome {
            dispatch(
                &DshSessionAdapter { transport: self },
                &SessionRuntimeCommand {
                    session: &SessionRuntimeReference::for_runtime("himind.builtin", "session-1")
                        .unwrap(),
                    command_type,
                    payload: &payload,
                },
            )
        }
    }

    impl DshControlTransport for Transport {
        fn call_runtime_api(&self, endpoint: &str, args: Value) -> Result<Value, String> {
            self.calls.borrow_mut().push((endpoint.to_string(), args));
            self.reply()
        }

        fn respond_runtime_request(&self, rpc_id: &str, value: Value) -> Result<Value, String> {
            self.calls
                .borrow_mut()
                .push((format!("respond:{rpc_id}"), value));
            self.reply()
        }
    }

    #[test]
    fn runtime_commands_use_installed_dsh_rpc_names_and_shapes() {
        let transport = Transport::returning(vec![
            Ok(
                json!({"result":{"ok":true,"value":{"accepted":true}}})
            );
            3
        ]);
        for _ in 0..2 {
            assert!(matches!(
                transport.execute("message.inject", json!({"content":"  继续处理  "})),
                SessionControlOutcome::Succeeded(_)
            ));
        }
        assert!(matches!(
            transport.execute("session.interrupt", json!({})),
            SessionControlOutcome::Succeeded(_)
        ));
        let calls = transport.calls.borrow();
        for (endpoint, payload) in &calls[..2] {
            assert_eq!(endpoint, "session/prompt");
            assert_eq!(payload["request"]["sessionId"], "session-1");
            assert_eq!(payload["request"]["mode"], "queue");
            assert_eq!(
                payload["request"]["content"],
                json!([{"type":"text","text":"  继续处理  "}])
            );
            assert!(!payload["request"]["requestId"].as_str().unwrap().is_empty());
        }
        assert_ne!(
            calls[0].1["request"]["requestId"],
            calls[1].1["request"]["requestId"]
        );
        assert_eq!(
            calls[2],
            (
                "session/cancel".to_string(),
                json!({"request":{"sessionId":"session-1"}})
            )
        );
    }

    #[test]
    fn strict_acceptance_and_turn_interrupt_boundary_never_fall_back_to_session_cancel() {
        for command in ["message.inject", "session.interrupt"] {
            for value in [
                json!({}),
                json!({"accepted":false}),
                json!({"accepted":"true"}),
                json!({"queued":true}),
            ] {
                let transport =
                    Transport::returning(vec![Ok(json!({"result":{"ok":true,"value":value}}))]);
                assert!(matches!(
                    transport.execute(command, json!({"content":"test"})),
                    SessionControlOutcome::Failed(_)
                ));
            }
        }
        let transport = Transport::returning(vec![]);
        assert_eq!(
            transport.execute("session.interrupt", json!({"expected_turn_id":"turn-1"})),
            SessionControlOutcome::Unsupported("SESSION_TURN_INTERRUPT_UNSUPPORTED".into())
        );
        assert!(transport.calls.borrow().is_empty());
        let transport = Transport::returning(vec![Ok(
            json!({"result":{"ok":true,"value":{"accepted":true}}}),
        )]);
        transport.execute(
            "message.inject",
            json!({"content":"test","request_id":"durable-provider-request"}),
        );
        assert_eq!(
            transport.calls.borrow()[0].1["request"]["requestId"],
            "durable-provider-request"
        );
    }

    #[test]
    fn client_response_commands_use_the_authenticated_response_carrier() {
        let response = json!({"responded":true});
        let transport = Transport::returning(vec![Ok(response.clone()); 3]);
        assert_eq!(
            transport.execute(
                "approval.respond",
                json!({
                    "rpc_id":"rpc-1", "approval_id":"approval-1", "outcome":"rejected",
                })
            ),
            SessionControlOutcome::Succeeded(response.clone())
        );
        assert_eq!(
            transport.execute(
                "question.respond",
                json!({
                    "rpc_id":"rpc-2", "answer":{"answers":["A"]},
                })
            ),
            SessionControlOutcome::Succeeded(response.clone())
        );
        assert_eq!(
            transport.execute("question.respond", json!({"rpc_id":"rpc-3"})),
            SessionControlOutcome::Succeeded(response)
        );
        assert_eq!(
            *transport.calls.borrow(),
            vec![
                (
                    "respond:rpc-1".into(),
                    json!({"sessionId":"session-1","approvalId":"approval-1","outcome":"rejected"})
                ),
                (
                    "respond:rpc-2".into(),
                    json!({"sessionId":"session-1","answer":{"answers":["A"]}})
                ),
                (
                    "respond:rpc-3".into(),
                    json!({"sessionId":"session-1","answer":{"answers":[]}})
                ),
            ]
        );
    }

    #[test]
    fn snapshot_uses_the_selected_native_sessions_reported_sequence() {
        let snapshot = json!({"result":{"items":[{"text":"hello"}]}});
        let transport = Transport::returning(vec![
            Ok(json!({"result":{"ok":true,"value":{"items":[
                {"sessionId":"other","projections":{"asOfSeq":99}},
                {"sessionId":"session-1","projections":{"asOfSeq":42}},
            ]}}})),
            Ok(snapshot.clone()),
        ]);
        assert_eq!(
            transport.execute("session.snapshot", json!({})),
            SessionControlOutcome::Succeeded(snapshot)
        );
        assert_eq!(
            *transport.calls.borrow(),
            vec![
                ("session/list".into(), json!({"_request":{}})),
                (
                    "session/page".into(),
                    json!({"request":{
                        "address":{"kind":"session","sessionId":"session-1"},"throughSeq":42,"maxMessages":200,
                    }})
                ),
            ]
        );
    }

    #[test]
    fn missing_snapshot_boundary_never_guesses_or_reads_another_session() {
        let transport =
            Transport::returning(vec![Ok(json!({"result":{"ok":true,"value":{"items":[
                {"sessionId":"other","projections":{"asOfSeq":99}},
            ]}}}))]);
        assert_eq!(
            transport.execute("session.snapshot", json!({})),
            SessionControlOutcome::Failed("DSH 会话列表缺少 session-1 的序列位置".into())
        );
        assert_eq!(transport.calls.borrow().len(), 1);
    }

    #[test]
    fn invalid_or_unknown_commands_do_not_touch_the_transport() {
        let transport = Transport::default();
        for payload in [json!({}), json!({"content":"  "}), json!({"content":3})] {
            assert_eq!(
                transport.execute("message.inject", payload),
                SessionControlOutcome::Unsupported(
                    "message.inject payload requires content".into()
                )
            );
        }
        assert_eq!(
            transport.execute("unknown", json!({})),
            SessionControlOutcome::Unsupported("unsupported runtime command type".into())
        );
        assert!(transport.calls.borrow().is_empty());
    }

    #[test]
    fn another_provider_cannot_reach_dsh_even_with_a_matching_native_session() {
        let transport = Transport::default();
        let payload = json!({});
        let outcome = dispatch(
            &DshSessionAdapter {
                transport: &transport,
            },
            &SessionRuntimeCommand {
                session: &SessionRuntimeReference::for_runtime("personal.codex", "session-1")
                    .unwrap(),
                command_type: "session.interrupt",
                payload: &payload,
            },
        );
        assert_eq!(
            outcome,
            SessionControlOutcome::Unsupported("本机 Agent 不承载 personal.codex 运行时".into())
        );
        assert!(transport.calls.borrow().is_empty());
    }

    #[test]
    fn business_errors_are_not_reported_as_success() {
        for (code, expected) in [
            (
                "method-not-found",
                SessionControlOutcome::Unsupported("missing".into()),
            ),
            (
                "permission-denied",
                SessionControlOutcome::Failed("missing".into()),
            ),
            (
                "session-not-found",
                SessionControlOutcome::Failed("missing".into()),
            ),
        ] {
            let transport = Transport::returning(vec![Ok(json!({"result":{
                "ok":false,"error":{"code":code,"message":"missing"},
            }}))]);
            assert_eq!(transport.execute("session.interrupt", json!({})), expected);
        }
    }

    #[test]
    fn transport_failure_categories_survive_each_control_path() {
        for kind in [
            "message.inject",
            "session.snapshot",
            "approval.respond",
            "question.respond",
        ] {
            for (error, expected) in [
                (
                    "method_not_found",
                    SessionControlOutcome::Unsupported("method_not_found".into()),
                ),
                (
                    "connection timed out",
                    SessionControlOutcome::Deferred("connection timed out".into()),
                ),
                (
                    "permission denied",
                    SessionControlOutcome::Failed("permission denied".into()),
                ),
            ] {
                let transport = Transport::returning(vec![Err(error.into())]);
                assert_eq!(
                    transport.execute(kind, json!({"content":"hello"})),
                    expected,
                    "{kind}"
                );
                assert_eq!(transport.calls.borrow().len(), 1);
            }
        }
    }

    #[test]
    fn unsupported_provider_errors_are_not_reported_as_success() {
        for error in [
            "method_not_found",
            "DSH returned unsupported command",
            "DSH session.prompt returned HTTP 404",
        ] {
            assert!(is_unsupported_error(error));
        }
        for error in [
            "session-not-found",
            "DSH session not found",
            "permission denied",
        ] {
            assert!(!is_unsupported_error(error));
        }
        assert!(is_unsupported_code("method-not-found"));
        assert!(!is_unsupported_code("session-not-found"));
    }
}
