//! Bounded history windows and authoritative control state share one read snapshot.
use super::*;
use crate::session_service::runtime::events::SessionEventRecord;
use serde_json::json;

const VISIBLE_TURN: &str = "NOT EXISTS(SELECT 1 FROM managed_session_reverted_turns r
    WHERE r.session_id=e.session_id AND r.turn_id=json_extract(e.payload_json,'$.turn_id'))";

const ARTIFACT_EVENT: &str = "json_extract(e.payload_json,'$.event_type')='host.workflow_artifact'";
const LINKED_ARTIFACT: &str = "e.provider_event_id GLOB 'host:workflow-artifact:*'
    AND json_extract(e.payload_json,'$.provider_event_id')=e.provider_event_id
    AND typeof(json_extract(e.payload_json,'$.payload.artifact.name'))='text'
    AND length(trim(json_extract(e.payload_json,'$.payload.artifact.name')))>0
    AND length(json_extract(e.payload_json,'$.payload.artifact.sha256'))=64
    AND json_extract(e.payload_json,'$.payload.artifact.sha256') NOT GLOB '*[^a-f0-9]*'
    AND EXISTS(SELECT 1 FROM managed_session_events m
        WHERE m.session_id=e.session_id
          AND m.sequence=json_extract(e.payload_json,'$.payload.message_sequence')
          AND m.sequence<e.sequence
          AND json_extract(m.payload_json,'$.turn_id')=json_extract(e.payload_json,'$.turn_id')
          AND json_extract(m.payload_json,'$.runtime_provider')=json_extract(e.payload_json,'$.runtime_provider')
          AND json_extract(m.payload_json,'$.provider_session_id')=json_extract(e.payload_json,'$.provider_session_id')
          AND json_extract(m.payload_json,'$.event_type') IN ('message.user','message.assistant'))";
pub(crate) struct HandoffSources {
    pub(crate) opening: Vec<(u64, String)>,
    pub(crate) decisions: Vec<(u64, String)>,
    pub(crate) evidence: Vec<(u64, Value)>,
}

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
    let terminal: Option<(String,Option<String>,Option<String>)> = connection.query_row(
        "SELECT json_extract(payload_json,'$.event_type'),
         CASE WHEN json_extract(payload_json,'$.payload.outcome') IN ('unknown','authentication_required')
         THEN json_extract(payload_json,'$.payload.outcome') ELSE NULL END,
         CASE WHEN json_type(payload_json,'$.payload.failure')='object'
         THEN json_extract(payload_json,'$.payload.failure') ELSE NULL END FROM managed_session_events e
         WHERE e.session_id=?1 AND sequence>?2 AND sequence<=?3
         AND (?4 IS NULL OR json_extract(payload_json,'$.turn_id')=?4)
         AND NOT EXISTS(SELECT 1 FROM managed_session_reverted_turns r
             WHERE r.session_id=e.session_id AND r.turn_id=json_extract(e.payload_json,'$.turn_id'))
         AND json_extract(payload_json,'$.event_type') IN ('turn.completed','turn.canceled','turn.failed')
         ORDER BY sequence DESC LIMIT 1",params![id,started,head,turn],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).optional()?;
    let (outcome, detail, failure) = terminal.unwrap_or_default();
    let failure = failure.and_then(|value| serde_json::from_str::<Value>(&value).ok());
    Ok(
        json!({"as_of_sequence":head,"turn_id":turn,"active_turn":if outcome.is_empty(){turn.clone().unwrap_or_default()}else{String::new()},"outcome":outcome,"outcome_detail":detail,"failure":failure}),
    )
}

impl LocalRunLedger {
    pub(crate) fn handoff_sources(
        &self,
        id: &str,
        through: u64,
        expected_revision: u64,
        recent_start: u64,
    ) -> Result<HandoffSources, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        if super::session_history_revert::history_revision(&transaction, id)? != expected_revision {
            return Err("SESSION_SWITCH_HANDOFF_HISTORY_CHANGED".into());
        }
        let mut statement = transaction.prepare(&format!(
            "SELECT sequence, json_extract(payload_json,'$.payload.content') AS content
             FROM managed_session_events e
             WHERE e.session_id=?1 AND sequence<=?2 AND {VISIBLE_TURN}
               AND json_extract(payload_json,'$.event_type')='message.user'
               AND typeof(content)='text' AND length(trim(content))>0
             ORDER BY sequence LIMIT 4"
        ))?;
        let messages: Vec<(u64, String)> = statement
            .query_map(params![id, through], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut decisions = transaction.prepare(&format!(
            "WITH excerpts AS (
               SELECT sequence, json_extract(payload_json,'$.payload.content') AS content
                 FROM managed_session_events e
                WHERE e.session_id=?1 AND e.sequence>?2 AND e.sequence<?3 AND {VISIBLE_TURN}
                  AND json_extract(e.payload_json,'$.event_type')='message.user'
                  AND typeof(content)='text'
             ) SELECT sequence, content FROM excerpts
                WHERE content LIKE '%决定%' OR content LIKE '%约束%' OR content LIKE '%要求%'
                   OR content LIKE '%必须%' OR content LIKE '%不要%' OR content LIKE '%只允许%'
                   OR content LIKE '%未完成%' OR content LIKE '%接下来%' OR content LIKE '%待处理%'
                   OR content LIKE '%must %' OR content LIKE '%do not %' OR content LIKE '%decision%'
                   OR content LIKE '%remaining%' OR content LIKE '%next step%'
                ORDER BY sequence DESC LIMIT 4"
        ))?;
        let decisions = decisions
            .query_map(
                params![
                    id,
                    messages.last().map_or(0, |(sequence, _)| *sequence),
                    recent_start
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .collect::<rusqlite::Result<_>>()?;
        let mut evidence = transaction.prepare(&format!(
            "SELECT e.sequence, e.payload_json FROM managed_session_events e
             WHERE e.session_id=?1 AND e.sequence<=?2 AND {VISIBLE_TURN}
               AND (({ARTIFACT_EVENT}) AND ({LINKED_ARTIFACT})
                 OR (json_extract(e.payload_json,'$.event_type')='tool.completed'
                    AND json_extract(e.payload_json,'$.payload.review.origin')='host_file_tool'
                    AND json_extract(e.payload_json,'$.payload.review.check.kind')='file_readback'
                    AND json_extract(e.payload_json,'$.payload.review.check.outcome')='succeeded'))
             ORDER BY e.sequence DESC LIMIT 5"
        ))?;
        let evidence = evidence
            .query_map(params![id, through], |row| {
                Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?))
            })?
            .map(|row| {
                let (sequence, raw) = row?;
                Ok((sequence, serde_json::from_str(&raw)?))
            })
            .collect::<Result<_, Box<dyn Error>>>()?;
        Ok(HandoffSources {
            opening: messages,
            decisions,
            evidence,
        })
    }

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
        let visible = format!(
            "e.session_id=?1 AND {VISIBLE_TURN}
             AND (NOT coalesce({ARTIFACT_EVENT}, false) OR ({LINKED_ARTIFACT}))"
        );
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

    pub(crate) fn search_project_messages(
        &self,
        project: &str,
        query: &str,
        before: Option<i64>,
    ) -> Result<Value, Box<dyn Error>> {
        self.search_visible_messages(
            "s.project_id=?1",
            project,
            "e.rowid",
            Some(query),
            before,
            None,
        )
    }

    pub(crate) fn search_registered_messages(
        &self,
        projects: &[&str],
        query: &str,
        before: Option<i64>,
    ) -> Result<Value, Box<dyn Error>> {
        self.search_visible_messages(
            "s.project_id IN (SELECT value FROM json_each(?1))",
            &serde_json::to_string(projects)?,
            "e.rowid",
            Some(query),
            before,
            None,
        )
    }

    pub(crate) fn search_session_messages(
        &self,
        session: &str,
        query: Option<&str>,
        before: Option<i64>,
        expected_revision: u64,
    ) -> Result<Value, Box<dyn Error>> {
        self.search_visible_messages(
            "s.session_id=?1",
            session,
            "e.sequence",
            query,
            before,
            Some(expected_revision),
        )
    }

    fn search_visible_messages(
        &self,
        scope_predicate: &str,
        scope_id: &str,
        cursor_column: &str,
        query: Option<&str>,
        before: Option<i64>,
        expected_revision: Option<u64>,
    ) -> Result<Value, Box<dyn Error>> {
        const PAGE_SIZE: usize = 50;
        let query = query.map(|text| text.trim().to_lowercase());
        if query
            .as_ref()
            .is_some_and(|text| text.is_empty() || text.chars().count() > 200)
            || before.is_some_and(|id| id < 1)
        {
            return Err("SESSION_MESSAGE_SEARCH_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        if let Some(revision) = expected_revision {
            if super::session_history_revert::history_revision(&transaction, scope_id)? != revision
            {
                return Err("SESSION_MESSAGE_HISTORY_CHANGED".into());
            }
        }
        let (event_predicate, content) = if query.is_some() {
            (
                "json_extract(e.payload_json,'$.event_type') IN ('message.user','message.assistant')".to_owned(),
                "json_extract(e.payload_json,'$.payload.content')",
            )
        } else {
            (
                format!(
                    "(json_extract(e.payload_json,'$.event_type')='message.user'
                     OR ({ARTIFACT_EVENT} AND {LINKED_ARTIFACT}))"
                ),
                "CASE WHEN json_extract(e.payload_json,'$.event_type')='message.user'
                      THEN json_extract(e.payload_json,'$.payload.content')
                      ELSE json_extract(e.payload_json,'$.payload.artifact.name') END",
            )
        };
        let mut statement = transaction.prepare(&format!(
            "SELECT {cursor_column},e.session_id,e.sequence,coalesce(o.title,'新对话'),
                {content} AS text,s.project_id,json_extract(e.payload_json,'$.event_type')
             FROM managed_session_events e
             JOIN managed_sessions s ON s.session_id=e.session_id
             LEFT JOIN managed_session_organization o ON o.session_id=e.session_id
             WHERE {scope_predicate} AND s.runtime_provider<>'himind.builtin'
               AND (?2 IS NULL OR {cursor_column}<?2)
               AND {event_predicate}
               AND typeof(text)='text' AND {VISIBLE_TURN}
               AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=e.session_id)
               AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=e.session_id)
             ORDER BY {cursor_column} DESC"
        ))?;
        let mut rows = statement.query(params![scope_id, before])?;
        let mut matches = Vec::new();
        let mut last = None;
        let mut more = false;
        while let Some(row) = rows.next()? {
            let content = row.get_ref(4)?.as_str()?;
            let center = if let Some(query) = query.as_ref() {
                let folded = content.to_lowercase();
                let Some(offset) = folded.find(query) else {
                    continue;
                };
                folded[..offset].chars().count()
            } else {
                if content.trim().is_empty() {
                    continue;
                }
                0
            };
            if matches.len() == PAGE_SIZE {
                more = true;
                break;
            }
            let snippet = content
                .chars()
                .skip(center.saturating_sub(48))
                .take(160)
                .collect::<String>();
            last = Some(row.get::<_, i64>(0)?);
            matches.push(
                json!({"session_id":row.get::<_, String>(1)?, "sequence":row.get::<_, u64>(2)?,
                "title":row.get::<_, String>(3)?, "snippet":snippet, "project_id":row.get::<_, Option<String>>(5)?,
                "event_type":row.get::<_, String>(6)?}),
            );
        }
        Ok(json!({"matches":matches,"next_before":last.filter(|_| more)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::{
        control::SessionRuntimeReference, events::SessionRuntimeEvent,
    };

    #[test]
    fn project_message_search_paginates_and_excludes_reverted_deleted_and_foreign_events() {
        let root = std::env::temp_dir().join(format!(
            "himind-message-find-{}-{}",
            std::process::id(),
            super::super::unix_now_i64()
        ));
        let ledger = LocalRunLedger::new(root.join(LOCAL_RUN_DB_FILE));
        let mut connection = ledger.connection().unwrap();
        let transaction = connection.transaction().unwrap();
        for (session, project) in [
            ("managed:source", "fixture"),
            ("managed:foreign", "other"),
            ("managed:deleted", "fixture"),
        ] {
            transaction.execute(
                "INSERT INTO managed_sessions(session_id,runtime_provider,provider_session_id,project_id,created_at,updated_at)
                 VALUES(?1,'personal.codex',?1,?2,'1','1')", params![session, project],
            ).unwrap();
            let count = if session == "managed:source" { 53 } else { 1 };
            for sequence in 1..=count {
                let event = json!({"event_type":"message.assistant", "turn_id":format!("turn-{sequence}"),
                    "payload":{"content":format!("结果 ÉCLAIR {sequence}")}});
                transaction.execute(
                    "INSERT INTO managed_session_events(session_id,sequence,provider_event_id,observed_at,payload_json)
                     VALUES(?1,?2,CAST(?2 AS TEXT),'1',?3)", params![session,sequence,event.to_string()],
                ).unwrap();
            }
        }
        transaction.execute("INSERT INTO managed_session_reverted_turns VALUES('managed:source','turn-53','revert')", []).unwrap();
        transaction
            .execute(
                "INSERT INTO managed_session_deletions(session_id) VALUES('managed:deleted')",
                [],
            )
            .unwrap();
        transaction.commit().unwrap();
        drop(connection);
        let first = ledger
            .search_project_messages("fixture", "éclair", None)
            .unwrap();
        assert_eq!(first["matches"].as_array().unwrap().len(), 50);
        assert_eq!(first["matches"][0]["sequence"], 52);
        assert!(first["matches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["session_id"] == "managed:source"));
        let last = ledger
            .search_project_messages("fixture", "éclair", first["next_before"].as_i64())
            .unwrap();
        assert_eq!(last["matches"].as_array().unwrap().len(), 2);
        assert_eq!(last["matches"][1]["sequence"], 1);
        assert!(last["next_before"].is_null());
        let revision = ledger.history_revision("managed:source").unwrap();
        let scoped = ledger
            .search_session_messages("managed:source", Some("结果"), None, revision)
            .unwrap();
        assert_eq!(scoped["matches"], first["matches"]);
        assert_eq!(scoped["next_before"], 3);
        let older = ledger
            .search_session_messages("managed:source", Some("ÉCLAIR"), Some(3), revision)
            .unwrap();
        assert_eq!(older["matches"], last["matches"]);
        assert!(ledger
            .search_session_messages("managed:source", Some("结果"), None, revision + 1)
            .is_err());
        let global = ledger
            .search_registered_messages(&["fixture", "other"], "结果", None)
            .unwrap();
        assert_eq!(global["matches"][0]["project_id"], "other");
        assert_eq!(
            ledger
                .search_registered_messages(&["fixture"], "结果", None)
                .unwrap(),
            first
        );
        let connection = ledger.connection().unwrap();
        connection.execute(
            "INSERT INTO managed_session_events(session_id,sequence,provider_event_id,observed_at,payload_json)
             VALUES('managed:source',54,'question-54','1',?1)",
            [json!({"event_type":"message.user","turn_id":"turn-54","runtime_provider":"personal.codex","provider_session_id":"managed:source","provider_event_id":"question-54","payload":{"content":"核对交付"}}).to_string()],
        ).unwrap();
        for (sequence, source, event_id, provider_session) in [
            (55, 54, "host:workflow-artifact:valid", "managed:source"),
            (56, 53, "host:workflow-artifact:unrelated", "managed:source"),
            (57, 54, "provider-claimed-artifact", "managed:source"),
            (
                58,
                54,
                "host:workflow-artifact:foreign",
                "different-native-session",
            ),
        ] {
            let event = json!({
                "event_type":"host.workflow_artifact","turn_id":"turn-54","runtime_provider":"personal.codex",
                "provider_session_id":provider_session,"provider_event_id":event_id,
                "payload":{"message_sequence":source,"artifact":{"name":"验收结果.md","sha256":"a".repeat(64)}}
            });
            connection.execute(
                "INSERT INTO managed_session_events(session_id,sequence,provider_event_id,observed_at,payload_json)
                 VALUES('managed:source',?1,?2,'1',?3)",
                params![sequence, event_id, event.to_string()],
            ).unwrap();
        }
        let turns = ledger
            .search_session_messages("managed:source", None, None, revision)
            .unwrap();
        assert_eq!(turns["matches"].as_array().unwrap().len(), 2);
        assert_eq!(turns["matches"][0]["sequence"], 55);
        assert_eq!(turns["matches"][0]["event_type"], "host.workflow_artifact");
        assert_eq!(turns["matches"][0]["snippet"], "验收结果.md");
        assert_eq!(turns["matches"][1]["sequence"], 54);
        assert_eq!(turns["matches"][1]["snippet"], "核对交付");
        let window = ledger
            .session_event_window("managed:source", 53, "after", 10)
            .unwrap();
        let sequences: Vec<_> = window["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["sequence"].as_u64().unwrap())
            .collect();
        assert_eq!(sequences, vec![54, 55]);
        assert_eq!(window["has_more"], false);
        assert_eq!(window["head_sequence"], 58);
        let text_search = ledger
            .search_session_messages("managed:source", Some("验收结果"), None, revision)
            .unwrap();
        assert!(text_search["matches"].as_array().unwrap().is_empty());
        drop(connection);
        std::fs::remove_dir_all(root).unwrap();
    }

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
