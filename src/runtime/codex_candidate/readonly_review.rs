//! Retained persisted review-report transaction data.
//! There is no active native sender or recovery driver for this type.
use super::sparse_application::PinnedCandidate;
use super::sparse_edits::{self, DiskState, FrozenBatch};
use crate::store::local_runs::mission_proposals::MissionProposalBinding;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;

const INVALID: &str = "CODEX_MISSION_READONLY_REVIEW_INVALID";
const MAX_REPORT: usize = 64 * 1024;

/// Opaque completion with read-only file handles retained until original-run
/// commit. Parsing never grants an edit or a replacement native delivery.
pub(crate) struct ReadonlyReviewReport {
    binding: MissionProposalBinding,
    raw_answer: String,
    report: Value,
    packet_sha256: String,
    pins: PinnedCandidate,
    implementation: FrozenBatch,
}

impl ReadonlyReviewReport {
    pub(crate) fn binding(&self) -> &MissionProposalBinding {
        &self.binding
    }
    pub(crate) fn raw_answer(&self) -> &str {
        &self.raw_answer
    }
    pub(crate) fn report(&self) -> &Value {
        &self.report
    }
    pub(crate) fn packet_sha256(&self) -> &str {
        &self.packet_sha256
    }
    pub(crate) fn verify_pinned_target(&mut self) -> Result<(), Box<dyn Error>> {
        if self.implementation.classify(&self.pins.current_bytes()?) != DiskState::Target {
            return Err("CODEX_MISSION_READONLY_REVIEW_TARGET_CHANGED".into());
        }
        Ok(())
    }
}

/// Transaction-test fixture only. The caller supplies fixture bytes and seals
/// its own simulated receipt; this is not evidence of a native request. Real
/// read-only pins still protect the exact frozen target during commit tests.
#[cfg(test)]
pub(crate) fn test_report(
    candidate: &Path,
    source: &Path,
    binding: MissionProposalBinding,
    raw_answer: String,
    implementation: FrozenBatch,
) -> Result<ReadonlyReviewReport, Box<dyn Error>> {
    binding.require_readonly_review()?;
    let packet_sha256 = binding
        .readonly_review_packet_sha256
        .clone()
        .ok_or(INVALID)?;
    if raw_answer.is_empty() || raw_answer.len() > MAX_REPORT {
        return Err(INVALID.into());
    }
    let _: WireReport = serde_json::from_str(&raw_answer)?;
    let report = serde_json::from_str(&raw_answer)?;
    let recipe: Value = serde_json::from_str(&implementation.encode_receipt().ok_or(INVALID)?)?;
    let paths = recipe["files"]
        .as_array()
        .ok_or(INVALID)?
        .iter()
        .map(|file| file["path"].as_str().map(str::to_owned).ok_or(INVALID))
        .collect::<Result<Vec<_>, _>>()?;
    let paths = exact_paths(&paths)?;
    let pins = PinnedCandidate::open(candidate, source, paths.iter().map(String::as_str), false)?;
    let mut result = ReadonlyReviewReport {
        binding,
        raw_answer,
        report,
        packet_sha256,
        pins,
        implementation,
    };
    result.verify_pinned_target()?;
    Ok(result)
}

fn exact_paths(paths: &[String]) -> Result<Vec<String>, Box<dyn Error>> {
    let unique: BTreeSet<_> = paths.iter().cloned().collect();
    if unique.is_empty()
        || unique.len() != paths.len()
        || unique.len() > sparse_edits::MAX_FILES
        || unique.iter().any(|path| !sparse_edits::valid_path(path))
    {
        return Err(INVALID.into());
    }
    Ok(unique.into_iter().collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReport {
    passed: bool,
    verified_task_ids: Vec<String>,
    plan_sha256: String,
    candidate: WireCandidate,
    checks: Vec<WireCheck>,
    reasons: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireCandidate {
    candidate_id: String,
    commit_sha: String,
    tree_digest: String,
    status_digest: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireCheck {
    command: String,
    exit_code: i32,
    detail: String,
}

fn validate_report(
    raw: &str,
    task: &str,
    plan: &str,
    candidate: &Value,
    checks: &Value,
) -> Result<Value, Box<dyn Error>> {
    if raw.is_empty() || raw.len() > MAX_REPORT {
        return Err(INVALID.into());
    }
    let wire: WireReport = serde_json::from_str(raw)?;
    let value: Value = serde_json::from_str(raw)?;
    let expected = json!({"candidate_id":candidate["candidate_id"],"commit_sha":candidate["commit_sha"],
        "tree_digest":candidate["tree_digest"],"status_digest":candidate["status_digest"]});
    if wire.plan_sha256 != plan
        || value["candidate"] != expected
        || value["checks"] != project_host_checks(checks)?
        || wire.verified_task_ids.iter().any(|id| id != task)
        || wire.verified_task_ids.len() > 1
        || (wire.passed && (wire.verified_task_ids.len() != 1 || wire.verified_task_ids[0] != task))
        || wire.reasons.len() > 32
        || wire.reasons.iter().any(|reason| reason.len() > 4096)
        || (wire.passed && wire.checks.iter().any(|check| check.exit_code != 0))
    {
        return Err(INVALID.into());
    }
    // Retain the real reviewer verdict. Passing host checks never constructs or
    // upgrades passed=true; negative reports remain negative native evidence.
    let _ = (
        &wire.candidate.candidate_id,
        &wire.candidate.commit_sha,
        &wire.candidate.tree_digest,
        &wire.candidate.status_digest,
        wire.checks
            .iter()
            .map(|check| (&check.command, &check.detail))
            .count(),
    );
    Ok(value)
}

fn project_host_checks(checks: &Value) -> Result<Value, Box<dyn Error>> {
    let checks: Vec<crate::mission::HostCheck> = serde_json::from_value(checks.clone())?;
    if checks.is_empty() {
        return Err(INVALID.into());
    }
    Ok(Value::Array(
        checks
            .into_iter()
            .map(|check| {
                json!({"command":check.command,"exit_code":check.exit_code,
        "detail":format!("source=host; output_sha256={}",check.output_sha256)})
            })
            .collect(),
    ))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn candidate() -> Value {
        json!({"candidate_id":"c","commit_sha":"head","tree_digest":"tree","status_digest":"status"})
    }
    fn checks() -> Value {
        json!([{"command":"host check","exit_code":0,"output_sha256":"a".repeat(64),"test_summary":"original host evidence","elapsed_ms":1,"error":""}])
    }
    fn report(passed: bool) -> Value {
        json!({"passed":passed,"verified_task_ids":["task"],"plan_sha256":"plan", "candidate":candidate(),"checks":project_host_checks(&checks()).unwrap(),"reasons":if passed{vec![]}else{vec!["animation remains static"]}})
    }
    #[test]
    fn readonly_review_preserves_negative_verdict_and_exact_original_raw_bytes() {
        let raw = format!("  {}\n", report(false));
        let parsed = validate_report(&raw, "task", "plan", &candidate(), &checks()).unwrap();
        assert_eq!(parsed["passed"], false);
        assert_ne!(raw, serde_json::to_string(&parsed).unwrap());
        assert_eq!(raw.as_bytes().first(), Some(&b' '));
    }
    #[test]
    fn readonly_review_rejects_fabricated_checks_wrong_plan_candidate_and_other_task() {
        for key in ["candidate", "checks", "plan_sha256", "verified_task_ids"] {
            let mut invalid = report(true);
            invalid[key] = json!("foreign");
            assert!(validate_report(
                &invalid.to_string(),
                "task",
                "plan",
                &candidate(),
                &checks()
            )
            .is_err());
        }
        let mut fake = report(true);
        fake["checks"][0]["detail"] = json!("invented run");
        assert!(
            validate_report(&fake.to_string(), "task", "plan", &candidate(), &checks()).is_err()
        );
    }
    #[test]
    fn readonly_review_never_constructs_success_from_host_checks_alone() {
        assert!(validate_report(
            &checks().to_string(),
            "task",
            "plan",
            &candidate(),
            &checks()
        )
        .is_err());
        let mut failed_checks = checks();
        failed_checks[0]["exit_code"] = json!(1);
        let mut contradictory = report(true);
        contradictory["checks"] = project_host_checks(&failed_checks).unwrap();
        assert!(validate_report(
            &contradictory.to_string(),
            "task",
            "plan",
            &candidate(),
            &failed_checks
        )
        .is_err());
        contradictory["passed"] = json!(false);
        assert!(validate_report(
            &contradictory.to_string(),
            "task",
            "plan",
            &candidate(),
            &failed_checks
        )
        .is_ok());
    }
    #[test]
    fn readonly_review_packet_requires_exact_approved_paths() {
        for paths in [
            vec![],
            vec!["src/x".into(), "src/x".into()],
            vec!["../x".into()],
            vec!["src/**".into()],
        ] {
            assert!(exact_paths(&paths).is_err());
        }
        assert_eq!(exact_paths(&["src/x.rs".into()]).unwrap(), ["src/x.rs"]);
    }
}
