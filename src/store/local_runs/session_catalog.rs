//! A bounded presentation of the existing bindings and safe observations.
use super::*;
use crate::session_service::runtime::control::SessionRuntimeReference;
use serde_json::json;

#[derive(Deserialize, Serialize)]
pub(super) struct CatalogSummary {
    pub(super) title: Option<String>,
    pub(super) created_at: String,
    pub(super) updated_at: String,
    pub(super) pinned: bool,
    pub(super) archived: bool,
    pub(super) deleted: bool,
    pub(super) custom_title: Option<String>,
    pub(super) completed: bool,
}

#[cfg(test)]
#[path = "session_catalog_scale.rs"]
mod scale;

pub(super) fn session_is_deleted_in(
    connection: &Connection,
    session_id: &str,
) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM managed_session_deletions
         WHERE session_id=COALESCE((SELECT root_id FROM managed_session_segments WHERE internal_id=?1),?1))",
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
        self.session_catalog_filtered(
            limit,
            offset,
            project_ids,
            workspace,
            query,
            archived,
            deleted,
            None,
        )
    }

    pub(crate) fn session_catalog_filtered(
        &self,
        limit: usize,
        offset: usize,
        project_ids: Option<&[String]>,
        workspace: Option<&str>,
        query: Option<&str>,
        archived: Option<bool>,
        deleted: bool,
        completed: Option<bool>,
    ) -> Result<Value, Box<dyn Error>> {
        if !(1..=200).contains(&limit) || offset > 1_000_000 {
            return Err("SESSION_LIMIT_INVALID".into());
        }
        let mut sessions = Vec::new();
        let mut summaries = serde_json::Map::new();
        let total = self.visit_session_catalog(
            limit,
            offset,
            project_ids,
            workspace,
            query,
            archived,
            deleted,
            completed,
            |reference, summary| {
                summaries.insert(reference.session_id.clone(), serde_json::to_value(summary)?);
                sessions.push(reference);
                Ok(())
            },
        )?;
        let next = (offset + sessions.len() < total).then(|| (offset + sessions.len()).to_string());
        Ok(json!({"sessions":sessions,"summaries":summaries,"total":total,"next_cursor":next}))
    }

    // The legacy offset API and the desktop snapshot share the same SQL and
    // public-session exclusions. A snapshot reads this metadata once, not one
    // independently changing query per page.
    pub(super) fn visit_session_catalog(
        &self,
        limit: usize,
        offset: usize,
        project_ids: Option<&[String]>,
        workspace: Option<&str>,
        query: Option<&str>,
        archived: Option<bool>,
        deleted: bool,
        completed: Option<bool>,
        mut visit: impl FnMut(SessionRuntimeReference, CatalogSummary) -> Result<(), Box<dyn Error>>,
    ) -> Result<usize, Box<dyn Error>> {
        self.visit_catalog_rows(
            limit,
            offset,
            project_ids,
            workspace,
            query,
            archived,
            deleted,
            completed,
            false,
            |row| {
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
                reference.validate().map_err(std::io::Error::other)?;
                visit(
                    reference,
                    CatalogSummary {
                        title: row.get(8)?,
                        created_at: row.get(6)?,
                        updated_at: row.get(7)?,
                        pinned: row.get(9)?,
                        archived: row.get(10)?,
                        deleted,
                        custom_title: row.get(11)?,
                        completed: row.get(12)?,
                    },
                )
            },
        )
    }

    pub(super) fn visit_snapshot_records(
        &self,
        project_ids: Option<&[String]>,
        mut visit: impl FnMut(&str) -> Result<(), Box<dyn Error>>,
    ) -> Result<usize, Box<dyn Error>> {
        use rusqlite::types::ValueRef;
        self.visit_catalog_rows(
            usize::MAX,
            0,
            project_ids,
            None,
            None,
            Some(false),
            false,
            None,
            true,
            |row| {
                let history = match row.get_ref(3)? {
                    ValueRef::Null => None,
                    value => Some(value.as_str()?),
                };
                let workspace = row.get_ref(4)?.as_str()?;
                let project = row.get_ref(5)?.as_str()?;
                SessionRuntimeReference::validate_fields(
                    row.get_ref(0)?.as_str()?,
                    row.get_ref(1)?.as_str()?,
                    row.get_ref(2)?.as_str()?,
                    history,
                    (!workspace.is_empty()).then_some(workspace),
                    (!project.is_empty()).then_some(project),
                )
                .map_err(std::io::Error::other)?;
                visit(row.get_ref(6)?.as_str()?)
            },
        )
    }

    fn visit_catalog_rows(
        &self,
        limit: usize,
        offset: usize,
        project_ids: Option<&[String]>,
        workspace: Option<&str>,
        query: Option<&str>,
        archived: Option<bool>,
        deleted: bool,
        completed: Option<bool>,
        snapshot_record: bool,
        mut visit: impl FnMut(&rusqlite::Row<'_>) -> Result<(), Box<dyn Error>>,
    ) -> Result<usize, Box<dyn Error>> {
        let query = query.unwrap_or("").trim().to_lowercase();
        if query.chars().count() > 200 {
            return Err("SESSION_QUERY_TOO_LONG".into());
        }
        let projects = project_ids.map(serde_json::to_string).transpose()?;
        let mut connection = self.connection()?;
        let unbounded = limit == usize::MAX;
        if unbounded {
            // Snapshot construction streams the ordered SQL output to disk.
            connection.pragma_update(None, "temp_store", "FILE")?;
            if project_ids.is_none() {
                // Only the global frozen scan can sort the entire catalog.
                connection.pragma_update(None, "threads", 2)?;
            }
        }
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
        let mut filter = String::from(
            "NOT EXISTS (SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)",
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(projects) = projects {
            filter.push_str(" AND s.project_id IN (SELECT value FROM json_each(?))");
            values.push(projects.into());
        }
        if let Some(workspaces) = matching_workspaces {
            filter.push_str(" AND s.workspace_ref IN (SELECT value FROM json_each(?))");
            values.push(workspaces.into());
        }
        if let Some(archived) = archived {
            filter.push_str(" AND COALESCE(o.archived,0)=?");
            values.push(i64::from(archived).into());
        }
        filter.push_str(if deleted {
            " AND EXISTS (SELECT 1 FROM managed_session_deletions d WHERE d.session_id=s.session_id)"
        } else {
            " AND NOT EXISTS (SELECT 1 FROM managed_session_deletions d WHERE d.session_id=s.session_id)"
        });
        filter.push_str(" AND NOT EXISTS (SELECT 1 FROM managed_session_segments g WHERE g.internal_id=s.session_id)");
        if let Some(completed) = completed {
            filter.push_str(" AND EXISTS (SELECT 1 FROM managed_session_completion c WHERE c.session_id=s.session_id) = ?");
            values.push(i64::from(completed).into());
        }
        const ORGANIZATION: &str =
            "LEFT JOIN managed_session_organization o ON o.session_id=s.session_id";
        // The catalog order depends on pinned in a second table. For a global
        // scan the timestamp index causes scattered table and title lookups
        // while SQLite still needs a sorter. Keep index choice for scoped
        // queries and for locating the rows of individual pages.
        let full_scan_source = if project_ids.is_none() && workspace.is_none() {
            "managed_sessions s NOT INDEXED"
        } else {
            "managed_sessions s"
        };
        const FIRST_MESSAGE_TITLE: &str =
            "(SELECT substr(json_extract(e.payload_json,'$.payload.content'),1,80)
              FROM managed_session_events e WHERE e.session_id=s.session_id
              AND CASE WHEN json_valid(e.payload_json)
                   THEN json_extract(e.payload_json,'$.event_type')='message.user' ELSE 0 END
              ORDER BY e.sequence ASC LIMIT 1)";
        if !query.is_empty() {
            connection.create_scalar_function(
                "himind_title_contains",
                2,
                rusqlite::functions::FunctionFlags::SQLITE_UTF8
                    | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
                |context| {
                    let title = context.get_raw(0).as_str()?;
                    let query = context.get_raw(1).as_str()?;
                    Ok(title.to_lowercase().contains(query))
                },
            )?;
            filter.push_str(&format!(
                " AND himind_title_contains(COALESCE(o.title,{FIRST_MESSAGE_TITLE},'新对话'),?)"
            ));
            values.push(query.clone().into());
        }

        let quick_count = project_ids.is_none()
            && workspace.is_none()
            && query.is_empty()
            && archived != Some(true)
            && !deleted
            && completed.is_none();
        let mut total: usize = 0;
        let select = if snapshot_record {
            // The process-local frozen file stores the same positional JSON
            // record as the typed search path. Keep the six binding columns
            // separate so the stream validates them before writing any row.
            format!(
                "SELECT s.session_id,s.runtime_provider,s.provider_session_id,s.history_session_id,
                    s.workspace_ref,s.project_id,
                    json_array(s.session_id,s.runtime_provider,s.provider_session_id,s.history_session_id,
                        NULLIF(s.workspace_ref,''),NULLIF(s.project_id,''),
                        COALESCE(o.title,{FIRST_MESSAGE_TITLE}),s.created_at,s.updated_at,
                        iif(o.pinned,json('true'),json('false')),json('false'),json('false'),o.title,
                        iif(EXISTS(SELECT 1 FROM managed_session_completion c
                                   WHERE c.session_id=s.session_id),json('true'),json('false')))
                 FROM {full_scan_source} {ORGANIZATION} WHERE {filter}
                 ORDER BY COALESCE(o.pinned,0) DESC,CAST(s.updated_at AS INTEGER) DESC,s.session_id ASC"
            )
        } else if unbounded {
            format!(
                "SELECT s.session_id,s.runtime_provider,s.provider_session_id,s.history_session_id,
                    s.workspace_ref,s.project_id,s.created_at,s.updated_at,COALESCE(o.title,{FIRST_MESSAGE_TITLE}),
                    COALESCE(o.pinned,0) AS pinned,COALESCE(o.archived,0),o.title,
                    EXISTS(SELECT 1 FROM managed_session_completion c WHERE c.session_id=s.session_id)
                 FROM {full_scan_source} {ORGANIZATION} WHERE {filter}
                 ORDER BY pinned DESC,CAST(s.updated_at AS INTEGER) DESC,s.session_id ASC"
            )
        } else {
            let count_sql = if quick_count {
                // Exclusions are usually sparse. Subtract their union in the
                // same snapshot as the page so archived/deleted overlaps count once.
                format!(
                    "WITH excluded AS MATERIALIZED (
                         SELECT session_id FROM managed_personal_chat_profiles
                         UNION SELECT session_id FROM managed_session_deletions
                         UNION SELECT internal_id FROM managed_session_segments
                         {}
                     )
                     SELECT (SELECT COUNT(*) FROM managed_sessions) -
                            (SELECT COUNT(*) FROM excluded
                             JOIN managed_sessions s USING(session_id)),
                         (SELECT COUNT(*) FROM managed_session_organization o
                          JOIN managed_sessions s USING(session_id)
                          WHERE o.pinned=1 AND o.session_id NOT IN
                              (SELECT session_id FROM excluded WHERE session_id IS NOT NULL))",
                    if archived == Some(false) {
                        "UNION SELECT session_id FROM managed_session_organization WHERE archived=1"
                    } else {
                        ""
                    }
                )
            } else {
                format!(
                    "SELECT COUNT(*),COALESCE(SUM(o.pinned),0)
                     FROM {full_scan_source} {ORGANIZATION} WHERE {filter}"
                )
            };
            let empty = [];
            let count_values = if quick_count { &empty[..] } else { &values };
            let (count, pinned): (usize, usize) = connection.query_row(
                &count_sql,
                rusqlite::params_from_iter(count_values),
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            total = count;
            let end = offset.saturating_add(limit).min(total);
            let mut page_sql = Vec::new();
            let mut page_values = Vec::new();

            // Pinned and unpinned are contiguous groups. Use the timestamp
            // index for each intersecting group; the final sort sees at most
            // one page and title extraction only happens for those rows.
            for (group, first, last) in [(1, 0, pinned), (0, pinned, total)] {
                let start = offset.max(first);
                let stop = end.min(last);
                if start >= stop {
                    continue;
                }
                let forward = start - first;
                let backward = last - stop;
                let (order, skip) = if forward <= backward {
                    (
                        "CAST(s.updated_at AS INTEGER) DESC,s.session_id ASC",
                        forward,
                    )
                } else {
                    (
                        "CAST(s.updated_at AS INTEGER) ASC,s.session_id DESC",
                        backward,
                    )
                };
                page_sql.push(format!(
                    "SELECT * FROM (
                        SELECT s.session_id,CAST(s.updated_at AS INTEGER) AS stamp,{group} AS pinned
                        FROM managed_sessions s {ORGANIZATION} WHERE {filter} AND COALESCE(o.pinned,0)={group}
                        ORDER BY {order} LIMIT ? OFFSET ?
                    )"
                ));
                page_values.extend(values.iter().cloned());
                page_values.push(i64::try_from(stop - start)?.into());
                page_values.push(i64::try_from(skip)?.into());
            }
            if page_sql.is_empty() {
                return Ok(total);
            }
            values = page_values;
            let page = page_sql.join(" UNION ALL ");
            format!(
                "WITH page AS MATERIALIZED ({page})
                 SELECT s.session_id,s.runtime_provider,s.provider_session_id,s.history_session_id,
                    s.workspace_ref,s.project_id,s.created_at,s.updated_at,
                    COALESCE(o.title,{FIRST_MESSAGE_TITLE}),page.pinned,COALESCE(o.archived,0),o.title,
                    EXISTS(SELECT 1 FROM managed_session_completion c WHERE c.session_id=s.session_id)
                 FROM page JOIN managed_sessions s ON s.session_id=page.session_id {ORGANIZATION}
                 ORDER BY page.pinned DESC,page.stamp DESC,s.session_id ASC"
            )
        };
        let mut statement = connection.prepare(&select)?;
        let mut rows = statement.query(rusqlite::params_from_iter(&values))?;
        while let Some(row) = rows.next()? {
            visit(row)?;
            if unbounded {
                total += 1;
            }
        }
        Ok(total)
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
                if !was_deleted && !organization_idle(&transaction, session_id)? {
                    return Err("SESSION_DELETE_BUSY".into());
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

    pub(crate) fn delete_unresolved_session(&self, id: &str) -> Result<(), Box<dyn Error>> {
        if self.is_plugin_proposal_session(id)? {
            return Err("SESSION_NOT_FOUND".into());
        }
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        session_window::head(&tx, id)?;
        if super::session_segments::segment_root(&tx, id)?.is_some() {
            return Err("SESSION_NOT_FOUND".into());
        }
        if session_is_deleted_in(&tx, id)? {
            return Ok(());
        }
        let (unknown_request, has_work, queued): (bool, bool, bool) = tx.query_row(
            "WITH scope(id) AS (
                SELECT ?1 UNION ALL SELECT internal_id FROM managed_session_segments WHERE root_id=?1
             ) SELECT
                EXISTS(SELECT 1 FROM managed_session_requests WHERE state='indeterminate'
                    AND json_extract(payload_json,'$.session_id') IN (SELECT id FROM scope))
                OR EXISTS(SELECT 1 FROM managed_session_inbox WHERE session_id IN (SELECT id FROM scope)
                    AND state='delivery_unknown')
                OR EXISTS(SELECT 1 FROM managed_session_inbox_control WHERE session_id IN (SELECT id FROM scope)
                    AND paused_reason IN ('delivery_unknown','outcome_unknown')),
                EXISTS(SELECT 1 FROM managed_session_requests WHERE state IN ('prepared','dispatching')
                    AND json_extract(payload_json,'$.session_id') IN (SELECT id FROM scope))
                OR EXISTS(SELECT 1 FROM managed_session_inbox WHERE session_id IN (SELECT id FROM scope)
                    AND state IN ('dispatching','accepted','running'))
                OR EXISTS(SELECT 1 FROM managed_session_inbox_control WHERE session_id IN (SELECT id FROM scope)
                    AND active_owner IS NOT NULL)
                OR EXISTS(SELECT 1 FROM managed_session_history_revert WHERE session_id IN (SELECT id FROM scope))
                OR EXISTS(SELECT 1 FROM managed_session_switches WHERE root_id=?1)
                OR EXISTS(SELECT 1 FROM managed_personal_chat_profiles WHERE session_id=?1),
                EXISTS(SELECT 1 FROM managed_session_inbox WHERE session_id IN (SELECT id FROM scope) AND state='queued')",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if has_work {
            return Err("SESSION_RECOVERY_ACTIVE".into());
        }
        if queued {
            return Err("SESSION_RECOVERY_QUEUE".into());
        }
        let mut unknown_turn = false;
        {
            let mut segments = tx.prepare(
                "SELECT ?1 UNION ALL SELECT internal_id FROM managed_session_segments WHERE root_id=?1",
            )?;
            for segment in segments.query_map([id], |row| row.get::<_, String>(0))? {
                let segment = segment?;
                let state = session_window::turn_state(
                    &tx,
                    &segment,
                    session_window::head(&tx, &segment)?,
                )?;
                if state["active_turn"] != "" {
                    return Err("SESSION_RECOVERY_ACTIVE".into());
                }
                unknown_turn |= state["outcome_detail"] == "unknown";
            }
        }
        let reason = match (unknown_request, unknown_turn) {
            (_, true) => "outcome_unknown",
            (true, false) => "delivery_unknown",
            _ => return Err("SESSION_RECOVERY_ALREADY_RESOLVED".into()),
        };
        tx.execute(
            "INSERT INTO managed_session_deletions(session_id) VALUES(?1)",
            [id],
        )?;
        tx.execute(
            "UPDATE managed_session_organization SET archived=0,updated_at=?2 WHERE session_id=?1",
            params![id, unix_now_string()],
        )?;
        tx.execute(
            "INSERT INTO managed_session_recovery_deletion_log(session_id,deleted_at_ms,reason)
             VALUES(?1, MAX(?2, COALESCE((SELECT MAX(deleted_at_ms)+1
                 FROM managed_session_recovery_deletion_log WHERE session_id=?1),0)), ?3)",
            params![id, super::unix_now_i64().saturating_mul(1000), reason],
        )?;
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn mark_session_complete(
        &self,
        id: &str,
        completed: bool,
    ) -> Result<(), Box<dyn Error>> {
        self.complete_session_with_delivery(id, completed, None)
    }

    pub(crate) fn complete_session_with_delivery(
        &self,
        id: &str,
        completed: bool,
        summary: Option<&str>,
    ) -> Result<(), Box<dyn Error>> {
        let summary = summary.map(str::trim);
        if summary.is_some_and(|summary| {
            summary.encode_utf16().count() > 6000
                || summary.chars().any(|character| {
                    character.is_control() && !matches!(character, '\t' | '\r' | '\n')
                })
        }) || summary.is_some() && !completed
        {
            return Err("SESSION_DELIVERY_SUMMARY_INVALID".into());
        }
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if completed {
            if !organization_idle(&tx, id)? {
                return Err("SESSION_ORGANIZATION_BUSY".into());
            }
            tx.execute(
                "INSERT OR IGNORE INTO managed_session_completion(session_id,completed_at) VALUES(?1,?2)",
                params![id, unix_now_string()],
            )?;
            match summary {
                Some("") => {
                    tx.execute(
                        "DELETE FROM managed_session_delivery WHERE session_id=?1",
                        [id],
                    )?;
                }
                Some(summary) => {
                    tx.execute(
                        "INSERT INTO managed_session_delivery(session_id,summary) VALUES(?1,?2)
                     ON CONFLICT(session_id) DO UPDATE SET summary=excluded.summary",
                        params![id, summary],
                    )?;
                }
                None => {}
            }
        } else {
            tx.execute(
                "DELETE FROM managed_session_completion WHERE session_id=?1",
                [id],
            )?;
        }
        tx.commit()?;
        crate::session_service::changes::notify(id);
        Ok(())
    }

    pub(crate) fn session_delivery(&self, id: &str) -> Result<Value, Box<dyn Error>> {
        let delivery = self.connection()?.query_row(
            "SELECT c.completed_at,d.summary FROM managed_session_completion c
             LEFT JOIN managed_session_delivery d ON d.session_id=c.session_id WHERE c.session_id=?1",
            [id],
            |row| Ok(json!({"completed":true,"completed_at":row.get::<_, String>(0)?,"summary":row.get::<_, Option<String>>(1)?})),
        ).optional()?;
        Ok(delivery.unwrap_or_else(|| json!({"completed":false})))
    }

    pub(crate) fn organize_completed_session(
        &self,
        id: &str,
        apply: bool,
        archive_after_days: Option<u8>,
    ) -> Result<bool, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cutoff = archive_after_days
            .map(|days| super::unix_now_i64().saturating_sub(i64::from(days) * 86400));
        let eligible: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_completion c WHERE c.session_id=?1
                            AND (?2 IS NULL OR CAST(c.completed_at AS INTEGER)<=?2))
                    AND NOT EXISTS(SELECT 1 FROM managed_session_organization o WHERE o.session_id=?1
                                   AND (o.pinned=1 OR o.archived=1 OR (?2 IS NOT NULL AND CAST(o.updated_at AS INTEGER)>?2)))
                    AND (?2 IS NULL OR NOT EXISTS(SELECT 1 FROM managed_session_events e
                         WHERE (e.session_id=?1 OR e.session_id IN (SELECT internal_id FROM managed_session_segments WHERE root_id=?1))
                           AND json_extract(e.payload_json,'$.event_type') IN ('host.workflow_artifact','tool.started')
                           AND (json_extract(e.payload_json,'$.event_type')='host.workflow_artifact'
                                OR NOT EXISTS(SELECT 1 FROM managed_session_events f WHERE f.session_id=e.session_id
                                     AND f.sequence>e.sequence AND json_extract(f.payload_json,'$.turn_id')=json_extract(e.payload_json,'$.turn_id')
                                     AND json_extract(f.payload_json,'$.payload.activity_id')=json_extract(e.payload_json,'$.payload.activity_id')
                                     AND json_extract(f.payload_json,'$.event_type') IN ('tool.completed','tool.failed')))))",
            params![id, cutoff],
            |row| row.get(0),
        )?;
        if !eligible || !organization_idle(&tx, id)? {
            return Ok(false);
        }
        if apply {
            tx.execute(
                "INSERT INTO managed_session_organization(session_id,archived,updated_at) VALUES(?1,1,?2)
                 ON CONFLICT(session_id) DO UPDATE SET archived=1,updated_at=excluded.updated_at",
                params![id, unix_now_string()],
            )?;
        }
        tx.commit()?;
        if apply {
            crate::session_service::changes::notify(id);
        }
        Ok(true)
    }

    pub(crate) fn completed_archive_candidates(
        &self,
        days: u8,
        after: &str,
    ) -> Result<Vec<String>, Box<dyn Error>> {
        let cutoff = super::unix_now_i64().saturating_sub(i64::from(days) * 86400);
        let db = self.connection()?;
        let mut query = db.prepare(
            "SELECT c.session_id FROM managed_session_completion c
             LEFT JOIN managed_session_organization o ON o.session_id=c.session_id
             WHERE c.session_id>?1 AND CAST(c.completed_at AS INTEGER)<=?2
               AND COALESCE(o.pinned,0)=0 AND COALESCE(o.archived,0)=0
               AND COALESCE(CAST(o.updated_at AS INTEGER),0)<=?2
               AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=c.session_id)
               AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=c.session_id)
               AND NOT EXISTS(SELECT 1 FROM managed_session_segments s WHERE s.internal_id=c.session_id)
             ORDER BY c.session_id LIMIT 24",
        )?;
        let candidates = query
            .query_map(params![after, cutoff], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(candidates)
    }
}

impl LocalRunLedger {
    pub(crate) fn session_workspace_idle(&self, id: &str) -> Result<bool, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction()?;
        let idle = organization_idle(&tx, id)?;
        tx.commit()?;
        Ok(idle)
    }
}

fn organization_idle(tx: &rusqlite::Transaction<'_>, id: &str) -> Result<bool, Box<dyn Error>> {
    if super::session_image_drafts::exists(tx, id)?
        || crate::session_service::runtime::codex_images::has_active_draft(id)?
    {
        return Ok(false);
    }
    let state = session_window::turn_state(tx, id, session_window::head(tx, id)?)?;
    if state["active_turn"] != "" || state["outcome_detail"] == "unknown" {
        return Ok(false);
    }
    {
        let mut segments =
            tx.prepare("SELECT internal_id FROM managed_session_segments WHERE root_id=?1")?;
        for segment in segments.query_map([id], |row| row.get::<_, String>(0))? {
            let segment = segment?;
            let state =
                session_window::turn_state(tx, &segment, session_window::head(tx, &segment)?)?;
            if state["active_turn"] != "" || state["outcome_detail"] == "unknown" {
                return Ok(false);
            }
        }
    }
    let blocked: bool = tx.query_row(
        "WITH scope(id) AS (
            SELECT ?1 UNION ALL SELECT internal_id FROM managed_session_segments WHERE root_id=?1
         ) SELECT
            EXISTS(SELECT 1 FROM managed_session_requests WHERE state IN ('prepared','queued','dispatching','indeterminate')
                   AND json_extract(payload_json,'$.session_id') IN (SELECT id FROM scope))
         OR EXISTS(SELECT 1 FROM managed_session_inbox WHERE session_id IN (SELECT id FROM scope)
                   AND state IN ('queued','dispatching','accepted','running','delivery_unknown'))
         OR EXISTS(SELECT 1 FROM managed_session_inbox_control WHERE session_id IN (SELECT id FROM scope)
                   AND (paused_reason IN ('delivery_unknown','outcome_unknown')
                     OR (active_item_id IS NOT NULL AND active_turn_id IS NULL AND active_owner IS NOT NULL)))
         OR EXISTS(SELECT 1 FROM managed_session_history_revert WHERE session_id IN (SELECT id FROM scope))
         OR EXISTS(SELECT 1 FROM managed_session_switches WHERE root_id=?1)
         OR EXISTS(SELECT 1 FROM managed_session_deletions WHERE session_id=?1)",
        [id],
        |row| row.get(0),
    )?;
    Ok(!blocked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_deletion_preserves_unknown_request_and_turn_across_restore() {
        let directory = std::env::temp_dir().join(format!(
            "himind-delete-unresolved-{:016x}",
            rand::random::<u64>()
        ));
        let ledger = LocalRunLedger::new(directory.join("ledger.sqlite"));
        let reference = SessionRuntimeReference::new_managed(
            "acp.deepseek-harness",
            "recovery-deletion-native",
            Some("C:/fixture".into()),
            None,
        )
        .unwrap();
        let id = &reference.session_id;
        ledger.register_session_binding(&reference).unwrap();
        let append = |kind: &str, payload: Value| {
            ledger
                .append_session_event(&SessionRuntimeEvent {
                    runtime_provider: reference.runtime_provider.clone(),
                    provider_session_id: reference.provider_session_id.clone(),
                    provider_event_id: kind.into(),
                    provider_sequence: None,
                    turn_id: Some("lost-turn".into()),
                    event_type: kind.into(),
                    occurred_at_ms: None,
                    payload,
                })
                .unwrap();
        };
        assert_eq!(
            ledger
                .delete_unresolved_session(id)
                .unwrap_err()
                .to_string(),
            "SESSION_RECOVERY_ALREADY_RESOLVED"
        );
        append("turn.started", json!({}));
        assert_eq!(
            ledger
                .delete_unresolved_session(id)
                .unwrap_err()
                .to_string(),
            "SESSION_RECOVERY_ACTIVE"
        );
        let payload = json!({"session_id":id});
        ledger
            .reserve_session_request("original-message", "send", &"a".repeat(64), &payload)
            .unwrap();
        ledger
            .update_session_request("original-message", "prepared", "indeterminate", &payload)
            .unwrap();
        let queued = ledger
            .enqueue_managed_session_message(
                id,
                "later-message",
                &"b".repeat(64),
                "still queued",
                None,
                &json!({}),
            )
            .unwrap()
            .1;
        append("turn.failed", json!({"outcome":"unknown"}));
        assert_eq!(
            ledger
                .delete_unresolved_session(id)
                .unwrap_err()
                .to_string(),
            "SESSION_RECOVERY_QUEUE"
        );
        ledger
            .cancel_managed_session_inbox_item(id, &queued.item_id, queued.revision)
            .unwrap();
        ledger.delete_unresolved_session(id).unwrap();
        assert!(ledger.session_is_deleted(id).unwrap());
        let reopened = LocalRunLedger::new(ledger.path());
        reopened
            .update_session_organization(id, None, None, None, Some(false))
            .unwrap();
        assert!(!reopened.session_is_deleted(id).unwrap());
        assert_eq!(
            reopened.session_turn_state(id).unwrap()["outcome_detail"],
            "unknown"
        );
        assert_eq!(
            reopened
                .session_request("original-message")
                .unwrap()
                .unwrap()
                .state,
            "indeterminate"
        );
        let reason: String = reopened
            .connection()
            .unwrap()
            .query_row(
                "SELECT reason FROM managed_session_recovery_deletion_log WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reason, "outcome_unknown");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn deletion_waits_for_the_current_execution_segment_queue() {
        let directory = std::env::temp_dir().join(format!(
            "himind-delete-segment-{:016x}",
            rand::random::<u64>()
        ));
        let ledger = LocalRunLedger::new(directory.join("ledger.sqlite"));
        let root = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_CODEX,
            "delete-root",
            Some("C:/fixture".into()),
            None,
        )
        .unwrap();
        let segment = SessionRuntimeReference::new_managed(
            crate::runtime::acp::managed::OPENCODE_PROVIDER,
            "delete-segment",
            root.workspace_ref.clone(),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&root).unwrap();
        ledger.register_session_binding(&segment).unwrap();
        ledger
            .activate_session_segment(
                &root.session_id,
                &segment.session_id,
                &crate::store::local_runs::session_segments::SwitchIntent {
                    provider: segment.runtime_provider.clone(),
                    access: "read_only".into(),
                    from: root.runtime_provider.clone(),
                    handoff: String::new(),
                    create_request: "delete-segment-bind".into(),
                    first_request: None,
                    approval: None,
                },
            )
            .unwrap();
        let delete =
            || ledger.update_session_organization(&root.session_id, None, None, None, Some(true));
        ledger
            .enqueue_managed_session_message(
                &segment.session_id,
                "delete-segment-queued",
                &"a".repeat(64),
                "queued on the current executor",
                None,
                &json!({}),
            )
            .unwrap();
        assert_eq!(delete().unwrap_err().to_string(), "SESSION_DELETE_BUSY");
        assert!(!ledger.session_is_deleted(&root.session_id).unwrap());
        assert!(!ledger.session_is_deleted(&segment.session_id).unwrap());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn scheduled_archive_observes_completion_age_and_recent_manual_restore() {
        let directory = std::env::temp_dir().join(format!(
            "himind-archive-policy-{:016x}",
            rand::random::<u64>()
        ));
        let ledger = LocalRunLedger::new(directory.join("ledger.sqlite"));
        let reference =
            crate::session_service::runtime::control::SessionRuntimeReference::new_managed(
                crate::runtime::PROVIDER_CODEX,
                "archive-policy",
                Some("C:/fixture".into()),
                None,
            )
            .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let id = &reference.session_id;
        ledger
            .complete_session_with_delivery(id, true, Some("Verified three checks."))
            .unwrap();
        assert_eq!(
            ledger.session_delivery(id).unwrap()["summary"],
            "Verified three checks."
        );
        assert!(!ledger
            .organize_completed_session(id, true, Some(7))
            .unwrap());
        ledger
            .connection()
            .unwrap()
            .execute(
                "UPDATE managed_session_completion SET completed_at=?2 WHERE session_id=?1",
                params![id, super::super::unix_now_i64() - 8 * 86400],
            )
            .unwrap();
        assert_eq!(
            ledger.completed_archive_candidates(7, "").unwrap(),
            vec![id.clone()]
        );
        assert!(!ledger
            .organize_completed_session(id, true, Some(30))
            .unwrap());
        assert!(ledger
            .organize_completed_session(id, true, Some(7))
            .unwrap());
        ledger
            .update_session_organization(id, None, None, Some(false), None)
            .unwrap();
        assert!(!ledger
            .organize_completed_session(id, true, Some(7))
            .unwrap());
        ledger
            .complete_session_with_delivery(id, false, None)
            .unwrap();
        assert_eq!(ledger.session_delivery(id).unwrap()["completed"], false);
        ledger
            .complete_session_with_delivery(id, true, None)
            .unwrap();
        assert!(ledger.session_delivery(id).unwrap()["summary"].is_null());
        drop(ledger);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn completion_and_archiving_are_separate_and_new_messages_reopen_the_task() {
        let directory = std::env::temp_dir().join(format!(
            "himind-organization-{:016x}",
            rand::random::<u64>()
        ));
        let ledger = LocalRunLedger::new(directory.join("ledger.sqlite"));
        let reference =
            crate::session_service::runtime::control::SessionRuntimeReference::new_managed(
                crate::runtime::PROVIDER_CODEX,
                "organization-case",
                Some("C:/fixture".into()),
                None,
            )
            .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let id = reference.session_id.as_str();
        ledger.mark_session_complete(id, true).unwrap();
        assert_eq!(
            ledger
                .session_catalog_filtered(20, 0, None, None, None, Some(false), false, Some(true))
                .unwrap()["total"],
            1
        );
        ledger
            .update_session_organization(id, None, Some(true), None, None)
            .unwrap();
        assert!(!ledger.organize_completed_session(id, true, None).unwrap());
        ledger
            .update_session_organization(id, None, Some(false), None, None)
            .unwrap();
        assert!(ledger.organize_completed_session(id, false, None).unwrap());
        use crate::session_service::runtime::codex_images;
        use base64::Engine;
        let png = base64::engine::general_purpose::STANDARD.encode(include_bytes!(
            "../../../docs/ui-reviews/conversation-v03/sample-build.png"
        ));
        let image = codex_images::paste(id, &png).unwrap();
        assert!(!ledger.session_workspace_idle(id).unwrap());
        assert!(!ledger.organize_completed_session(id, false, None).unwrap());
        assert!(!ledger.organize_completed_session(id, true, None).unwrap());
        codex_images::revoke(id, image["id"].as_str().unwrap()).unwrap();
        assert!(ledger.session_workspace_idle(id).unwrap());
        assert!(ledger.organize_completed_session(id, false, None).unwrap());
        assert_eq!(
            ledger
                .session_catalog(20, 0, None, None, None, Some(true), false)
                .unwrap()["total"],
            0
        );
        ledger
            .enqueue_managed_session_message(
                id,
                "organization-request",
                &"a".repeat(64),
                "new work",
                None,
                &json!({}),
            )
            .unwrap();
        assert!(ledger.mark_session_complete(id, true).is_err());
        assert!(!ledger.organize_completed_session(id, true, None).unwrap());
        assert_eq!(
            ledger
                .session_catalog_filtered(20, 0, None, None, None, Some(false), false, Some(true))
                .unwrap()["total"],
            0
        );
    }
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
        {
            let connection = ledger.connection().unwrap();
            // Exercise schema initialization on existing events from the
            // sequence-only index, as seen when an old ledger is reopened.
            connection
                .execute_batch(
                    "DROP INDEX idx_managed_events_first_title;
                     CREATE INDEX idx_managed_events_user_title
                     ON managed_session_events(session_id, sequence)
                     WHERE CASE WHEN json_valid(payload_json)
                         THEN json_extract(payload_json,'$.event_type')='message.user' ELSE 0 END;",
                )
                .unwrap();
            initialize_schema(&connection).unwrap();
            initialize_schema(&connection).unwrap();
        }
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

    #[test]
    fn bounded_pages_keep_exact_totals_order_and_unicode_literal_search() {
        let root = std::env::temp_dir().join(format!(
            "himind-catalog-page-{:016x}",
            rand::random::<u64>()
        ));
        let ledger = LocalRunLedger::new(root.join(LOCAL_RUN_DB_FILE));
        let project = vec!["page-fixture".to_owned()];
        let mut ids = Vec::new();
        for index in 0..27 {
            let reference = SessionRuntimeReference::new_managed(
                "himind.builtin",
                &format!("page-{index}"),
                Some("C:/fixture/pages".into()),
                Some(project[0].clone()),
            )
            .unwrap();
            ledger.register_session_binding(&reference).unwrap();
            ledger
                .update_session_organization(
                    &reference.session_id,
                    Some(if index % 2 == 0 {
                        "ÉTÉ İΣ中文_%🙂"
                    } else {
                        "普通标题"
                    }),
                    Some(false),
                    None,
                    None,
                )
                .unwrap();
            ids.push(reference.session_id);
        }
        let connection = ledger.connection().unwrap();
        connection
            .execute("UPDATE managed_sessions SET updated_at='10'", [])
            .unwrap();
        drop(connection);
        ids.sort();
        let first = ledger
            .session_catalog(24, 0, Some(&project), None, None, None, false)
            .unwrap();
        let last = ledger
            .session_catalog(24, 24, Some(&project), None, None, None, false)
            .unwrap();
        let empty = ledger
            .session_catalog(24, 30, Some(&project), None, None, None, false)
            .unwrap();
        assert_eq!(
            (first["total"].as_u64(), first["next_cursor"].as_str()),
            (Some(27), Some("24"))
        );
        assert_eq!(last["sessions"].as_array().unwrap().len(), 3);
        assert!(last["next_cursor"].is_null());
        assert_eq!(empty["total"], 27);
        assert!(empty["sessions"].as_array().unwrap().is_empty());
        assert!(empty["next_cursor"].is_null());
        let actual: Vec<_> = first["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .chain(last["sessions"].as_array().unwrap().iter())
            .map(|session| session["session_id"].as_str().unwrap())
            .collect();
        assert_eq!(actual, ids.iter().map(String::as_str).collect::<Vec<_>>());
        let needle = "été i\u{307}ς中文_%🙂";
        let result = ledger
            .session_catalog(1, 13, Some(&project), None, Some(needle), None, false)
            .unwrap();
        assert_eq!(result["total"], 14);
        assert_eq!(result["sessions"].as_array().unwrap().len(), 1);
        assert!(result["next_cursor"].is_null());
        assert_eq!(
            ledger
                .session_catalog(24, 0, Some(&project), None, Some("%_"), None, false)
                .unwrap()["total"],
            0
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
