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
        // Match the authoritative turn reader: an old turn's late terminal event
        // must not hide a newer active turn. Active and paused work precedes the
        // explicitly requested idle rows, so an old pending question is discoverable.
        let active = "EXISTS(SELECT 1 FROM managed_session_events e
            WHERE e.session_id=s.session_id AND json_extract(e.payload_json,'$.event_type')='turn.started'
            AND e.sequence=(SELECT MAX(n.sequence) FROM managed_session_events n WHERE n.session_id=s.session_id
                AND json_extract(n.payload_json,'$.event_type')='turn.started')
            AND NOT EXISTS(SELECT 1 FROM managed_session_events t WHERE t.session_id=s.session_id AND t.sequence>e.sequence
                AND json_extract(t.payload_json,'$.event_type') IN ('turn.completed','turn.failed','turn.canceled')
                AND (json_extract(e.payload_json,'$.turn_id') IS NULL OR json_extract(t.payload_json,'$.turn_id')=json_extract(e.payload_json,'$.turn_id'))))
            OR EXISTS(SELECT 1 FROM managed_session_inbox i WHERE i.session_id=s.session_id
                AND i.state IN ('queued','dispatching','accepted','running','delivery_unknown'))
            OR EXISTS(SELECT 1 FROM managed_session_inbox_control c WHERE c.session_id=s.session_id
                AND (c.paused_reason IS NOT NULL OR c.active_item_id IS NOT NULL))";
        let filter = format!("NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=s.session_id)
            AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)
            AND (s.session_id IN (SELECT value FROM json_each(?1)) OR ({active}))");
        let total: usize = transaction.query_row(
            &format!("SELECT COUNT(*) FROM managed_sessions s WHERE {filter}"),
            params![requested],
            |row| row.get(0),
        )?;
        let entries = {
            let mut statement = transaction.prepare(&format!(
                "SELECT s.session_id,s.runtime_provider,s.provider_session_id,s.history_session_id,s.workspace_ref,s.project_id,
                    COALESCE(o.title,(SELECT substr(json_extract(e.payload_json,'$.payload.content'),1,80)
                        FROM managed_session_events e WHERE e.session_id=s.session_id AND json_extract(e.payload_json,'$.event_type')='message.user'
                        ORDER BY e.sequence LIMIT 1),'新对话'),s.updated_at,
                    c.paused_reason,c.active_item_id,COALESCE(c.updated_at,0),
                    (SELECT COUNT(*) FROM managed_session_inbox i WHERE i.session_id=s.session_id AND i.state IN ('queued','dispatching','delivery_unknown')),
                    COALESCE((SELECT MAX(i.revision) FROM managed_session_inbox i WHERE i.session_id=s.session_id),0)
                 FROM managed_sessions s LEFT JOIN managed_session_organization o ON o.session_id=s.session_id
                 LEFT JOIN managed_session_inbox_control c ON c.session_id=s.session_id
                 WHERE {filter} ORDER BY CASE WHEN ({active}) THEN 0 ELSE 1 END,CAST(s.updated_at AS INTEGER) DESC,s.session_id LIMIT ?2"
            ))?;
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
        ) in entries
        {
            reference.validate().map_err(std::io::Error::other)?;
            let head = super::session_window::head(&transaction, &reference.session_id)?;
            let turn_state =
                super::session_window::turn_state(&transaction, &reference.session_id, head)?;
            states.push(json!({"session":reference,"title":title,"updated_at":updated,"turn_state":turn_state,
                "paused_reason":pause,"active_item_id":active_item,"queued_count":queued_count,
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
