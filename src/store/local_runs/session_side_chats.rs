use super::*;
use crate::session_service::runtime::{
    control::SessionRuntimeReference, events::SessionRuntimeEvent,
};
use serde_json::json;
use std::collections::HashSet;

impl LocalRunLedger {
    pub(crate) fn register_codex_child(
        &self,
        source: &SessionRuntimeReference,
        child: &SessionRuntimeReference,
        inherited_turns: &[String],
        visible_history: Option<&[SessionRuntimeEvent]>,
        request_id: &str,
    ) -> Result<Value, Box<dyn Error>> {
        child.validate().map_err(std::io::Error::other)?;
        if child.runtime_provider != crate::runtime::PROVIDER_CODEX
            || source.runtime_provider != child.runtime_provider
            || child.provider_session_id == source.provider_session_id
            || child.workspace_ref != source.workspace_ref
            || child.project_id != source.project_id
        {
            return Err("SESSION_SIDE_CHAT_INVALID".into());
        }
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if session_catalog::session_is_deleted_in(&tx, &source.session_id)? {
            return Err("SESSION_DELETED".into());
        }
        let now = unix_now_string();
        let inserted = tx.execute(
            "INSERT INTO managed_sessions(session_id,runtime_provider,provider_session_id,workspace_ref,project_id,created_at,updated_at)
             SELECT ?2,runtime_provider,?3,workspace_ref,project_id,?4,?4 FROM managed_sessions
             WHERE session_id=?1 AND provider_session_id=?5 AND runtime_provider=?6 AND workspace_ref=?7 AND project_id=?8",
            params![source.session_id,child.session_id,child.provider_session_id,now,source.provider_session_id,
                source.runtime_provider,source.workspace_ref.as_deref().unwrap_or_default(),source.project_id.as_deref().unwrap_or_default()],
        )?;
        if inserted != 1 {
            return Err("SESSION_BINDING_CHANGED".into());
        }
        if tx.execute(
            "INSERT INTO managed_session_executors(session_id,binding_json)
             SELECT ?2,binding_json FROM managed_session_executors WHERE session_id=?1",
            params![source.session_id, child.session_id],
        )? != 1
        {
            return Err("SESSION_EXECUTOR_UNBOUND".into());
        }
        tx.execute(
            "INSERT INTO managed_session_execution_access(session_id,execution_access)
             SELECT ?2,execution_access FROM managed_session_execution_access WHERE session_id=?1",
            params![source.session_id, child.session_id],
        )?;
        let (operation, title) = if let Some(history) = visible_history {
            for event in history {
                event.validate().map_err(std::io::Error::other)?;
                if event.runtime_provider != child.runtime_provider
                    || event.provider_session_id != child.provider_session_id
                {
                    return Err("SESSION_BINDING_CHANGED".into());
                }
                Self::append_session_event_in(&tx, event)?.ok_or("SESSION_BINDING_CHANGED")?;
            }
            tx.execute(
                "INSERT INTO managed_session_branches(session_id,source_id,boundary_turn)
                 VALUES(?1,?2,?3)",
                params![
                    child.session_id,
                    source.session_id,
                    inherited_turns
                        .last()
                        .ok_or("SESSION_FORK_TURN_UNAVAILABLE")?
                ],
            )?;
            ("native_fork", "对话分支")
        } else {
            tx.execute(
                "INSERT INTO managed_session_side_chats(session_id,source_id,inherited_turns)
                 VALUES(?1,?2,?3)",
                params![
                    child.session_id,
                    source.session_id,
                    serde_json::to_string(inherited_turns)?
                ],
            )?;
            ("side_chat", "侧会话")
        };
        tx.execute(
            "INSERT INTO managed_session_organization(session_id,title,updated_at) VALUES(?1,?2,?3)",
            params![child.session_id,title,now],
        )?;
        let response = json!({"session":child,"request_id":request_id});
        if tx.execute(
            "UPDATE managed_session_requests SET state='accepted',payload_json=?2,updated_at=?3
             WHERE request_id=?1 AND operation=?5 AND state='prepared'
             AND json_extract(payload_json,'$.session_id')=?4",
            params![
                request_id,
                serde_json::to_string(&response)?,
                unix_now_i64(),
                source.session_id,
                operation
            ],
        )? != 1
        {
            return Err("SESSION_REQUEST_STATE_CHANGED".into());
        }
        tx.commit()?;
        crate::session_service::changes::notify(&source.session_id);
        Ok(response)
    }

    pub(crate) fn side_chat_inherits_turn(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<bool, Box<dyn Error>> {
        Ok(self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_side_chats s,json_each(s.inherited_turns) t
              WHERE s.session_id=?1 AND t.value=?2)", params![session_id,turn_id], |row| row.get(0),
        )?)
    }

    pub(crate) fn side_chat_inherited_turns(
        &self,
        session_id: &str,
    ) -> Result<HashSet<String>, Box<dyn Error>> {
        let value: Option<String> = self
            .connection()?
            .query_row(
                "SELECT inherited_turns FROM managed_session_side_chats WHERE session_id=?1",
                [session_id],
                |row| row.get(0),
            )
            .optional()?;
        value.map_or_else(
            || Ok(HashSet::new()),
            |value| Ok(serde_json::from_str(&value)?),
        )
    }

    pub(crate) fn side_chat_status(&self, session_id: &str) -> Result<Value, Box<dyn Error>> {
        let connection = self.connection()?;
        let source: Option<(String, usize)> = connection.query_row(
            "SELECT source_id,json_array_length(inherited_turns) FROM managed_session_side_chats WHERE session_id=?1",
            [session_id], |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional()?;
        let branch_source: Option<String> = connection
            .query_row(
                "SELECT source_id FROM managed_session_branches WHERE session_id=?1",
                [session_id],
                |row| row.get(0),
            )
            .optional()?;
        let mut statement = connection.prepare(
            "SELECT c.session_id,COALESCE(o.title,'侧会话') FROM managed_session_side_chats c
             JOIN managed_sessions s ON s.session_id=c.session_id
             LEFT JOIN managed_session_organization o ON o.session_id=c.session_id
             WHERE c.source_id=?1 AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=c.session_id)
             ORDER BY s.updated_at DESC,c.session_id LIMIT 100",
        )?;
        let children = statement
            .query_map([session_id], |row| {
                Ok(json!({"session_id":row.get::<_, String>(0)?,"title":row.get::<_, String>(1)?}))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut branch_statement = connection.prepare(
            "SELECT b.session_id,COALESCE(o.title,'对话分支') FROM managed_session_branches b
             JOIN managed_sessions s ON s.session_id=b.session_id
             LEFT JOIN managed_session_organization o ON o.session_id=b.session_id
             WHERE b.source_id=?1 AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=b.session_id)
             ORDER BY s.updated_at DESC,b.session_id LIMIT 100",
        )?;
        let branches = branch_statement
            .query_map([session_id], |row| {
                Ok(json!({"session_id":row.get::<_, String>(0)?,"title":row.get::<_, String>(1)?}))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(json!({"source_session_id":source.as_ref().map(|(id,_)| id),
            "source_branch_id":branch_source,"inherited_turn_count":source.map(|(_,count)| count),
            "children":children,"branches":branches}))
    }

    pub(crate) fn side_chat_result(
        &self,
        child_id: &str,
        sequence: u64,
    ) -> Result<Value, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction()?;
        let source: String = tx
            .query_row(
                "SELECT source_id FROM managed_session_side_chats WHERE session_id=?1",
                [child_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or("SESSION_SIDE_CHAT_INVALID")?;
        if session_catalog::session_is_deleted_in(&tx, child_id)?
            || session_catalog::session_is_deleted_in(&tx, &source)?
        {
            return Err("SESSION_DELETED".into());
        }
        let payload: String = tx.query_row(
            "SELECT a.payload_json FROM managed_session_events a
             JOIN managed_session_side_chats c ON c.session_id=a.session_id
             WHERE a.session_id=?1 AND a.sequence=?2
             AND json_extract(a.payload_json,'$.event_type')='message.assistant'
             AND NOT EXISTS(SELECT 1 FROM json_each(c.inherited_turns) i WHERE i.value=json_extract(a.payload_json,'$.turn_id'))
             AND EXISTS(SELECT 1 FROM managed_session_events e WHERE e.session_id=a.session_id
                AND json_extract(e.payload_json,'$.turn_id')=json_extract(a.payload_json,'$.turn_id')
                AND json_extract(e.payload_json,'$.event_type')='turn.completed')",
            params![child_id,sequence], |row| row.get(0),
        ).optional()?.ok_or("SESSION_SIDE_CHAT_RESULT_REQUIRED")?;
        let event: crate::session_service::runtime::events::SessionRuntimeEvent =
            serde_json::from_str(&payload)?;
        let content = event.payload["content"]
            .as_str()
            .filter(|text| !text.trim().is_empty() && text.encode_utf16().count() <= 30_000)
            .ok_or("SESSION_SIDE_CHAT_RESULT_REQUIRED")?;
        Ok(json!({"source_session_id":source,"content":content}))
    }
}
