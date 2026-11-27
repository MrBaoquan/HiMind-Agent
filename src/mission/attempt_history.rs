//! Existing-only observation of a retained canceled implementation attempt.
//! This is deliberately not a Runner owner, recovery/apply grant, or send permit.
use super::*;
use crate::agent_core_contracts::{LocalRun, LocalRunStatus};
use crate::store::local_runs::mission_proposals::MissionProposalReadback;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionAttemptHistoryRequest {
    pub schema_version: String,
    pub mission_id: String,
    pub expected_plan_revision: u64,
    pub expected_plan_sha256: String,
    pub task_id: String,
    pub run_id: String,
    pub step_id: String,
    pub attempt: u32,
    pub expected_proposal_binding_sha256: String,
}

impl MissionAttemptHistoryRequest {
    pub(crate) fn validate(&self) -> Result<(), Box<dyn Error>> {
        if self.schema_version != "mission.attempt.history.v1"
            || self.expected_plan_revision == 0
            || self.attempt == 0
        {
            return Err("invalid attempt history version or identity".into());
        }
        for (name, value) in [
            ("mission_id", &self.mission_id),
            ("task_id", &self.task_id),
            ("run_id", &self.run_id),
            ("step_id", &self.step_id),
        ] {
            require_id(name, value)?;
        }
        require_sha256(&self.expected_plan_sha256)?;
        require_sha256(&self.expected_proposal_binding_sha256)
    }
}

/// Private fields and no Deserialize/Clone: only a verified storage snapshot
/// can construct this context. Its API exposes no execution or mutation owner.
pub(crate) struct RetainedAttemptHistory {
    task_id: String,
    receipt: MissionProposalReadback,
    resources: crate::mission::CheckRuntimeResources,
    basis_sha256: String,
}

impl RetainedAttemptHistory {
    pub(crate) fn identity(&self) -> (&str, &str, u32) {
        let b = &self.receipt.binding;
        (&b.run_id, &b.step_id, b.attempt)
    }

    pub(crate) fn mission_task(&self) -> (&str, &str) {
        (&self.receipt.binding.mission_id, &self.task_id)
    }

    pub(crate) fn workspace(&self) -> &str {
        &self.receipt.binding.workspace_ref
    }

    pub(crate) fn workflow_plan_digest(&self) -> &str {
        &self.receipt.binding.workflow_plan_digest
    }

    pub(crate) fn model(&self) -> &str {
        &self.receipt.binding.model
    }

    pub(crate) fn receipt(&self) -> &MissionProposalReadback {
        &self.receipt
    }

    pub(crate) fn basis_sha256(&self) -> &str {
        &self.basis_sha256
    }

    pub(crate) fn directory(
        &self,
    ) -> Result<crate::mission::NativeAttemptDirectory, Box<dyn Error>> {
        let (run, step, attempt) = self.identity();
        self.resources
            .native_attempt_directory(run, step, attempt, true)
    }
}

impl MissionStore {
    /// Path selection only: unlike open_default, observing an absent host
    /// must not create AgentHome before the read-only database open fails.
    pub(crate) fn existing_for_attempt_history() -> Self {
        Self::new(crate::store::paths::agent_home().join(MISSION_DB_FILE))
    }

    /// Raw read-only connections avoid open_default/connection migrations,
    /// legacy claim repair and any run/workspace lease admission. The explicit
    /// execution deadline does not authorize a send here, expired or otherwise.
    pub(crate) fn prepare_attempt_history(
        &self,
        request: &MissionAttemptHistoryRequest,
    ) -> Result<RetainedAttemptHistory, Box<dyn Error>> {
        request.validate()?;
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut connection = Connection::open_with_flags(&self.path, flags)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let snapshot = connection.transaction()?;
        let mission = load_mission(&snapshot, &request.mission_id)?.ok_or("mission not found")?;
        if !matches!(
            mission.status,
            MissionStatus::Active | MissionStatus::Waiting
        ) || mission.plan_revision != request.expected_plan_revision
            || mission.plan_sha256 != request.expected_plan_sha256
            || mission.confirmation.as_ref().map(|c| &c.plan_sha256)
                != Some(&request.expected_plan_sha256)
        {
            return Err("history requires the exact current confirmed plan".into());
        }
        let task = mission
            .tasks
            .iter()
            .find(|t| t.spec.id == request.task_id)
            .ok_or("history task not found")?;
        if task.status != TaskStatus::Running
            || task.attempt_run_id != request.run_id
            || !task.verification_run_id.is_empty()
            || task.verification_passed.is_some()
            || task.spec.id != request.step_id
            || task.spec.execution.executor != crate::runtime::PROVIDER_CODEX
        {
            return Err("history requires the exact unresolved implementation task".into());
        }
        let ledger_path = self
            .path
            .parent()
            .ok_or("Mission storage parent missing")?
            .join(crate::store::local_runs::LOCAL_RUN_DB_FILE);
        let mut ledger_connection = Connection::open_with_flags(&ledger_path, flags)?;
        ledger_connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let ledger_snapshot = ledger_connection.transaction()?;
        let (status, raw): (String, String) = ledger_snapshot.query_row(
            "SELECT status,payload_json FROM local_runs WHERE run_id=?1",
            params![request.run_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let run: LocalRun = serde_json::from_str(&raw)?;
        run.validate()?;
        if status != "canceled"
            || run.status != LocalRunStatus::Canceled
            || run.run_id != request.run_id
            || run.runtime_provider != task.spec.execution.executor
            || !run.current_step_id.is_empty()
            || run.execution_plan.as_ref().is_none_or(|plan| {
                plan.workflow_id != format!("com.himind.mission.{}", mission.mission_id)
            })
            || run
                .steps
                .iter()
                .filter(|s| s.step_id == request.step_id)
                .map(|s| s.attempt)
                .max()
                != Some(request.attempt)
            || run
                .steps
                .iter()
                .filter(|s| s.step_id == request.step_id && s.attempt == request.attempt)
                .count()
                != 1
            || !run.steps.iter().any(|s| {
                s.step_id == request.step_id
                    && s.attempt == request.attempt
                    && s.runtime_provider == run.runtime_provider
            })
            || !crate::workspace_registry::paths_equal(&run.workspace_ref, &mission.workspace.root)
        {
            return Err("history requires the exact retained Canceled run and attempt".into());
        }
        let leased: bool = ledger_snapshot.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_run_leases WHERE run_id=?1)",
            params![request.run_id],
            |row| row.get(0),
        )?;
        if leased {
            // Expiry alone never establishes native stop or evicts an owner.
            return Err("the retained run still has an owner reservation".into());
        }
        let ledger = crate::store::local_runs::LocalRunLedger::new(&ledger_path);
        let receipt = ledger
            .mission_proposal_readback(&request.run_id, &request.step_id, request.attempt)?
            .ok_or("the exact retained private proposal is missing")?;
        let b = &receipt.binding;
        b.require_implementation()?;
        if receipt.observation.binding_sha256 != request.expected_proposal_binding_sha256
            || b.mission_id != mission.mission_id
            || b.mission_plan_sha256 != request.expected_plan_sha256
            || b.provider != run.runtime_provider
            || b.workflow_plan_digest
                != run
                    .execution_plan
                    .as_ref()
                    .ok_or("run execution plan missing")?
                    .plan_digest
            || !crate::workspace_registry::paths_equal(&b.workspace_ref, &run.workspace_ref)
            || b.host_descriptor_sha256
                .as_deref()
                .is_none_or(|v| require_sha256(v).is_err())
            || b.model.trim().is_empty()
            || (!task.spec.execution.model.trim().is_empty()
                && task.spec.execution.model.trim().strip_prefix("cli:codex:")
                    != Some(b.model.as_str()))
        {
            return Err("retained history binding differs from the reviewed attempt".into());
        }
        let workspace_key = workspace_claim_key(&mission.workspace.root);
        let claim_key = if mission.scheduling.is_some() {
            format!("attempt:{}", request.run_id)
        } else {
            workspace_key.clone()
        };
        let claims = {
            let mut statement = snapshot.prepare(
                "SELECT mission_id,task_id,run_id,workspace_key,source_key,execution_root
                 FROM mission_workspace_claims
                 WHERE mission_id=?1 OR run_id=?3 OR workspace_key=?2 OR source_key=?2",
            )?;
            let rows = statement.query_map(
                params![mission.mission_id, workspace_key, request.run_id],
                |row| {
                    Ok(serde_json::json!({"mission_id":row.get::<_,String>(0)?,
                    "task_id":row.get::<_,String>(1)?,"run_id":row.get::<_,String>(2)?,
                    "workspace_key":row.get::<_,String>(3)?,"source_key":row.get::<_,String>(4)?,
                    "execution_root":row.get::<_,String>(5)?}))
                },
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if claims.len() != 1
            || claims.iter().any(|c| {
                c["mission_id"] != request.mission_id
                    || c["task_id"] != request.task_id
                    || c["run_id"] != request.run_id
                    || c["workspace_key"] != claim_key
                    || c["source_key"] != workspace_key
                    || !c["execution_root"].as_str().is_some_and(|root| {
                        crate::workspace_registry::paths_equal(root, &run.workspace_ref)
                    })
            })
        {
            return Err("retained history workspace claim is absent or conflicting".into());
        }
        let cursor: i64 = snapshot.query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM mission_events WHERE mission_id=?1",
            params![request.mission_id],
            |row| row.get(0),
        )?;
        let basis = serde_json::json!({"request":request,"mission_status":mission.status,
            "mission_updated_at":mission.updated_at,"workspace":mission.workspace,
            "confirmation":mission.confirmation,"task":task,"cursor":cursor,
            "run":raw,"claim":claims,"binding":b,
            "proposal_observation":{"binding_sha256":receipt.observation.binding_sha256,
                "accepted_turn_id":receipt.observation.accepted_turn_id,
                "terminal_sha256":receipt.observation.terminal_sha256,
                "target_sha256":receipt.observation.target_sha256}});
        let basis_sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(&basis)?));
        // This host route supports the confirmed candidate's existing layout.
        // Never try a different layout after a missing/corrupt allocation.
        let resources = crate::mission::CheckRuntimeResources::open_existing(
            std::path::Path::new(&run.workspace_ref),
            &mission.mission_id,
            &request.task_id,
        )?;
        resources.require_identity(
            std::path::Path::new(&run.workspace_ref),
            &mission.mission_id,
            &request.task_id,
        )?;
        resources.native_attempt_directory(
            &request.run_id,
            &request.step_id,
            request.attempt,
            true,
        )?;
        Ok(RetainedAttemptHistory {
            task_id: request.task_id.clone(),
            receipt,
            resources,
            basis_sha256,
        })
    }

    /// A historical observation never clears a hold or settles application.
    /// If any retained fact changes during native I/O, do not return a stale
    /// success summary as if it described the new current attempt.
    pub(crate) fn verify_attempt_history_unchanged(
        &self,
        request: &MissionAttemptHistoryRequest,
        retained: &RetainedAttemptHistory,
    ) -> Result<(), Box<dyn Error>> {
        let current = self.prepare_attempt_history(request)?;
        if current.basis_sha256 != retained.basis_sha256 {
            return Err("retained attempt changed during native history observation".into());
        }
        Ok(())
    }
}
