//! A bounded presentation of the existing bindings and safe observations.
use super::*;
use serde_json::json;

pub(super) fn session_is_deleted_in(
    connection: &Connection,
    session_id: &str,
) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM managed_session_deletions WHERE session_id=?1)",
        params![session_id],
        |row| row.get(0),
    )
}

impl LocalRunLedger {
    pub(crate) fn session_is_deleted(&self, session_id: &str) -> Result<bool, Box<dyn Error>> {
        Ok(session_is_deleted_in(&self.connection()?, session_id)?)
    }

    pub(crate) fn session_catalog(
        &self,
        limit: usize,
        offset: usize,
        project_ids: Option<&[String]>,
        workspace: Option<&str>,
        query: Option<&str>,
        archived: Option<bool>,
        deleted: bool,
    ) -> Result<Value, Box<dyn Error>> {
        if !(1..=200).contains(&limit) || offset > 1_000_000 {
            return Err("SESSION_LIMIT_INVALID".into());
        }
        self.session_catalog_read(
            limit,
            offset,
            project_ids,
            workspace,
            query,
            archived,
            deleted,
        )
    }

    // The legacy offset API and the desktop snapshot share the same SQL and
    // public-session exclusions. A snapshot reads this metadata once, not one
    // independently changing query per page.
    pub(super) fn session_catalog_read(
        &self,
        limit: usize,
        offset: usize,
        project_ids: Option<&[String]>,
        workspace: Option<&str>,
        query: Option<&str>,
        archived: Option<bool>,
        deleted: bool,
    ) -> Result<Value, Box<dyn Error>> {
        let query = query.unwrap_or("").trim().to_lowercase();
        if query.chars().count() > 200 {
            return Err("SESSION_QUERY_TOO_LONG".into());
        }
        let projects = project_ids.map(serde_json::to_string).transpose()?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let connection = &transaction;
        // Match with the registry's platform path semantics (including Unicode
        // case folding on Windows), rather than SQLite's ASCII-only lower().
        let matching_workspaces = if let Some(workspace) = workspace {
            let mut statement = connection.prepare(
                "SELECT DISTINCT workspace_ref FROM managed_sessions WHERE workspace_ref <> ''",
            )?;
            let mut matches = Vec::new();
            for stored in statement.query_map([], |row| row.get::<_, String>(0))? {
                let stored = stored?;
                // Existing bindings retain native display spelling, including
                // backslashes and long-path prefixes. Normalize for comparison
                // while keeping the exact stored value for SQLite selection.
                if crate::workspace_registry::normalize_path(&stored)
                    .ok()
                    .is_some_and(|normalized| {
                        crate::workspace_registry::paths_equal(&normalized, workspace)
                    })
                {
                    matches.push(stored);
                }
            }
            Some(serde_json::to_string(&matches)?)
        } else {
            None
        };
        let filter = "(?1 IS NULL OR s.project_id IN (SELECT value FROM json_each(?1)))
            AND (?2 IS NULL OR s.workspace_ref IN (SELECT value FROM json_each(?2)))
            AND (?3 IS NULL OR COALESCE(o.archived,0)=?3)
            AND NOT EXISTS (SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)
            AND (d.session_id IS NOT NULL)=?4";
        let mut statement = connection.prepare(&format!(
            "SELECT s.session_id,s.runtime_provider,s.provider_session_id,s.history_session_id,
                s.workspace_ref,s.project_id,s.created_at,s.updated_at,
                COALESCE(o.title,(SELECT substr(json_extract(e.payload_json,'$.payload.content'),1,80)
                 FROM managed_session_events e WHERE e.session_id=s.session_id
                 AND json_extract(e.payload_json,'$.event_type')='message.user'
                 ORDER BY e.sequence ASC LIMIT 1)),
                COALESCE(o.pinned,0),COALESCE(o.archived,0),o.title
             FROM managed_sessions s LEFT JOIN managed_session_organization o ON o.session_id=s.session_id
             LEFT JOIN managed_session_deletions d ON d.session_id=s.session_id
             WHERE {filter}
             ORDER BY COALESCE(o.pinned,0) DESC,CAST(s.updated_at AS INTEGER) DESC,s.session_id ASC"
        ))?;
        let rows = statement.query_map(
            params![projects, matching_workspaces, archived, deleted],
            |row| {
                let reference = crate::session_service::runtime::control::SessionRuntimeReference {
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
                    row.get::<_, bool>(9)?,
                    row.get::<_, bool>(10)?,
                    row.get::<_, Option<String>>(11)?,
                ))
            },
        )?;
        let mut sessions = Vec::new();
        let mut summaries = serde_json::Map::new();
        let mut total = 0usize;
        for row in rows {
            let (reference, created, updated, title, pinned, archived, custom_title) = row?;
            // Rust Unicode case folding is consistent with the desktop search;
            // only this page's bindings are retained, never conversation bodies.
            if !query.is_empty()
                && !title
                    .as_deref()
                    .unwrap_or("新对话")
                    .to_lowercase()
                    .contains(&query)
            {
                continue;
            }
            total += 1;
            if total <= offset || sessions.len() >= limit {
                continue;
            }
            reference.validate().map_err(std::io::Error::other)?;
            summaries.insert(
                reference.session_id.clone(),
                json!({"title":title,"created_at":created,"updated_at":updated,"pinned":pinned,"archived":archived,"deleted":deleted,"custom_title":custom_title}),
            );
            sessions.push(reference);
        }
        let next = (offset + sessions.len() < total).then(|| (offset + sessions.len()).to_string());
        Ok(json!({"sessions":sessions,"summaries":summaries,"total":total,"next_cursor":next}))
    }

    pub(crate) fn update_session_organization(
        &self,
        session_id: &str,
        title: Option<&str>,
        pinned: Option<bool>,
        archived: Option<bool>,
        deleted: Option<bool>,
    ) -> Result<Value, Box<dyn Error>> {
        if title.is_none() && pinned.is_none() && archived.is_none() && deleted.is_none() {
            return Err("SESSION_UPDATE_EMPTY".into());
        }
        if title
            .is_some_and(|value| value.chars().count() > 120 || value.chars().any(char::is_control))
        {
            return Err("SESSION_TITLE_INVALID".into());
        }
        let title = title.map(str::trim);
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (exists, was_deleted): (bool, bool) = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_sessions s WHERE s.session_id=?1
               AND NOT EXISTS (SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)),
                    EXISTS(SELECT 1 FROM managed_session_deletions WHERE session_id=?1)",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if !exists {
            return Err("SESSION_NOT_FOUND".into());
        }
        let is_deleted = deleted.unwrap_or(was_deleted);
        if is_deleted && archived == Some(true) {
            return Err("SESSION_VISIBILITY_CONFLICT".into());
        }
        // The catalogue flag is independent from native data and scoped
        // result links. Restoring returns to the unarchived list by default.
        let archived = if is_deleted { Some(false) } else { archived };
        match deleted {
            Some(true) => {
                if !was_deleted {
                    let head = session_window::head(&transaction, session_id)?;
                    let turn = session_window::turn_state(&transaction, session_id, head)?;
                    let unresolved_send = transaction.query_row(
                        "SELECT EXISTS(
                            SELECT 1 FROM managed_session_requests WHERE operation='send'
                            AND state IN ('prepared','queued','dispatching','indeterminate')
                            AND json_extract(payload_json,'$.session_id')=?1
                        ) OR EXISTS(
                            SELECT 1 FROM managed_session_inbox_control WHERE session_id=?1
                            AND active_item_id IS NOT NULL AND active_turn_id IS NULL
                            AND (active_owner IS NOT NULL OR paused_reason='delivery_unknown')
                        ) OR EXISTS(
                            SELECT 1 FROM managed_session_history_revert WHERE session_id=?1
                        )",
                        params![session_id],
                        |row| row.get::<_, bool>(0),
                    )?;
                    if unresolved_send
                        || turn["active_turn"]
                            .as_str()
                            .is_some_and(|id| !id.is_empty())
                    {
                        return Err("SESSION_DELETE_BUSY".into());
                    }
                }
                transaction.execute(
                    "INSERT OR IGNORE INTO managed_session_deletions(session_id) VALUES(?1)",
                    params![session_id],
                )?;
            }
            Some(false) => {
                transaction.execute(
                    "DELETE FROM managed_session_deletions WHERE session_id=?1",
                    params![session_id],
                )?;
            }
            None => {}
        }
        transaction.execute(
            "INSERT INTO managed_session_organization(session_id,title,pinned,archived,updated_at)
             VALUES(?1,NULLIF(?2,''),COALESCE(?3,0),COALESCE(?4,0),?5)
             ON CONFLICT(session_id) DO UPDATE SET
                title=CASE WHEN ?6 THEN NULLIF(?2,'') ELSE title END,
                pinned=COALESCE(?3,pinned),archived=COALESCE(?4,archived),updated_at=?5",
            params![
                session_id,
                title,
                pinned,
                archived,
                unix_now_string(),
                title.is_some()
            ],
        )?;
        let organization = transaction.query_row(
            "SELECT title,pinned,archived FROM managed_session_organization WHERE session_id=?1",
            params![session_id], |row| Ok(json!({"custom_title":row.get::<_,Option<String>>(0)?,"pinned":row.get::<_,bool>(1)?,"archived":row.get::<_,bool>(2)?,"deleted":is_deleted})),
        )?;
        transaction.commit()?;
        Ok(json!({"session_id":session_id,"organization":organization}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::{
        control::SessionRuntimeReference, events::SessionRuntimeEvent,
    };

    #[test]
    fn workspace_filter_matches_native_display_aliases_without_rewriting_bindings() {
        let root = std::env::temp_dir().join(format!(
            "himind-catalog-paths-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join(LOCAL_RUN_DB_FILE));
        let mut references = Vec::new();
        for (index, stored) in [
            r"C:\工作区\Été\project",
            "C:/工作区/Été/./project/",
            r"\\?\C:\工作区\Été\temporary\..\project",
            r"C:\工作区\Été\project-other",
            r"\\server\share\工作区\project",
            r"\\?\UNC\server\share\工作区\.\project\",
        ]
        .into_iter()
        .enumerate()
        {
            let reference = SessionRuntimeReference::new_managed(
                "himind.builtin",
                &format!("path-{index}"),
                Some(stored.into()),
                None,
            )
            .unwrap();
            ledger.register_session_binding(&reference).unwrap();
            references.push(reference);
        }
        let reopened = LocalRunLedger::new(ledger.path().to_owned());
        let workspace = if cfg!(windows) {
            "C:/工作区/été/project"
        } else {
            "C:/工作区/Été/project"
        };
        let local = reopened
            .session_catalog(20, 0, None, Some(workspace), None, None, false)
            .unwrap();
        assert_eq!(local["total"], 3);
        let ids: std::collections::HashSet<_> = local["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|session| session["session_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 3);
        for reference in &references[..3] {
            assert!(ids.contains(reference.session_id.as_str()));
        }
        let unc = reopened
            .session_catalog(
                20,
                0,
                None,
                Some("//server/share/工作区/project"),
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(unc["total"], 2);
        for reference in references {
            assert_eq!(
                reopened.get_session_binding(&reference.session_id).unwrap(),
                Some(reference)
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn organization_is_durable_scoped_unicode_searchable_and_preserves_native_history() {
        let root = std::env::temp_dir().join(format!(
            "himind-catalog-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join(LOCAL_RUN_DB_FILE));
        let mut sessions = Vec::new();
        for (native, project) in [
            ("one", "project-a"),
            ("two", "project-a"),
            ("three", "project-b"),
        ] {
            let reference = SessionRuntimeReference::new_managed(
                "himind.builtin",
                native,
                Some("C:/fixture".into()),
                Some(project.into()),
            )
            .unwrap();
            ledger.register_session_binding(&reference).unwrap();
            ledger
                .append_session_event(&SessionRuntimeEvent {
                    runtime_provider: reference.runtime_provider.clone(),
                    provider_session_id: reference.provider_session_id.clone(),
                    provider_event_id: "first".into(),
                    provider_sequence: Some(1),
                    turn_id: Some("turn".into()),
                    event_type: "message.user".into(),
                    occurred_at_ms: None,
                    payload: json!({"content":format!("自动标题 {native}")}),
                })
                .unwrap();
            sessions.push(reference);
        }
        let first = &sessions[0].session_id;
        let events = ledger.list_session_events(first, 0, 100).unwrap();
        ledger
            .update_session_organization(first, Some("  ÉTÉ 中文标题  "), Some(true), None, None)
            .unwrap();
        ledger
            .update_session_organization(first, None, None, Some(true), None)
            .unwrap();
        let projects = vec!["project-a".to_owned()];
        assert_eq!(
            ledger
                .session_catalog(10, 0, Some(&projects), None, None, Some(false), false)
                .unwrap()["total"],
            1
        );
        let archived = ledger
            .session_catalog(
                10,
                0,
                Some(&projects),
                None,
                Some("été 中文"),
                Some(true),
                false,
            )
            .unwrap();
        assert_eq!(archived["sessions"][0]["session_id"], *first);
        assert_eq!(archived["summaries"][first]["pinned"], true);
        assert_eq!(archived["total"], 1);
        assert_eq!(
            ledger
                .session_catalog(
                    10,
                    0,
                    Some(&["project-b".into()]),
                    None,
                    Some("été"),
                    None,
                    false
                )
                .unwrap()["total"],
            0
        );
        let reopened = LocalRunLedger::new(ledger.path().to_owned());
        reopened
            .update_session_organization(first, None, None, Some(false), None)
            .unwrap();
        let page = reopened
            .session_catalog(1, 0, Some(&projects), None, None, Some(false), false)
            .unwrap();
        assert_eq!(page["sessions"][0]["session_id"], *first);
        assert_eq!(page["next_cursor"], "1");
        let next = reopened
            .session_catalog(1, 1, Some(&projects), None, None, Some(false), false)
            .unwrap();
        assert_eq!(next["sessions"][0]["session_id"], sessions[1].session_id);
        assert!(next["next_cursor"].is_null());
        reopened
            .update_session_organization(first, Some(""), Some(false), None, None)
            .unwrap();
        let reset = reopened
            .session_catalog(10, 0, None, None, Some("自动标题 one"), None, false)
            .unwrap();
        assert_eq!(reset["total"], 1);
        assert_eq!(reset["summaries"][first]["custom_title"], Value::Null);
        assert_eq!(
            reopened.get_session_binding(first).unwrap().as_ref(),
            Some(&sessions[0])
        );
        assert_eq!(reopened.list_session_events(first, 0, 100).unwrap(), events);
        assert_eq!(
            reopened
                .session_catalog(10, 0, None, None, None, None, false)
                .unwrap()["total"],
            3,
            "legacy list includes archived sessions when no filter is requested"
        );
        assert!(reopened
            .update_session_organization(first, None, None, None, None)
            .is_err());
        assert!(reopened
            .update_session_organization(first, Some("bad\ntitle"), None, None, None)
            .is_err());
        assert!(reopened
            .update_session_organization(first, Some(&"中".repeat(121)), None, None, None)
            .is_err());
        assert!(reopened
            .update_session_organization("managed:missing", Some("title"), None, None, None)
            .is_err());
        assert!(reopened
            .session_catalog(10, 0, None, None, Some(&"中".repeat(201)), None, false)
            .is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
