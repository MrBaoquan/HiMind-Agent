//! Shared attempt boundary used to protect native Mission terminal writes.

use super::*;

pub(super) fn require_completion_boundary(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    waiting: bool,
) -> Result<(), Box<dyn Error>> {
    let original_owner: String = tx.query_row(
        "SELECT owner FROM private_mission_proposals_v1 WHERE run_id=?1 AND step_id=?2 AND attempt=?3",
        params![binding.run_id, binding.step_id, binding.attempt],
        |row| row.get(0),
    )?;
    let commitment = mission_proposal_start_commitment(
        &original_owner,
        &binding.run_id,
        &binding.step_id,
        binding.attempt,
    );
    let hold_id = format!(
        "{}:{}:{}:delivery-uncertain",
        binding.run_id, binding.step_id, binding.attempt
    );
    let mut stmt = tx.prepare(
        "SELECT payload_json FROM runtime_events WHERE run_id=?1 AND step_id=?2
           AND (event_type='tool_started' OR event_type='tool_completed' OR event_type='error')
           AND (json_type(payload_json,'$.payload.runtime_attempt') IS NOT 'integer'
                OR json_extract(payload_json,'$.payload.runtime_attempt')=?3)
           ORDER BY sequence LIMIT 3",
    )?;
    let rows = stmt.query_map(
        params![binding.run_id, binding.step_id, binding.attempt],
        |row| row.get::<_, String>(0),
    )?;
    let events = rows
        .map(|row| -> Result<RuntimeEvent, Box<dyn Error>> { Ok(serde_json::from_str(&row?)?) })
        .collect::<Result<Vec<_>, _>>()?;
    match events.as_slice() {
        [start, rest @ ..]
            if start.validate().is_ok()
                && start.run_id == binding.run_id
                && start.step_id == binding.step_id
                && start.event_type == RuntimeEventType::ToolStarted
                && start.provider == binding.provider
                && start.payload["runtime_attempt"] == binding.attempt
                && start.payload["delivery_mode"] == "private_proposal_v1"
                && start.payload["dispatch_claim_sha256"] == commitment
                && match rest {
                    [] => !waiting,
                    [hold] => {
                        hold.validate().is_ok()
                            && hold.run_id == binding.run_id
                            && hold.step_id == binding.step_id
                            && hold.event_id == hold_id
                            && hold.event_type == RuntimeEventType::Error
                            && hold.provider == binding.provider
                            && hold.payload["runtime_attempt"] == binding.attempt
                            && hold.payload["delivery_state"] == "uncertain"
                            && hold.payload["last_evidence_event_id"] == start.event_id
                    }
                    _ => false,
                } =>
        {
            Ok(())
        }
        _ => Err("MISSION_SPARSE_APPLICATION_EVIDENCE_CONFLICT".into()),
    }
}
