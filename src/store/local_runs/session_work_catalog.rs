//! Read-only work metadata. Use the same public-session exclusion and turn-state
//! reader as the conversation service; never return queue or event bodies.
use super::*;
use crate::session_service::runtime::control::SessionRuntimeReference;
use serde_json::json;

impl LocalRunLedger {
    pub(crate) fn session_work_catalog(
        &self,
        requested: &[String],
        limit: usize,
    ) -> Result<Value, Box<dyn Error>> {
        if !(1..=256).contains(&limit) || requested.len() > 200 {
            return Err("SESSION_LIMIT_INVALID".into());
        }
        if requested
            .iter()
            .any(|id| !id.starts_with("managed:") || id.len() > 128)
        {
            return Err("SESSION_MANAGED_ID_REQUIRED".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let requested = serde_json::to_string(requested)?;
        // Match the authoritative turn reader: only the last visible start
        // and a terminal from that same turn determine active status.
        let mut total = 0;
        let entries = {
            let mut statement = transaction.prepare(
                "WITH requested AS (SELECT value AS session_id FROM json_each(?1)),
                 started AS (
                    SELECT e.session_id,MAX(e.sequence) AS sequence
                    FROM managed_session_events e
                    WHERE CASE WHEN json_valid(e.payload_json)
                            THEN json_extract(e.payload_json,'$.event_type')='turn.started' ELSE 0 END
                      AND NOT EXISTS(SELECT 1 FROM managed_session_reverted_turns r
                          WHERE r.session_id=e.session_id AND r.turn_id=json_extract(e.payload_json,'$.turn_id'))
                    GROUP BY e.session_id
                 ), activity AS MATERIALIZED (
                    SELECT e.session_id FROM started
                    JOIN managed_session_events e USING(session_id,sequence)
                    WHERE json_extract(e.payload_json,'$.turn_id') <> ''
                      AND NOT EXISTS(SELECT 1 FROM managed_session_events t
                          WHERE t.session_id=e.session_id AND t.sequence>e.sequence
                            AND json_extract(t.payload_json,'$.turn_id')=json_extract(e.payload_json,'$.turn_id')
                            AND json_extract(t.payload_json,'$.event_type') IN ('turn.completed','turn.failed','turn.canceled'))
                    UNION SELECT session_id FROM managed_session_inbox
                    WHERE state IN ('queued','dispatching','accepted','running','delivery_unknown')
                    UNION SELECT session_id FROM managed_session_inbox_control
                    WHERE paused_reason IS NOT NULL OR active_item_id IS NOT NULL
                 ), candidates AS (
                    SELECT COALESCE(g.root_id,a.session_id) AS session_id FROM activity a
                    LEFT JOIN managed_session_segments g ON g.internal_id=a.session_id
                    UNION SELECT session_id FROM requested
                 ), visible AS MATERIALIZED (
                    SELECT s.session_id,COALESCE((
                        SELECT g.internal_id FROM managed_session_segments g
                        WHERE g.root_id=s.session_id ORDER BY g.number DESC LIMIT 1
                    ), s.session_id) AS runtime_id
                    FROM candidates JOIN managed_sessions s USING(session_id)
                    WHERE NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=s.session_id)
                      AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)
                      AND NOT EXISTS(SELECT 1 FROM managed_session_segments g WHERE g.internal_id=s.session_id)
                ), matching AS (
                    SELECT visible.*,activity.session_id IS NOT NULL AS active,COUNT(*) OVER () AS total
                    FROM visible LEFT JOIN activity ON activity.session_id=visible.runtime_id
                    WHERE (activity.session_id IS NOT NULL OR visible.session_id IN (SELECT session_id FROM requested))
                      AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=visible.runtime_id)
                      AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=visible.runtime_id)
                )
                 SELECT s.session_id,r.runtime_provider,r.provider_session_id,r.history_session_id,s.workspace_ref,s.project_id,
                    COALESCE(o.title,(SELECT substr(json_extract(e.payload_json,'$.payload.content'),1,80)
                        FROM managed_session_events e WHERE e.session_id=s.session_id
                        AND CASE WHEN json_valid(e.payload_json)
                            THEN json_extract(e.payload_json,'$.event_type')='message.user' ELSE 0 END
                        ORDER BY e.sequence LIMIT 1),'新对话'),s.updated_at,
                    c.paused_reason,c.active_item_id,COALESCE(c.updated_at,0),
                    (SELECT COUNT(*) FROM managed_session_inbox i WHERE i.session_id=r.session_id AND i.state IN ('queued','dispatching','delivery_unknown')),
                    COALESCE((SELECT MAX(i.revision) FROM managed_session_inbox i WHERE i.session_id=r.session_id),0),
                    r.session_id,matching.total
                 FROM matching JOIN managed_sessions s ON s.session_id=matching.session_id
                 JOIN managed_sessions r ON r.session_id=matching.runtime_id
                 LEFT JOIN managed_session_organization o ON o.session_id=s.session_id
                 LEFT JOIN managed_session_inbox_control c ON c.session_id=r.session_id
                 ORDER BY matching.active DESC,CAST(s.updated_at AS INTEGER) DESC,s.session_id LIMIT ?2"
            )?;
            let rows = statement.query_map(params![requested, limit as i64], |row| {
                let reference = SessionRuntimeReference {
                    session_id: row.get(0)?,
                    runtime_provider: row.get(1)?,
                    provider_session_id: row.get(2)?,
                    history_session_id: row.get(3)?,
                    workspace_ref: row
                        .get::<_, String>(4)
                        .map(|s| (!s.is_empty()).then_some(s))?,
                    project_id: row
                        .get::<_, String>(5)
                        .map(|s| (!s.is_empty()).then_some(s))?,
                };
                Ok((
                    reference,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, i64>(10)?,
                    row.get::<_, u64>(11)?,
                    row.get::<_, u64>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, usize>(14)?,
                ))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut states = Vec::with_capacity(entries.len());
        for (
            reference,
            title,
            updated,
            pause,
            active_item,
            queue_updated,
            queued_count,
            queue_revision,
            runtime_id,
            matched,
        ) in entries
        {
            total = matched;
            reference.validate().map_err(std::io::Error::other)?;
            let head = super::session_window::head(&transaction, &runtime_id)?;
            let turn_state = super::session_window::turn_state(&transaction, &runtime_id, head)?;
            states.push(json!({"session":reference,"title":title,"updated_at":updated,"turn_state":turn_state,
                "paused_reason":pause,"active_item_id":active_item,"queued_count":queued_count,
                "runtime_session_id":runtime_id,
                "queue_revision":format!("{queue_updated}:{queue_revision}")}));
        }
        transaction.commit()?;
        Ok(json!({"states":states,"total":total,"complete":total<=limit}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::events::SessionRuntimeEvent;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!(
                    "himind-work-catalog-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                )))
        }
        fn ledger(&self) -> LocalRunLedger {
            LocalRunLedger::new(self.0.join(LOCAL_RUN_DB_FILE))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.0.starts_with(std::env::temp_dir()) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }
    fn session(ledger: &LocalRunLedger, native: &str) -> SessionRuntimeReference {
        let reference = SessionRuntimeReference::new_managed(
            "personal.codex",
            native,
            Some("C:/fixture".into()),
            Some("project".into()),
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        ledger
            .update_session_organization(&reference.session_id, Some("工作标题"), None, None, None)
            .unwrap();
        reference
    }
    fn event(
        ledger: &LocalRunLedger,
        reference: &SessionRuntimeReference,
        id: &str,
        turn: &str,
        kind: &str,
    ) {
        ledger
            .append_session_event(&SessionRuntimeEvent {
                runtime_provider: reference.runtime_provider.clone(),
                provider_session_id: reference.provider_session_id.clone(),
                provider_event_id: id.into(),
                provider_sequence: None,
                turn_id: Some(turn.into()),
                event_type: kind.into(),
                occurred_at_ms: None,
                payload: json!({"content":"private-tool-and-queue-body"}),
            })
            .unwrap();
    }
    #[test]
    fn old_active_work_precedes_requested_idle_rows_without_exporting_bodies() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let active = session(&ledger, "old-active");
        let idle = session(&ledger, "new-idle");
        event(&ledger, &active, "s1", "older", "turn.started");
        event(&ledger, &active, "s2", "current", "turn.started");
        event(&ledger, &active, "e1", "older", "turn.completed");
        ledger
            .connection()
            .unwrap()
            .execute(
                "UPDATE managed_sessions SET updated_at='1' WHERE session_id=?1",
                params![active.session_id],
            )
            .unwrap();
        let page = ledger
            .session_work_catalog(&[idle.session_id.clone()], 1)
            .unwrap();
        assert_eq!(page["total"], 2);
        assert_eq!(page["complete"], false);
        assert_eq!(
            page["states"][0]["session"]["session_id"],
            active.session_id
        );
        assert_eq!(page["states"][0]["turn_state"]["active_turn"], "current");
        assert_eq!(page["states"][0]["turn_state"]["as_of_sequence"], 3);
        assert!(!page.to_string().contains("private-tool-and-queue-body"));
    }

    #[test]
    fn work_status_uses_the_current_executor_under_the_application_conversation() {
        use crate::store::local_runs::session_segments::SwitchIntent;

        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let root = session(&ledger, "original");
        let child = SessionRuntimeReference::new_managed(
            crate::runtime::acp::managed::OPENCODE_PROVIDER,
            "switched",
            root.workspace_ref.clone(),
            root.project_id.clone(),
        )
        .unwrap();
        ledger.register_session_binding(&child).unwrap();
        ledger
            .activate_session_segment(
                &root.session_id,
                &child.session_id,
                &SwitchIntent {
                    provider: child.runtime_provider.clone(),
                    access: "read_only".into(),
                    from: root.runtime_provider.clone(),
                    handoff: String::new(),
                    create_request: "switch-fixture".into(),
                    first_request: None,
                    approval: None,
                },
            )
            .unwrap();
        event(&ledger, &child, "start", "switched-turn", "turn.started");
        let page = ledger
            .session_work_catalog(&[root.session_id.clone(), child.session_id.clone()], 10)
            .unwrap();
        let row = &page["states"][0];
        assert_eq!(page["total"], 1);
        assert_eq!(row["session"]["session_id"], root.session_id);
        assert_eq!(row["session"]["runtime_provider"], child.runtime_provider);
        assert_eq!(row["runtime_session_id"], child.session_id);
        assert_eq!(row["title"], "工作标题");
        assert_eq!(row["turn_state"]["active_turn"], "switched-turn");

        event(&ledger, &child, "finish", "switched-turn", "turn.completed");
        let page = ledger
            .session_work_catalog(&[child.session_id], 10)
            .unwrap();
        assert_eq!(page["total"], 0);
    }

    #[test]
    fn deleted_rows_are_excluded_and_paused_queue_metadata_is_discoverable() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let deleted = session(&ledger, "deleted");
        let paused = session(&ledger, "paused");
        ledger
            .update_session_organization(&deleted.session_id, None, None, None, Some(true))
            .unwrap();
        ledger.connection().unwrap().execute("INSERT INTO managed_session_inbox_control(session_id,paused_reason,updated_at) VALUES(?1,'interrupted',123)",params![paused.session_id]).unwrap();
        let page = ledger
            .session_work_catalog(&[deleted.session_id], 256)
            .unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["complete"], true);
        assert_eq!(
            page["states"][0]["session"]["session_id"],
            paused.session_id
        );
        assert_eq!(page["states"][0]["paused_reason"], "interrupted");
        assert_eq!(page["states"][0]["queue_revision"], "123:0");
        assert!(ledger.session_work_catalog(&[], 0).is_err());
        assert!(ledger
            .session_work_catalog(&vec!["managed:x".into(); 201], 256)
            .is_err());
        assert!(ledger
            .session_work_catalog(&["other:private".into()], 256)
            .is_err());
    }
}
