//! Exact request/turn projections over the existing durable event stream.
use super::*;
use crate::session_service::runtime::{
    control::SessionRuntimeReference, events::SessionEventRecord,
};
use serde_json::json;

impl LocalRunLedger {
    pub(crate) fn session_request_observation(
        &self,
        reference: &SessionRuntimeReference,
        request_id: &str,
        expected_turn: Option<&str>,
    ) -> Result<Option<SessionEventRecord>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT sequence,observed_at,payload_json FROM managed_session_events
             WHERE session_id=?1 AND json_extract(payload_json,'$.event_type')='message.user'
               AND json_extract(payload_json,'$.payload.request_id')=?2
               AND (?3 IS NULL OR json_extract(payload_json,'$.turn_id')=?3)
             ORDER BY sequence LIMIT 2",
        )?;
        let rows = statement
            .query_map(
                params![reference.session_id, request_id, expected_turn],
                |row| {
                    Ok((
                        row.get::<_, u64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        // Ambiguous evidence is not proof of a single delivery.
        if rows.len() != 1 {
            return Ok(None);
        }
        let (sequence, observed_at, payload) = &rows[0];
        let event: crate::session_service::runtime::events::SessionRuntimeEvent =
            serde_json::from_str(payload)?;
        event.validate().map_err(std::io::Error::other)?;
        if event.runtime_provider != reference.runtime_provider
            || event.provider_session_id != reference.provider_session_id
            || event.turn_id.as_deref().is_none_or(str::is_empty)
        {
            return Ok(None);
        }
        if event.payload["delivery_evidence"] == "local_dispatch" {
            match event.runtime_provider.as_str() {
                crate::runtime::PROVIDER_CODEX => {}
                crate::session_service::runtime::deepseek_harness::PROVIDER
                | "acp.workbuddy"
                | crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER => {
                    let native_request = if reference.runtime_provider == "acp.workbuddy" {
                        let Some(id) = event.payload["native_request_id"].as_str() else {
                            return Ok(None);
                        };
                        if id.len() != 32
                            || !id
                                .bytes()
                                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                        {
                            return Ok(None);
                        }
                        Some(id)
                    } else {
                        None
                    };
                    let proved: bool = connection.query_row(
                        "SELECT EXISTS(SELECT 1 FROM managed_session_events WHERE session_id=?1 AND sequence>?2
                         AND json_extract(payload_json,'$.turn_id')=?3
                         AND json_extract(payload_json,'$.runtime_provider')=?4
                         AND json_extract(payload_json,'$.provider_session_id')=?5
                         AND json_extract(payload_json,'$.event_type')='turn.completed'
                         AND json_extract(payload_json,'$.payload.request_id')=?6
                         AND (?7 IS NULL OR json_extract(payload_json,'$.payload.native_request_id')=?7)
                         AND json_extract(payload_json,'$.payload.origin')='native_prompt_response'
                         AND json_extract(payload_json,'$.payload.outcome')='succeeded')",
                        params![reference.session_id,sequence,event.turn_id,event.runtime_provider,event.provider_session_id,request_id,native_request],
                        |row| row.get(0),
                    )?;
                    if !proved {
                        return Ok(None);
                    }
                }
                _ => return Ok(None),
            }
        }
        Ok(Some(SessionEventRecord {
            session_id: reference.session_id.clone(),
            sequence: *sequence,
            observed_at: observed_at.clone(),
            event,
        }))
    }

    pub(crate) fn session_turn_result(
        &self,
        reference: &SessionRuntimeReference,
        turn: &str,
    ) -> Result<Value, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let terminal: Option<(u64,String)> = transaction.query_row(
            "SELECT sequence,payload_json FROM managed_session_events WHERE session_id=?1
             AND json_extract(payload_json,'$.turn_id')=?2
             AND json_extract(payload_json,'$.event_type') IN ('turn.completed','turn.canceled','turn.failed')
             ORDER BY sequence DESC LIMIT 1", params![reference.session_id,turn],
            |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional()?;
        let through = terminal
            .as_ref()
            .map(|(sequence, _)| *sequence)
            .unwrap_or(i64::MAX as u64);
        let codex = reference.runtime_provider == crate::runtime::PROVIDER_CODEX;
        let allow_late_final = codex
            && terminal.as_ref().is_some_and(|(_, payload)| {
                serde_json::from_str::<Value>(payload)
                    .is_ok_and(|event| event["event_type"] == "turn.completed")
            });
        // The ledger sequence is arrival order. Codex history can supply the
        // exact turn's final answer after its completion event is already saved.
        let answer: Option<String> = transaction
            .query_row(
                "SELECT payload_json FROM managed_session_events WHERE session_id=?1
             AND json_extract(payload_json,'$.turn_id')=?2
             AND json_extract(payload_json,'$.event_type')='message.assistant'
             AND (?4=0 OR COALESCE(json_extract(payload_json,'$.payload.assistant_phase'),'')!='commentary')
             AND (sequence<=?3 OR (?5 AND json_extract(payload_json,'$.payload.assistant_phase')='final_answer'))
             ORDER BY CASE WHEN ?4 AND json_extract(payload_json,'$.payload.assistant_phase')='final_answer'
                      THEN 1 ELSE 0 END DESC, sequence DESC LIMIT 1",
                params![reference.session_id, turn, through, codex, allow_late_final],
                |row| row.get(0),
            )
            .optional()?;
        let cursor: u64 = transaction.query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM managed_session_events WHERE session_id=?1",
            params![reference.session_id],
            |row| row.get(0),
        )?;
        let valid = |payload: &str| -> Result<
            crate::session_service::runtime::events::SessionRuntimeEvent,
            Box<dyn Error>,
        > {
            let event: crate::session_service::runtime::events::SessionRuntimeEvent =
                serde_json::from_str(payload)?;
            event.validate().map_err(std::io::Error::other)?;
            if event.runtime_provider != reference.runtime_provider
                || event.provider_session_id != reference.provider_session_id
                || event.turn_id.as_deref() != Some(turn)
            {
                return Err("SESSION_EVENT_BINDING_MISMATCH".into());
            }
            Ok(event)
        };
        let mut state = "running";
        let mut failure = None;
        if let Some((_, payload)) = terminal.as_ref() {
            let event = valid(payload)?;
            state = match event.event_type.as_str() {
                "turn.completed" => "completed",
                "turn.canceled" => "canceled",
                _ if event.payload["outcome"] == "unknown" => "outcome_unknown",
                _ => "failed",
            };
            if state == "failed" && event.runtime_provider == crate::runtime::PROVIDER_CODEX {
                failure = event
                    .payload
                    .get("failure")
                    .filter(|value| {
                        crate::session_service::runtime::codex_events::valid_failure(value)
                    })
                    .cloned();
            }
        }
        let text = answer
            .as_deref()
            .map(valid)
            .transpose()?
            .and_then(|event| event.payload["content"].as_str().map(str::to_owned))
            .unwrap_or_default();
        transaction.commit()?;
        let mut result = json!({"state":state,"turn_id":turn,"text":text,"cursor":format!("{}:{cursor}",reference.session_id)});
        if let Some(failure) = failure {
            result["failure"] = failure;
        }
        Ok(result)
    }
}
