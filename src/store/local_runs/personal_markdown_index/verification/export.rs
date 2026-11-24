//! Return a byte snapshot of both verified A05 deliverables to the local host.

use super::*;
use crate::{
    agent_core_contracts::{InteractionEnvelope, InteractionSource, InteractionTransport},
    mission::MissionEvent,
    store::local_runs::personal_index_workflow::{
        exact_package, task, valid_scope, verification::VERIFY_PROVIDER, EXECUTOR,
    },
    workflow::WorkflowStore,
};
use serde_json::{json, Value};

const UNAVAILABLE: &str = "PERSONAL_INDEX_VERIFIED_ARTIFACTS_UNAVAILABLE";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PersonalIndexArtifactKind {
    CsvIndex,
    MarkdownSummary,
}

pub(crate) struct VerifiedPersonalIndexArtifact {
    pub(crate) kind: PersonalIndexArtifactKind,
    pub(crate) artifact_ref: String,
    pub(crate) sha256: String,
    pub(crate) bytes: Vec<u8>,
}

#[derive(PartialEq, Eq)]
struct Proof {
    host_event_id: String,
    completion_event_id: String,
    report: Value,
}

fn proof(mission: &MissionView, events: &[MissionEvent]) -> Outcome<Proof> {
    let [current] = mission.tasks.as_slice() else {
        return Err(UNAVAILABLE.into());
    };
    if mission.status != MissionStatus::Completed
        || current.status != TaskStatus::Completed
        || current.verification_passed != Some(true)
        || current.spec.id != TASK_ID
        || current.attempt_run_id != format!("workflow_run_personal_index_{}", mission.mission_id)
        || current.verification_run_id
            != format!("workflow_run_verify_personal_index_{}", mission.mission_id)
    {
        return Err(UNAVAILABLE.into());
    }
    let event = |event_type: &str| {
        events
            .iter()
            .filter(|event| {
                event.event_type == event_type
                    && event.mission_id == mission.mission_id
                    && event.task_id == TASK_ID
            })
            .max_by_key(|event| event.sequence)
    };
    let checked = event("host_verification_checked").ok_or(UNAVAILABLE)?;
    let completed = event("task_completed").ok_or(UNAVAILABLE)?;
    for event in [checked, completed] {
        if event.payload["implementation_run_id"] != current.attempt_run_id
            || event.payload["verification_run_id"] != current.verification_run_id
            || event.payload["passed"] != true
        {
            return Err(UNAVAILABLE.into());
        }
    }
    if checked.payload["plan_sha256"] != mission.plan_sha256
        || !checked.payload["reviewer_output"].is_object()
        || checked.sequence >= completed.sequence
        || completed.payload["evidence_refs"] != json!(current.evidence_refs)
        || !current
            .evidence_refs
            .contains(&format!("mission-event:{}", checked.event_id))
        || !current
            .evidence_refs
            .contains(&format!("local-run:{}", current.verification_run_id))
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(Proof {
        host_event_id: checked.event_id.clone(),
        completion_event_id: completed.event_id.clone(),
        report: checked.payload["reviewer_output"].clone(),
    })
}

fn check_run(
    tx: &Transaction<'_>,
    owner: &LocalChannelIdentity,
    run: &LocalRun,
    request_id: &str,
    workflow_id: &str,
    provider: &str,
    pin_digest: &str,
    expected_input: &Value,
) -> Outcome<()> {
    if run.source != InteractionSource::Workflow
        || run.transport != InteractionTransport::Local
        || run.runtime_provider != provider
        || run.interaction_id != format!("workflow_int_{request_id}")
    {
        return Err(UNAVAILABLE.into());
    }
    let raw: String = tx.query_row(
        "SELECT payload_json FROM local_interactions WHERE interaction_id=?1",
        [&run.interaction_id],
        |row| row.get(0),
    )?;
    let interaction = InteractionEnvelope::decode_persisted(&raw)?;
    if interaction.interaction_id != run.interaction_id
        || interaction.source != InteractionSource::Workflow
        || interaction.transport != InteractionTransport::Local
        || interaction.agent_id != owner.installation_id
        || interaction.correlation_id != request_id
        || interaction.idempotency_key != format!("workflow:{workflow_id}:{request_id}")
        || interaction.runtime_hint != provider
        || interaction
            .business_context
            .pointer("/workflow/id")
            .and_then(Value::as_str)
            != Some(workflow_id)
        || interaction
            .business_context
            .pointer("/workflow/package_digest")
            .and_then(Value::as_str)
            != Some(pin_digest)
        || interaction.business_context.get("input") != Some(expected_input)
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(())
}

fn artifact_ref(
    identity: &VerificationIdentity<'_>,
    grant: &WorkspaceGrantRef,
    filename: &str,
    sha256: &str,
) -> Outcome<String> {
    let identity = serde_json::to_vec(&(
        "himind.personal-index-artifact.v1",
        identity.mission_id,
        identity.reviewed_plan,
        identity.implementation_run_id,
        identity.verifier_run_id,
        &grant.grant_id,
        grant.revision,
        filename,
        sha256,
    ))?;
    Ok(format!("pa_{:x}", Sha256::digest(identity)))
}

impl LocalRunLedger {
    /// Only trusted local host code calls this accessor. The result owns the two
    /// exact byte snapshots. File handles are released as the call returns.
    pub(crate) fn read_verified_personal_markdown_index(
        &self,
        missions: &MissionStore,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        mission_id: &str,
    ) -> Outcome<[VerifiedPersonalIndexArtifact; 2]> {
        self.read_verified_index_inner(missions, owner, registry, mission_id)
            .map_err(|_| UNAVAILABLE.into())
    }

    fn read_verified_index_inner(
        &self,
        missions: &MissionStore,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        mission_id: &str,
    ) -> Outcome<[VerifiedPersonalIndexArtifact; 2]> {
        require_identifier("MISSION_ID", mission_id)?;
        let (mission, events) = missions.executor_handoff_context(mission_id)?;
        let initial = proof(&mission, &events)?;
        let [current] = mission.tasks.as_slice() else {
            return Err(UNAVAILABLE.into());
        };
        if mission.mission_id != mission_id
            || current.spec != task()
            || !valid_scope(&mission.workspace)
            || mission.assignment.is_some()
        {
            return Err(UNAVAILABLE.into());
        }
        let pin = mission.workflow.as_ref().ok_or(UNAVAILABLE)?;
        exact_package(&WorkflowStore::open_default_read_only()?, pin)?;
        let identity = VerificationIdentity {
            mission_id,
            reviewed_plan: &mission.plan_sha256,
            implementation_run_id: &current.attempt_run_id,
            verifier_run_id: &current.verification_run_id,
        };
        self.with_checked_index(
            missions,
            owner,
            registry,
            &identity,
            IndexReadMode::Export,
            || chrono::Utc::now().timestamp(),
            |checked, grant, tx, implementation, verifier| {
                let implementation_request = format!("personal_index_{mission_id}");
                let verifier_request = format!("verify_personal_index_{mission_id}");
                let input =
                    json!({"mission_id": mission_id, "plan_sha256": identity.reviewed_plan});
                check_run(
                    tx,
                    owner,
                    implementation,
                    &implementation_request,
                    WORKFLOW_ID,
                    EXECUTOR,
                    &pin.workflow_sha256,
                    &input,
                )?;
                let verifier_input = json!({
                    "mission_id": mission_id, "plan_sha256": identity.reviewed_plan,
                    "implementation_run_id": identity.implementation_run_id,
                });
                check_run(
                    tx,
                    owner,
                    verifier,
                    &verifier_request,
                    VERIFY_WORKFLOW_ID,
                    VERIFY_PROVIDER,
                    "",
                    &verifier_input,
                )?;
                let (current_mission, current_events) =
                    missions.executor_handoff_context(mission_id)?;
                if current_mission != mission
                    || proof(&current_mission, &current_events)? != initial
                    || serde_json::to_value(&checked.receipt)? != initial.report
                {
                    return Err(UNAVAILABLE.into());
                }
                let [index, summary] = checked.receipt.artifacts;
                let [index_bytes, summary_bytes] = checked.bytes;
                let build =
                    |kind, fact: FileFact, bytes| -> Outcome<VerifiedPersonalIndexArtifact> {
                        let artifact_ref =
                            artifact_ref(&identity, grant, &fact.relative_path, &fact.sha256)?;
                        Ok(VerifiedPersonalIndexArtifact {
                            kind,
                            artifact_ref,
                            sha256: fact.sha256,
                            bytes,
                        })
                    };
                Ok([
                    build(PersonalIndexArtifactKind::CsvIndex, index, index_bytes)?,
                    build(
                        PersonalIndexArtifactKind::MarkdownSummary,
                        summary,
                        summary_bytes,
                    )?,
                ])
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a05_export_proof_binds_both_runs_and_the_frozen_host_verdict() -> Outcome<()> {
        let mut mission = serde_json::from_value::<MissionView>(json!({
            "schema_version": "mission.v1",
            "mission_id": "mission-fixture",
            "title": "A05",
            "objective": "A05",
            "status": "completed",
            "workspace": { "root": "C:/fixture" },
            "acceptance_criteria": [],
            "plan_revision": 1,
            "plan_sha256": "plan-fixture",
            "plan_summary": "A05",
            "required_acceptance": [],
            "tasks": [{
                "spec": task(),
                "status": "completed",
                "attempt_run_id": "workflow_run_personal_index_mission-fixture",
                "verification_run_id": "workflow_run_verify_personal_index_mission-fixture",
                "verification_passed": true,
                "evidence_refs": [
                    "local-run:workflow_run_verify_personal_index_mission-fixture",
                    "mission-event:mission-fixture:3",
                ],
            }],
            "created_at": "fixture",
            "updated_at": "fixture",
        }))?;
        let event = |sequence, kind: &str, payload| MissionEvent {
            event_id: format!("mission-fixture:{sequence}"),
            mission_id: "mission-fixture".into(),
            task_id: TASK_ID.into(),
            event_type: kind.into(),
            summary: "A05".into(),
            occurred_at: "fixture".into(),
            sequence,
            payload,
        };
        let verdict = json!({
            "implementation_run_id": "workflow_run_personal_index_mission-fixture",
            "verification_run_id": "workflow_run_verify_personal_index_mission-fixture",
            "passed": true,
        });
        let mut checked = verdict.clone();
        checked["plan_sha256"] = json!("plan-fixture");
        checked["reviewer_output"] = json!({"test": "byte comparison"});
        let mut completion = verdict;
        completion["evidence_refs"] = json!(mission.tasks[0].evidence_refs);
        let events = [
            event(3, "host_verification_checked", checked.clone()),
            event(4, "task_completed", completion.clone()),
        ];
        assert!(proof(&mission, &events).is_ok());
        assert!(proof(&mission, &events[..1]).is_err());

        let mut foreign = checked.clone();
        foreign["verification_run_id"] = json!("workflow_run_verify_someone-else");
        assert!(proof(
            &mission,
            &[
                event(3, "host_verification_checked", foreign),
                events[1].clone()
            ]
        )
        .is_err());
        assert!(proof(
            &mission,
            &[
                event(2, "host_verification_checked", checked.clone()),
                events[1].clone()
            ]
        )
        .is_err());
        assert!(proof(
            &mission,
            &[events[0].clone(), event(4, "task_completed", json!({}))]
        )
        .is_err());
        assert!(proof(
            &mission,
            &[
                events[0].clone(),
                events[1].clone(),
                event(5, "host_verification_checked", checked)
            ]
        )
        .is_err());
        mission.tasks[0].verification_passed = Some(false);
        assert!(proof(&mission, &events).is_err());
        Ok(())
    }
}
