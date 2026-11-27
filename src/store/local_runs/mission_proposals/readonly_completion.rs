//! Project one sealed native review into its original LocalRun. Mission owns
//! acceptance and the canonical task result; this transaction records only the
//! review attempt, its exact report and observed native usage.
use super::*;

const CONFLICT: &str = "MISSION_READONLY_REVIEW_COMPLETION_CONFLICT";

#[cfg(windows)]
impl LocalRunLedger {
    pub(crate) fn commit_readonly_review(
        &self,
        report: &mut crate::runtime::codex_candidate::ReadonlyReviewReport,
        owner: &str,
        verify_mission_claim: impl FnOnce(&MissionProposalBinding) -> Result<(), Box<dyn Error>>,
    ) -> Result<LocalRun, Box<dyn Error>> {
        use crate::agent_core_contracts::LocalRunUsage;
        use crate::runtime::codex_usage_delivery::{project_in_transaction, rebuild_projection};

        let binding = report.binding().clone();
        binding.require_readonly_review()?;
        let mut connection = self.connection()?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (status, payload): (String, String) = tx
            .query_row(
                "SELECT r.status,r.payload_json FROM local_runs r
             JOIN local_run_leases l ON l.run_id=r.run_id
             WHERE r.run_id=?1 AND l.owner=?2 AND l.expires_at>?3",
                params![binding.run_id, owner, unix_now_i64()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or("MISSION_READONLY_REVIEW_ACTIVE_LEASE_REQUIRED")?;
        let mut run: LocalRun = serde_json::from_str(&payload)?;
        binding.require_review_run_shape(&run)?;
        let waiting = run.awaits_delivery_reconciliation();
        let completed = status == "succeeded" && run.status == LocalRunStatus::Succeeded;
        if run.run_id != binding.run_id
            || run.runtime_provider != binding.provider
            || run
                .execution_plan
                .as_ref()
                .is_none_or(|plan| plan.plan_digest != binding.workflow_plan_digest)
            || run.source != InteractionSource::Workflow
            || run.transport != InteractionTransport::Local
            || run.completion_mode != "full"
            || run.workspace_ref != binding.workspace_ref
            || !(completed
                || waiting && status == "waiting"
                || (status == "running"
                    && run.status == LocalRunStatus::Running
                    && run.pause_kind == RunPauseKind::None))
            || (!completed && run.current_step_id != "VERIFY")
            || run.steps[0].status
                != if completed {
                    LocalStepStatus::Succeeded
                } else if waiting {
                    LocalStepStatus::Waiting
                } else {
                    LocalStepStatus::Running
                }
        {
            return Err(CONFLICT.into());
        }
        let receipt = super::readonly_review::require_completion_in(&tx, report)?;
        if !completed {
            application::require_completion_boundary(&tx, &binding, waiting)?;
        }
        // No callback may reopen LocalRun while its write fence is held.
        verify_mission_claim(&binding)?;
        report.verify_pinned_target()?;
        let totals = receipt.totals();
        let usage = LocalRunUsage {
            input_tokens: totals.input_tokens,
            output_tokens: totals.output_tokens,
            estimated_cost: 0.0,
            currency: String::new(),
            billing_owner: "user".into(),
        };
        let mut output = report.report().clone();
        let object = output.as_object_mut().ok_or(CONFLICT)?;
        object.insert("provider".into(), binding.provider.clone().into());
        object.insert("model".into(), binding.model.clone().into());
        object.insert("workspace".into(), binding.workspace_ref.clone().into());
        object.insert(
            "codex".into(),
            serde_json::json!({
                "execution_profile":"codex_private_readonly_review.v1",
                "native_thread_id":binding.native_session_id,
                "native_turn_id":receipt.native_turn_id(),
                "binding_sha256":receipt.observation().binding_sha256,
                "report_sha256":receipt.report_sha256(), "packet_sha256":receipt.packet_sha256(),
            }),
        );
        if completed {
            let mut statement = tx.prepare("SELECT payload_json FROM runtime_events WHERE run_id=?1 AND step_id='VERIFY' AND event_type='tool_completed' ORDER BY sequence LIMIT 2")?;
            let rows =
                statement.query_map(params![binding.run_id], |row| row.get::<_, String>(0))?;
            let events = rows
                .map(|row| -> Result<RuntimeEvent, Box<dyn Error>> {
                    Ok(serde_json::from_str(&row?)?)
                })
                .collect::<Result<Vec<_>, _>>()?;
            let [event] = events.as_slice() else {
                return Err(CONFLICT.into());
            };
            if event.validate().is_err()
                || event.run_id != run.run_id
                || event.step_id != "VERIFY"
                || event.provider != binding.provider
                || event.payload["output_recorded"] != true
                || event.payload["output"] != output
                || event.payload["runtime_attempt"] != binding.attempt
                || event.payload["runtime_usage"] != serde_json::to_value(&usage)?
                || event.payload["delivery_mode"] != "mission_readonly_review_v1"
            {
                return Err(CONFLICT.into());
            }
            drop(statement);
            tx.commit()?;
            return Ok(run);
        }
        let now = unix_now_string();
        let sequence = LocalRunLedger::next_runtime_sequence_in(&tx, &run.run_id)?;
        let event = RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.into(),
            event_id: format!("{}:VERIFY:{sequence}", run.run_id),
            run_id: run.run_id.clone(),
            step_id: "VERIFY".into(),
            capability_id: run.steps[0].capability_id.clone(),
            sequence,
            occurred_at: now.clone(),
            provider: binding.provider.clone(),
            event_type: RuntimeEventType::ToolCompleted,
            payload: serde_json::json!({
                "output_recorded":true,"output":output,"runtime_attempt":binding.attempt,
                "runtime_usage":usage,"delivery_mode":"mission_readonly_review_v1","artifact_ids":[],
                "evidence":{"role_id":"verifier","capability_id":run.steps[0].capability_id,
                    "runtime_provider":binding.provider,"model":binding.model,"artifact_ids":[]},
            }),
        };
        if !LocalRunLedger::append_event_in(&tx, &event)? {
            return Err(CONFLICT.into());
        }
        // A negative verdict is a successfully collected review, never a
        // fabricated positive verdict. Mission validates the report below.
        let step = &mut run.steps[0];
        step.status = LocalStepStatus::Succeeded;
        step.finished_at = now.clone();
        step.error.clear();
        step.model = binding.model;
        run.status = LocalRunStatus::Succeeded;
        run.pause_kind = RunPauseKind::None;
        run.current_step_id.clear();
        run.error.clear();
        run.updated_at = now;
        rebuild_projection(&tx, &mut run, None)?;
        run.validate().map_err(std::io::Error::other)?;
        if tx.execute("UPDATE local_runs SET status='succeeded',current_step_id='',payload_json=?2,updated_at=?3 WHERE run_id=?1",
            params![run.run_id,serde_json::to_string(&run)?,run.updated_at])? != 1 { return Err(CONFLICT.into()); }
        project_in_transaction(&tx, &run)?;
        tx.commit()?;
        Ok(run)
    }
}

#[cfg(all(windows, test))]
mod tests;
