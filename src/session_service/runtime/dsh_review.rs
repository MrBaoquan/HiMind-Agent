//! Local-only, bounded evidence from a paired native DSH edit result.
//! No tool stdout or request replacement text enters the durable projection.
use super::control::SessionRuntimeReference;
use super::events::{native_item_id, SessionRuntimeEvent};
use crate::store::local_runs::LocalRunLedger;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_TEXT_BYTES: usize = 8192;
const MAX_FRAGMENTS: usize = 8;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EditTarget {
    version: u32,
    path: String,
    step: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Fragment {
    old_text: String,
    new_text: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Review {
    version: u32,
    kind: String,
    origin: String,
    path: String,
    fragments: Vec<Fragment>,
    truncated: bool,
}

pub(super) fn ordinary_relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.chars().any(char::is_control)
        && !path.contains(['\\', ':'])
        && path
            .split('/')
            .all(|part| !matches!(part, "" | "." | "..") && !part.ends_with([' ', '.']))
}

/// Lexical scope only: this never reads a file or claims a host readback.
pub(super) fn relative_path(workspace: &str, input: &str) -> Option<String> {
    if input.is_empty() || input.len() > 4096 || input.chars().any(char::is_control) {
        return None;
    }
    let root = workspace.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let candidate = input.replace('\\', "/");
    let windows = root.as_bytes().get(1) == Some(&b':') && root.as_bytes().get(2) == Some(&b'/');
    if !(windows || root.starts_with('/') && !root.starts_with("//")) {
        return None;
    }
    let absolute = candidate.starts_with('/') || candidate.as_bytes().get(1) == Some(&b':');
    let relative = if absolute {
        let prefix = candidate.get(..root.len())?;
        if !(if windows {
            prefix.eq_ignore_ascii_case(root)
        } else {
            prefix == root
        }) || candidate.as_bytes().get(root.len()) != Some(&b'/')
        {
            return None;
        }
        candidate.get(root.len() + 1..)?
    } else {
        candidate.as_str()
    };
    ordinary_relative(relative).then(|| relative.to_owned())
}

pub(crate) fn valid_target(value: &Value) -> bool {
    serde_json::from_value::<EditTarget>(value.clone()).is_ok_and(|target| {
        target.version == 1
            && ordinary_relative(&target.path)
            && (0..=9_007_199_254_740_991).contains(&target.step)
    })
}

pub(crate) fn valid_review(value: &Value) -> bool {
    serde_json::from_value::<Review>(value.clone()).is_ok_and(|review| {
        review.version == 1
            && review.kind == "file_edit"
            && review.origin == "native_tool_result"
            && ordinary_relative(&review.path)
            && !review.fragments.is_empty()
            && review.fragments.len() <= MAX_FRAGMENTS
            && review
                .fragments
                .iter()
                .map(|fragment| fragment.old_text.len() + fragment.new_text.len())
                .sum::<usize>()
                <= MAX_TEXT_BYTES
            && review
                .fragments
                .iter()
                .all(|fragment| safe_text(&fragment.old_text) && safe_text(&fragment.new_text))
    })
}

fn safe_text(value: &str) -> bool {
    !value
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}

fn prefix(value: &str, remaining: &mut usize, truncated: &mut bool) -> String {
    let mut bytes = value.len().min(*remaining);
    while !value.is_char_boundary(bytes) {
        bytes -= 1;
    }
    *truncated |= bytes < value.len();
    *remaining -= bytes;
    value[..bytes].to_owned()
}

pub(crate) fn enrich(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    raw: &Value,
    observation: &mut SessionRuntimeEvent,
) {
    let Some(workspace) = reference.workspace_ref.as_deref() else {
        return;
    };
    let frame = raw.get("payload").unwrap_or(raw);
    if reference.runtime_provider != crate::runtime::PROVIDER_BUILTIN
        || reference.provider_session_id != observation.provider_session_id
        || frame["type"] != "session/event"
        || frame["sessionId"] != reference.provider_session_id
    {
        return;
    }
    let source = &frame["event"];
    let data = &source["data"];
    let Some(turn) = data["turn"].as_i64().filter(|v| *v >= 0) else {
        return;
    };
    if observation.turn_id.as_deref() != Some(format!("turn-{turn}").as_str()) {
        return;
    }
    let Some(step) = data["step"]
        .as_i64()
        .filter(|v| (0..=9_007_199_254_740_991).contains(v))
    else {
        return;
    };
    let Some(activity) = observation.payload["activity_id"]
        .as_str()
        .and_then(native_item_id)
    else {
        return;
    };
    if source["type"] == "tool/call" && observation.event_type == "tool.started" {
        if data["name"] != "edit" || data["callId"] != activity {
            return;
        }
        let arguments = if let Some(text) = data["arguments"].as_str() {
            if text.len() > 262_144 {
                return;
            }
            match serde_json::from_str::<Value>(text) {
                Ok(value) => value,
                Err(_) => return,
            }
        } else {
            data["arguments"].clone()
        };
        let Some(path) = arguments["file_path"]
            .as_str()
            .and_then(|v| relative_path(workspace, v))
        else {
            return;
        };
        observation.payload["native_edit"] = json!(EditTarget {
            version: 1,
            path,
            step
        });
        return;
    }
    if source["type"] != "tool/result"
        || observation.event_type != "tool.completed"
        || observation.payload["outcome"] != "succeeded"
        || data.get("error").is_some_and(|v| !v.is_null())
        || data["message"]["isError"] != false
        || data["message"]["toolCallId"] != activity
        || data["message"]["content"]
            .as_array()
            .is_none_or(|blocks| blocks.iter().any(|block| block["isError"] == true))
    {
        return;
    }
    if data["meta"]["diffs"]
        .as_array()
        .is_none_or(|diffs| diffs.is_empty())
    {
        return;
    }
    let start = match ledger.paired_native_tool_start(
        reference,
        observation.turn_id.as_deref().unwrap_or_default(),
        activity,
    ) {
        Ok(Some(start)) => start,
        Ok(None) => return,
        Err(_) => {
            eprintln!("DSH 编辑结果未能关联本机工具记录");
            return;
        }
    };
    if start.payload["label"] != "edit"
        || start
            .provider_sequence
            .zip(observation.provider_sequence)
            .is_none_or(|(a, b)| a >= b)
    {
        return;
    }
    let Ok(target) = serde_json::from_value::<EditTarget>(start.payload["native_edit"].clone())
    else {
        return;
    };
    if !valid_target(&start.payload["native_edit"]) || target.step != step {
        return;
    }
    let meta = &data["meta"];
    if meta["path"]
        .as_str()
        .and_then(|v| relative_path(workspace, v))
        .as_deref()
        != Some(&target.path)
    {
        return;
    }
    let Some(diffs) = meta["diffs"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 64)
    else {
        return;
    };
    if diffs.iter().any(|diff| {
        diff["path"]
            .as_str()
            .and_then(|v| relative_path(workspace, v))
            .as_deref()
            != Some(&target.path)
            || diff["oldText"]
                .as_str()
                .is_none_or(|v| v.len() > 524_288 || !safe_text(v))
            || diff["newText"]
                .as_str()
                .is_none_or(|v| v.len() > 524_288 || !safe_text(v))
    }) {
        return;
    }
    let mut remaining = MAX_TEXT_BYTES;
    let mut truncated = diffs.len() > MAX_FRAGMENTS;
    let mut fragments = Vec::new();
    for diff in diffs.iter().take(MAX_FRAGMENTS) {
        if remaining == 0 {
            truncated = true;
            break;
        }
        fragments.push(Fragment {
            old_text: prefix(
                diff["oldText"].as_str().unwrap_or_default(),
                &mut remaining,
                &mut truncated,
            ),
            new_text: prefix(
                diff["newText"].as_str().unwrap_or_default(),
                &mut remaining,
                &mut truncated,
            ),
        });
    }
    let review = json!(Review {
        version: 1,
        kind: "file_edit".into(),
        origin: "native_tool_result".into(),
        path: target.path,
        fragments,
        truncated
    });
    if valid_review(&review) {
        observation.payload["review"] = review;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::builtin::interactive_event_projector;

    fn fixture() -> (LocalRunLedger, SessionRuntimeReference) {
        let root = std::env::temp_dir().join(format!(
            "dsh-review-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join("local.sqlite3"));
        let reference = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_BUILTIN,
            "native-review",
            Some("C:/fixture".into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        (ledger, reference)
    }

    fn frame(seq: i64, kind: &str, data: Value) -> Value {
        json!({"type":"session/event","sessionId":"native-review","event":{"seq":seq,"time":1000+seq,"type":kind,"data":data}})
    }

    fn start() -> Value {
        frame(
            1,
            "tool/call",
            json!({"turn":3,"step":2,"callId":"edit-1","name":"edit",
            "arguments":json!({"file_path":"C:\\fixture\\src\\合成.py","old_string":"DO_NOT_STORE_ARGS","new_string":"DO_NOT_STORE_ARGS"}).to_string()}),
        )
    }

    fn result() -> Value {
        frame(
            2,
            "tool/result",
            json!({"turn":3,"step":2,"message":{"toolCallId":"edit-1","isError":false,
            "content":[{"type":"text","text":"DO_NOT_STORE_STDOUT"}]},
            "meta":{"path":"C:\\fixture\\src\\合成.py","diffs":[{"path":"C:\\fixture\\src\\合成.py","oldText":"before","newText":"after"}]}}),
        )
    }

    #[test]
    fn paired_edit_result_is_local_bounded_and_survives_reopen_without_rewriting() {
        let (ledger, reference) = fixture();
        let mut projector = interactive_event_projector();
        projector
            .project(&frame(0, "turn/start", json!({"turn":3})))
            .unwrap();
        let raw_start = start();
        let projected = projector.project(&raw_start).unwrap();
        let observed =
            super::super::dsh::observed_event_in(&ledger, &reference, &raw_start, &projected);
        assert_eq!(observed.payload["native_edit"]["path"], "src/合成.py");
        assert!(!observed.payload.to_string().contains("DO_NOT_STORE_ARGS"));
        ledger.append_session_event(&observed).unwrap();
        let checkpoint = projector.checkpoint("native-review").unwrap();
        let ledger = LocalRunLedger::new(ledger.path().to_path_buf());
        let mut resumed = interactive_event_projector();
        resumed.restore("native-review", &checkpoint).unwrap();
        let raw = result();
        let projected = resumed.project(&raw).unwrap();
        let upload = serde_json::to_value(&projected).unwrap();
        let observed = super::super::dsh::observed_event_in(&ledger, &reference, &raw, &projected);
        assert!(valid_review(&observed.payload["review"]));
        assert_eq!(
            observed.payload["review"]["fragments"],
            json!([{"old_text":"before","new_text":"after"}])
        );
        assert!(upload.get("review").is_none());
        assert!(!upload.to_string().contains("before"));
        assert!(!observed.payload.to_string().contains("DO_NOT_STORE_STDOUT"));
        let first = ledger.append_session_event(&observed).unwrap().unwrap();
        assert_eq!(
            first,
            ledger.append_session_event(&observed).unwrap().unwrap()
        );
        let legacy = super::super::dsh::observed_event(&raw, &projected);
        assert_eq!(
            first,
            ledger.append_session_event(&legacy).unwrap().unwrap()
        );
        let mut conflict = observed.clone();
        conflict.payload["review"]["fragments"][0]["new_text"] = json!("different");
        assert!(ledger
            .append_session_event(&conflict)
            .unwrap_err()
            .to_string()
            .contains("SESSION_EVENT_ID_CONFLICT"));
    }

    #[test]
    fn historical_rows_remain_exact_and_do_not_receive_backfilled_review() {
        let (ledger, reference) = fixture();
        let mut projector = interactive_event_projector();
        projector
            .project(&frame(0, "turn/start", json!({"turn":3})))
            .unwrap();
        let raw_start = start();
        let projected_start = projector.project(&raw_start).unwrap();
        let old_start = super::super::dsh::observed_event(&raw_start, &projected_start);
        let original = ledger.append_session_event(&old_start).unwrap().unwrap();
        let enriched =
            super::super::dsh::observed_event_in(&ledger, &reference, &raw_start, &projected_start);
        assert_eq!(
            ledger.append_session_event(&enriched).unwrap().unwrap(),
            original
        );
        let raw = result();
        let projected = projector.project(&raw).unwrap();
        let observed = super::super::dsh::observed_event_in(&ledger, &reference, &raw, &projected);
        assert!(observed.payload.get("review").is_none());
    }

    #[test]
    fn invalid_unpaired_cross_turn_and_outside_results_never_produce_review() {
        for mutation in 0..12 {
            let (ledger, reference) = fixture();
            let mut projector = interactive_event_projector();
            projector
                .project(&frame(0, "turn/start", json!({"turn":3})))
                .unwrap();
            let raw_start = start();
            let projected = projector.project(&raw_start).unwrap();
            let mut observed =
                super::super::dsh::observed_event_in(&ledger, &reference, &raw_start, &projected);
            if mutation == 10 {
                observed.payload["label"] = json!("mcp__edit");
            }
            if mutation == 11 {
                observed.turn_id = Some("turn-2".into());
            }
            if mutation != 0 {
                ledger.append_session_event(&observed).unwrap();
            }
            let mut raw = result();
            let data = &mut raw["event"]["data"];
            match mutation {
                1 => data["message"]["isError"] = json!(true),
                2 => {
                    data["message"].as_object_mut().unwrap().remove("isError");
                }
                3 => data["message"]["toolCallId"] = json!("wrong-call"),
                4 => data["turn"] = json!(4),
                5 => data["step"] = json!(8),
                6 => data["meta"]["path"] = json!("C:/outside/secret"),
                7 => data["meta"]["diffs"][0]["path"] = json!("../outside"),
                8 => data["error"] = json!({"kind":"failed"}),
                9 => data["meta"]["diffs"][0]["oldText"] = json!("bad\u{0}text"),
                _ => {}
            }
            let projected = projector.project(&raw).unwrap();
            let observed =
                super::super::dsh::observed_event_in(&ledger, &reference, &raw, &projected);
            if mutation == 1 {
                assert_eq!(
                    observed.payload["outcome"], "failed",
                    "native message error must not look successful"
                );
            }
            assert!(
                observed.payload.get("review").is_none(),
                "mutation {mutation}"
            );
        }
    }

    #[test]
    fn windows_scope_and_utf8_preview_are_explicit_without_hash_or_check_claims() {
        assert_eq!(
            relative_path("C:/fixture", "c:\\fixture\\src\\文.py").as_deref(),
            Some("src/文.py")
        );
        for path in [
            "C:/fixture-more/x",
            "C:/fixture/../x",
            "C:/fixture/x:stream",
            "C:/fixture/a/./b",
            "C:/fixture/x.",
            "//server/share/file",
        ] {
            assert!(relative_path("C:/fixture", path).is_none(), "{path}");
        }
        let (ledger, reference) = fixture();
        let mut projector = interactive_event_projector();
        projector
            .project(&frame(0, "turn/start", json!({"turn":3})))
            .unwrap();
        let raw_start = start();
        let projected = projector.project(&raw_start).unwrap();
        let start =
            super::super::dsh::observed_event_in(&ledger, &reference, &raw_start, &projected);
        ledger.append_session_event(&start).unwrap();
        let mut raw = result();
        raw["event"]["data"]["meta"]["diffs"][0]["oldText"] = json!("合".repeat(4000));
        let projected = projector.project(&raw).unwrap();
        let observed = super::super::dsh::observed_event_in(&ledger, &reference, &raw, &projected);
        let review = &observed.payload["review"];
        assert!(valid_review(review));
        assert_eq!(review["truncated"], true);
        assert!(review.get("check").is_none() && review.get("after_sha256").is_none());
        assert!(review["fragments"][0]["old_text"].as_str().unwrap().len() <= MAX_TEXT_BYTES);
    }

    #[test]
    fn corrected_native_error_accepts_legacy_replay_but_keeps_original_bytes() {
        let (ledger, reference) = fixture();
        let mut projector = interactive_event_projector();
        projector
            .project(&frame(0, "turn/start", json!({"turn":3})))
            .unwrap();
        let raw_start = start();
        projector.project(&raw_start).unwrap();
        let mut raw = result();
        raw["event"]["data"]["message"]["isError"] = json!(true);
        let projected = projector.project(&raw).unwrap();
        let corrected = super::super::dsh::observed_event_in(&ledger, &reference, &raw, &projected);
        assert_eq!(corrected.payload["outcome"], "failed");
        assert!(corrected.payload.get("review").is_none());
        let mut legacy = corrected.clone();
        legacy.payload["outcome"] = json!("succeeded");
        legacy
            .payload
            .as_object_mut()
            .unwrap()
            .remove("native_tool_error");
        let stored = ledger.append_session_event(&legacy).unwrap().unwrap();
        assert_eq!(
            stored,
            ledger.append_session_event(&corrected).unwrap().unwrap()
        );
        let mut conflict = corrected.clone();
        conflict.payload["label"] = json!("different");
        assert!(ledger.append_session_event(&conflict).is_err());
    }
}
