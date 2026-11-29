//! Frozen scheduled completion evidence. Recovery publishes this exact snapshot;
//! it never infers a successful delivery from a terminal status and live files.

use super::{MissionStatus, MissionView, TaskStatus};
use crate::development_checkpoint::{DevelopmentCheckpoint, IsolatedCheckpointOrigin};
use crate::scheduler::{authorization, candidate, scheduled_mission};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::path::{Path, PathBuf};

const SCHEMA: &str = "scheduled_mission_completion.v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Preparation {
    schema_version: String,
    checkpoint: DevelopmentCheckpoint,
    result: Value,
}

const DIFF_SCHEMA: &str = "scheduled_mission_diff.v1";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffArtifact {
    schema_version: String,
    artifact_id: String,
    artifact_type: String,
    name: String,
    uri: String,
    sha256: String,
    size_bytes: usize,
    occurrence_id: String,
    mission_id: String,
    plan_sha256: String,
    checkpoint_id: String,
    tree_digest: String,
    workspace_receipt_sha256: String,
    baseline_head: String,
    changed_paths: Vec<String>,
}

pub(crate) struct NativeCandidateOrigin {
    receipt: candidate::CandidateReceipt,
    receipt_sha256: String,
    storage: PathBuf,
    mission_id: String,
    pub project_id: String,
    pub target_id: String,
}

impl NativeCandidateOrigin {
    pub(crate) fn checkpoint_origin(&self) -> IsolatedCheckpointOrigin<'_> {
        IsolatedCheckpointOrigin {
            candidate: &self.receipt,
            storage: &self.storage,
            mission_id: &self.mission_id,
            project_id: &self.project_id,
            target_id: &self.target_id,
        }
    }
}

fn uses_native_candidate(mission: &MissionView) -> bool {
    mission.workspace.execution_mode == "native_tools"
        && mission
            .handoff
            .as_ref()
            .is_some_and(|handoff| handoff.source_client == "scheduler-candidate")
}

/// Resolve immutable handoff evidence. Runtime admission has its own live
/// authorization checks. Publishing an already verified result must not renew
/// execution authority, depend on expiry, or open another Mission transaction.
pub(crate) fn native_candidate_origin(
    mission: &MissionView,
) -> Result<Option<NativeCandidateOrigin>, Box<dyn Error>> {
    let Some(handoff) = mission
        .handoff
        .as_ref()
        .filter(|_| uses_native_candidate(mission))
    else {
        return Ok(None);
    };
    let binding = authorization::binding_snapshot(&handoff.source_reference)?
        .ok_or("native completion has no durable candidate binding")?;
    if binding.occurrence_id != handoff.source_reference
        || binding.mission_id != mission.mission_id
        || binding.candidate_root != mission.workspace.root
        || binding.plan_sha256.is_empty()
        || binding.plan_sha256 != mission.plan_sha256
        || !mission.confirmation.as_ref().is_some_and(|confirmation| {
            confirmation.plan_sha256 == mission.plan_sha256
                && confirmation.confirmed_by
                    == format!("schedule-authorization:{}", binding.authorization.id)
        })
    {
        return Err("native completion binding does not match the confirmed Mission".into());
    }
    let (project_id, target_id, source_root) =
        scheduled_mission::native_completion_target(mission, &binding)?;
    let storage = candidate::scheduled_storage_root();
    let receipt = candidate::completion_receipt(&storage, &binding, &source_root)?;
    let receipt_sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(&receipt)?));
    Ok(Some(NativeCandidateOrigin {
        receipt,
        receipt_sha256,
        storage,
        mission_id: binding.mission_id,
        project_id,
        target_id,
    }))
}

/// Compute the diff before persisting final verification evidence, while the
/// verifier still holds its runtime write lease. Recovery only reads this
/// exact artifact. The same content digest may be safely reused after a crash.
pub(crate) fn freeze_prepared_diff(
    mission: &MissionView,
    proof: &super::draft_workspace::PreparedWorkspace,
    checkpoint: &mut DevelopmentCheckpoint,
) -> Result<(), Box<dyn Error>> {
    super::draft_workspace::validate_prepared_workspace(mission, proof)?;
    let storage = super::draft_workspace::storage_root();
    freeze_diff(
        mission,
        IsolatedCheckpointOrigin {
            candidate: &proof.candidate,
            storage: &storage,
            mission_id: &proof.mission_id,
            project_id: &proof.target.project_id,
            target_id: &proof.target.workspace_id,
        },
        super::draft_workspace::prepared_workspace_sha256(proof)?,
        checkpoint,
    )
}

pub(crate) fn freeze_native_candidate_diff(
    mission: &MissionView,
    checkpoint: &mut DevelopmentCheckpoint,
) -> Result<(), Box<dyn Error>> {
    if let Some(origin) = native_candidate_origin(mission)? {
        freeze_diff(
            mission,
            origin.checkpoint_origin(),
            origin.receipt_sha256.clone(),
            checkpoint,
        )?;
    }
    Ok(())
}

fn freeze_diff(
    mission: &MissionView,
    origin: IsolatedCheckpointOrigin<'_>,
    receipt_sha256: String,
    checkpoint: &mut DevelopmentCheckpoint,
) -> Result<(), Box<dyn Error>> {
    if checkpoint.project_id != origin.project_id
        || checkpoint.target_id != origin.target_id
        || checkpoint.commit_sha != origin.candidate.baseline_head
        || checkpoint.created_by.client != "scheduler"
        || checkpoint.created_by.session_id != origin.mission_id
        || Path::new(&checkpoint.workspace_root).canonicalize()?
            != Path::new(&mission.workspace.root).canonicalize()?
        || !checkpoint.artifacts.is_empty()
    {
        return Err("cannot attach scheduled diff to a different checkpoint baseline".into());
    }
    crate::workspace_lease::validate_active(
        &checkpoint.created_by.lease_id,
        Path::new(&mission.workspace.root),
        "write",
    )?;
    let diff = candidate::freeze_mission_diff(
        origin.candidate,
        origin.storage,
        &checkpoint.tree_digest,
        |paths| validate_diff_paths(mission, paths),
    )?;
    checkpoint
        .artifacts
        .push(serde_json::to_value(DiffArtifact {
            schema_version: DIFF_SCHEMA.into(),
            artifact_id: format!("scheduled-diff-{}", diff.sha256),
            artifact_type: "git_patch".into(),
            name: "定时协作结果差异".into(),
            uri: diff.uri,
            sha256: diff.sha256,
            size_bytes: diff.size_bytes,
            occurrence_id: origin.candidate.occurrence_id.clone(),
            mission_id: mission.mission_id.clone(),
            plan_sha256: mission.plan_sha256.clone(),
            checkpoint_id: checkpoint.checkpoint_id.clone(),
            tree_digest: checkpoint.tree_digest.clone(),
            workspace_receipt_sha256: receipt_sha256,
            baseline_head: origin.candidate.baseline_head.clone(),
            changed_paths: diff.changed_paths,
        })?);
    Ok(())
}

fn validate_diff_paths(mission: &MissionView, paths: &[String]) -> Result<(), Box<dyn Error>> {
    let confirmation = mission
        .confirmation
        .as_ref()
        .filter(|value| value.plan_sha256 == mission.plan_sha256)
        .ok_or("scheduled diff requires confirmation of this plan")?;
    let allowed_writes = mission
        .tasks
        .iter()
        .filter(|task| {
            task.status == TaskStatus::Completed
                || (mission.status != MissionStatus::Completed
                    && task.status == TaskStatus::AwaitingVerification)
        })
        .flat_map(|task| task.spec.write_paths.iter())
        .cloned()
        .collect::<Vec<_>>();
    if !confirmation.approved_absolute_write_paths.is_empty() {
        return Err("scheduled diff cannot account for absolute write paths".into());
    }
    for path in paths {
        if !super::contract::path_allowed(path, &confirmation.approved_paths)
            || !super::contract::path_allowed(path, &allowed_writes)
        {
            return Err(format!(
                "scheduled diff contains a path outside verified write scope: {path}"
            )
            .into());
        }
    }
    Ok(())
}

/// Accepts the historically empty artifact field. Store must require a
/// matching proof digest for all newly completed prepared-workspace Missions.
pub(crate) fn validate_checkpoint_diff(
    mission: &MissionView,
    checkpoint: &DevelopmentCheckpoint,
) -> Result<Option<String>, Box<dyn Error>> {
    let [value] = checkpoint.artifacts.as_slice() else {
        if checkpoint.artifacts.is_empty() {
            return Ok(None);
        }
        return Err("scheduled checkpoint has invalid frozen diff count".into());
    };
    let diff: DiffArtifact = serde_json::from_value(value.clone())?;
    let valid_source = mission.handoff.as_ref().is_some_and(|handoff| {
        (handoff.source_client == "scheduler" || uses_native_candidate(mission))
            && handoff.source_reference == diff.occurrence_id
    });
    if !valid_source
        || diff.schema_version != DIFF_SCHEMA
        || diff.artifact_type != "git_patch"
        || diff.artifact_id != format!("scheduled-diff-{}", diff.sha256)
        || diff.name != "定时协作结果差异"
        || diff.mission_id != mission.mission_id
        || diff.plan_sha256 != mission.plan_sha256
        || diff.checkpoint_id != checkpoint.checkpoint_id
        || diff.tree_digest != checkpoint.tree_digest
        || diff.baseline_head != checkpoint.commit_sha
        || diff.changed_paths.is_empty() != (diff.size_bytes == 0)
    {
        return Err(
            "frozen scheduled diff does not match the verified Mission and checkpoint".into(),
        );
    }
    super::contract::require_sha256(&diff.workspace_receipt_sha256)?;
    validate_diff_paths(mission, &diff.changed_paths)?;
    let storage = if uses_native_candidate(mission) {
        let origin = native_candidate_origin(mission)?
            .ok_or("scheduled result is missing its native candidate receipt")?;
        if diff.workspace_receipt_sha256 != origin.receipt_sha256
            || checkpoint.target_id != origin.target_id
            || checkpoint.project_id != origin.project_id
            || checkpoint.commit_sha != origin.receipt.baseline_head
        {
            return Err("native result refers to a different frozen workspace receipt".into());
        }
        origin.storage
    } else {
        super::draft_workspace::storage_root()
    };
    candidate::validate_mission_diff(
        &storage,
        &diff.occurrence_id,
        &diff.uri,
        &diff.sha256,
        diff.size_bytes,
    )?;
    Ok(Some(diff.workspace_receipt_sha256))
}

pub(crate) fn is_scheduled(mission: &MissionView) -> bool {
    mission.handoff.as_ref().is_some_and(|handoff| {
        matches!(
            handoff.source_client.as_str(),
            "scheduler" | "scheduler-candidate"
        )
    })
}

/// Command labels in the checkpoint identify the independently verified tasks.
/// Actual outcomes remain linked by each task's immutable evidence references.
pub(crate) fn check_commands(mission: &MissionView, completing_task: &str) -> Vec<String> {
    let mut completed_by_repair = std::collections::BTreeSet::new();
    let mut current = completing_task;
    while !current.is_empty() && completed_by_repair.insert(current) {
        current = mission
            .tasks
            .iter()
            .find(|task| task.spec.id == current)
            .map(|task| task.spec.repair_of.as_str())
            .unwrap_or_default();
    }
    let mut checks = mission
        .tasks
        .iter()
        .filter(|task| {
            task.status == TaskStatus::Completed
                || completed_by_repair.contains(task.spec.id.as_str())
        })
        .flat_map(|task| task.spec.required_checks.iter().cloned())
        .map(|command| command.trim().to_string())
        .filter(|command| !command.is_empty())
        .collect::<Vec<_>>();
    checks.sort();
    checks.dedup();
    checks
}

/// Called inside the Mission's final verification transaction, after all task
/// updates. The event and Completed transition commit or roll back together.
pub(crate) fn prepare(
    mission: &MissionView,
    checkpoint: &DevelopmentCheckpoint,
) -> Result<Value, Box<dyn Error>> {
    let handoff = mission
        .handoff
        .as_ref()
        .filter(|_| is_scheduled(mission))
        .ok_or("scheduled completion requires a scheduler handoff")?;
    if mission.status != MissionStatus::Completed
        || !mission
            .tasks
            .iter()
            .any(|task| task.status == TaskStatus::Completed)
        || mission
            .tasks
            .iter()
            .any(|task| !matches!(task.status, TaskStatus::Completed | TaskStatus::Canceled))
        || checkpoint.project_id.trim().is_empty()
        || checkpoint.created_by.client != "scheduler"
        || checkpoint.created_by.session_id != mission.mission_id
        || checkpoint.created_by.lease_id.trim().is_empty()
        || Path::new(&checkpoint.workspace_root).canonicalize()?
            != Path::new(&mission.workspace.root).canonicalize()?
        || checkpoint.tests != check_commands(mission, "")
    {
        return Err("scheduled completion checkpoint does not match the verified Mission".into());
    }
    validate_checkpoint_diff(mission, checkpoint)?;
    let checks = mission
        .tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Completed)
        .map(|task| {
            // A repaired task keeps its original run identity. The accepted
            // descendant supplies the independent verification for its result.
            let mut accepted = task;
            let mut visited = std::collections::BTreeSet::new();
            while visited.insert(accepted.spec.id.as_str()) {
                let Some(repair) = mission.tasks.iter().find(|repair| {
                    repair.spec.repair_of == accepted.spec.id
                        && repair.status == TaskStatus::Completed
                        && repair.verification_passed == Some(true)
                        && repair.evidence_refs == task.evidence_refs
                }) else { break };
                accepted = repair;
            }
            if task.verification_passed != Some(true)
                || accepted.verification_passed != Some(true)
                || accepted.verification_run_id.is_empty()
            {
                return Err("scheduled completion checkpoint does not match the verified Mission");
            }
            Ok(json!({
                "task_id":task.spec.id, "required_checks":task.spec.required_checks,
                "verification_passed":accepted.verification_passed,
                "verified_by_task_id":accepted.spec.id,
                "verification_run_id":accepted.verification_run_id, "evidence_refs":task.evidence_refs,
            }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut evidence_refs = mission
        .tasks
        .iter()
        .flat_map(|task| task.evidence_refs.iter().cloned())
        .collect::<Vec<_>>();
    evidence_refs.sort();
    evidence_refs.dedup();
    let result = json!({
        "schema_version":"scheduled_mission_result.v1",
        "occurrence_id":handoff.source_reference, "mission_id":mission.mission_id,
        "mission_status":"completed", "plan_sha256":mission.plan_sha256,
        "checks":checks, "checkpoint":checkpoint, "artifacts":checkpoint.artifacts, "evidence_refs":evidence_refs,
    });
    Ok(serde_json::to_value(Preparation {
        schema_version: SCHEMA.into(),
        checkpoint: checkpoint.clone(),
        result,
    })?)
}

pub(crate) fn publish(
    mission: &MissionView,
    prepared: &Value,
    lease_id: &str,
) -> Result<Value, Box<dyn Error>> {
    validate_preparation(mission, prepared)?;
    let preparation: Preparation = serde_json::from_value(prepared.clone())?;
    let checkpoint =
        if let Some(receipt_sha) = validate_checkpoint_diff(mission, &preparation.checkpoint)? {
            if let Some(origin) = native_candidate_origin(mission)? {
                crate::development_checkpoint::publish_isolated(
                    &preparation.checkpoint,
                    lease_id,
                    origin.checkpoint_origin(),
                )?
            } else {
                let store = super::MissionStore::open_default()?;
                let proof = store
                    .require_confirmed_draft_workspace(mission)?
                    .ok_or("scheduled result is missing its prepared workspace receipt")?;
                if super::draft_workspace::prepared_workspace_sha256(&proof)? != receipt_sha {
                    return Err(
                        "scheduled result refers to a different prepared workspace receipt".into(),
                    );
                }
                crate::development_checkpoint::publish_isolated_mission(
                    &preparation.checkpoint,
                    lease_id,
                    &proof,
                )?
            }
        } else {
            crate::development_checkpoint::publish_prepared(&preparation.checkpoint, lease_id)?
        };
    let mut result = preparation.result;
    result["checkpoint"] = checkpoint["checkpoint"].clone();
    let mut artifacts = checkpoint["artifacts"]
        .as_array()
        .ok_or("development checkpoint did not publish an artifact")?
        .clone();
    artifacts.extend(preparation.checkpoint.artifacts);
    result["artifacts"] = Value::Array(artifacts);
    Ok(result)
}

pub(crate) fn validate_preparation(
    mission: &MissionView,
    prepared: &Value,
) -> Result<(), Box<dyn Error>> {
    let preparation: Preparation = serde_json::from_value(prepared.clone())?;
    if preparation.schema_version != SCHEMA
        || prepare(mission, &preparation.checkpoint)? != *prepared
    {
        return Err("scheduled completion preparation conflicts with the verified Mission".into());
    }
    Ok(())
}
