//! Read-only projection of the current bound LocalRun; never a retry permit.
use super::*;
use crate::agent_core_contracts::LocalRun;

pub(super) fn delivery_uncertain(
    connection: &Connection,
    mission: &MissionView,
) -> Result<bool, Box<dyn Error>> {
    if !matches!(
        mission.status,
        MissionStatus::Active | MissionStatus::Waiting
    ) {
        return Ok(false);
    }
    let attempts = mission
        .tasks
        .iter()
        .filter_map(|task| {
            let (run_id, workflow_id, step_id) = match task.status {
                TaskStatus::Running => (
                    &task.attempt_run_id,
                    format!("com.himind.mission.{}", mission.mission_id),
                    task.spec.id.as_str(),
                ),
                TaskStatus::AwaitingVerification => (
                    &task.verification_run_id,
                    format!("com.himind.mission.verify.{}", mission.mission_id),
                    "VERIFY",
                ),
                _ => return None,
            };
            (!run_id.is_empty()).then_some((run_id, workflow_id, step_id))
        })
        .collect::<Vec<_>>();
    if attempts.is_empty() {
        return Ok(false);
    }
    let Some(home) = connection
        .path()
        .and_then(|path| std::path::Path::new(path).parent())
    else {
        return Ok(false);
    };
    let path = home.join(crate::store::local_runs::LOCAL_RUN_DB_FILE);
    if !path.is_file() {
        return Ok(false);
    }
    // Use this Mission's sibling ledger without creating storage or sweeping leases.
    let mut ledger = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    ledger.busy_timeout(std::time::Duration::from_secs(5))?;
    let snapshot = ledger.transaction()?;
    let exists: bool = snapshot.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='local_runs')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    for (run_id, workflow_id, step_id) in attempts {
        let row: Option<(String, String)> = snapshot
            .query_row(
                "SELECT status,payload_json FROM local_runs WHERE run_id=?1",
                [run_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((status, raw)) = row else { continue };
        let run: LocalRun = serde_json::from_str(&raw)?;
        if status == "waiting"
            && run.run_id == *run_id
            && run.awaits_delivery_reconciliation()
            && run
                .execution_plan
                .as_ref()
                .is_some_and(|plan| plan.workflow_id == workflow_id)
            && run.current_step_id == step_id
            && run
                .steps
                .iter()
                .any(|step| step.step_id == step_id && step.attempt > 0)
        {
            return Ok(true);
        }
    }
    Ok(false)
}
