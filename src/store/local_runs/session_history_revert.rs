use super::*;
use serde_json::json;

impl LocalRunLedger {
    pub(crate) fn stage_history_revert(
        &self,
        session_id: &str,
        request_id: &str,
        before_turn: &str,
        native_turns: &[String],
    ) -> Result<(), Box<dyn Error>> {
        let boundary = native_turns
            .iter()
            .position(|turn| turn == before_turn)
            .ok_or("SESSION_REVERT_BOUNDARY_CHANGED")?;
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if session_catalog::session_is_deleted_in(&tx, session_id)? {
            return Err("SESSION_DELETED".into());
        }
        let occupied: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_inbox_control
             WHERE session_id=?1 AND (active_item_id IS NOT NULL OR active_turn_id IS NOT NULL OR paused_reason IS NOT NULL))
             OR EXISTS(SELECT 1 FROM managed_session_inbox
             WHERE session_id=?1 AND state IN ('queued','dispatching','delivery_unknown'))
             OR EXISTS(SELECT 1 FROM managed_session_history_revert WHERE session_id=?1)",
            [session_id], |row| row.get(0),
        )?;
        let head = session_window::head(&tx, session_id)?;
        let turn = session_window::turn_state(&tx, session_id, head)?;
        if occupied || turn["active_turn"] != "" || turn["outcome_detail"] == "unknown" {
            return Err("SESSION_REVERT_BUSY".into());
        }
        let operation = json!({
            "session_id":session_id, "before_turn_id":before_turn,
            "kept_turns":&native_turns[..boundary], "removed_turns":&native_turns[boundary..]
        });
        let payload = serde_json::to_string(&operation)?;
        if payload.len() > 65_536 {
            return Err("SESSION_REVERT_HISTORY_LIMIT".into());
        }
        if tx.execute(
            "UPDATE managed_session_requests SET state='indeterminate',payload_json=?3,updated_at=?4
             WHERE request_id=?2 AND operation='native_revert' AND state='prepared'
             AND json_extract(payload_json,'$.session_id')=?1 AND json_extract(payload_json,'$.before_turn_id')=?5",
            params![session_id,request_id,payload,unix_now_i64(),before_turn],
        )? != 1 {
            return Err("SESSION_REQUEST_STATE_CHANGED".into());
        }
        tx.execute(
            "INSERT INTO managed_session_history_revert(session_id,request_id) VALUES(?1,?2)",
            params![session_id, request_id],
        )?;
        tx.commit()?;
        crate::session_service::changes::notify(session_id);
        Ok(())
    }

    pub(crate) fn finish_history_revert(
        &self,
        session_id: &str,
        request_id: &str,
        observed_turns: &[String],
        rejected: bool,
    ) -> Result<Value, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let payload: String = tx.query_row(
            "SELECT r.payload_json FROM managed_session_requests r
             JOIN managed_session_history_revert p ON p.request_id=r.request_id
             WHERE p.session_id=?1 AND r.request_id=?2 AND r.operation='native_revert' AND r.state='indeterminate'",
            params![session_id,request_id], |row| row.get(0),
        ).optional()?.ok_or("SESSION_REQUEST_STATE_CHANGED")?;
        let mut operation: Value = serde_json::from_str(&payload)?;
        let kept: Vec<String> = serde_json::from_value(operation["kept_turns"].clone())?;
        let removed: Vec<String> = serde_json::from_value(operation["removed_turns"].clone())?;
        let expected = if rejected {
            kept.iter()
                .chain(&removed)
                .map(String::as_str)
                .collect::<Vec<_>>()
        } else {
            kept.iter().map(String::as_str).collect::<Vec<_>>()
        };
        if !observed_turns.iter().map(String::as_str).eq(expected) {
            return Err("SESSION_REVERT_OUTCOME_UNCERTAIN".into());
        }
        if !rejected {
            for turn in &removed {
                tx.execute(
                    "INSERT OR IGNORE INTO managed_session_reverted_turns(session_id,turn_id,request_id)
                     VALUES(?1,?2,?3)", params![session_id,turn,request_id],
                )?;
            }
        }
        tx.execute(
            "DELETE FROM managed_session_history_revert WHERE session_id=?1 AND request_id=?2",
            params![session_id, request_id],
        )?;
        operation["request_id"] = json!(request_id);
        operation["removed_count"] = json!(if rejected { 0 } else { removed.len() });
        operation.as_object_mut().unwrap().remove("removed_turns");
        operation.as_object_mut().unwrap().remove("kept_turns");
        tx.execute(
            "UPDATE managed_session_requests SET state=?2,payload_json=?3,updated_at=?4 WHERE request_id=?1",
            params![request_id,if rejected { "rejected" } else { "accepted" },serde_json::to_string(&operation)?,unix_now_i64()],
        )?;
        tx.commit()?;
        crate::session_service::changes::notify(session_id);
        Ok(operation)
    }

    pub(crate) fn history_revert_request(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, Box<dyn Error>> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT request_id FROM managed_session_history_revert WHERE session_id=?1",
                [session_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(crate) fn history_revision(&self, session_id: &str) -> Result<u64, Box<dyn Error>> {
        history_revision(&self.connection()?, session_id)
    }
}

pub(super) fn history_revision(
    connection: &Connection,
    session_id: &str,
) -> Result<u64, Box<dyn Error>> {
    Ok(connection.query_row(
        "SELECT COUNT(*) FROM managed_session_reverted_turns WHERE session_id=?1",
        [session_id],
        |row| row.get(0),
    )?)
}
