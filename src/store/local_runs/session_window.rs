//! Bounded history windows and authoritative control state share one read snapshot.
use super::*;
use crate::session_service::runtime::events::SessionEventRecord;
use serde_json::json;

pub(super) fn head(connection: &Connection, id: &str) -> Result<u64, Box<dyn Error>> {
    if !connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM managed_sessions WHERE session_id=?1)",
        params![id],
        |row| row.get::<_, bool>(0),
    )? {
        return Err("SESSION_NOT_FOUND".into());
    }
    Ok(connection.query_row(
        "SELECT COALESCE(MAX(sequence),0) FROM managed_session_events WHERE session_id=?1",
        params![id],
        |row| row.get(0),
    )?)
}

pub(super) fn turn_state(
    connection: &Connection,
    id: &str,
    head: u64,
) -> Result<Value, Box<dyn Error>> {
    let start: Option<(u64, Option<String>)> = connection.query_row(
        "SELECT sequence,json_extract(payload_json,'$.turn_id') FROM managed_session_events e
         WHERE e.session_id=?1 AND sequence<=?2 AND json_extract(payload_json,'$.event_type')='turn.started'
         AND NOT EXISTS(SELECT 1 FROM managed_session_reverted_turns r
             WHERE r.session_id=e.session_id AND r.turn_id=json_extract(e.payload_json,'$.turn_id'))
         ORDER BY sequence DESC LIMIT 1", params![id,head], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    let (started, turn) = start.unwrap_or((0, None));
    let terminal: Option<(String,Option<String>)> = connection.query_row(
        "SELECT json_extract(payload_json,'$.event_type'),
         CASE WHEN json_extract(payload_json,'$.payload.outcome') IN ('unknown','authentication_required')
         THEN json_extract(payload_json,'$.payload.outcome') ELSE NULL END FROM managed_session_events e
         WHERE e.session_id=?1 AND sequence>?2 AND sequence<=?3
         AND (?4 IS NULL OR json_extract(payload_json,'$.turn_id')=?4)
         AND NOT EXISTS(SELECT 1 FROM managed_session_reverted_turns r
             WHERE r.session_id=e.session_id AND r.turn_id=json_extract(e.payload_json,'$.turn_id'))
         AND json_extract(payload_json,'$.event_type') IN ('turn.completed','turn.canceled','turn.failed')
         ORDER BY sequence DESC LIMIT 1",params![id,started,head,turn],|row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    let (outcome, detail) = terminal.unwrap_or_default();
    Ok(
        json!({"as_of_sequence":head,"turn_id":turn,"active_turn":if outcome.is_empty(){turn.clone().unwrap_or_default()}else{String::new()},"outcome":outcome,"outcome_detail":detail}),
    )
}

impl LocalRunLedger {
    pub(crate) fn session_turn_state(&self, id: &str) -> Result<Value, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let head = head(&transaction, id)?;
        let state = turn_state(&transaction, id, head)?;
        transaction.commit()?;
        Ok(state)
    }

    pub(crate) fn session_event_window(
        &self,
        id: &str,
        position: u64,
        direction: &str,
        limit: usize,
    ) -> Result<Value, Box<dyn Error>> {
        if !(1..=200).contains(&limit)
            || position > i64::MAX as u64
            || !matches!(direction, "after" | "before" | "latest")
        {
            return Err("SESSION_EVENT_PAGE_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let head = head(&transaction, id)?;
        let (comparison, order) = match direction {
            "before" => ("<", "DESC"),
            "latest" => ("<=", "DESC"),
            _ => (">", "ASC"),
        };
        let boundary = if direction == "latest" {
            head
        } else {
            position
        };
        let visible = "e.session_id=?1 AND NOT EXISTS(SELECT 1 FROM managed_session_reverted_turns r
             WHERE r.session_id=e.session_id AND r.turn_id=json_extract(e.payload_json,'$.turn_id'))";
        let mut statement=transaction.prepare(&format!(
            "SELECT sequence,observed_at,payload_json FROM managed_session_events e
             WHERE {visible} AND sequence {comparison} ?2 AND sequence<=?3 ORDER BY sequence {order} LIMIT ?4"
        ))?;
        let mut events = Vec::new();
        for row in statement.query_map(params![id, boundary, head, limit as u64], |row| {
            Ok((
                row.get::<_, u64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })? {
            let (sequence, observed_at, payload) = row?;
            events.push(SessionEventRecord {
                session_id: id.into(),
                sequence,
                observed_at,
                event: serde_json::from_str(&payload)?,
            });
        }
        drop(statement);
        if direction != "after" {
            events.reverse();
        }
        let first = events
            .first()
            .map(|event| event.sequence)
            .unwrap_or(position);
        let last = events
            .last()
            .map(|event| event.sequence)
            .unwrap_or(position);
        let has_previous: bool=transaction.query_row(&format!("SELECT EXISTS(SELECT 1 FROM managed_session_events e WHERE {visible} AND sequence<?2)"),params![id,first],|row|row.get(0))?;
        let has_more: bool=transaction.query_row(&format!("SELECT EXISTS(SELECT 1 FROM managed_session_events e WHERE {visible} AND sequence>?2 AND sequence<=?3)"),params![id,last,head],|row|row.get(0))?;
        let history_revision = super::session_history_revert::history_revision(&transaction, id)?;
        let state = turn_state(&transaction, id, head)?;
        transaction.commit()?;
        Ok(
            json!({"events":events,"cursor":format!("{id}:{last}"),"previous_cursor":format!("{id}:{first}"),"has_more":has_more,"has_previous":has_previous,"head_sequence":head,"history_revision":history_revision,"turn_state":state}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::{
        control::SessionRuntimeReference, events::SessionRuntimeEvent,
    };

    #[test]
    fn thousand_event_windows_stay_bounded_with_stable_backfill_live_append_and_independent_turn_state(
    ) {
        let root = std::env::temp_dir().join(format!(
            "himind-window-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join(LOCAL_RUN_DB_FILE));
        let reference =
            SessionRuntimeReference::new_managed("himind.builtin", "native-long", None, None)
                .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let mut connection = ledger.connection().unwrap();
        let transaction = connection.transaction().unwrap();
        let mut event = SessionRuntimeEvent {
            runtime_provider: "himind.builtin".into(),
            provider_session_id: "native-long".into(),
            provider_event_id: String::new(),
            provider_sequence: None,
            turn_id: Some("active-turn".into()),
            event_type: String::new(),
            occurred_at_ms: None,
            payload: json!({}),
        };
        for index in 0..1201 {
            event.provider_event_id = format!("native-{index}");
            event.event_type = if index == 0 {
                "turn.started"
            } else {
                "message.assistant"
            }
            .into();
            event.payload = json!({"content":format!("历史消息 {index}")});
            LocalRunLedger::append_session_event_in(&transaction, &event).unwrap();
        }
        transaction.commit().unwrap();
        drop(connection);
        let id = &reference.session_id;
        let latest = ledger.session_event_window(id, 0, "latest", 100).unwrap();
        assert_eq!(latest["events"].as_array().unwrap().len(), 100);
        assert_eq!(latest["events"][0]["sequence"], 1102);
        assert_eq!(latest["has_previous"], true);
        assert_eq!(latest["has_more"], false);
        assert_eq!(
            latest["turn_state"]["active_turn"], "active-turn",
            "start lies outside the window"
        );
        let older = ledger
            .session_event_window(id, 1102, "before", 100)
            .unwrap();
        assert_eq!(older["events"][0]["sequence"], 1002);
        assert_eq!(older["events"][99]["sequence"], 1101);
        event.provider_event_id = "late-old-end".into();
        event.turn_id = Some("old-turn".into());
        event.event_type = "turn.completed".into();
        ledger.append_session_event(&event).unwrap();
        let after_append = ledger
            .session_event_window(id, 1102, "before", 100)
            .unwrap();
        assert_eq!(
            older["events"], after_append["events"],
            "new arrivals cannot shift historical pages"
        );
        assert_eq!(after_append["turn_state"]["active_turn"], "active-turn");
        let forward = ledger.session_event_window(id, 1201, "after", 100).unwrap();
        assert_eq!(forward["events"].as_array().unwrap().len(), 1);
        assert_eq!(forward["events"][0]["sequence"], 1202);
        event.provider_event_id = "active-end".into();
        event.turn_id = Some("active-turn".into());
        event.event_type = "turn.canceled".into();
        ledger.append_session_event(&event).unwrap();
        let state = ledger.session_turn_state(id).unwrap();
        assert_eq!(state["active_turn"], "");
        assert_eq!(state["outcome"], "turn.canceled");
        let mut before = 1204;
        let mut seen = HashSet::new();
        loop {
            let page = ledger
                .session_event_window(id, before, "before", 100)
                .unwrap();
            let rows = page["events"].as_array().unwrap();
            assert!(rows.len() <= 100);
            for row in rows {
                assert!(
                    seen.insert(row["sequence"].as_u64().unwrap()),
                    "pages must not overlap"
                );
            }
            if page["has_previous"] == false {
                break;
            }
            before = rows[0]["sequence"].as_u64().unwrap();
        }
        assert_eq!(seen.len(), 1203);
        assert!(ledger
            .session_event_window(id, u64::MAX, "before", 100)
            .is_err());
        assert!(ledger.session_event_window(id, 0, "unknown", 100).is_err());
        assert!(ledger.session_event_window(id, 0, "latest", 201).is_err());
        assert!(ledger
            .session_event_window("missing", 0, "latest", 100)
            .is_err());
        event.provider_event_id = "unknown-start".into();
        event.turn_id = Some("unknown-turn".into());
        event.event_type = "turn.started".into();
        ledger.append_session_event(&event).unwrap();
        event.provider_event_id = "unknown-end".into();
        event.event_type = "turn.failed".into();
        event.payload = json!({"outcome":"unknown","private":"must not enter control state"});
        ledger.append_session_event(&event).unwrap();
        let old_page = ledger.session_event_window(id, 100, "before", 20).unwrap();
        assert_eq!(old_page["turn_state"]["active_turn"], "");
        assert_eq!(old_page["turn_state"]["outcome_detail"], "unknown");
        assert!(!old_page["turn_state"].to_string().contains("private"));
        event.provider_event_id = "next-start".into();
        event.turn_id = Some("next-turn".into());
        event.event_type = "turn.started".into();
        ledger.append_session_event(&event).unwrap();
        let next = ledger.session_turn_state(id).unwrap();
        assert_eq!(next["active_turn"], "next-turn");
        assert!(
            next["outcome_detail"].is_null(),
            "old unknown reason cannot leak into a new turn"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
