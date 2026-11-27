//! Executor observations on the existing Workflow ledger, never launch authority.
//! An original live Runner attempt is required for both first capture and handshake.
use super::session_executor::{ExecutionType, SessionExecutorBinding};
use super::*;
use crate::agent_core_contracts::LocalRunExecutionPlan;
use std::collections::BTreeMap;

/// Passive provenance projection. A resolved binding alone does not prove a
/// process started; an initialize response does not prove authentication or work.
#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum WorkflowExecutorRecord {
    Bound {
        binding: SessionExecutorBinding,
        protocol_initialized: bool,
    },
    Unbound,
    Unavailable,
}

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS workflow_step_executors(
    run_id TEXT NOT NULL REFERENCES local_runs(run_id) ON DELETE CASCADE,
    step_id TEXT NOT NULL,
    binding_json TEXT NOT NULL,
    initialized INTEGER NOT NULL CHECK(initialized IN (0,1)),
    PRIMARY KEY(run_id, step_id)
);";

fn valid_observation(binding: &SessionExecutorBinding, initialized: bool) -> bool {
    use super::session_executor::VersionSource;
    match binding.instance.execution_type {
        ExecutionType::Acp => {
            crate::runtime::acp::is_provider(&binding.instance.provider_id)
                && (initialized || binding.version.source.is_none())
        }
        // --version measures the CLI file; it is never an ACP handshake.
        ExecutionType::Cli => {
            binding.instance.provider_id == "personal.codex"
                && binding.instance.instance_id == "personal.codex"
                && !initialized
                && binding.version.source == Some(VersionSource::CliVersion)
                && binding.version.reported_version.is_some()
        }
        _ => false,
    }
}

fn read_in(
    connection: &Connection,
    run_id: &str,
    step_id: &str,
) -> Result<Option<(SessionExecutorBinding, bool)>, Box<dyn Error>> {
    let payload: Option<(String, bool)> = connection.query_row(
        "SELECT binding_json,initialized FROM workflow_step_executors WHERE run_id=?1 AND step_id=?2",
        params![run_id, step_id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    payload
        .map(|(payload, initialized)| {
            let binding: SessionExecutorBinding =
                serde_json::from_str(&payload).map_err(|_| "WORKFLOW_EXECUTOR_BINDING_INVALID")?;
            binding.validate(&binding.instance.provider_id)?;
            if !valid_observation(&binding, initialized) {
                return Err("WORKFLOW_EXECUTOR_BINDING_INVALID".into());
            }
            Ok((binding, initialized))
        })
        .transpose()
}

impl LocalRunLedger {
    /// Only original run/step rows are observations. Event evidence and today's
    /// configured instance are deliberately not consulted or used as fallbacks.
    pub(crate) fn workflow_executor_records(
        &self,
        run: &LocalRun,
    ) -> BTreeMap<String, WorkflowExecutorRecord> {
        let connection = self.connection();
        run.steps
            .iter()
            .map(|step| {
                let record = match connection.as_ref() {
                    Ok(connection) => match read_in(connection, &run.run_id, &step.step_id) {
                        Ok(Some((binding, protocol_initialized)))
                            if binding.instance.provider_id == step.runtime_provider =>
                        {
                            WorkflowExecutorRecord::Bound {
                                binding,
                                protocol_initialized,
                            }
                        }
                        Ok(None) => WorkflowExecutorRecord::Unbound,
                        _ => WorkflowExecutorRecord::Unavailable,
                    },
                    Err(_) => WorkflowExecutorRecord::Unavailable,
                };
                (step.step_id.clone(), record)
            })
            .collect()
    }

    /// Reading missing historical provenance never creates a binding or a process.
    pub(crate) fn workflow_executor_binding(
        &self,
        run_id: &str,
        step_id: &str,
    ) -> Result<Option<SessionExecutorBinding>, Box<dyn Error>> {
        Ok(read_in(&self.connection()?, run_id, step_id)?.map(|(binding, _)| binding))
    }

    pub(crate) fn observe_workflow_executor(
        &self,
        run_id: &str,
        step_id: &str,
        attempt: u32,
        owner: &str,
        current: &SessionExecutorBinding,
        initialized: bool,
        expected_plan: &LocalRunExecutionPlan,
    ) -> Result<SessionExecutorBinding, Box<dyn Error>> {
        current.validate(&current.instance.provider_id)?;
        if !valid_observation(current, initialized) {
            return Err("WORKFLOW_EXECUTOR_BINDING_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let payload: Option<String> = transaction.query_row(
            "SELECT r.payload_json FROM local_runs r JOIN local_run_leases l ON r.run_id=l.run_id
             WHERE r.run_id=?1 AND l.owner=?2 AND l.expires_at>?3",
            params![run_id, owner, unix_now_i64()], |row| row.get(0),
        ).optional()?;
        let run: LocalRun =
            serde_json::from_str(&payload.ok_or("WORKFLOW_EXECUTOR_LIVE_ATTEMPT_REQUIRED")?)?;
        if attempt == 0
            || run.status != LocalRunStatus::Running
            || run.pause_kind != RunPauseKind::None
            || run.current_step_id != step_id
            || run.execution_plan.as_ref() != Some(expected_plan)
            || !run.steps.iter().any(|row| {
                row.step_id == step_id
                    && row.attempt == attempt
                    && row.status == LocalStepStatus::Running
                    && row.runtime_provider == current.instance.provider_id
            })
        {
            return Err("WORKFLOW_EXECUTOR_LIVE_ATTEMPT_REQUIRED".into());
        }
        let existing = read_in(&transaction, run_id, step_id)?;
        let (stored, was_initialized) = match existing {
            None => {
                // A restored or explicitly retried legacy attempt has no known
                // original program. Do not silently bind today's configuration.
                if initialized || attempt != 1 {
                    return Err("WORKFLOW_EXECUTOR_UNBOUND".into());
                }
                if current.instance.execution_type == ExecutionType::Acp
                    && current.version.source.is_some()
                {
                    return Err("WORKFLOW_EXECUTOR_BINDING_INVALID".into());
                }
                (current.clone(), false)
            }
            Some((mut stored, was_initialized)) => {
                if current.instance.execution_type == ExecutionType::Cli {
                    stored
                        .ensure_matches(current)
                        .map_err(|_| "WORKFLOW_EXECUTOR_BINDING_CONFLICT")?;
                }
                if stored.instance != current.instance
                    || stored.version.configured != current.version.configured
                {
                    return Err("WORKFLOW_EXECUTOR_BINDING_CONFLICT".into());
                }
                if initialized {
                    if was_initialized {
                        stored
                            .ensure_matches(current)
                            .map_err(|_| "WORKFLOW_EXECUTOR_BINDING_CONFLICT")?;
                    } else {
                        stored.version = current.version.clone();
                    }
                }
                (stored, was_initialized)
            }
        };
        if initialized
            && stored
                .version
                .source
                .as_ref()
                .is_some_and(|source| *source != session_executor::VersionSource::AcpInitialize)
        {
            return Err("WORKFLOW_EXECUTOR_BINDING_INVALID".into());
        }
        transaction.execute(
            "INSERT INTO workflow_step_executors(run_id,step_id,binding_json,initialized) VALUES (?1,?2,?3,?4)
             ON CONFLICT(run_id,step_id) DO UPDATE SET binding_json=excluded.binding_json,initialized=excluded.initialized",
            params![run_id,step_id,serde_json::to_string(&stored)?,was_initialized || initialized],
        )?;
        transaction.commit()?;
        Ok(stored)
    }
}
