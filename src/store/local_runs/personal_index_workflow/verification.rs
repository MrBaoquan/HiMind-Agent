//! Run an independent A05 verification through the desktop Mission control.

use super::*;
use crate::store::local_runs::personal_markdown_index::verification::{
    VerificationIdentity, VERIFY_STEP_ID, VERIFY_WORKFLOW_ID,
};

pub(in crate::store::local_runs) const VERIFY_PROVIDER: &str =
    "himind.host.personal-markdown-index-verification";
const VERIFY_TITLE: &str = "独立核验 Markdown 索引";

fn workflow() -> Outcome<WorkflowPackage> {
    let package = serde_json::from_value::<WorkflowPackage>(json!({
        "schema_version": "workflow_package.v1",
        "id": VERIFY_WORKFLOW_ID,
        "version": VERSION,
        "name": VERIFY_TITLE,
        "description": "重新读取六份已授权原件，逐字节比对索引、摘要和回执。",
        "min_agent_version": "0.1.0",
        "steps": [{
            "id": VERIFY_STEP_ID, "title": VERIFY_TITLE, "kind": "provider_defined",
            "execution_mode": "provider_defined", "risk_level": "read_only", "input": {}
        }],
        "supported_runtimes": [VERIFY_PROVIDER],
        "execution_policy": "segmented",
        "ui": {"mode": "standard", "entry": "", "surfaces": ["agent"]},
        "entrypoints": [{"id": "start", "at_step": VERIFY_STEP_ID, "label": "开始核验"}],
        "default_entrypoint": "start",
        "exits": [{"id": "completed", "at_step": VERIFY_STEP_ID, "label": "完成核验"}],
        "default_exitpoint": "completed"
    }))?;
    package.validate()?;
    Ok(package)
}

struct Executor<'a> {
    ledger: &'a LocalRunLedger,
    missions: &'a MissionStore,
    owner: &'a LocalChannelIdentity,
    registry: &'a Registry,
    identity: &'a VerificationIdentity<'a>,
    input: &'a Value,
}

impl WorkflowStepExecutor for Executor<'_> {
    fn execute(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
    ) -> Outcome<WorkflowStepExecution> {
        if package.id != VERIFY_WORKFLOW_ID
            || step.id != VERIFY_STEP_ID
            || input
                .pointer("/workflow_context/run/run_id")
                .and_then(Value::as_str)
                != Some(self.identity.verifier_run_id)
            || input.pointer("/workflow_context/input") != Some(self.input)
        {
            return Err(DENIED.into());
        }
        self.ledger.with_verified_index(
            self.missions,
            self.owner,
            self.registry,
            self.identity,
            LocalRunStatus::Running,
            || chrono::Utc::now().timestamp(),
            |receipt| {
                Ok(WorkflowStepExecution::output(serde_json::to_value(
                    receipt,
                )?))
            },
        )
    }
}

pub(super) fn run(
    ledger: &LocalRunLedger,
    missions: &MissionStore,
    owner: &LocalChannelIdentity,
    registry: &Registry,
    mission: &MissionView,
    pending: &crate::mission::MissionTaskView,
    pin: &MissionWorkflowPin,
) -> Outcome<Value> {
    let mission_id = &mission.mission_id;
    let plan = &mission.plan_sha256;
    let implementation_id = &pending.attempt_run_id;
    let expected_implementation_id = format!("workflow_run_personal_index_{mission_id}");
    missions.assert_verification_ownership(mission_id, TASK_ID, implementation_id)?;
    let implementation = ledger.get_run(implementation_id)?.ok_or(DENIED)?;
    let implementation_input = json!({"mission_id": mission_id, "plan_sha256": plan});
    validate_run(
        ledger,
        &implementation,
        &expected_implementation_id,
        pin,
        &implementation_input,
    )?;
    if implementation.status != LocalRunStatus::Succeeded {
        return Err(DENIED.into());
    }

    let request = format!("verify_personal_index_{mission_id}");
    let verify_id = format!("workflow_run_{request}");
    if !pending.verification_run_id.is_empty() && pending.verification_run_id != verify_id {
        return Err(DENIED.into());
    }
    let input = json!({
        "mission_id": mission_id, "plan_sha256": plan, "implementation_run_id": implementation_id,
    });
    let identity = VerificationIdentity {
        mission_id,
        reviewed_plan: plan,
        implementation_run_id: implementation_id,
        verifier_run_id: &verify_id,
    };
    let package = workflow()?;
    let runner = WorkflowRunner::open_default()?;
    let run = match ledger.get_run(&verify_id)? {
        Some(run) => run,
        None if pending.verification_run_id.is_empty() => {
            runner.start(&owner.installation_id, &package, &request, &input)?
        }
        None => return Err(DENIED.into()),
    };
    let interaction = ledger.get_interaction(&run.interaction_id)?.ok_or(DENIED)?;
    if run.run_id != verify_id
        || run.runtime_provider != VERIFY_PROVIDER
        || run.execution_plan.as_ref().is_none_or(|plan| {
            plan.workflow_id != VERIFY_WORKFLOW_ID
                || !plan
                    .active_step_ids
                    .iter()
                    .map(String::as_str)
                    .eq([VERIFY_STEP_ID])
        })
        || interaction.business_context.get("input") != Some(&input)
    {
        return Err(DENIED.into());
    }
    missions.begin_verification_attempt(mission_id, TASK_ID, &verify_id)?;
    let terminal = match run.status {
        LocalRunStatus::Queued => {
            let executor = Executor {
                ledger,
                missions,
                owner,
                registry,
                identity: &identity,
                input: &input,
            };
            match runner.run_ready(&package, run, &input, &executor) {
                Ok(outcome) => outcome.run,
                Err(error) if error.to_string().contains("leased by another process") => {
                    return Ok(json!({"dispatched": false, "reason": "独立核验仍由另一进程持有"}));
                }
                Err(error) => {
                    ledger.mark_run_failed(&verify_id, &error.to_string())?;
                    ledger.get_run(&verify_id)?.ok_or(DENIED)?
                }
            }
        }
        _ => run,
    };
    if !terminal.status.is_terminal() {
        return Ok(
            json!({"dispatched": false, "run_id": verify_id, "run_status": terminal.status}),
        );
    }

    let record = |report: Option<Value>, reason: &str| -> Outcome<Value> {
        let passed = report.is_some();
        let event = missions.append_event(
            mission_id,
            "host_verification_checked",
            TASK_ID,
            if passed {
                "本机索引、摘要和授权资料核验通过"
            } else {
                "本机索引独立核验未通过"
            },
            json!({
                "plan_sha256": plan, "implementation_run_id": implementation_id,
                "verification_run_id": verify_id, "passed": passed,
                "reviewer_output": report, "reason": reason,
            }),
        )?;
        let evidence = [
            format!("local-run:{verify_id}"),
            format!("mission-event:{}", event.event_id),
        ];
        let updated = missions.record_verification_result(
            mission_id,
            TASK_ID,
            implementation_id,
            &verify_id,
            passed,
            &evidence,
            reason,
        )?;
        Ok(json!({"dispatched": true, "run_id": verify_id, "passed": passed, "mission": updated}))
    };

    if terminal.status == LocalRunStatus::Succeeded {
        // Repeat the check before finalizing. Source/output files and grant
        // must still be pinned when Mission commits the positive outcome.
        let mut record_started = false;
        match ledger.with_verified_index(
            missions,
            owner,
            registry,
            &identity,
            LocalRunStatus::Succeeded,
            || chrono::Utc::now().timestamp(),
            |receipt| {
                let payload = serde_json::to_value(receipt)?;
                record_started = true;
                record(Some(payload), "")
            },
        ) {
            Ok(result) => return Ok(result),
            // A persistence error after successful checking is recoverable.
            // Do not change a potentially committed positive result to failure.
            Err(error) if record_started => return Err(error),
            Err(_) => {}
        }
    }
    record(
        None,
        "授权已变更，或资料、回执、索引和摘要未通过一致性核对。",
    )
}
