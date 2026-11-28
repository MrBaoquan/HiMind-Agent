//! Shared identity checks for native Mission attempts. These checks borrow the
//! persisted plan and Runner facts; they do not grant, reserve or recover work.
use super::resolve_role;
use crate::agent_core_contracts::LocalRun;
use crate::mission::native_runtime::Provider;
use crate::mission::{
    MissionRoleAssignment, MissionStatus, MissionTaskView, MissionView, TaskStatus,
};
use crate::store::local_runs::LocalRunLedger;
use crate::workflow::validate_native_pinned_model as pinned_model;
use crate::workflow::{WorkflowPackage, WorkflowStep};
use serde_json::Value;
use std::error::Error;

/// Review roles come from the original assignment or frozen scheduler policy,
/// never from the Workflow package. Duplicate reviewers are ambiguous authority.
fn reviewer(roles: &[MissionRoleAssignment]) -> Result<&MissionRoleAssignment, Box<dyn Error>> {
    let mut reviewers = roles.iter().filter(|role| role.role_id == "reviewer");
    let reviewer = reviewers
        .next()
        .ok_or("native Mission reviewer is missing")?;
    if reviewers.next().is_some() {
        return Err("native Mission reviewer is ambiguous".into());
    }
    Ok(reviewer)
}

/// Compare the adapter's confirmed native model with the frozen model alias.
/// This is result validation, not permission to launch or retry a request.
pub(super) fn require_acp_model_receipt(
    provider: Provider,
    model: Option<&str>,
    reported: &str,
) -> Result<(), Box<dyn Error>> {
    if provider == Provider::Codex {
        return Err("native ACP receipt requires its original ACP provider".into());
    }
    let model = model.ok_or("native ACP receipt requires its frozen model")?;
    pinned_model(provider, model, "")?;
    let expected = super::strip_acp_model_prefix(provider.id(), Some(model))?
        .ok_or("native ACP receipt requires its frozen model")?;
    if reported != expected {
        return Err("native ACP result model differs from its frozen authority".into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_task(
    package: &WorkflowPackage,
    step: &WorkflowStep,
    input: &Value,
    mission: &MissionView,
    task: &MissionTaskView,
    provider: &str,
    model: Option<&str>,
    review_roles: &[MissionRoleAssignment],
    confirmed_continuation: bool,
) -> Result<(), Box<dyn Error>> {
    let confirmation = mission
        .confirmation
        .as_ref()
        .ok_or("native Mission confirmation is missing")?;
    let run = input
        .pointer("/workflow_context/run/run_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or("native Mission run identity is missing")?;
    if mission.workspace.execution_mode != "native_tools"
        || mission.status != MissionStatus::Active
        || mission.mission_id.is_empty()
        || input.get("mission_id").and_then(Value::as_str) != Some(mission.mission_id.as_str())
        || input.get("task_id").and_then(Value::as_str) != Some(task.spec.id.as_str())
        || mission.plan_sha256.is_empty()
        || confirmation.plan_sha256 != mission.plan_sha256
        || !(confirmed_continuation || confirmation.selected_task_ids.contains(&task.spec.id))
    {
        return Err("native Mission identity differs from its current confirmed task".into());
    }
    let review = package.id == format!("com.himind.mission.verify.{}", mission.mission_id);
    let (executor, expected_model, service_id, instance) = if review {
        if step.id != "VERIFY"
            || step.role_id != "verifier"
            || step.risk_level != "read_only"
            || task.status != TaskStatus::AwaitingVerification
            || task.verification_run_id != run
            || task.attempt_run_id.is_empty()
            || task.attempt_run_id == run
            || input.get("implementation_run_id").and_then(Value::as_str)
                != Some(task.attempt_run_id.as_str())
            || input.get("expected_plan_sha256").and_then(Value::as_str)
                != Some(mission.plan_sha256.as_str())
        {
            return Err(
                "native Mission review differs from its original verification attempt".into(),
            );
        }
        let role = reviewer(review_roles)?;
        (
            role.executor.as_str(),
            role.model.as_str(),
            role.service_id.as_str(),
            role.runtime_instance_id.as_deref(),
        )
    } else {
        if package.id != format!("com.himind.mission.{}", mission.mission_id)
            || step.id != task.spec.id
            || task.spec.execution.role_id.is_empty()
            || step.role_id != task.spec.execution.role_id
            || step.risk_level
                != if task.spec.write_paths.is_empty() {
                    "read_only"
                } else {
                    "local_write"
                }
            || task.status != TaskStatus::Running
            || task.attempt_run_id != run
        {
            return Err("native Mission implementation differs from its original attempt".into());
        }
        let role = &task.spec.execution;
        (
            role.executor.as_str(),
            role.model.as_str(),
            role.service_id.as_str(),
            role.runtime_instance_id.as_deref(),
        )
    };
    let pinned = Provider::from_id(executor).ok_or("native Mission executor is unsupported")?;
    pinned_model(pinned, expected_model, service_id)?;
    crate::workflow::validate_runtime_instance(executor, instance)?;
    let runtime = step
        .runtime
        .as_ref()
        .ok_or("native Mission runtime is missing")?;
    if provider != pinned.id()
        || runtime.provider != pinned.id()
        || model != Some(expected_model)
        || runtime.model != expected_model
        || runtime.runtime_instance_id.as_deref() != instance
        || resolve_role(package, step).is_some_and(|role| {
            (!role.runtime_provider.trim().is_empty()
                && role.runtime_provider.trim() != pinned.id())
                || (!role.model.trim().is_empty() && role.model.trim() != expected_model)
        })
    {
        return Err("native Mission runtime differs from its pinned role and model".into());
    }
    Ok(())
}

/// Call only after the original host-held WorkflowStepAttempt::require_active.
/// A passive journal locator, model output or matching run ID is not that lease.
#[allow(clippy::too_many_arguments)]
pub(super) fn require_original_localrun(
    provider: Provider,
    ledger: &LocalRunLedger,
    run: &LocalRun,
    package: &WorkflowPackage,
    step: &WorkflowStep,
    mission_id: &str,
    task_id: &str,
    candidate: &str,
) -> Result<(), Box<dyn Error>> {
    if run.runtime_provider != provider.id()
        || !run.steps.iter().any(|row| {
            row.step_id == step.id
                && row.runtime_provider == provider.id()
                && row.role_id == step.role_id
        })
        || !super::mission_codex_authority::same_candidate(&run.workspace_ref, candidate)?
    {
        return Err("native Mission differs from its original LocalRun step and workspace".into());
    }
    let interaction = ledger
        .get_interaction(&run.interaction_id)?
        .ok_or("native Mission LocalRun input is missing")?;
    if interaction
        .business_context
        .pointer("/workflow/id")
        .and_then(Value::as_str)
        != Some(package.id.as_str())
        || interaction
            .business_context
            .pointer("/input/mission_id")
            .and_then(Value::as_str)
            != Some(mission_id)
        || interaction
            .business_context
            .pointer("/input/task_id")
            .and_then(Value::as_str)
            != Some(task_id)
        || !super::mission_codex_authority::same_candidate(
            interaction
                .business_context
                .pointer("/input/workspace_root")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            candidate,
        )?
    {
        return Err("native Mission LocalRun input differs from its persisted binding".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
