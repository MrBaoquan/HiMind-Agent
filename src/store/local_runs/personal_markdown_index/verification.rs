//! Regenerate and compare the fixed index under local file handles.

use super::*;
use crate::{
    agent_core_contracts::{LocalRunArtifact, LocalStepStatus},
    session_service::runtime::{read_selected_pinned_bytes, PinnedWorkspaceRead},
};

pub(in crate::store::local_runs) const VERIFY_STEP_ID: &str = "verify-index";
pub(in crate::store::local_runs) const VERIFY_WORKFLOW_ID: &str =
    "com.himind.workflow.personal-markdown-index-verification";
const FAILED: &str = "PERSONAL_INDEX_VERIFICATION_MISMATCH";
const MAX_RECEIPT_BYTES: usize = 8192;

pub(crate) mod export;

struct CheckedIndex {
    receipt: IndexReceipt,
    bytes: [Vec<u8>; 2],
}

enum IndexReadMode {
    Verification(LocalRunStatus),
    Export,
}

fn hold_read(
    pins: &mut Vec<PinnedWorkspaceRead>,
    root: &Path,
    filename: &str,
    max_bytes: usize,
) -> Outcome<Vec<u8>> {
    let read = read_selected_pinned_bytes(root, &root.join(filename), max_bytes)?;
    let bytes = read.bytes().to_vec();
    pins.push(read);
    Ok(bytes)
}

fn output(
    implementation_run_id: &str,
    host: &PinnedDirectory,
    prepared: &PreparedIndex,
) -> Outcome<PinnedDirectory> {
    let parent = index_output_parent(host, &prepared.source_root)?;
    let parent = pin_directory(&parent)?;
    pin_directory(
        &parent
            .path()
            .join(index_output_id(implementation_run_id, &prepared.grant)?),
    )
}

fn verify_published(
    pins: &mut Vec<PinnedWorkspaceRead>,
    output: &PinnedDirectory,
    expected: &PreparedIndex,
    ledger_artifacts: &[LocalRunArtifact],
) -> Outcome<CheckedIndex> {
    let receipt = index_receipt(expected);
    if ledger_artifacts.len() != 2
        || hold_read(pins, output.path(), "receipt.json", MAX_RECEIPT_BYTES)?
            != serde_json::to_vec(&receipt)?
    {
        return Err(FAILED.into());
    }
    let mut bytes = [Vec::new(), Vec::new()];
    for (slot, (expected, artifact_id, artifact_type, content)) in [
        (
            &receipt.artifacts[0],
            "index",
            "csv",
            expected.csv.as_bytes(),
        ),
        (
            &receipt.artifacts[1],
            "summary",
            "markdown",
            expected.summary.as_bytes(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let expected_path = output.path().join(&expected.relative_path);
        let matches = ledger_artifacts
            .iter()
            .filter(|artifact| {
                artifact.artifact_id == artifact_id
                    && artifact.artifact_type == artifact_type
                    && artifact.name == expected.relative_path
                    && Path::new(&artifact.uri) == expected_path
                    && artifact.sha256 == expected.sha256
                    && artifact.size_bytes == expected.size_bytes as u64
            })
            .count();
        if matches != 1 {
            return Err(FAILED.into());
        }
        bytes[slot] = hold_read(
            pins,
            output.path(),
            &expected.relative_path,
            expected.size_bytes,
        )?;
        if bytes[slot] != content {
            return Err(FAILED.into());
        }
    }
    Ok(CheckedIndex { receipt, bytes })
}

fn read_run(tx: &Transaction<'_>, run_id: &str) -> Outcome<LocalRun> {
    let json: String = tx.query_row(
        "SELECT payload_json FROM local_runs WHERE run_id=?1",
        [run_id],
        |row| row.get(0),
    )?;
    LocalRun::decode_persisted(&json)
}

pub(in crate::store::local_runs) struct VerificationIdentity<'a> {
    pub(in crate::store::local_runs) mission_id: &'a str,
    pub(in crate::store::local_runs) reviewed_plan: &'a str,
    pub(in crate::store::local_runs) implementation_run_id: &'a str,
    pub(in crate::store::local_runs) verifier_run_id: &'a str,
}

fn valid_verifier_run(run: &LocalRun, run_id: &str, phase: &LocalRunStatus) -> bool {
    let expected_step_status = if *phase == LocalRunStatus::Running {
        LocalStepStatus::Running
    } else {
        LocalStepStatus::Succeeded
    };
    run.run_id == run_id
        && run.status == *phase
        && run.steps.len() == 1
        && run.steps[0].step_id == VERIFY_STEP_ID
        && run.steps[0].status == expected_step_status
        && run.execution_plan.as_ref().is_some_and(|plan| {
            plan.workflow_id == VERIFY_WORKFLOW_ID
                && plan
                    .active_step_ids
                    .iter()
                    .map(String::as_str)
                    .eq([VERIFY_STEP_ID])
        })
}

impl LocalRunLedger {
    /// All read handles and the grant-writer fence stay live until the
    /// verification receipt has been consumed, including when Mission writes it.
    pub(in crate::store::local_runs) fn with_verified_index<T>(
        &self,
        missions: &MissionStore,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        identity: &VerificationIdentity<'_>,
        phase: LocalRunStatus,
        now: impl FnMut() -> i64,
        consume: impl FnOnce(IndexReceipt) -> Outcome<T>,
    ) -> Outcome<T> {
        self.with_checked_index(
            missions,
            owner,
            registry,
            identity,
            IndexReadMode::Verification(phase),
            now,
            |checked, _, _, _, _| consume(checked.receipt),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_checked_index<T>(
        &self,
        missions: &MissionStore,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        identity: &VerificationIdentity<'_>,
        mode: IndexReadMode,
        mut now: impl FnMut() -> i64,
        consume: impl FnOnce(
            CheckedIndex,
            &WorkspaceGrantRef,
            &Transaction<'_>,
            &LocalRun,
            &LocalRun,
        ) -> Outcome<T>,
    ) -> Outcome<T> {
        let VerificationIdentity {
            mission_id,
            reviewed_plan,
            implementation_run_id,
            verifier_run_id,
        } = *identity;
        for id in [mission_id, implementation_run_id, verifier_run_id] {
            require_identifier("A05_VERIFICATION_ID", id)?;
        }
        if implementation_run_id == verifier_run_id {
            return Err(FAILED.into());
        }
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (phase, mission_status, task_status) = match mode {
            IndexReadMode::Verification(phase) => (
                phase,
                MissionStatus::Active,
                TaskStatus::AwaitingVerification,
            ),
            IndexReadMode::Export => (
                LocalRunStatus::Succeeded,
                MissionStatus::Completed,
                TaskStatus::Completed,
            ),
        };
        let validate_mission = |mission: &MissionView| -> Outcome<()> {
            validate_index_confirmation(
                mission,
                reviewed_plan,
                implementation_run_id,
                task_status.clone(),
                mission_status.clone(),
            )?;
            if mission.tasks[0].verification_run_id != verifier_run_id
                || (task_status == TaskStatus::Completed
                    && mission.tasks[0].verification_passed != Some(true))
            {
                return Err(FAILED.into());
            }
            Ok(())
        };
        let mission = missions.get(mission_id)?;
        validate_mission(&mission)?;
        if task_status == TaskStatus::AwaitingVerification {
            missions.assert_verification_ownership(mission_id, TASK_ID, implementation_run_id)?;
        }
        let (record, source) = index_source(self, &tx, owner, registry, &mission, now())?;
        let implementation = read_run(&tx, implementation_run_id)?;
        let verifier = read_run(&tx, verifier_run_id)?;
        if implementation.run_id != implementation_run_id
            || implementation.status != LocalRunStatus::Succeeded
            || implementation.steps.len() != 1
            || implementation.steps[0].step_id != STEP_ID
            || implementation.steps[0].status != LocalStepStatus::Succeeded
            || implementation.execution_plan.as_ref().is_none_or(|plan| {
                plan.workflow_id != WORKFLOW_ID
                    || !plan
                        .active_step_ids
                        .iter()
                        .map(String::as_str)
                        .eq([STEP_ID])
            })
            || !valid_verifier_run(&verifier, verifier_run_id, &phase)
        {
            return Err(FAILED.into());
        }

        let endpoint = personal_endpoint_for_admission(&source);
        let root = pin_read_only_channel_workspace_grant_on(
            self,
            &tx,
            owner,
            &record.grant,
            &endpoint,
            source.instance_generation,
            registry,
            now(),
        )?;
        let mut pins = Vec::with_capacity(INPUT_PATHS.len() + 3);
        let expected = read_index_with(&record.grant, &root, |root, filename, max_bytes| {
            hold_read(&mut pins, root, filename, max_bytes)
        })?;
        let host = pin_directory(&crate::store::paths::agent_home())?;
        let output = output(implementation_run_id, &host, &expected)?;
        let checked = verify_published(&mut pins, &output, &expected, &implementation.artifacts)?;
        // The transaction serializes revocation/rebinding, and this also
        // checks expiration again after the files were opened.
        let grant_root = pin_read_only_channel_workspace_grant_on(
            self,
            &tx,
            owner,
            &record.grant,
            &endpoint,
            source.instance_generation,
            registry,
            now(),
        )?;
        if grant_root.path() != root.path() {
            return Err(FAILED.into());
        }
        validate_mission(&missions.get(mission_id)?)?;
        let result = consume(checked, &record.grant, &tx, &implementation, &verifier)?;
        tx.commit()?;
        drop(pins);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn contains_tampering(path: &Path, compare: impl FnOnce() -> Outcome<()>) -> Outcome<()> {
        let baseline = fs::read(path)?;
        let mut bytes = baseline.clone();
        bytes[0] ^= 1;
        fs::write(path, &bytes)?;
        let result = compare();
        assert!(result.is_err(), "tampering passed for {}", path.display());
        assert_eq!(
            fs::read(path)?,
            bytes,
            "verification must not rewrite bytes"
        );
        fs::write(path, baseline)?;
        Ok(())
    }

    #[test]
    fn a05_verifier_compares_exact_file_bytes_and_keeps_handles_pinned() -> Outcome<()> {
        let test_root = std::env::var_os("HIMIND_PROBE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let fixture = Scratch(test_root.join(format!(
            "himind-a05-verifier-{:016x}",
            rand::random::<u64>()
        )));
        fs::create_dir(&fixture.0).map_err(|error| format!("create verifier fixture: {error}"))?;
        let source = fixture.0.join("source");
        let host = fixture.0.join("host");
        fs::create_dir(&source)?;
        fs::create_dir(&host)?;
        for (offset, path) in INPUT_PATHS.iter().enumerate() {
            let n = offset + 1;
            fs::write(
                source.join(path),
                format!("---\ntitle: Index fixture {n}\ndate: 2026-01-0{n}\nmarker: fixture-{n}\n---\n正文 {n}\n"),
            )?;
        }
        fs::write(
            source.join("unrelated.md"),
            "not part of the six file scope",
        )?;
        let grant = WorkspaceGrantRef {
            grant_id: "grant-fixture".into(),
            revision: 1,
        };
        let host = pin_directory(&host)?;
        let source_dir = pin_directory(&source)?;
        let prepared = read_index(&grant, &source_dir)?;
        let (artifact_root, receipt) = publish_index(&host, "run-fixture", &prepared)
            .map_err(|error| format!("publish fixture artifacts: {error}"))?;
        let artifacts = receipt
            .artifacts
            .iter()
            .zip(["index", "summary"])
            .zip(["csv", "markdown"])
            .map(|((artifact, id), kind)| LocalRunArtifact {
                artifact_id: id.into(),
                artifact_type: kind.into(),
                name: artifact.relative_path.clone(),
                uri: artifact_root
                    .join(&artifact.relative_path)
                    .to_string_lossy()
                    .into_owned(),
                sha256: artifact.sha256.clone(),
                size_bytes: artifact.size_bytes as u64,
            })
            .collect::<Vec<_>>();
        assert!(output("run-other", &host, &prepared).is_err());
        let wrong_revision = WorkspaceGrantRef {
            grant_id: grant.grant_id.clone(),
            revision: 2,
        };
        assert!(output(
            "run-fixture",
            &host,
            &read_index(&wrong_revision, &source_dir)?
        )
        .is_err());
        let verify = |ledger_artifacts: &[LocalRunArtifact]| -> Outcome<()> {
            let mut pins = Vec::new();
            let fresh = read_index_with(&grant, &source_dir, |root, name, max| {
                hold_read(&mut pins, root, name, max)
            })?;
            let output = output("run-fixture", &host, &fresh)?;
            let verified = verify_published(&mut pins, &output, &fresh, ledger_artifacts)?;
            assert_eq!(verified.receipt.inputs.len(), 6);
            assert_eq!(verified.receipt.artifacts.len(), 2);
            assert_eq!(
                verified.bytes[0],
                fs::read(artifact_root.join("index.csv"))?
            );
            assert_eq!(
                verified.bytes[1],
                fs::read(artifact_root.join("summary.md"))?
            );
            assert_eq!(pins.len(), 9);
            assert!(fs::write(source.join(INPUT_PATHS[0]), "write must be denied").is_err());
            assert!(fs::write(artifact_root.join("summary.md"), "write must be denied").is_err());
            Ok(())
        };
        verify(&artifacts).map_err(|error| format!("verify untouched publication: {error}"))?;
        for path in ["index.csv", "summary.md", "receipt.json"] {
            contains_tampering(&artifact_root.join(path), || verify(&artifacts))?;
        }
        let input = source.join(INPUT_PATHS[0]);
        let baseline = fs::read(&input)?;
        let mut modified = baseline.clone();
        // A body change does not change rendered output. The historical
        // input hashes must still make the check fail.
        *modified.last_mut().unwrap() = b'X';
        fs::write(&input, &modified)?;
        assert!(verify(&artifacts).is_err());
        fs::write(&input, baseline)?;
        let mut fabricated = artifacts.clone();
        fabricated[0].uri = source.join(INPUT_PATHS[0]).to_string_lossy().into_owned();
        assert!(verify(&fabricated).is_err());
        let mut wrong_hash = artifacts.clone();
        wrong_hash[1].sha256 = "0".repeat(64);
        assert!(verify(&wrong_hash).is_err());
        assert!(verify(&artifacts[..1]).is_err());
        verify(&artifacts)?;
        Ok(())
    }
}
