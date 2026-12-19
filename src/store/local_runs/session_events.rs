use super::*;
use crate::session_service::runtime::events::{SessionEventRecord, SessionRuntimeEvent};

pub(crate) struct ManagedHistoryEntry {
    pub reference: crate::session_service::runtime::control::SessionRuntimeReference,
    pub title: Option<String>,
    pub updated_at_ms: Option<i64>,
    pub message_count: usize,
}

impl LocalRunLedger {
    pub(crate) fn conversation_dates(
        &self,
        id: &str,
    ) -> Result<Option<(String, String)>, Box<dyn Error>> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT created_at, updated_at FROM managed_sessions WHERE session_id=?1
             AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles WHERE session_id=?1)
             AND NOT EXISTS(SELECT 1 FROM managed_session_segments WHERE internal_id=?1)",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    pub(crate) fn latest_session_context_usage(
        &self,
        reference: &crate::session_service::runtime::control::SessionRuntimeReference,
    ) -> Result<Option<Value>, Box<dyn Error>> {
        use crate::session_service::runtime::codex_events::CONTEXT_USAGE_EVENT;
        let payload: Option<String> = self
            .connection()?
            .query_row(
                "SELECT payload_json FROM managed_session_events e WHERE session_id=?1
                 AND json_extract(payload_json,'$.event_type')=?2
                 AND json_extract(payload_json,'$.runtime_provider')=?3
                 AND json_extract(payload_json,'$.provider_session_id')=?4
                 AND NOT EXISTS(SELECT 1 FROM managed_session_reverted_turns r
                   WHERE r.session_id=e.session_id AND r.turn_id=json_extract(e.payload_json,'$.turn_id'))
                 ORDER BY sequence DESC LIMIT 1",
                params![reference.session_id, CONTEXT_USAGE_EVENT,
                    reference.runtime_provider, reference.provider_session_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let event: SessionRuntimeEvent = serde_json::from_str(&payload)?;
        if event.runtime_provider != reference.runtime_provider
            || event.provider_session_id != reference.provider_session_id
        {
            return Ok(None);
        }
        Ok(Some(event.payload))
    }

    pub(crate) fn failed_request_message(
        &self,
        reference: &crate::session_service::runtime::control::SessionRuntimeReference,
        request_id: &str,
        turn: Option<&str>,
    ) -> Result<Option<SessionEventRecord>, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let mut statement = transaction.prepare(
            "SELECT sequence,observed_at,payload_json FROM managed_session_events
             WHERE session_id=?1 AND json_extract(payload_json,'$.event_type')='message.user'
             AND json_extract(payload_json,'$.payload.request_id')=?2
             AND (?3 IS NULL OR json_extract(payload_json,'$.turn_id')=?3)
             ORDER BY sequence DESC LIMIT 2",
        )?;
        let rows = statement.query_map(params![reference.session_id, request_id, turn], |row| {
            Ok((
                row.get::<_, u64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let found: Vec<_> = rows.collect::<Result<_, _>>()?;
        if found.len() != 1 {
            return Ok(None);
        }
        let (sequence, observed_at, payload) = &found[0];
        let event: SessionRuntimeEvent = serde_json::from_str(payload)?;
        event.validate().map_err(std::io::Error::other)?;
        if event.runtime_provider != reference.runtime_provider
            || event.provider_session_id != reference.provider_session_id
            || event.turn_id.as_deref().is_none_or(str::is_empty)
            || event.payload["content"].as_str().is_none_or(|content| {
                content.trim().is_empty() || content.encode_utf16().count() > 32_000
            })
        {
            return Ok(None);
        }
        let latest: Option<(u64, String)> = transaction.query_row(
            "SELECT sequence,payload_json FROM managed_session_events WHERE session_id=?1
             AND json_extract(payload_json,'$.event_type') IN ('turn.started','turn.completed','turn.canceled','turn.failed')
             ORDER BY sequence DESC LIMIT 1", params![reference.session_id],
            |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional()?;
        let Some((terminal_sequence, terminal)) = latest else {
            return Ok(None);
        };
        let terminal: SessionRuntimeEvent = serde_json::from_str(&terminal)?;
        terminal.validate().map_err(std::io::Error::other)?;
        let started: Option<(u64, String)> = transaction.query_row(
            "SELECT sequence,payload_json FROM managed_session_events WHERE session_id=?1
             AND json_extract(payload_json,'$.event_type')='turn.started' ORDER BY sequence DESC LIMIT 1",
            params![reference.session_id], |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional()?;
        let Some((started_sequence, started)) = started else {
            return Ok(None);
        };
        let started: SessionRuntimeEvent = serde_json::from_str(&started)?;
        started.validate().map_err(std::io::Error::other)?;
        let newer_user: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_events WHERE session_id=?1 AND sequence>?2
             AND json_extract(payload_json,'$.event_type')='message.user')",
            params![reference.session_id, sequence],
            |row| row.get(0),
        )?;
        if terminal_sequence <= *sequence
            || started_sequence >= *sequence
            || started.runtime_provider != reference.runtime_provider
            || started.provider_session_id != reference.provider_session_id
            || started.turn_id != event.turn_id
            || terminal.runtime_provider != reference.runtime_provider
            || terminal.provider_session_id != reference.provider_session_id
            || terminal.turn_id != event.turn_id
            || terminal.event_type != "turn.failed"
            || !matches!(
                terminal.payload["outcome"].as_str(),
                Some("failed" | "authentication_required")
            )
            || newer_user
        {
            return Ok(None);
        }
        Ok(Some(SessionEventRecord {
            session_id: reference.session_id.clone(),
            sequence: *sequence,
            observed_at: observed_at.clone(),
            event,
        }))
    }

    /// Only existing host-admitted message observations are projected. Client
    /// configuration, private runtime files and tool payloads are never queried.
    pub(crate) fn session_event_at(
        &self,
        session_id: &str,
        sequence: u64,
    ) -> Result<Option<SessionRuntimeEvent>, Box<dyn Error>> {
        let payload: Option<String> = self.connection()?.query_row(
            "SELECT payload_json FROM managed_session_events WHERE session_id=?1 AND sequence=?2",
            params![session_id, sequence],
            |row| row.get(0),
        ).optional()?;
        payload
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    pub(crate) fn append_session_artifact_link(
        &self,
        session_id: &str,
        source_sequence: u64,
        event: &SessionRuntimeEvent,
    ) -> Result<SessionEventRecord, Box<dyn Error>> {
        if event.event_type != crate::session_service::workflow_artifacts::EVENT_TYPE
            || !event
                .provider_event_id
                .starts_with(crate::session_service::workflow_artifacts::EVENT_ID_PREFIX)
            || event.payload["message_sequence"].as_u64() != Some(source_sequence)
        {
            return Err("SESSION_EVENT_INVALID".into());
        }
        event.validate().map_err(std::io::Error::other)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if session_catalog::session_is_deleted_in(&transaction, session_id)? {
            return Err("SESSION_DELETED".into());
        }
        let source: Option<String> = transaction.query_row(
            "SELECT payload_json FROM managed_session_events WHERE session_id=?1 AND sequence=?2",
            params![session_id, source_sequence],
            |row| row.get(0),
        ).optional()?;
        let source: SessionRuntimeEvent =
            serde_json::from_str(&source.ok_or("SESSION_ARTIFACT_MESSAGE_REQUIRED")?)?;
        if !matches!(
            source.event_type.as_str(),
            "message.user" | "message.assistant"
        ) || source.turn_id.is_none()
            || source.turn_id != event.turn_id
            || source.runtime_provider != event.runtime_provider
            || source.provider_session_id != event.provider_session_id
        {
            return Err("SESSION_ARTIFACT_MESSAGE_REQUIRED".into());
        }
        let existing: Option<String> = transaction.query_row(
            "SELECT payload_json FROM managed_session_events WHERE session_id=?1 AND provider_event_id=?2",
            params![session_id, event.provider_event_id],
            |row| row.get(0),
        ).optional()?;
        let existing = existing
            .map(|payload| serde_json::from_str::<SessionRuntimeEvent>(&payload))
            .transpose()?;
        if let Some(stored) = &existing {
            // A run may update its display name or timestamp after the first link.
            // Preserve the original receipt, and reject changes to the linked identity.
            let artifact = "artifact";
            if stored.event_type != event.event_type
                || stored.runtime_provider != event.runtime_provider
                || stored.provider_session_id != event.provider_session_id
                || stored.turn_id != event.turn_id
                || stored.payload["message_sequence"] != event.payload["message_sequence"]
                || ["workflow_id", "run_id", "artifact_id", "sha256"]
                    .into_iter()
                    .any(|key| stored.payload[artifact][key] != event.payload[artifact][key])
            {
                return Err("SESSION_EVENT_ID_CONFLICT".into());
            }
        }
        let result =
            Self::append_session_event_in(&transaction, existing.as_ref().unwrap_or(event))?
                .filter(|result| result.session_id == session_id)
                .ok_or("SESSION_NOT_FOUND")?;
        transaction.commit()?;
        Ok(result)
    }

    pub(crate) fn recent_successful_workspace_runs(
        &self,
        workspace: &str,
    ) -> Result<Vec<LocalRun>, Box<dyn Error>> {
        let connection = self.connection()?;
        let path = workspace.replace('\\', "/");
        let collate = if cfg!(windows) { " COLLATE NOCASE" } else { "" };
        let mut statement = connection.prepare(&format!(
            "SELECT payload_json FROM local_runs WHERE status='succeeded'
             AND rtrim(replace(workspace_ref,char(92),'/'),'/')=?1{collate}
             ORDER BY updated_at DESC,run_id DESC LIMIT 50"
        ))?;
        let rows =
            statement.query_map([path.trim_end_matches('/')], |row| row.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    /// Only existing host-admitted message observations are projected. Client
    /// configuration, private runtime files and tool payloads are never queried.
    pub(crate) fn managed_history_catalog(
        &self,
        provider: &str,
        limit: usize,
    ) -> Result<(Vec<ManagedHistoryEntry>, bool), Box<dyn Error>> {
        if !(1..=10_000).contains(&limit) {
            return Err("SESSION_LIMIT_INVALID".into());
        }
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT s.session_id,
                COALESCE(o.title,(SELECT substr(json_extract(e.payload_json,'$.payload.content'),1,80)
                  FROM managed_session_events e WHERE e.session_id=s.session_id
                  AND json_extract(e.payload_json,'$.event_type')='message.user'
                  ORDER BY e.sequence ASC LIMIT 1)),
                (SELECT MAX(json_extract(e.payload_json,'$.occurred_at_ms'))
                  FROM managed_session_events e WHERE e.session_id=s.session_id
                  AND json_extract(e.payload_json,'$.event_type') IN ('message.user','message.assistant')),
                (SELECT COUNT(*) FROM managed_session_events e WHERE e.session_id=s.session_id
                  AND json_extract(e.payload_json,'$.event_type') IN ('message.user','message.assistant'))
             FROM managed_sessions s LEFT JOIN managed_session_organization o ON o.session_id=s.session_id
             WHERE s.runtime_provider=?1 AND NOT EXISTS (
                SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id
             ) ORDER BY s.session_id ASC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![provider, limit + 1], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, usize>(3)?,
            ))
        })?;
        let mut entries = Vec::new();
        for row in rows {
            let (id, title, updated_at_ms, message_count) = row?;
            let reference = self.get_session_binding(&id)?.ok_or("SESSION_NOT_FOUND")?;
            if reference.runtime_provider != provider {
                return Err("SESSION_REFERENCE_PROVIDER_INVALID".into());
            }
            entries.push(ManagedHistoryEntry {
                reference,
                title,
                updated_at_ms,
                message_count,
            });
        }
        let more = entries.len() > limit;
        entries.truncate(limit);
        Ok((entries, more))
    }

    pub(crate) fn managed_history_page(
        &self,
        provider: &str,
        native: &str,
        upper: Option<u64>,
        before: Option<u64>,
        limit: usize,
    ) -> Result<
        (
            crate::session_service::runtime::control::SessionRuntimeReference,
            Vec<SessionEventRecord>,
            u64,
            u64,
            bool,
        ),
        Box<dyn Error>,
    > {
        if !(1..=32).contains(&limit) {
            return Err("SESSION_LIMIT_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let id: String = transaction
            .query_row(
                "SELECT s.session_id FROM managed_sessions s
             WHERE s.runtime_provider=?1 AND s.provider_session_id=?2 AND NOT EXISTS (
                SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id
             )",
                params![provider, native],
                |row| row.get(0),
            )
            .optional()?
            .ok_or("SESSION_NOT_FOUND")?;
        let reference = self.get_session_binding(&id)?.ok_or("SESSION_NOT_FOUND")?;
        if reference.runtime_provider != provider || reference.provider_session_id != native {
            return Err("SESSION_REFERENCE_IDENTITY_MISMATCH".into());
        }
        let current: u64 = transaction.query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM managed_session_events WHERE session_id=?1",
            params![id],
            |row| row.get(0),
        )?;
        let upper = upper.unwrap_or(current);
        let before = before.unwrap_or(upper.saturating_add(1));
        if upper > current || upper >= i64::MAX as u64 || before == 0 || before > upper + 1 {
            return Err("SESSION_CURSOR_INVALID".into());
        }
        let mut statement = transaction.prepare(
            "SELECT sequence,observed_at,payload_json FROM managed_session_events
             WHERE session_id=?1 AND sequence<=?2 AND sequence<?3
             AND json_extract(payload_json,'$.event_type') IN ('message.user','message.assistant')
             ORDER BY sequence DESC LIMIT ?4",
        )?;
        let rows = statement.query_map(params![id, upper, before, limit + 1], |row| {
            Ok((
                row.get::<_, u64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (sequence, observed_at, payload) = row?;
            let event: SessionRuntimeEvent = serde_json::from_str(&payload)?;
            event.validate().map_err(std::io::Error::other)?;
            if event.runtime_provider != provider || event.provider_session_id != native {
                return Err("SESSION_EVENT_IDENTITY_MISMATCH".into());
            }
            events.push(SessionEventRecord {
                session_id: id.clone(),
                sequence,
                observed_at,
                event,
            });
        }
        let more = events.len() > limit;
        events.truncate(limit);
        events.reverse();
        Ok((reference, events, upper, before, more))
    }

    /// Exact native activity/turn pairing; ambiguity never produces edit evidence.
    pub(crate) fn paired_native_tool_start(
        &self,
        reference: &crate::session_service::runtime::control::SessionRuntimeReference,
        turn: &str,
        activity: &str,
    ) -> Result<Option<SessionRuntimeEvent>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT payload_json FROM managed_session_events
             WHERE session_id=?1 AND json_extract(payload_json, '$.event_type')='tool.started'
             AND json_extract(payload_json, '$.turn_id')=?2
             AND json_extract(payload_json, '$.payload.activity_id')=?3
             ORDER BY sequence DESC LIMIT 2",
        )?;
        let rows = statement.query_map(params![reference.session_id, turn, activity], |row| {
            row.get::<_, String>(0)
        })?;
        let found: Vec<String> = rows.collect::<Result<_, _>>()?;
        if found.len() != 1 {
            return Ok(None);
        }
        let event: SessionRuntimeEvent = serde_json::from_str(&found[0])?;
        event.validate().map_err(std::io::Error::other)?;
        Ok((event.runtime_provider == reference.runtime_provider
            && event.provider_session_id == reference.provider_session_id)
            .then_some(event))
    }

    /// Unbound observations return None; this method never invents a session or run.
    pub(crate) fn append_session_event(
        &self,
        event: &SessionRuntimeEvent,
    ) -> Result<Option<SessionEventRecord>, Box<dyn Error>> {
        if event.event_type.starts_with("host.") || event.provider_event_id.starts_with("host:") {
            return Err("SESSION_EVENT_INVALID".into());
        }
        event.validate().map_err(std::io::Error::other)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = Self::append_session_event_in(&transaction, event)?;
        transaction.commit()?;
        if let Some(record) = &record {
            crate::session_service::turn_snapshots::terminal(
                &record.session_id,
                event.turn_id.as_deref(),
                &event.event_type,
            );
            crate::session_service::changes::notify(&record.session_id);
            if let Ok(Some(root)) = self.session_segment_root(&record.session_id) {
                crate::session_service::changes::notify(&root);
            }
        }
        Ok(record)
    }

    pub(super) fn append_session_event_in(
        transaction: &rusqlite::Transaction<'_>,
        event: &SessionRuntimeEvent,
    ) -> Result<Option<SessionEventRecord>, Box<dyn Error>> {
        let session_id: Option<String> = transaction
            .query_row(
                "SELECT session_id FROM managed_sessions
                 WHERE runtime_provider = ?1 AND provider_session_id = ?2",
                params![event.runtime_provider, event.provider_session_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session_id) = session_id else {
            return Ok(None);
        };
        let record = Self::append_session_event_for(transaction, &session_id, event)?;
        if let Some(root) = super::session_segments::segment_root(transaction, &session_id)? {
            Self::append_session_event_for(transaction, &root, event)?;
        }
        Ok(Some(record))
    }

    pub(super) fn append_session_event_for(
        transaction: &rusqlite::Transaction<'_>,
        session_id: &str,
        event: &SessionRuntimeEvent,
    ) -> Result<SessionEventRecord, Box<dyn Error>> {
        let existing: Option<(u64, String, String)> = transaction
            .query_row(
                "SELECT sequence, observed_at, payload_json FROM managed_session_events
                 WHERE session_id = ?1 AND provider_event_id = ?2",
                params![session_id, event.provider_event_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((sequence, observed_at, payload)) = existing {
            let mut stored: SessionRuntimeEvent = serde_json::from_str(&payload)?;
            if stored.matches_replay(event) {
                let mut enriched = false;
                if stored.runtime_provider == crate::runtime::PROVIDER_CODEX
                    && stored.event_type == "turn.started"
                    && stored.occurred_at_ms.is_none()
                {
                    if let Some(time) = event.occurred_at_ms {
                        // The dispatch receipt may precede the native start
                        // notification. Keep its sequence and observed time.
                        stored.occurred_at_ms = Some(time);
                        enriched = true;
                    }
                }
                if stored.runtime_provider == crate::runtime::PROVIDER_CODEX
                    && stored.event_type == "message.assistant"
                    && stored.payload.get("assistant_phase").is_none()
                {
                    if let Some(phase @ ("commentary" | "final_answer")) =
                        event.payload["assistant_phase"].as_str()
                    {
                        stored.payload["assistant_phase"] = serde_json::json!(phase);
                        enriched = true;
                    }
                }
                if enriched {
                    transaction.execute(
                        "UPDATE managed_session_events SET payload_json=?3 WHERE session_id=?1 AND sequence=?2",
                        params![session_id, sequence, serde_json::to_string(&stored)?],
                    )?;
                }
            } else {
                let diagnostic = |value: &SessionRuntimeEvent| {
                    (value.runtime_provider == crate::runtime::PROVIDER_CODEX
                        && value.event_type == "turn.failed")
                        .then(|| value.payload.get("failure"))
                        .flatten()
                        .filter(|failure| {
                            crate::session_service::runtime::codex_events::valid_failure(failure)
                        })
                        .cloned()
                };
                let without_diagnostic = |value: &SessionRuntimeEvent| {
                    let mut base = value.clone();
                    base.payload.as_object_mut().unwrap().remove("failure");
                    base
                };
                let same_failure_source =
                    |left: &SessionRuntimeEvent, right: &SessionRuntimeEvent| {
                        let mut left = without_diagnostic(left);
                        let mut right = without_diagnostic(right);
                        // Retain the original receipt metadata. Codex can omit the
                        // paired fields on a history read after restart.
                        let no_origin = |event: &SessionRuntimeEvent| {
                            event.payload.get("request_id").is_none()
                                && event.payload.get("origin").is_none()
                        };
                        let drop_origin = |event: &mut SessionRuntimeEvent| {
                            if event.payload["origin"] == "native_prompt_response"
                                && event.payload["request_id"]
                                    .as_str()
                                    .and_then(
                                        crate::session_service::runtime::events::native_item_id,
                                    )
                                    .is_some()
                            {
                                let payload = event.payload.as_object_mut().unwrap();
                                payload.remove("request_id");
                                payload.remove("origin");
                            }
                        };
                        if no_origin(&left) {
                            drop_origin(&mut right);
                        } else if no_origin(&right) {
                            drop_origin(&mut left);
                        }
                        left.matches_replay(&right)
                    };
                match (diagnostic(&stored), diagnostic(event)) {
                    (None, Some(failure))
                        if stored.payload.get("failure").is_none()
                            && same_failure_source(&stored, event) =>
                    {
                        stored.payload["failure"] = failure;
                        transaction.execute(
                            "UPDATE managed_session_events SET payload_json=?3 WHERE session_id=?1 AND sequence=?2",
                            params![session_id, sequence, serde_json::to_string(&stored)?],
                        )?;
                    }
                    (Some(_), None)
                        if event.payload.get("failure").is_none()
                            && same_failure_source(&stored, event) => {}
                    (Some(left), Some(right))
                        if left == right && same_failure_source(&stored, event) => {}
                    _ => return Err(std::io::Error::other("SESSION_EVENT_ID_CONFLICT").into()),
                }
            }
            return Ok(SessionEventRecord {
                session_id: session_id.into(),
                sequence,
                observed_at,
                event: stored,
            });
        }
        let sequence: u64 = transaction.query_row(
            "SELECT COALESCE(MAX(sequence), 0) + 1 FROM managed_session_events WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        let observed_at = unix_now_string();
        transaction.execute(
            "INSERT INTO managed_session_events(session_id, sequence, provider_event_id, observed_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, sequence, event.provider_event_id, observed_at, serde_json::to_string(event)?],
        )?;
        transaction.execute(
            "UPDATE managed_sessions SET updated_at=?2 WHERE session_id=?1",
            params![session_id, observed_at],
        )?;
        Ok(SessionEventRecord {
            session_id: session_id.into(),
            sequence,
            observed_at,
            event: event.clone(),
        })
    }

    pub(crate) fn list_session_events(
        &self,
        session_id: &str,
        after: u64,
        limit: usize,
    ) -> Result<(Vec<SessionEventRecord>, bool), Box<dyn Error>> {
        if !(1..=200).contains(&limit) || after > i64::MAX as u64 {
            return Err(std::io::Error::other("SESSION_EVENT_PAGE_INVALID").into());
        }
        let connection = self.connection()?;
        let exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_sessions WHERE session_id = ?1)",
            params![session_id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(std::io::Error::other("SESSION_NOT_FOUND").into());
        }
        let mut statement = connection.prepare(
            "SELECT sequence, observed_at, payload_json FROM managed_session_events
             WHERE session_id = ?1 AND sequence > ?2 ORDER BY sequence ASC LIMIT ?3",
        )?;
        let rows = statement.query_map(params![session_id, after, limit + 1], |row| {
            Ok((
                row.get::<_, u64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut records = Vec::new();
        for row in rows {
            let (sequence, observed_at, payload) = row?;
            records.push(SessionEventRecord {
                session_id: session_id.to_string(),
                sequence,
                observed_at,
                event: serde_json::from_str(&payload)?,
            });
        }
        let has_more = records.len() > limit;
        records.truncate(limit);
        Ok((records, has_more))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::control::SessionRuntimeReference;
    use serde_json::json;

    fn ledger() -> LocalRunLedger {
        let directory = std::env::temp_dir().join(format!(
            "himind-session-events-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        LocalRunLedger::new(directory.join(LOCAL_RUN_DB_FILE))
    }

    fn fixture() -> (LocalRunLedger, SessionRuntimeReference, SessionRuntimeEvent) {
        let ledger = ledger();
        let reference =
            SessionRuntimeReference::new_managed("himind.builtin", "native-1", None, None).unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let event = SessionRuntimeEvent {
            runtime_provider: "himind.builtin".into(),
            provider_session_id: "native-1".into(),
            provider_event_id: "event-1".into(),
            provider_sequence: Some(42),
            turn_id: Some("turn-1".into()),
            event_type: "turn.started".into(),
            occurred_at_ms: Some(1234),
            payload: json!({"content":"hello"}),
        };
        (ledger, reference, event)
    }

    #[test]
    fn codex_native_start_enriches_a_prior_receipt_without_changing_sequence() {
        let ledger = ledger();
        let reference = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_CODEX,
            "native-time",
            None,
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let mut event = SessionRuntimeEvent {
            runtime_provider: reference.runtime_provider,
            provider_session_id: reference.provider_session_id,
            provider_event_id: "start".into(),
            provider_sequence: None,
            turn_id: Some("turn".into()),
            event_type: "turn.started".into(),
            occurred_at_ms: None,
            payload: json!({}),
        };
        let original = ledger.append_session_event(&event).unwrap().unwrap();
        let fallback = event.clone();
        event.occurred_at_ms = Some(1_796_000_000_000);
        let native = ledger.append_session_event(&event).unwrap().unwrap();
        assert_eq!(native.sequence, original.sequence);
        assert_eq!(native.observed_at, original.observed_at);
        assert_eq!(native.event.occurred_at_ms, event.occurred_at_ms);
        assert_eq!(
            ledger.append_session_event(&fallback).unwrap(),
            Some(native)
        );
    }

    #[test]
    fn session_events_are_deduplicated_conflict_checked_and_cursor_stable_after_reopen() {
        let (ledger, reference, event) = fixture();
        let first = ledger.append_session_event(&event).unwrap().unwrap();
        assert_eq!(first.sequence, 1);
        assert_eq!(
            ledger.append_session_event(&event).unwrap(),
            Some(first.clone())
        );
        let mut changed = event.clone();
        changed.payload = json!({"content":"different"});
        assert!(ledger
            .append_session_event(&changed)
            .unwrap_err()
            .to_string()
            .contains("SESSION_EVENT_ID_CONFLICT"));
        changed = event.clone();
        changed.provider_event_id = "event-2".into();
        changed.provider_sequence = Some(7);
        let second = ledger.append_session_event(&changed).unwrap().unwrap();
        assert_eq!(second.sequence, 2);
        assert_eq!(second.event.provider_sequence, Some(7));
        let (page, more) = ledger
            .list_session_events(&reference.session_id, 0, 1)
            .unwrap();
        assert_eq!(page, vec![first]);
        assert!(more);
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            reopened
                .list_session_events(&reference.session_id, 1, 1)
                .unwrap(),
            (vec![second], false)
        );
        let connection = ledger.connection().unwrap();
        let runs: u64 = connection
            .query_row("SELECT COUNT(*) FROM local_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            runs, 0,
            "session observations must not create fabricated runs"
        );
    }

    #[test]
    fn codex_failure_replay_enriches_legacy_event_and_keeps_original_receipt() {
        let (ledger, _, mut event) = fixture();
        let reference = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_CODEX,
            "failure-native",
            None,
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        event.runtime_provider = reference.runtime_provider.clone();
        event.provider_session_id = reference.provider_session_id.clone();
        ledger.append_session_event(&event).unwrap();
        event.provider_event_id = "failed-event".into();
        event.event_type = "turn.failed".into();
        event.payload = json!({
            "content":"","label":"","outcome":"failed",
            "request_id":"original-request","origin":"native_prompt_response"
        });
        let first = ledger.append_session_event(&event).unwrap().unwrap();
        let mut history = event.clone();
        history.payload = json!({
            "content":"","label":"","outcome":"failed",
            "failure":{"kind":"model_unavailable","http_status":404,"model":"gpt-6-luna"}
        });
        let enriched = ledger.append_session_event(&history).unwrap().unwrap();
        assert_eq!(enriched.sequence, first.sequence);
        assert_eq!(enriched.observed_at, first.observed_at);
        assert_eq!(enriched.event.payload["request_id"], "original-request");
        assert_eq!(
            ledger.append_session_event(&event).unwrap(),
            Some(enriched.clone())
        );
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            reopened.session_turn_state(&reference.session_id).unwrap()["failure"],
            history.payload["failure"],
        );
        history.payload["request_id"] = json!("different-request");
        history.payload["origin"] = json!("native_prompt_response");
        assert!(ledger.append_session_event(&history).is_err());
    }

    #[test]
    fn artifact_links_preserve_first_receipt_and_require_a_bound_message() {
        let (ledger, reference, mut source) = fixture();
        source.event_type = "message.assistant".into();
        let message = ledger.append_session_event(&source).unwrap().unwrap();
        let mut link = source.clone();
        link.provider_event_id = "host:workflow-artifact:1".into();
        link.event_type = crate::session_service::workflow_artifacts::EVENT_TYPE.into();
        link.payload = json!({
            "message_sequence": message.sequence,
            "artifact": {
                "workflow_id": "sample", "run_id": "run", "artifact_id": "report",
                "sha256": "7".repeat(64), "name": "Report", "updated_at": "10",
            }
        });
        assert!(ledger.append_session_event(&link).is_err());
        assert!(ledger
            .commit_session_checkpoint(&reference, None, 42, &json!({}), Some(&link))
            .is_err());
        assert!(ledger
            .session_checkpoint(&reference.session_id)
            .unwrap()
            .is_none());

        let first = ledger
            .append_session_artifact_link(&reference.session_id, message.sequence, &link)
            .unwrap();
        link.payload["artifact"]["name"] = json!("Updated report");
        link.payload["artifact"]["updated_at"] = json!("20");
        assert_eq!(
            ledger
                .append_session_artifact_link(&reference.session_id, message.sequence, &link)
                .unwrap(),
            first
        );
        let other =
            SessionRuntimeReference::new_managed("personal.codex", "other", None, None).unwrap();
        ledger.register_session_binding(&other).unwrap();
        assert!(ledger
            .append_session_artifact_link(&other.session_id, message.sequence, &link)
            .is_err());
        link.payload["artifact"]["sha256"] = json!("8".repeat(64));
        assert!(ledger
            .append_session_artifact_link(&reference.session_id, message.sequence, &link)
            .is_err());
    }

    #[test]
    fn tool_identity_upgrade_preserves_old_rows_and_rejects_conflicting_known_ids() {
        let (ledger, _, mut event) = fixture();
        event.event_type = "tool.started".into();
        let old = ledger.append_session_event(&event).unwrap().unwrap();
        event.payload["activity_id"] = json!("native-tool-1");
        assert_eq!(ledger.append_session_event(&event).unwrap(), Some(old));
        event.provider_event_id = "new-event".into();
        assert!(ledger.append_session_event(&event).unwrap().is_some());
        event.payload["activity_id"] = json!("native-tool-2");
        assert!(ledger
            .append_session_event(&event)
            .unwrap_err()
            .to_string()
            .contains("SESSION_EVENT_ID_CONFLICT"));
    }

    #[test]
    fn session_events_are_scoped_by_provider_native_binding_and_reject_invalid_input() {
        let (ledger, reference, event) = fixture();
        let external =
            SessionRuntimeReference::new_managed("personal.codex", "native-1", None, None).unwrap();
        ledger.register_session_binding(&external).unwrap();
        let mut other = event.clone();
        other.runtime_provider = "personal.codex".into();
        assert_eq!(
            ledger
                .append_session_event(&other)
                .unwrap()
                .unwrap()
                .session_id,
            external.session_id
        );
        assert!(ledger
            .list_session_events(&reference.session_id, 0, 200)
            .unwrap()
            .0
            .is_empty());
        other.provider_session_id = "unbound".into();
        assert!(ledger.append_session_event(&other).unwrap().is_none());
        for invalid in [
            json!([]),
            json!("text"),
            json!({"huge":"x".repeat(262_145)}),
        ] {
            other = event.clone();
            other.payload = invalid;
            assert!(ledger.append_session_event(&other).is_err());
        }
        other = event.clone();
        other.provider_sequence = Some(-1);
        assert!(ledger.append_session_event(&other).is_err());
        assert!(ledger.list_session_events("managed:missing", 0, 1).is_err());
        assert!(ledger
            .list_session_events(&reference.session_id, u64::MAX, 1)
            .is_err());
        assert!(ledger
            .list_session_events(&reference.session_id, 0, 201)
            .is_err());
    }

    #[test]
    fn concurrent_session_event_writers_allocate_unique_durable_sequences() {
        let (ledger, reference, event) = fixture();
        let workers: Vec<_> = (0..8)
            .map(|index| {
                let ledger = ledger.clone();
                let mut event = event.clone();
                event.provider_event_id = format!("event-{index}");
                std::thread::spawn(move || ledger.append_session_event(&event).unwrap().unwrap())
            })
            .collect();
        let mut sequences: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap().sequence)
            .collect();
        sequences.sort();
        assert_eq!(sequences, (1..=8).collect::<Vec<_>>());
        assert_eq!(
            ledger
                .list_session_events(&reference.session_id, 0, 200)
                .unwrap()
                .0
                .len(),
            8
        );
    }

    #[test]
    fn schema_v3_upgrade_preserves_existing_bindings_and_adds_event_table() {
        let ledger = ledger();
        std::fs::create_dir_all(ledger.path().parent().unwrap()).unwrap();
        let connection = Connection::open(ledger.path()).unwrap();
        connection.execute_batch(
            "CREATE TABLE local_schema_migrations(version INTEGER PRIMARY KEY);
             INSERT INTO local_schema_migrations(version) VALUES(3);
             CREATE TABLE managed_sessions(session_id TEXT PRIMARY KEY, runtime_provider TEXT NOT NULL,
             provider_session_id TEXT NOT NULL, history_session_id TEXT UNIQUE, workspace_ref TEXT NOT NULL,
             project_id TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
             UNIQUE(runtime_provider,provider_session_id));"
        ).unwrap();
        let reference =
            SessionRuntimeReference::new_managed("himind.builtin", "native-1", None, None).unwrap();
        connection.execute("INSERT INTO managed_sessions VALUES(?1,'himind.builtin','native-1',NULL,'','','1','1')", params![reference.session_id]).unwrap();
        drop(connection);
        assert_eq!(
            ledger.get_session_binding(&reference.session_id).unwrap(),
            Some(reference.clone())
        );
        assert!(ledger
            .list_session_events(&reference.session_id, 0, 20)
            .unwrap()
            .0
            .is_empty());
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
