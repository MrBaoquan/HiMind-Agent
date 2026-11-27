//! Durable admission for the host commands that precede a Mission reviewer.

use std::error::Error;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::mission::HostCheck;
use crate::store::atomic_file;

const SCHEMA: &str = "mission_host_checks.v1";
const INTEGRITY_CHECK: &str = "host:candidate-integrity";

#[derive(Serialize)]
pub(crate) struct ReviewScope<'a> {
    pub request_id: &'a str,
    pub mission_id: &'a str,
    pub task_id: &'a str,
    pub implementation_run_id: &'a str,
    pub plan_sha256: &'a str,
    pub workspace_root: &'a str,
    pub required_checks: &'a [String],
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Preparation {
    pub checks: Vec<HostCheck>,
    pub host_check_boundary: Value,
    pub host_runtime_resources: Value,
}

pub(crate) enum Admission {
    Start(Attempt),
    Reuse(Preparation),
    NeedsAttention(&'static str),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: String,
    scope: Value,
    before: Candidate,
    completed: Option<Completed>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Candidate {
    identity: Value,
    snapshot_sha256: String,
}

impl Candidate {
    fn from_snapshot(snapshot: &Value) -> Result<Self, Box<dyn Error>> {
        let identity = snapshot
            .get("candidate")
            .filter(|identity| {
                [
                    "candidate_id",
                    "workspace_root",
                    "tree_digest",
                    "status_digest",
                ]
                .iter()
                .all(|key| {
                    identity[*key]
                        .as_str()
                        .is_some_and(|value| !value.is_empty())
                })
            })
            .ok_or("Host checks require a complete candidate identity")?;
        if !snapshot.get("files").is_some_and(Value::is_object) {
            return Err("Host checks require a candidate file manifest".into());
        }
        Ok(Self {
            identity: identity.clone(),
            snapshot_sha256: crate::mission::schedule_authorization::sha256(snapshot)?,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Completed {
    after: Candidate,
    preparation: Preparation,
}

pub(crate) struct Attempt {
    path: PathBuf,
    record: Record,
    _lock: atomic_file::AtomicFileLock,
}

pub(crate) fn begin(
    scope: &ReviewScope<'_>,
    current_candidate: &Value,
) -> Result<Admission, Box<dyn Error>> {
    begin_in(
        &crate::store::paths::agent_home().join("mission-host-checks"),
        scope,
        current_candidate,
        false,
    )
}

/// Pass legacy_preparation=true when an older dispatcher already recorded this
/// review's preparation with no durable check receipt.
pub(crate) fn begin_with_legacy_history(
    scope: &ReviewScope<'_>,
    current_candidate: &Value,
    legacy_preparation: bool,
) -> Result<Admission, Box<dyn Error>> {
    if !legacy_preparation {
        return begin(scope, current_candidate);
    }
    begin_in(
        &crate::store::paths::agent_home().join("mission-host-checks"),
        scope,
        current_candidate,
        true,
    )
}

fn begin_in(
    directory: &Path,
    scope: &ReviewScope<'_>,
    current_candidate: &Value,
    legacy_preparation: bool,
) -> Result<Admission, Box<dyn Error>> {
    if scope.request_id.trim().is_empty() {
        return Err("Host checks require a stable review request ID".into());
    }
    let required_checks = scope.required_checks;
    let key = Sha256::digest(scope.request_id.as_bytes());
    let path = directory.join(format!("{key:x}.json"));
    let candidate = Candidate::from_snapshot(current_candidate)?;
    let scope = serde_json::to_value(scope)?;
    let lock = atomic_file::lock(&path)?;
    let existing = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(bytes) = existing {
        let Ok(record) = serde_json::from_slice::<Record>(&bytes) else {
            return Ok(Admission::NeedsAttention(
                "宿主检查收据无法读取，已保留原尝试",
            ));
        };
        if record.schema != SCHEMA || record.scope != scope {
            return Ok(Admission::NeedsAttention("宿主检查收据与原复核合同不匹配"));
        }
        let Some(completed) = record.completed else {
            return Ok(Admission::NeedsAttention(
                "上次宿主检查可能已经执行，缺少完整收据，需要人工核对",
            ));
        };
        if completed.after != candidate
            || validate_preparation(
                required_checks,
                &record.before,
                &completed.after,
                &completed.preparation,
            )
            .is_err()
        {
            return Ok(Admission::NeedsAttention(
                "宿主检查收据与当前候选或检查结果不匹配",
            ));
        }
        return Ok(Admission::Reuse(completed.preparation));
    }
    if legacy_preparation {
        return Ok(Admission::NeedsAttention(
            "旧版本已开始准备本次宿主检查，缺少完整收据，需要人工核对",
        ));
    }
    let record = Record {
        schema: SCHEMA.into(),
        scope,
        before: candidate,
        completed: None,
    };
    atomic_file::write_without_backup(&path, &serde_json::to_vec(&record)?)?;
    Ok(Admission::Start(Attempt {
        path,
        record,
        _lock: lock,
    }))
}

impl Attempt {
    pub(crate) fn complete(
        mut self,
        post_check: &Value,
        preparation: Preparation,
    ) -> Result<Preparation, Box<dyn Error>> {
        let after = Candidate::from_snapshot(post_check)?;
        let required_checks =
            serde_json::from_value::<Vec<String>>(self.record.scope["required_checks"].clone())?;
        validate_preparation(&required_checks, &self.record.before, &after, &preparation)?;
        self.record.completed = Some(Completed { after, preparation });
        atomic_file::write_without_backup(&self.path, &serde_json::to_vec(&self.record)?)?;
        Ok(self.record.completed.take().unwrap().preparation)
    }
}

fn validate_preparation(
    required_checks: &[String],
    before: &Candidate,
    after: &Candidate,
    preparation: &Preparation,
) -> Result<(), Box<dyn Error>> {
    let unchanged = before == after;
    let boundary = &preparation.host_check_boundary;
    if boundary.get("before") != Some(&before.identity)
        || boundary.get("after") != Some(&after.identity)
        || boundary["matches"].as_bool() != Some(unchanged)
    {
        return Err("Host check result is missing its actual candidate comparison".into());
    }
    let checks = &preparation.checks;
    let (originals, guard) = if unchanged {
        (checks.as_slice(), None)
    } else {
        let (guard, originals) = checks
            .split_last()
            .ok_or("Host checks changed the candidate without recording an integrity failure")?;
        (originals, Some(guard))
    };
    if !originals
        .iter()
        .map(|check| check.command.as_str())
        .eq(required_checks.iter().map(String::as_str))
        || guard.is_some_and(|check| check.command != INTEGRITY_CHECK || check.exit_code == 0)
    {
        return Err("Host check receipt does not cover the confirmed command list".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn scope(checks: &[String]) -> ReviewScope<'_> {
        ReviewScope {
            request_id: "mission_sample_task_verify",
            mission_id: "sample",
            task_id: "task",
            implementation_run_id: "workflow_run_mission_sample_task",
            plan_sha256: "fixed-plan",
            workspace_root: "S:/repository",
            required_checks: checks,
        }
    }

    fn candidate(version: &str) -> Value {
        json!({
            "candidate": {
                "candidate_id": version, "workspace_root": "S:/repository",
                "tree_digest": version, "status_digest": "tracked-paths"
            },
            "files": {"src/entry.rs":version}
        })
    }

    fn check(command: &str, code: i32) -> HostCheck {
        HostCheck {
            command: command.into(),
            exit_code: code,
            output_sha256: "output-hash".into(),
            test_summary: "test result".into(),
            elapsed_ms: 1,
            error: String::new(),
        }
    }

    fn test_directory() -> PathBuf {
        std::env::temp_dir().join(format!(
            "himind-host-check-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ))
    }

    #[test]
    fn interrupted_host_checks_are_not_replayed_before_reviewer_start() {
        let directory = test_directory();
        let output = crate::runtime::process::hidden_command(std::env::current_exe().unwrap())
            .args([
                "app::mission_host_checks::tests::host_check_interruption_worker",
                "--exact",
                "--ignored",
            ])
            .env("HIMIND_TEST_HOST_CHECK_INTERRUPTION_DIRECTORY", &directory)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(86));
        assert_eq!(fs::read(directory.join("side-effect")).unwrap(), b"x");

        let commands = ["node --test".into()];
        for _ in 0..2 {
            assert!(matches!(
                begin_in(&directory, &scope(&commands), &candidate("before"), false).unwrap(),
                Admission::NeedsAttention(_)
            ));
        }
        assert_eq!(fs::read(directory.join("side-effect")).unwrap(), b"x");
    }

    #[test]
    #[ignore = "spawned by interrupted_host_checks_are_not_replayed_before_reviewer_start"]
    fn host_check_interruption_worker() {
        let directory = PathBuf::from(
            std::env::var_os("HIMIND_TEST_HOST_CHECK_INTERRUPTION_DIRECTORY").unwrap(),
        );
        let commands = ["node --test".into()];
        let Admission::Start(_attempt) =
            begin_in(&directory, &scope(&commands), &candidate("before"), false).unwrap()
        else {
            panic!("fresh review should admit host checks");
        };
        let mut side_effect = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("side-effect"))
            .unwrap();
        side_effect.write_all(b"x").unwrap();
        side_effect.sync_all().unwrap();
        std::process::exit(86);
    }

    #[test]
    fn completed_check_receipt_reuses_its_frozen_failed_boundary() {
        let directory = test_directory();
        let commands = ["node --test".into()];
        let scope = scope(&commands);
        let before = candidate("before");
        let after = candidate("mutated");
        let Admission::Start(attempt) = begin_in(&directory, &scope, &before, false).unwrap()
        else {
            panic!("fresh review should admit host checks");
        };
        attempt
            .complete(
                &after,
                Preparation {
                    checks: vec![check(&commands[0], 0), check(INTEGRITY_CHECK, 1)],
                    host_check_boundary: json!({
                        "before": before["candidate"], "after": after["candidate"], "matches":false
                    }),
                    host_runtime_resources: json!({"source":"host"}),
                },
            )
            .unwrap();
        let Admission::Reuse(preparation) = begin_in(&directory, &scope, &after, true).unwrap()
        else {
            panic!("matching post-check candidate should use the complete receipt");
        };
        assert_eq!(preparation.checks[1].exit_code, 1);
        assert_eq!(preparation.host_check_boundary["matches"], false);
        assert!(matches!(
            begin_in(&directory, &scope, &before, false).unwrap(),
            Admission::NeedsAttention(_)
        ));
        assert!(matches!(
            begin_in(
                &directory,
                &ReviewScope {
                    plan_sha256: "another-plan",
                    ..scope
                },
                &after,
                false,
            )
            .unwrap(),
            Admission::NeedsAttention(_)
        ));
    }

    #[test]
    fn legacy_preparation_without_receipt_requires_manual_reconciliation() {
        let commands = ["node --test".into()];
        assert!(matches!(
            begin_in(
                &test_directory(),
                &scope(&commands),
                &candidate("before"),
                true
            )
            .unwrap(),
            Admission::NeedsAttention(_)
        ));
    }
}
