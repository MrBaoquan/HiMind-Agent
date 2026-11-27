use super::{apply_session_update, AcpSessionState};
use agent_client_protocol::schema::v1::SessionNotification;
use serde_json::{json, Value};

// Round-trip the actual SDK type as the notification handler does; messageId
// must survive deserialization before the result collector can use it.
fn apply(state: &mut AcpSessionState, update: Value) {
    let notification: SessionNotification = serde_json::from_value(json!({
        "sessionId": "current-session", "update": update
    }))
    .unwrap();
    apply_session_update(&serde_json::to_value(notification.update).unwrap(), state);
}

fn text(id: Option<&str>, value: &str) -> Value {
    let mut update = json!({"sessionUpdate":"agent_message_chunk",
        "content":{"type":"text","text":value}});
    if let Some(id) = id {
        update["messageId"] = json!(id);
    }
    update
}

#[test]
fn new_message_discards_progress_and_preserves_final_streaming_chunks() {
    let mut state = AcpSessionState::default();
    apply(&mut state, text(Some("progress"), "I'll explore "));
    apply(&mut state, text(Some("progress"), "the workspace."));
    apply(
        &mut state,
        json!({"sessionUpdate":"tool_call", "toolCallId":"tool-1",
        "title":"Read project", "kind":"read", "status":"completed"}),
    );
    apply(&mut state, text(Some("final"), "{\"passed\":"));
    apply(
        &mut state,
        text(Some("final"), "true,\"summary\":\"done\"}"),
    );
    assert_eq!(state.final_text, r#"{"passed":true,"summary":"done"}"#);
    assert_eq!(
        serde_json::from_str::<Value>(&state.final_text).unwrap()["passed"],
        true
    );
    assert_eq!(state.tool_call_count, 1);
}

#[test]
fn thought_or_tool_updates_do_not_split_the_current_message() {
    let mut state = AcpSessionState::default();
    apply(&mut state, text(Some("final"), "{\"passed\":"));
    apply(
        &mut state,
        json!({"sessionUpdate":"agent_thought_chunk", "messageId":"thought",
        "content":{"type":"text","text":"private reasoning"}}),
    );
    apply(
        &mut state,
        json!({"sessionUpdate":"tool_call_update", "toolCallId":"tool-1",
        "status":"completed"}),
    );
    apply(&mut state, text(Some("final"), "false}"));
    assert_eq!(state.final_text, r#"{"passed":false}"#);
}

#[test]
fn legacy_chunks_without_message_ids_keep_existing_append_semantics() {
    let mut state = AcpSessionState::default();
    for chunk in ["ordinary ", "workflow ", "answer"] {
        apply(&mut state, text(None, chunk));
    }
    assert_eq!(state.final_text, "ordinary workflow answer");
}

#[test]
fn identity_changes_including_missing_ids_never_borrow_prior_text() {
    let mut state = AcpSessionState::default();
    apply(&mut state, text(None, "legacy progress"));
    apply(&mut state, text(Some("named"), "named progress"));
    apply(&mut state, text(None, "anonymous "));
    apply(&mut state, text(None, "answer"));
    assert_eq!(state.final_text, "anonymous answer");
}

#[test]
fn truncated_final_message_does_not_salvage_an_earlier_success() {
    let mut state = AcpSessionState::default();
    apply(&mut state, text(Some("earlier"), r#"{"passed":true}"#));
    apply(
        &mut state,
        text(Some("final"), r#"{"passed":false,"details":"#),
    );
    apply(&mut state, text(Some("final"), r#"{"passed":true}"#));
    assert_eq!(
        state.final_text,
        r#"{"passed":false,"details":{"passed":true}"#
    );
    assert!(serde_json::from_str::<Value>(&state.final_text).is_err());
}

#[test]
fn non_text_new_message_cannot_reuse_a_previous_json_report() {
    let mut state = AcpSessionState::default();
    apply(&mut state, text(Some("earlier"), r#"{"passed":true}"#));
    apply(
        &mut state,
        json!({"sessionUpdate":"agent_message_chunk", "messageId":"image",
        "content":{"type":"image","mimeType":"image/png","data":"AA=="}}),
    );
    assert!(state.final_text.is_empty());
}
