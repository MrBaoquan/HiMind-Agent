//! Bounded, passive reconciliation from the public DSH history API.
//! A provider cut is separate from the durable local arrival-order cursor.
use super::control::SessionRuntimeReference;
use crate::app::builtin_ai_proxy::{runtime_result_value, BuiltinAiProxyControl};
use crate::store::local_runs::LocalRunLedger;
use serde_json::{json, Value};

const MAX_PAGES: usize = 16;
const MAX_RECORDS: usize = 10_000;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_SAFE_SEQUENCE: i64 = 9_007_199_254_740_991;

pub(crate) fn reconcile(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    control: &BuiltinAiProxyControl,
) -> Result<Value, String> {
    reconcile_with(ledger, reference, |request| {
        control.read_session_event_page(request)
    })
}

fn reconcile_with(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    fetch: impl FnMut(Value) -> Result<Value, String>,
) -> Result<Value, String> {
    recover_with(ledger, reference, fetch).map(|state| state.result)
}

pub(super) struct RecoveredSession {
    pub result: Value,
    pub projector: crate::runtime::builtin::BuiltinAIEventProjector,
    pub through_sequence: i64,
}

pub(super) fn recover_with(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    mut fetch: impl FnMut(Value) -> Result<Value, String>,
) -> Result<RecoveredSession, String> {
    reference.validate()?;
    if reference.runtime_provider != crate::runtime::PROVIDER_BUILTIN {
        return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
    }
    // Resolve only a previously registered exact identity; never create a binding.
    if ledger
        .get_session_binding(&reference.session_id)
        .map_err(|error| error.to_string())?
        .as_ref()
        != Some(reference)
    {
        return Err("SESSION_BINDING_CHANGED".into());
    }
    let checkpoint = ledger
        .session_checkpoint(&reference.session_id)
        .map_err(|e| e.to_string())?;
    let baseline = checkpoint.as_ref().map(|(sequence, _)| *sequence);
    let mut projector = crate::runtime::builtin::interactive_event_projector();
    if let Some((_, projection)) = &checkpoint {
        projector.restore(&reference.provider_session_id, projection)?;
    }
    let mut pages = Vec::new();
    let mut cut = None;
    let mut before = None;
    let mut records_read = 0;
    let mut bytes_read = 0;
    loop {
        if pages.len() >= MAX_PAGES {
            return Err("SESSION_REPLAY_BUDGET_EXCEEDED".into());
        }
        let mut request = json!({
            "address": {"kind":"session", "sessionId":reference.provider_session_id},
            "maxMessages": 200
        });
        if let Some(cut) = cut {
            request["throughSeq"] = json!(cut);
        }
        if let Some(before) = before {
            request["beforeSeq"] = json!(before);
        }
        let response = fetch(request)?;
        bytes_read += serde_json::to_vec(&response)
            .map_err(|_| "SESSION_REPLAY_PAGE_INVALID")?
            .len();
        if bytes_read > MAX_BYTES {
            return Err("SESSION_REPLAY_BUDGET_EXCEEDED".into());
        }
        let page = runtime_result_value(&response, "读取 DSH 会话事件")?;
        let cursor = page
            .get("cursor")
            .and_then(Value::as_i64)
            .filter(|value| (-1..=MAX_SAFE_SEQUENCE).contains(value))
            .ok_or("SESSION_REPLAY_PAGE_INVALID")?;
        if cut.is_some_and(|cut| cursor != cut) {
            return Err("SESSION_REPLAY_CUT_CHANGED".into());
        }
        if baseline.is_some_and(|sequence| cursor < sequence) {
            return Err("SESSION_REPLAY_SOURCE_REWOUND".into());
        }
        cut = Some(cursor);
        let records = page
            .get("records")
            .and_then(Value::as_array)
            .ok_or("SESSION_REPLAY_PAGE_INVALID")?;
        let has_more = page
            .get("hasMore")
            .and_then(Value::as_bool)
            .ok_or("SESSION_REPLAY_PAGE_INVALID")?;
        records_read += records.len();
        if records_read > MAX_RECORDS {
            return Err("SESSION_REPLAY_BUDGET_EXCEEDED".into());
        }
        let mut previous = None;
        let mut first = None;
        for record in records {
            let event = record.get("event").ok_or("SESSION_REPLAY_PAGE_INVALID")?;
            let sequence = event
                .get("seq")
                .and_then(Value::as_i64)
                .filter(|value| (0..=cursor).contains(value))
                .ok_or("SESSION_REPLAY_PAGE_INVALID")?;
            if record.get("type").and_then(Value::as_str) != Some("event")
                || event.get("type").and_then(Value::as_str).is_none()
                || event.get("data").is_none()
                || event
                    .get("time")
                    .and_then(Value::as_i64)
                    .is_none_or(|v| v < 0)
                || previous.is_some_and(|previous| sequence <= previous)
                || before.is_some_and(|before| sequence >= before)
            {
                return Err("SESSION_REPLAY_PAGE_INVALID".into());
            }
            first.get_or_insert(sequence);
            previous = Some(sequence);
        }
        if (records.is_empty() && cursor != -1)
            || (has_more && (first.is_none() || first == Some(0)))
        {
            return Err("SESSION_REPLAY_PAGE_INVALID".into());
        }
        if pages.is_empty() && previous.is_some_and(|last| last != cursor) {
            return Err("SESSION_REPLAY_PAGE_INVALID".into());
        }
        let reached_checkpoint =
            baseline.is_some_and(|sequence| first.is_some_and(|first| first <= sequence));
        before = first;
        pages.push(records.clone());
        if !has_more || reached_checkpoint {
            break;
        }
    }
    // Validate all pages before writes. Rebuild from the oldest record so turn
    // and tool labels do not depend on the observer's lifetime or page order.
    let mut validation_sequence = baseline.unwrap_or(-1);
    for records in pages.iter().rev() {
        for record in records {
            let sequence = record["event"]["seq"]
                .as_i64()
                .ok_or("SESSION_REPLAY_PAGE_INVALID")?;
            if sequence <= validation_sequence {
                continue;
            }
            if sequence != validation_sequence + 1 {
                return Err("SESSION_REPLAY_SEQUENCE_GAP".into());
            }
            validation_sequence = sequence;
        }
    }
    if validation_sequence != cut.unwrap_or(-1) {
        return Err("SESSION_REPLAY_SEQUENCE_GAP".into());
    }
    let mut expected = baseline;
    let mut projected_count = 0usize;
    for records in pages.iter().rev() {
        for record in records {
            let sequence = record["event"]["seq"]
                .as_i64()
                .ok_or("SESSION_REPLAY_PAGE_INVALID")?;
            if baseline.is_some_and(|through| sequence <= through) {
                continue;
            }
            let frame = json!({
                "type":"session/event", "sessionId":reference.provider_session_id,
                "event":record["event"]
            });
            let observation = if let Some(event) = projector.project(&frame) {
                let observation = super::dsh::observed_event_in(ledger, reference, &frame, &event);
                observation.validate()?;
                Some(observation)
            } else {
                None
            };
            let projection = projector.checkpoint(&reference.provider_session_id)?;
            ledger
                .commit_session_checkpoint(
                    reference,
                    expected,
                    sequence,
                    &projection,
                    observation.as_ref(),
                )
                .map_err(|e| e.to_string())?;
            expected = Some(sequence);
            if observation.is_some() {
                projected_count += 1;
            }
        }
    }
    // Only committed observations advance the safe source checkpoint. A repeat
    // pass resumes after any committed prefix; local arrival cursors never
    // impersonate source positions. Raw records are not persisted.
    if expected.is_none() {
        ledger
            .commit_session_checkpoint(
                reference,
                None,
                -1,
                &projector.checkpoint(&reference.provider_session_id)?,
                None,
            )
            .map_err(|e| e.to_string())?;
    }
    let result = json!({
        "through_sequence":cut, "pages_read":pages.len(), "records_read":records_read,
        "projected_events":projected_count, "complete_at_cut":true,
        "resume_after_sequence":baseline,
        "live_subscription":false
    });
    Ok(RecoveredSession {
        result,
        projector,
        through_sequence: cut.unwrap_or(-1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn fixture() -> (LocalRunLedger, SessionRuntimeReference) {
        let root = std::env::temp_dir().join(format!(
            "himind-replay-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let reference = SessionRuntimeReference::new_managed(
            "himind.builtin",
            "native-replay",
            Some("C:/fixture".into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        (ledger, reference)
    }

    fn event(seq: i64, kind: &str, data: Value) -> Value {
        json!({"type":"event", "event":{"seq":seq,"time":1000+seq,"type":kind,"data":data}})
    }

    fn page(cut: i64, more: bool, records: Vec<Value>) -> Value {
        json!({"result":{"ok":true,"value":{"cursor":cut,"hasMore":more,"records":records}}})
    }

    fn history() -> Vec<Value> {
        vec![
            page(
                3,
                true,
                vec![
                    event(
                        2,
                        "tool/result",
                        json!({"message":{"content":[{"toolCallId":"call-1"}]}}),
                    ),
                    event(
                        3,
                        "turn/end",
                        json!({"turn":4,"reason":{"kind":"completed"}}),
                    ),
                ],
            ),
            page(
                3,
                false,
                vec![
                    event(0, "turn/start", json!({"turn":4})),
                    event(
                        1,
                        "tool/call",
                        json!({"callId":"call-1","name":"safe-tool","arguments":{"secret":"DO_NOT_STORE"}}),
                    ),
                ],
            ),
        ]
    }

    #[test]
    fn native_edit_fragments_recover_from_current_wire_and_remain_exact_after_reopen() {
        let (ledger, reference) = fixture();
        let records = vec![
            event(0, "turn/start", json!({"turn":3})),
            event(
                1,
                "tool/call",
                json!({"turn":3,"step":1,"callId":"edit-1","name":"edit",
                "arguments":json!({"file_path":"C:\\fixture\\src\\test.py","old_string":"SECRET_ARGUMENT","new_string":"SECRET_ARGUMENT"}).to_string()}),
            ),
            event(
                2,
                "tool/result",
                json!({"turn":3,"step":1,"message":{"toolCallId":"edit-1","isError":false,
                "content":[{"type":"text","text":"SECRET_STDOUT"}]},"meta":{"path":"C:\\fixture\\src\\test.py",
                "diffs":[{"path":"C:\\fixture\\src\\test.py","oldText":"before","newText":"after"}]}}),
            ),
            event(
                3,
                "turn/end",
                json!({"turn":3,"reason":{"kind":"completed"}}),
            ),
        ];
        let response = page(3, false, records);
        reconcile_with(&ledger, &reference, |_| Ok(response.clone())).unwrap();
        let (before, _) = ledger
            .list_session_events(&reference.session_id, 0, 200)
            .unwrap();
        assert_eq!(before.len(), 4);
        assert_eq!(
            before[1].event.payload["native_edit"]["path"],
            "src/test.py"
        );
        assert_eq!(
            before[2].event.payload["review"]["fragments"],
            json!([{"old_text":"before","new_text":"after"}])
        );
        assert!(!serde_json::to_string(&before).unwrap().contains("SECRET_"));
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        let result = reconcile_with(&reopened, &reference, |_| Ok(response.clone())).unwrap();
        assert_eq!(result["projected_events"], 0);
        assert_eq!(
            reopened
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0,
            before
        );
    }

    #[test]
    fn replay_pins_cut_rebuilds_turn_and_tool_context_and_deduplicates_after_reopen() {
        let (ledger, reference) = fixture();
        for pass in 0..2 {
            let ledger = LocalRunLedger::new(ledger.path().to_path_buf());
            let mut replies = VecDeque::from(history());
            let mut requests = Vec::new();
            let result = reconcile_with(&ledger, &reference, |request| {
                requests.push(request);
                Ok(replies.pop_front().unwrap())
            })
            .unwrap();
            assert_eq!(result["projected_events"], if pass == 0 { 4 } else { 0 });
            assert_eq!(result["complete_at_cut"], true);
            assert_eq!(
                requests[0],
                json!({"address":{"kind":"session","sessionId":"native-replay"},"maxMessages":200})
            );
            if pass == 0 {
                assert_eq!(requests[1]["throughSeq"], 3);
                assert_eq!(requests[1]["beforeSeq"], 2);
            } else {
                assert_eq!(requests.len(), 1);
                assert_eq!(result["resume_after_sequence"], 3);
            }
            assert!(requests.iter().all(|r| r.get("activate").is_none()));
            let (stored, more) = ledger
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap();
            assert!(!more);
            assert_eq!(stored.len(), 4, "pass {pass}");
            assert_eq!(stored[2].event.payload["label"], "safe-tool");
            assert!(stored
                .iter()
                .all(|e| e.event.turn_id.as_deref() == Some("turn-4")));
            assert!(!serde_json::to_string(&stored)
                .unwrap()
                .contains("DO_NOT_STORE"));
        }
    }

    #[test]
    fn replay_resumes_from_durable_projection_without_reading_old_history_and_rejects_rewind() {
        let (ledger, reference) = fixture();
        let mut pages = VecDeque::from(history());
        reconcile_with(&ledger, &reference, |_| Ok(pages.pop_front().unwrap())).unwrap();
        let ledger = LocalRunLedger::new(ledger.path().to_path_buf());
        let result = reconcile_with(&ledger, &reference, |request| {
            assert!(
                request.get("beforeSeq").is_none(),
                "old history must not be requested"
            );
            Ok(page(
                4,
                true,
                vec![
                    event(
                        3,
                        "turn/end",
                        json!({"turn":4,"reason":{"kind":"completed"}}),
                    ),
                    event(4, "unknown/ignorable", json!({"private":"DO_NOT_PERSIST"})),
                ],
            ))
        })
        .unwrap();
        assert_eq!(result["resume_after_sequence"], 3);
        assert_eq!(result["projected_events"], 0);
        assert_eq!(
            ledger
                .session_checkpoint(&reference.session_id)
                .unwrap()
                .unwrap()
                .0,
            4
        );
        assert_eq!(
            ledger
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0
                .len(),
            4
        );
        assert_eq!(
            reconcile_with(&ledger, &reference, |_| Ok(page(
                2,
                false,
                vec![event(2, "unknown", json!({}))]
            )))
            .unwrap_err(),
            "SESSION_REPLAY_SOURCE_REWOUND"
        );
        assert_eq!(
            reconcile_with(&ledger, &reference, |_| Ok(page(
                6,
                false,
                vec![event(6, "unknown", json!({}))]
            )))
            .unwrap_err(),
            "SESSION_REPLAY_SEQUENCE_GAP"
        );
        let checkpoint = ledger
            .session_checkpoint(&reference.session_id)
            .unwrap()
            .unwrap();
        assert_eq!(checkpoint.0, 4);
        assert!(!checkpoint.1.to_string().contains("DO_NOT_PERSIST"));
    }

    #[test]
    fn replay_rejects_changed_cuts_overlaps_invalid_order_and_nonprogress_without_writes() {
        let (ledger, reference) = fixture();
        let good = history();
        let mut cases = vec![vec![good[0].clone(), page(4, false, vec![])]];
        for records in [
            vec![event(2, "turn/start", json!({"turn":4}))],
            vec![
                event(1, "turn/start", json!({"turn":4})),
                event(0, "turn/start", json!({"turn":4})),
            ],
            vec![
                event(0, "turn/start", json!({"turn":4})),
                event(0, "turn/start", json!({"turn":4})),
            ],
            vec![event(4, "turn/start", json!({"turn":4}))],
        ] {
            cases.push(vec![good[0].clone(), page(3, false, records)]);
        }
        cases.push(vec![page(3, true, vec![])]);
        cases.push(vec![page(
            3,
            true,
            vec![event(0, "turn/start", json!({"turn":4}))],
        )]);
        cases.push(vec![
            json!({"result":{"ok":true,"value":{"cursor":3,"records":[]}}}),
        ]);
        cases.push(vec![
            json!({"result":{"ok":false,"error":{"message":"denied"}}}),
        ]);
        for case in cases {
            let mut pages = VecDeque::from(case);
            assert!(reconcile_with(&ledger, &reference, |_| Ok(pages
                .pop_front()
                .expect("extra request")))
            .is_err());
            assert!(ledger
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0
                .is_empty());
        }
    }

    #[test]
    fn replay_budget_exhaustion_and_transport_failure_leave_no_successful_prefix() {
        let (ledger, reference) = fixture();
        let mut seq = 101;
        let result = reconcile_with(&ledger, &reference, |_| {
            seq -= 1;
            Ok(page(
                100,
                true,
                vec![event(seq, "turn/start", json!({"turn":4}))],
            ))
        });
        assert_eq!(result.unwrap_err(), "SESSION_REPLAY_BUDGET_EXCEEDED");
        let mut calls = 0;
        assert!(reconcile_with(&ledger, &reference, |_| {
            calls += 1;
            if calls == 1 {
                Ok(history()[0].clone())
            } else {
                Err("offline".into())
            }
        })
        .is_err());
        assert!(ledger
            .list_session_events(&reference.session_id, 0, 200)
            .unwrap()
            .0
            .is_empty());
        assert_eq!(
            reconcile_with(&ledger, &reference, |_| Ok(page(-1, false, vec![]))).unwrap()
                ["through_sequence"],
            -1
        );
        let mut unbound = reference.clone();
        unbound.provider_session_id = "wrong-native".into();
        assert_eq!(
            reconcile_with(&ledger, &unbound, |_| panic!("must not call provider")).unwrap_err(),
            "SESSION_BINDING_CHANGED"
        );
    }

    #[test]
    fn replay_enforces_record_and_total_byte_budgets_and_preserves_conflicting_records() {
        let (ledger, reference) = fixture();
        let over_limit = page(
            MAX_RECORDS as i64,
            false,
            (0..=MAX_RECORDS)
                .map(|seq| event(seq as i64, "unknown/ignorable", json!({})))
                .collect(),
        );
        assert_eq!(
            reconcile_with(&ledger, &reference, |_| Ok(over_limit.clone())).unwrap_err(),
            "SESSION_REPLAY_BUDGET_EXCEEDED"
        );
        let mut seq = 101;
        assert_eq!(
            reconcile_with(&ledger, &reference, |_| {
                seq -= 1;
                Ok(page(
                    100,
                    true,
                    vec![event(
                        seq,
                        "unknown/ignorable",
                        json!({"padding":"x".repeat(1_100_000)}),
                    )],
                ))
            })
            .unwrap_err(),
            "SESSION_REPLAY_BUDGET_EXCEEDED"
        );
        assert!(ledger
            .list_session_events(&reference.session_id, 0, 200)
            .unwrap()
            .0
            .is_empty());

        // Existing conflict is retained; a partially committed earlier event
        // remains a normal deduplicated prefix, never a success checkpoint.
        let frame = json!({"type":"session/event", "sessionId":reference.provider_session_id,
            "event":{"seq":1,"time":1001,"type":"tool/call","data":{"callId":"call-1","name":"different-label","turn":4}}});
        let mut projector = crate::runtime::builtin::interactive_event_projector();
        let observation =
            super::super::dsh::observed_event(&frame, &projector.project(&frame).unwrap());
        ledger.append_session_event(&observation).unwrap();
        for _ in 0..2 {
            let mut pages = VecDeque::from(history());
            assert!(
                reconcile_with(&ledger, &reference, |_| Ok(pages.pop_front().unwrap()))
                    .unwrap_err()
                    .contains("SESSION_EVENT_ID_CONFLICT")
            );
            let records = ledger
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0;
            assert_eq!(records.len(), 2);
            assert_eq!(records[0].event.payload["label"], "different-label");
        }
    }
}
