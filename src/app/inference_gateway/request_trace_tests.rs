use super::*;

#[test]
fn trace_storage_is_bounded_and_omission_is_explicit() {
    let mut trace = Trace::new(Instant::now());
    for number in 1..=1000 {
        trace.route("opaque-route", false);
        trace.attempt(number);
        trace.headers(number, Ok(200));
    }
    assert_eq!(trace.events.len(), MAX_EVENTS);
    assert_eq!(trace.attempts.len(), DEFAULT_MAX_ATTEMPTS);
    assert_eq!(trace.omitted_events, 1000 - MAX_EVENTS as u64);
    assert_eq!(trace.omitted_attempts, 1000 - DEFAULT_MAX_ATTEMPTS as u64);
    assert!(serde_json::to_vec(&trace).unwrap().len() < 16 * 1024);
}

#[test]
fn trace_only_serializes_generated_id_hashes_numbers_and_closed_categories() {
    let mut trace = Trace::new(Instant::now());
    let sensitive =
        "https://user:secret@private.invalid/key?token=local-token prompt=private-prompt";
    trace.route(sensitive, false);
    trace.attempt(1);
    trace.headers(1, Err(Error::Transport(FailureClass::Network)));
    trace.admission(false, Duration::ZERO, Admission::Denied(Denied::Full));
    let json = serde_json::to_string(&trace).unwrap();
    for raw in [
        sensitive,
        "user:secret",
        "private.invalid",
        "local-token",
        "private-prompt",
    ] {
        assert!(!json.contains(raw), "{json}");
    }
    assert_eq!(RouteKey::new(sensitive).0.len(), 64);
    assert_ne!(RouteKey::new(sensitive), RouteKey::new("other"));
    assert!(trace.request_id().starts_with("req_himind_"));
}

#[test]
fn trace_finalization_keeps_status_but_does_not_label_cancelled_or_panicked_as_success() {
    for (reason, panicked, expected) in [
        (None, false, Outcome::Completed),
        (Some(StopReason::Cancelled), false, Outcome::Cancelled),
        (Some(StopReason::Deadline), false, Outcome::Deadline),
        (None, true, Outcome::Panicked),
    ] {
        let mut trace = Trace::new(Instant::now());
        trace.result(200);
        trace.finish(reason, panicked);
        assert_eq!(trace.outcome, expected);
        assert_eq!(trace.status, Some(200));
    }
    let mut trace = Trace::new(Instant::now());
    trace.finish(None, false);
    assert_eq!(trace.outcome, Outcome::Unrecorded);
}

#[test]
fn observer_counts_actual_contention_and_poison_without_waiting_or_losing_id() {
    let trace = Trace::new(Instant::now());
    let id = trace.request_id();
    let handle = Handle::new(trace);
    let held = handle.value.lock().unwrap();
    let began = Instant::now();
    handle.update(|_| panic!("held observer must not run"));
    assert!(began.elapsed() < Duration::from_millis(100));
    assert!(handle.snapshot().is_none());
    drop(held);
    assert_eq!(handle.snapshot().unwrap().collection_losses, 1);
    assert!(std::panic::catch_unwind(|| handle.update(|_| panic!("fixture poison"))).is_err());
    handle.update(|_| panic!("poisoned observer must not run"));
    let recovered = handle.snapshot().unwrap();
    assert_eq!(recovered.collection_losses, 2);
    assert_eq!(recovered.request_id(), id);
}

#[test]
fn semantic_first_token_recognizes_text_and_tool_deltas_for_three_protocols() {
    use serde_json::json;
    for (protocol, event, value) in [
        (
            "openai-chat",
            "",
            json!({"choices":[{"delta":{"content":" "}}]}),
        ),
        (
            "openai-chat",
            "",
            json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"{"}}]}}]}),
        ),
        (
            "openai-chat",
            "",
            json!({"choices":[{"delta":{"function_call":{"name":"tool"}}}]}),
        ),
        (
            "openai-responses",
            "response.output_text.delta",
            json!({"type":"response.output_text.delta","delta":"hello"}),
        ),
        (
            "openai-responses",
            "",
            json!({"type":"response.function_call_arguments.delta","delta":"{"}),
        ),
        (
            "openai-responses",
            "",
            json!({"type":"response.output_item.added","item":{"type":"function_call","name":"tool"}}),
        ),
        (
            "anthropic",
            "content_block_delta",
            json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"hello"}}),
        ),
        (
            "anthropic",
            "",
            json!({"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{"}}),
        ),
        (
            "anthropic",
            "content_block_start",
            json!({"type":"content_block_start","content_block":{"type":"tool_use","name":"tool"}}),
        ),
    ] {
        assert!(
            has_content_delta(protocol, event, &value),
            "{protocol}: {value}"
        );
    }
}

#[test]
fn semantic_first_token_ignores_role_usage_terminal_empty_wrong_type_and_mismatched_events() {
    use serde_json::json;
    for (protocol, event, value) in [
        (
            "openai-chat",
            "",
            json!({"choices":[{"delta":{"role":"assistant"}}]}),
        ),
        (
            "openai-chat",
            "",
            json!({"choices":[{"delta":{"content":"","tool_calls":[{"id":"call"}]},"finish_reason":"stop"}],"usage":{"output_tokens":3}}),
        ),
        (
            "openai-chat",
            "",
            json!({"choices":[{"delta":{"content":3}}]}),
        ),
        (
            "openai-chat",
            "",
            json!({"error":{},"choices":[{"delta":{"content":"secret"}}]}),
        ),
        (
            "openai-responses",
            "",
            json!({"type":"response.created","response":{"id":"start"}}),
        ),
        (
            "openai-responses",
            "",
            json!({"type":"response.completed","output_text":"complete"}),
        ),
        (
            "openai-responses",
            "response.completed",
            json!({"type":"response.output_text.delta","delta":"wrong-envelope"}),
        ),
        (
            "anthropic",
            "",
            json!({"type":"message_start","message":{"role":"assistant"}}),
        ),
        (
            "anthropic",
            "content_block_start",
            json!({"type":"content_block_start","content_block":{"type":"text","text":""}}),
        ),
        (
            "anthropic",
            "content_block_delta",
            json!({"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":null}}),
        ),
    ] {
        assert!(
            !has_content_delta(protocol, event, &value),
            "{protocol}: {value}"
        );
    }
}

#[test]
fn first_body_token_and_buffered_completion_are_distinct_and_first_only() {
    let mut trace = Trace::new(Instant::now());
    trace.attempt(1);
    trace.body_bytes(1, 0);
    assert_eq!(trace.first_upstream_body_byte_ms, None);
    trace.body_bytes(1, 3);
    let first_byte = trace.first_upstream_body_byte_ms;
    assert!(first_byte.is_some() && trace.ttft_ms.is_none());
    trace.buffered_complete();
    assert!(trace.buffered_response_complete_ms.is_some() && trace.ttft_ms.is_none());
    trace.content(
        "openai-chat",
        "",
        &serde_json::json!({"choices":[{"delta":{"content":"first"}}]}),
    );
    let token = trace.ttft_ms;
    assert!(token.is_some());
    trace.content(
        "openai-chat",
        "",
        &serde_json::json!({"choices":[{"delta":{"content":"later"}}]}),
    );
    trace.body_bytes(1, 4);
    assert_eq!(trace.first_upstream_body_byte_ms, first_byte);
    assert_eq!(trace.ttft_ms, token);
    assert_eq!(trace.attempts[0].body_bytes_received, 7);
}
