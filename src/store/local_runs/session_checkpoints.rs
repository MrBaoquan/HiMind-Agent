use super::*;
use crate::session_service::runtime::control::SessionRuntimeReference;
use crate::session_service::runtime::events::SessionRuntimeEvent;

fn unix_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

impl LocalRunLedger {
    pub(crate) fn session_checkpoint(
        &self,
        session_id: &str,
    ) -> Result<Option<(i64, Value)>, Box<dyn Error>> {
        let connection = self.connection()?;
        let row:Option<(i64,String)>=connection.query_row(
            "SELECT provider_sequence,projection_json FROM managed_session_checkpoints WHERE session_id=?1",
            params![session_id], |row| Ok((row.get(0)?,row.get(1)?))
        ).optional()?;
        row.map(|(sequence, json)| Ok((sequence, serde_json::from_str(&json)?)))
            .transpose()
    }

    /// Compare-and-swap the source checkpoint in the same transaction as the
    /// optional safe event. A failed insert cannot advance the source position.
    pub(crate) fn commit_session_checkpoint(
        &self,
        reference: &SessionRuntimeReference,
        expected: Option<i64>,
        sequence: i64,
        projection: &Value,
        event: Option<&SessionRuntimeEvent>,
    ) -> Result<(), Box<dyn Error>> {
        if !(-1..=9_007_199_254_740_991).contains(&sequence)
            || expected.is_some_and(|v| sequence <= v)
        {
            return Err(std::io::Error::other("SESSION_CHECKPOINT_INVALID").into());
        }
        reference.validate().map_err(std::io::Error::other)?;
        // Adapter-specific sanitization stays at the runtime boundary. The
        // generic ledger accepts a bounded opaque checkpoint for any provider.
        if !projection.is_object() || serde_json::to_vec(projection)?.len() > 65_536 {
            return Err(std::io::Error::other("SESSION_PROJECTION_INVALID").into());
        }
        if let Some(event) = event {
            event.validate().map_err(std::io::Error::other)?;
            if event.event_type.starts_with("host.")
                || event.provider_event_id.starts_with("host:")
                || event.runtime_provider != reference.runtime_provider
                || event.provider_session_id != reference.provider_session_id
                || event.provider_sequence != Some(sequence)
            {
                return Err(std::io::Error::other("SESSION_CHECKPOINT_EVENT_MISMATCH").into());
            }
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let identity:Option<(String,String,String,String)>=transaction.query_row(
            "SELECT runtime_provider,provider_session_id,workspace_ref,project_id FROM managed_sessions WHERE session_id=?1",params![reference.session_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))
        ).optional()?;
        if identity
            != Some((
                reference.runtime_provider.clone(),
                reference.provider_session_id.clone(),
                reference.workspace_ref.clone().unwrap_or_default(),
                reference.project_id.clone().unwrap_or_default(),
            ))
        {
            return Err(std::io::Error::other("SESSION_BINDING_CHANGED").into());
        }
        let actual: Option<i64> = transaction
            .query_row(
                "SELECT provider_sequence FROM managed_session_checkpoints WHERE session_id=?1",
                params![reference.session_id],
                |row| row.get(0),
            )
            .optional()?;
        if actual != expected {
            return Err(std::io::Error::other("SESSION_CHECKPOINT_CHANGED").into());
        }
        if let Some(event) = event {
            let stored = Self::append_session_event_in(&transaction, event)?
                .ok_or_else(|| std::io::Error::other("SESSION_BINDING_CHANGED"))?;
            if stored.session_id != reference.session_id {
                return Err(std::io::Error::other("SESSION_BINDING_CHANGED").into());
            }
        }
        transaction.execute("INSERT INTO managed_session_checkpoints(session_id,provider_sequence,projection_json,updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(session_id) DO UPDATE SET provider_sequence=excluded.provider_sequence,projection_json=excluded.projection_json,updated_at=excluded.updated_at",params![reference.session_id,sequence,serde_json::to_string(projection)?,unix_seconds()])?;
        transaction.commit()?;
        if let Some(event) = event {
            crate::session_service::turn_snapshots::terminal(
                &reference.session_id,
                event.turn_id.as_deref(),
                &event.event_type,
            );
            crate::session_service::changes::notify(&reference.session_id);
        }
        Ok(())
    }

    pub(crate) fn set_session_stream_state(
        &self,
        session_id: &str,
        state: &str,
    ) -> Result<(), Box<dyn Error>> {
        if !matches!(
            state,
            "connecting"
                | "replaying"
                | "live"
                | "retrying"
                | "stopped"
                | "capacity_limited"
                | "ready"
        ) {
            return Err(std::io::Error::other("SESSION_STREAM_STATE_INVALID").into());
        }
        self.connection()?.execute("INSERT INTO managed_session_stream_states(session_id,state,last_error,updated_at) VALUES(?1,?2,'',?3) ON CONFLICT(session_id) DO UPDATE SET state=excluded.state,last_error='',updated_at=excluded.updated_at",params![session_id,state,unix_seconds()])?;
        Ok(())
    }

    pub(crate) fn session_stream_state(&self, session_id: &str) -> Result<Value, Box<dyn Error>> {
        let row:Option<(String,String,i64)>=self.connection()?.query_row("SELECT state,last_error,updated_at FROM managed_session_stream_states WHERE session_id=?1",params![session_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
        Ok(match row {
            Some((state, error, updated_at)) => {
                let stale = matches!(state.as_str(), "connecting" | "replaying" | "live")
                    && unix_seconds().saturating_sub(updated_at) > 30;
                serde_json::json!({"state":if stale {"stale"} else {&state},"last_error":error,"updated_at":updated_at,"stale":stale})
            }
            None => serde_json::json!({"state":"not_started","stale":false}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (LocalRunLedger, SessionRuntimeReference) {
        let root = std::env::temp_dir().join(format!(
            "himind-checkpoint-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let reference =
            SessionRuntimeReference::new_managed("himind.builtin", "checkpoint-native", None, None)
                .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        (ledger, reference)
    }

    fn frame(seq: i64, kind: &str, data: Value) -> Value {
        json!({"type":"session/event","sessionId":"checkpoint-native","event":{"type":kind,"seq":seq,"time":seq+1000,"data":data}})
    }

    #[test]
    fn checkpoint_and_event_commit_atomically_restore_safe_context_and_compare_source_position() {
        let (ledger, reference) = fixture();
        let mut projector = crate::runtime::builtin::interactive_event_projector();
        for raw in [
            frame(0, "turn/start", json!({"turn":5})),
            frame(
                1,
                "tool/call",
                json!({"callId":"call","name":"safe name","arguments":{"credential":"DO_NOT_STORE"}}),
            ),
        ] {
            let projected = projector.project(&raw).unwrap();
            let event = crate::session_service::runtime::dsh::observed_event(&raw, &projected);
            let sequence = event.provider_sequence.unwrap();
            ledger
                .commit_session_checkpoint(
                    &reference,
                    if sequence == 0 {
                        None
                    } else {
                        Some(sequence - 1)
                    },
                    sequence,
                    &projector.checkpoint("checkpoint-native").unwrap(),
                    Some(&event),
                )
                .unwrap();
        }
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        let (sequence, projection) = reopened
            .session_checkpoint(&reference.session_id)
            .unwrap()
            .unwrap();
        assert_eq!(sequence, 1);
        assert!(!projection.to_string().contains("DO_NOT_STORE"));
        let mut projector = crate::runtime::builtin::interactive_event_projector();
        projector.restore("checkpoint-native", &projection).unwrap();
        let raw = frame(
            2,
            "tool/result",
            json!({"message":{"content":[{"toolCallId":"call"}]}}),
        );
        let projected = projector.project(&raw).unwrap();
        assert_eq!(projected.label, "safe name");
        assert_eq!(projected.turn_id, "turn-5");
        let event = crate::session_service::runtime::dsh::observed_event(&raw, &projected);
        let next = projector.checkpoint("checkpoint-native").unwrap();
        assert!(reopened
            .commit_session_checkpoint(&reference, None, 2, &next, Some(&event))
            .unwrap_err()
            .to_string()
            .contains("SESSION_CHECKPOINT_CHANGED"));
        assert_eq!(
            reopened
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0
                .len(),
            2
        );
        // A checkpoint write failure must roll back the event inserted earlier
        // in the transaction. This reproduces disk/constraint failure ordering.
        reopened.connection().unwrap().execute_batch("CREATE TRIGGER fail_checkpoint BEFORE UPDATE ON managed_session_checkpoints BEGIN SELECT RAISE(ABORT,'fixture checkpoint write failure'); END;").unwrap();
        assert!(reopened
            .commit_session_checkpoint(&reference, Some(1), 2, &next, Some(&event))
            .is_err());
        assert_eq!(
            reopened
                .session_checkpoint(&reference.session_id)
                .unwrap()
                .unwrap()
                .0,
            1
        );
        assert_eq!(
            reopened
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0
                .len(),
            2
        );
        reopened
            .connection()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_checkpoint;")
            .unwrap();
        reopened
            .commit_session_checkpoint(&reference, Some(1), 2, &next, Some(&event))
            .unwrap();
        assert_eq!(
            reopened
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0
                .len(),
            3
        );
        assert!(projector.restore("checkpoint-native",&json!({"current_turn":"turn-5","next_sequence":3,"tool_labels":{},"raw_args":"secret"})).is_err());
        let other =
            SessionRuntimeReference::new_managed("himind.builtin", "other-native", None, None)
                .unwrap();
        reopened.register_session_binding(&other).unwrap();
        assert!(reopened
            .session_checkpoint(&other.session_id)
            .unwrap()
            .is_none());
        assert!(reopened
            .commit_session_checkpoint(&other, None, 2, &next, Some(&event))
            .is_err());
    }

    #[test]
    fn stream_health_marks_abandoned_live_state_stale_and_rejects_unknown_states() {
        let (ledger, reference) = fixture();
        assert_eq!(
            ledger.session_stream_state(&reference.session_id).unwrap()["state"],
            "not_started"
        );
        ledger
            .set_session_stream_state(&reference.session_id, "live")
            .unwrap();
        assert_eq!(
            ledger.session_stream_state(&reference.session_id).unwrap()["state"],
            "live"
        );
        ledger
            .connection()
            .unwrap()
            .execute(
                "UPDATE managed_session_stream_states SET updated_at=0 WHERE session_id=?1",
                params![reference.session_id],
            )
            .unwrap();
        assert_eq!(
            ledger.session_stream_state(&reference.session_id).unwrap()["state"],
            "stale"
        );
        ledger
            .set_session_stream_state(&reference.session_id, "stopped")
            .unwrap();
        assert_eq!(
            ledger.session_stream_state(&reference.session_id).unwrap()["state"],
            "stopped"
        );
        assert!(ledger
            .set_session_stream_state(&reference.session_id, "fake_live")
            .is_err());
    }

    #[test]
    fn v4_migration_retains_existing_observations_and_adds_empty_checkpoints() {
        let root = std::env::temp_dir().join(format!(
            "himind-v4-upgrade-{}-{}",
            std::process::id(),
            unix_seconds()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("local-runs.sqlite3");
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("CREATE TABLE local_schema_migrations(version INTEGER PRIMARY KEY); INSERT INTO local_schema_migrations VALUES(4);
            CREATE TABLE managed_sessions(session_id TEXT PRIMARY KEY,runtime_provider TEXT NOT NULL,provider_session_id TEXT NOT NULL,history_session_id TEXT UNIQUE,workspace_ref TEXT NOT NULL,project_id TEXT NOT NULL,created_at TEXT NOT NULL,updated_at TEXT NOT NULL,UNIQUE(runtime_provider,provider_session_id));
            CREATE TABLE managed_session_events(session_id TEXT NOT NULL,sequence INTEGER NOT NULL,provider_event_id TEXT NOT NULL,observed_at TEXT NOT NULL,payload_json TEXT NOT NULL,PRIMARY KEY(session_id,sequence),UNIQUE(session_id,provider_event_id));").unwrap();
        let reference =
            SessionRuntimeReference::new_managed("himind.builtin", "checkpoint-native", None, None)
                .unwrap();
        connection.execute("INSERT INTO managed_sessions VALUES(?1,'himind.builtin','checkpoint-native',NULL,'','','1','1')",params![reference.session_id]).unwrap();
        let raw = frame(0, "turn/start", json!({"turn":3}));
        let event = crate::session_service::runtime::dsh::observed_event(
            &raw,
            &crate::runtime::builtin::interactive_event_projector()
                .project(&raw)
                .unwrap(),
        );
        connection
            .execute(
                "INSERT INTO managed_session_events VALUES(?1,1,?2,'1',?3)",
                params![
                    reference.session_id,
                    event.provider_event_id,
                    serde_json::to_string(&event).unwrap()
                ],
            )
            .unwrap();
        drop(connection);
        let ledger = LocalRunLedger::new(path);
        assert_eq!(
            ledger
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0
                .len(),
            1
        );
        assert!(ledger
            .session_checkpoint(&reference.session_id)
            .unwrap()
            .is_none());
        assert_eq!(
            ledger.session_stream_state(&reference.session_id).unwrap()["state"],
            "not_started"
        );
        let version: i64 = ledger
            .connection()
            .unwrap()
            .query_row(
                "SELECT MAX(version) FROM local_schema_migrations",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }
}
