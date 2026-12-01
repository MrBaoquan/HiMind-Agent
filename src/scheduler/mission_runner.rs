//! Advance approved scheduled candidates outside scheduler/dispatch locks.

use super::authorization::{self, Binding};
use crate::capability::service::CapabilityGateway;
use crate::mission::{MissionAssignmentInput, MissionStatus, MissionStore, MissionView};
use fs4::fs_std::FileExt;
use std::error::Error;
use std::fs;
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Debug)]
struct RetryCandidatePublication(String);

impl std::fmt::Display for RetryCandidatePublication {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "候选结果暂未发布，将在下次调度重试：{}", self.0)
    }
}

impl Error for RetryCandidatePublication {}

fn retry_publication(error: Box<dyn Error>) -> Box<dyn Error> {
    // A changed Mission/result is a permanent conflict. Only retry transient
    // storage failures, with the original authorization and deadline intact.
    if error
        .downcast_ref::<rusqlite::Error>()
        .is_some_and(|cause| {
            matches!(cause, rusqlite::Error::SqliteFailure(failure, _) if matches!(
                failure.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ))
        })
    {
        Box::new(RetryCandidatePublication(error.to_string()))
    } else {
        error
    }
}

fn now() -> u64 {
    super::now_epoch().max(0) as u64
}

pub(crate) fn fail(binding: &mut Binding, error: &str) -> Result<()> {
    binding.phase = "needs_attention".into();
    binding.error = error.into();
    authorization::save_binding(binding)?;
    authorization::suspend(&binding.authorization.id)?;
    Ok(())
}

pub(super) fn planning_is_canceled(
    binding: &Binding,
    expected: &MissionView,
    now: u64,
) -> Result<bool> {
    if authorization::active(&binding.authorization, now).is_err()
        || authorization::remaining_seconds(binding, now).is_err()
        || binding
            .planning_started_at
            .is_none_or(|start| now >= start.saturating_add(8 * 60))
    {
        return Ok(true);
    }
    let Some(current_binding) = authorization::binding(&binding.occurrence_id)? else {
        return Ok(true);
    };
    if current_binding.phase != "planning"
        || current_binding.authorization != binding.authorization
        || current_binding.mission_id != binding.mission_id
        || current_binding.candidate_root != binding.candidate_root
        || current_binding.deadline_at != binding.deadline_at
        || current_binding.planning_started_at != binding.planning_started_at
    {
        return Ok(true);
    }
    let current = MissionStore::open_default()?.get(&expected.mission_id)?;
    Ok(current.status != expected.status
        || current.plan_revision != expected.plan_revision
        || current.plan_sha256 != expected.plan_sha256
        || current.assignment != expected.assignment
        || current.workspace != expected.workspace
        || current.workflow != expected.workflow
        || current.title != expected.title
        || current.objective != expected.objective
        || current.acceptance_criteria != expected.acceptance_criteria
        || current.handoff != expected.handoff
        || current.plan_mode != expected.plan_mode
        || current.budget != expected.budget
        || current.confirmation != expected.confirmation
        || current.scheduling != expected.scheduling)
}

/// Spawn bounded workers and return immediately. Only the occurrence-specific
/// lock is held while a model works; unrelated schedules remain responsive.
pub(crate) fn kick(gateway: CapabilityGateway) -> Result<()> {
    for item in authorization::pending()?
        .into_iter()
        .filter(|item| !item.mission_id.is_empty())
        .take(16)
    {
        let gateway = gateway.clone();
        std::thread::Builder::new()
            .name("scheduled-candidate".into())
            .spawn(move || {
                if let Err(error) = run_worker(&gateway, &item.occurrence_id) {
                    eprintln!("scheduled candidate failed: {error}");
                }
            })?;
    }
    Ok(())
}

pub(super) fn run_worker(gateway: &CapabilityGateway, occurrence_id: &str) -> Result<()> {
    let lock_root = crate::store::paths::agent_home().join("schedule-candidate-locks");
    fs::create_dir_all(&lock_root)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_root.join(format!(
            "{}.lock",
            crate::mission::schedule_authorization::sha256(&occurrence_id)?
        )))?;
    if !lock.try_lock_exclusive()? {
        return Ok(());
    }
    // Keep failure projection inside the same lock as advancement. A newer
    // worker must not race a previous worker's transition to needs_attention.
    let result = run_one(gateway, occurrence_id);
    if let Err(error) = &result {
        if !error.is::<RetryCandidatePublication>() {
            if let Ok(Some(mut current)) = authorization::binding(occurrence_id) {
                if !authorization::terminal_phase(&current.phase) {
                    if let Err(projection_error) = fail(&mut current, &error.to_string()) {
                        eprintln!(
                            "scheduled candidate failure could not be recorded: {projection_error}"
                        );
                    }
                }
            }
        }
    }
    result
}

pub(super) fn run_one(gateway: &CapabilityGateway, occurrence_id: &str) -> Result<()> {
    let mut binding = authorization::binding(occurrence_id)?.ok_or("代码候选触发记录不存在")?;
    if authorization::terminal_phase(&binding.phase) {
        return Ok(());
    }
    let store = MissionStore::open_default()?;
    let mut mission = store.get(&binding.mission_id)?;
    if mission.status == MissionStatus::Completed
        && crate::mission::completion::is_read_only_scheduled(&mission)
    {
        // The final review already committed. Publication and recovery only
        // validate that receipt and do not depend on a live execution grant.
        let result =
            super::scheduled_mission::recover_completed_result(&store, &mission, occurrence_id)
                .map_err(retry_publication)?;
        super::scheduled_mission::persist_terminal_result(
            occurrence_id,
            &mission.mission_id,
            &result,
        )
        .map_err(retry_publication)?;
        binding.phase = "read_only_ready".into();
        binding.error.clear();
        return authorization::save_binding(&binding).map_err(retry_publication);
    }
    // Explicit pauses and budget stops are recoverable Mission states. Keep
    // their grant/binding intact; only a later explicit resume can dispatch.
    if mission.status == MissionStatus::Waiting {
        return Ok(());
    }
    let authorization = authorization::authority_for_binding(&binding, now())?;
    authorization::remaining_seconds(&binding, now())?;
    if matches!(
        mission.status,
        MissionStatus::AwaitingAssignment
            | MissionStatus::Draft
            | MissionStatus::Planned
            | MissionStatus::AwaitingConfirmation
    ) {
        if let Err(error) = authorization::ensure_source_idle(&authorization.policy.source_root) {
            if authorization::is_skipped(error.as_ref()) {
                // An existing Mission keeps its occurrence and waits for the
                // source claim to clear within the original deadline.
                return Ok(());
            }
            return Err(error);
        }
        authorization::verify_source_unchanged(&binding)?;
    }
    if binding.phase == "planning" {
        if mission.status == MissionStatus::AwaitingConfirmation
            && store.proposed_plan(&mission.mission_id)?.is_some()
        {
            binding.phase = "plan_ready".into();
            authorization::save_binding(&binding)?;
        } else {
            let expected = mission.clone();
            mission = crate::app::mission_commands::reconcile_scheduled_mission_plan(
                &mission.mission_id,
                mission.plan_revision,
                &|| planning_is_canceled(&binding, &expected, now()),
            )
            .map_err(std::io::Error::other)?;
            binding.phase = "plan_ready".into();
            authorization::save_binding(&binding)?;
        }
    }
    if mission.status == MissionStatus::AwaitingAssignment {
        let input = MissionAssignmentInput {
            roles: authorization.policy.roles.clone(),
            task_roles: vec![],
            applied_by: format!("schedule-authorization:{}", authorization.reference.id),
            recommended: false,
        };
        mission = store.assign_roles(&mission.mission_id, &input)?;
        binding.phase = "assigned".into();
        authorization::save_binding(&binding)?;
    }
    if matches!(
        mission.status,
        MissionStatus::Draft | MissionStatus::Planned
    ) {
        binding.phase = "planning".into();
        binding.planning_started_at.get_or_insert_with(now);
        authorization::save_binding(&binding)?;
        let expected = mission.clone();
        mission = crate::app::mission_commands::generate_scheduled_mission_plan(
            gateway.options(),
            &mission.mission_id,
            mission.plan_revision,
            &|| planning_is_canceled(&binding, &expected, now()),
        )
        .map_err(std::io::Error::other)?;
        binding.phase = "plan_ready".into();
        authorization::save_binding(&binding)?;
    }
    if mission.status == MissionStatus::AwaitingConfirmation {
        authorization::active(&binding.authorization, now())?;
        let proposal = store
            .proposed_plan(&mission.mission_id)?
            .ok_or("代码候选缺少待确认计划")?;
        authorization.policy.validate_plan(&mission, &proposal)?;
        binding.plan_sha256 = mission.plan_sha256.clone();
        binding.phase = "admitted".into();
        authorization::save_binding(&binding)?;
        mission = match store.confirm_scheduled_candidate_plan(
            &mission.mission_id,
            &mission.plan_sha256,
            &binding.authorization.id,
        ) {
            Ok(confirmed) => confirmed,
            Err(error) => {
                // Confirmation commits before returning its view. Read back the
                // exact receipt before treating an ambiguous result as failure.
                let current = store.get(&mission.mission_id)?;
                let confirmed_by = format!("schedule-authorization:{}", binding.authorization.id);
                if !current.confirmation.as_ref().is_some_and(|receipt| {
                    receipt.plan_sha256 == binding.plan_sha256
                        && receipt.confirmed_by == confirmed_by
                }) {
                    return Err(error);
                }
                authorization::gate(&current, now())?.ok_or("自动确认回执缺少授权绑定")?;
                current
            }
        };
    }
    match mission.status {
        MissionStatus::Active => {
            authorization::gate(&mission, now())?;
            binding.phase = "running".into();
            authorization::save_binding(&binding)?;
            // The existing persistent Mission supervisor owns task attempts,
            // checks and independent review. It does not depend on this worker.
        }
        MissionStatus::Completed => {
            authorization::gate(&mission, now())?;
            let result = super::candidate::write_result(&binding)?;
            store
                .record_scheduled_candidate_result(
                    &mission.mission_id,
                    &binding.occurrence_id,
                    &binding.plan_sha256,
                    &binding.authorization.id,
                    &result,
                    &binding.source_manifest_sha256,
                )
                .map_err(retry_publication)?;
            binding.phase = "candidate_ready".into();
            binding.error.clear();
            authorization::save_binding(&binding).map_err(retry_publication)?;
        }
        MissionStatus::Failed | MissionStatus::Canceled | MissionStatus::Waiting => {
            return Err("代码候选已失败、取消或等待处理；自动计划已暂停，候选和证据已保留".into());
        }
        _ => {}
    }
    if Path::new(&binding.candidate_root) == Path::new(&authorization.policy.source_root) {
        return Err("代码候选与源工作区不允许相同".into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "candidate_publication_tests.rs"]
mod tests;
