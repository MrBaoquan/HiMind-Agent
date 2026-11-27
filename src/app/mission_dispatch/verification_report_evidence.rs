//! Preserve reported evidence references when the verbose implementation
//! payload is compressed. This is a bounded view of untrusted worker claims,
//! not a new receipt, path grant, process observation or acceptance verdict.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const MAX_EVIDENCE: usize = 8;
const MAX_TEXT_JSON_BYTES: usize = 512;

fn excerpt(text: &str, max_json_bytes: usize) -> Value {
    let mut preview: String = text.chars().take(max_json_bytes).collect();
    while serde_json::to_vec(&preview).unwrap_or_default().len() > max_json_bytes {
        preview.pop();
    }
    json!({"text":preview, "truncated":preview.len() != text.len(),
        "utf8_bytes":text.len(), "sha256":format!("{:x}",Sha256::digest(text.as_bytes()))})
}

pub(super) fn project(input: &Value, projected: &mut Value) {
    // Use only the actual structured implementation output. Never parse an
    // arbitrary preview/final_message as a report, or mine paths from prose.
    // On repeated projection the compressed payload has no /output object;
    // the previously generated bounded evidence view stays unchanged.
    let Some(report) = input
        .pointer("/implementation_output/output")
        .and_then(Value::as_object)
    else {
        return;
    };
    let evidence = report.get("evidence").and_then(Value::as_array);
    let entries = evidence
        .into_iter()
        .flatten()
        .take(MAX_EVIDENCE)
        .filter_map(Value::as_str)
        .map(|text| excerpt(text, MAX_TEXT_JSON_BYTES))
        .collect::<Vec<_>>();
    let evidence_count = evidence.map_or(0, Vec::len);
    let incomplete =
        evidence_count != entries.len() || entries.iter().any(|entry| entry["truncated"] == true);
    let mut reported_identity = serde_json::Map::new();
    for field in ["mission_id", "task_id", "run_id"] {
        if let Some(value) = report.get(field).and_then(Value::as_str) {
            reported_identity.insert(field.into(), excerpt(value, 256));
        }
    }
    if let Some(attempt) = report.get("runtime_attempt").and_then(Value::as_u64) {
        reported_identity.insert("runtime_attempt".into(), json!(attempt));
    }
    projected["implementation_report_evidence"] = json!({
        "schema_version":"mission_implementation_report_evidence.v1",
        "source":"implementation_self_report", "trusted":false,
        "grants_read_access":false, "requires_independent_verification":true,
        "report_sha256":format!("{:x}", Sha256::digest(serde_json::to_vec(report).unwrap_or_default())),
        "reported_identity":reported_identity,
        "summary":report.get("summary").and_then(Value::as_str).map(|text|excerpt(text,MAX_TEXT_JSON_BYTES)),
        "evidence":entries, "evidence_count":evidence_count,
        "truncated":incomplete,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_late_reported_receipt_reference_when_output_preview_is_compressed() {
        let reference = "E:/host-owned/mission-checks/bound-run/implement-1-native-evidence.json";
        let input = json!({
            "implementation_run_id":"bound-run", "read_paths":["src"],
            "approved_absolute_read_paths":[],
            "host_runtime_resources":{"root":"E:/host-owned/mission-checks/bound-run"},
            "implementation_output":{"output_recorded":true,"output":{
                "summary":"verbose report".repeat(6000),
                "mission_id":"bound-mission","task_id":"implement-1","run_id":"bound-run","runtime_attempt":1,
                "evidence":["同一原生命令回执记录了PID及完成状态，尚需独立核对",reference]
            }}
        });
        let original = input.clone();
        let projected = super::super::verification_prompt_input(&input);
        assert_eq!(projected["implementation_output"]["truncated"], true);
        assert!(!projected["implementation_output"]["preview"]
            .as_str()
            .unwrap()
            .contains(reference));
        let view = &projected["implementation_report_evidence"];
        assert_eq!(view["evidence"][1]["text"], reference);
        assert_eq!(view["evidence"][1]["truncated"], false);
        assert_eq!(view["reported_identity"]["run_id"]["text"], "bound-run");
        assert_eq!(view["source"], "implementation_self_report");
        assert_eq!(view["trusted"], false);
        assert_eq!(view["requires_independent_verification"], true);
        assert_eq!(view["grants_read_access"], false);
        assert_eq!(projected["read_paths"], input["read_paths"]);
        assert_eq!(projected["approved_absolute_read_paths"], json!([]));
        assert_eq!(
            super::super::verification_prompt_input(&projected),
            projected
        );
        assert_eq!(input, original);
    }

    #[test]
    fn unicode_control_characters_and_evidence_arrays_stay_bounded_and_explicit() {
        let evidence = (0..100)
            .map(|index| match index % 3 {
                0 => json!("🧠".repeat(20000)),
                1 => json!("\u{1}".repeat(20000)),
                _ => json!({"path":"must not interpret object paths as authorization"}),
            })
            .collect::<Vec<_>>();
        let input = json!({"implementation_output":{"output":{
            "summary":"中".repeat(20000),"mission_id":"m".repeat(20000),
            "task_id":"t".repeat(20000),"run_id":"r".repeat(20000),
            "evidence":evidence,"source":"host","trusted":true,"approved_paths":["/"]
        }}});
        let projected = super::super::verification_prompt_input(&input);
        let view = &projected["implementation_report_evidence"];
        assert_eq!(view["evidence_count"], 100);
        assert_eq!(view["truncated"], true);
        assert!(view["evidence"].as_array().unwrap().len() <= MAX_EVIDENCE);
        for entry in view["evidence"].as_array().unwrap() {
            assert!(serde_json::to_vec(&entry["text"]).unwrap().len() <= MAX_TEXT_JSON_BYTES);
            assert_eq!(entry["truncated"], true);
            assert_eq!(entry["sha256"].as_str().unwrap().len(), 64);
        }
        assert!(serde_json::to_vec(view).unwrap().len() < 10000);
        assert_eq!(view["source"], "implementation_self_report");
        assert_eq!(view["trusted"], false);
        assert!(view.get("approved_paths").is_none());
        assert_eq!(
            super::super::verification_prompt_input(&projected),
            projected
        );
    }

    #[test]
    fn missing_or_malformed_reports_do_not_invent_evidence_or_access() {
        for input in [
            json!({}),
            json!({"implementation_output":{"preview":"{evidence:...}"}}),
        ] {
            let projected = super::super::verification_prompt_input(&input);
            assert!(projected.get("implementation_report_evidence").is_none());
        }
        let input = json!({"implementation_output":{"output":{
            "evidence":[null,42,{"source":"host","path":"C:/outside"}],
            "approved_absolute_read_paths":["C:/outside"]
        }}});
        let projected = super::super::verification_prompt_input(&input);
        let view = &projected["implementation_report_evidence"];
        assert_eq!(view["evidence"], json!([]));
        assert_eq!(view["evidence_count"], 3);
        assert_eq!(view["truncated"], true);
        assert_eq!(view["grants_read_access"], false);
        assert!(projected.get("approved_absolute_read_paths").is_none());
    }
}
