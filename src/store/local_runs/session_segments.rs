//! Application conversation identity spans one or more native managed bindings.
use super::LocalRunLedger;
use crate::session_service::runtime::events::SessionRuntimeEvent;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::error::Error;

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SwitchIntent {
    pub provider: String,
    pub access: String,
    pub from: String,
    pub handoff: String,
    pub create_request: String,
    pub first_request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<SwitchApproval>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SwitchApproval {
    pub source_session: String,
    pub source_access: String,
    pub target: super::session_executor::SessionExecutorBinding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_through: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::control::SessionRuntimeReference;

    #[test]
    fn distinct_native_segments_project_into_the_original_event_sequence_after_reopen() {
        let path = std::env::temp_dir()
            .join(format!("himind-segments-{:016x}", rand::random::<u64>()))
            .join("ledger.sqlite");
        let ledger = LocalRunLedger::new(path.clone());
        let workspace = Some("C:/fixture".to_owned());
        let codex = crate::runtime::PROVIDER_CODEX;
        let opencode = crate::runtime::acp::managed::OPENCODE_PROVIDER;
        let original =
            SessionRuntimeReference::new_managed(codex, "original", workspace.clone(), None)
                .unwrap();
        let second = SessionRuntimeReference::new_managed(
            opencode,
            "switch-opencode",
            workspace.clone(),
            None,
        )
        .unwrap();
        let third =
            SessionRuntimeReference::new_managed(codex, "switch-codex", workspace.clone(), None)
                .unwrap();
        let unrelated =
            SessionRuntimeReference::new_managed(codex, "unrelated", workspace, None).unwrap();
        for reference in [&original, &second, &third, &unrelated] {
            ledger.register_session_binding(reference).unwrap();
        }
        let observe =
            |ledger: &LocalRunLedger, reference: &SessionRuntimeReference, content: &str| {
                let event = SessionRuntimeEvent {
                    runtime_provider: reference.runtime_provider.clone(),
                    provider_session_id: reference.provider_session_id.clone(),
                    provider_event_id: format!("event:{}", reference.provider_session_id),
                    provider_sequence: None,
                    turn_id: Some(format!("turn:{}", reference.provider_session_id)),
                    event_type: "message.assistant".into(),
                    occurred_at_ms: None,
                    payload: json!({"content":content}),
                };
                ledger.append_session_event(&event).unwrap();
            };
        observe(&ledger, &original, "before");
        let mut intent = SwitchIntent {
            provider: opencode.into(),
            access: "read_only".into(),
            from: codex.into(),
            handoff: "reviewed".into(),
            create_request: "request-1".into(),
            first_request: None,
            approval: None,
        };
        ledger
            .save_session_switch(&original.session_id, Some(&intent))
            .unwrap();
        ledger
            .activate_session_segment(&original.session_id, &second.session_id, &intent)
            .unwrap();
        observe(&ledger, &second, "second");
        let ledger = LocalRunLedger::new(path);
        assert_eq!(
            ledger
                .session_switch(&original.session_id)
                .unwrap()
                .unwrap()
                .handoff,
            "reviewed"
        );
        assert_eq!(
            ledger
                .current_session_segment(&original.session_id)
                .unwrap()
                .as_deref(),
            Some(second.session_id.as_str())
        );
        intent.from = opencode.into();
        intent.provider = codex.into();
        intent.create_request = "request-2".into();
        ledger
            .activate_session_segment(&original.session_id, &third.session_id, &intent)
            .unwrap();
        observe(&ledger, &third, "third");
        observe(&ledger, &third, "third");
        let events = ledger
            .list_session_events(&original.session_id, 0, 10)
            .unwrap()
            .0;
        assert_eq!(
            events.iter().map(|row| row.sequence).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
        assert_eq!(events[2].event.runtime_provider, opencode);
        assert_eq!(events[4].event.payload["content"], "third");
        assert_eq!(
            ledger
                .codex_conversation_segments(&original.session_id)
                .unwrap(),
            [
                (original.session_id, "original".into()),
                (third.session_id, "switch-codex".into())
            ]
        );
        assert_eq!(
            ledger
                .session_catalog(5, 0, None, None, None, None, false)
                .unwrap()["total"],
            2
        );
    }
}

pub(super) fn segment_root(db: &Connection, id: &str) -> Result<Option<String>, rusqlite::Error> {
    db.query_row(
        "SELECT root_id FROM managed_session_segments WHERE internal_id=?1",
        [id],
        |row| row.get(0),
    )
    .optional()
}

impl LocalRunLedger {
    pub(crate) fn owns_switch_prompt(
        &self,
        root: &str,
        request: &str,
    ) -> Result<bool, Box<dyn Error>> {
        Ok(self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_switch_prompts WHERE root_id=?1 AND request_id=?2)",
            params![root, request], |row| row.get(0),
        )?)
    }

    // The switch lock must be held. A missing send receipt under that lock proves
    // inbox admission did not commit. Freeze that decision before releasing it.
    pub(crate) fn reject_unadmitted_switch_prompt(
        &self,
        root: &str,
        request: &str,
        reason: &str,
    ) -> Result<(), Box<dyn Error>> {
        self.connection()?.execute(
            "INSERT INTO managed_session_requests(request_id,operation,fingerprint,state,payload_json,updated_at)
             SELECT request_id,'send',input_sha256,'rejected',?3,?4
             FROM managed_session_switch_prompts WHERE root_id=?1 AND request_id=?2
             ON CONFLICT(request_id) DO NOTHING",
            params![root, request, json!({"session_id":root,"delivery_error":reason}).to_string(), super::unix_now_i64()],
        )?;
        Ok(())
    }

    pub(crate) fn start_switch_prompt(
        &self,
        root: &str,
        intent: &SwitchIntent,
        request: &str,
        fingerprint: &str,
    ) -> Result<(), Box<dyn Error>> {
        // Write the prompt ownership and the pending selection together. After a crash,
        // readback must never see a first request whose ownership was only half written.
        self.switch_prompt_matches(root, request, fingerprint)?;
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT INTO managed_session_switch_prompts(request_id,root_id,input_sha256) VALUES(?1,?2,?3)
             ON CONFLICT(request_id) DO NOTHING",
            params![request, root, fingerprint],
        )?;
        if inserted == 0 {
            let original: (String, String) = tx.query_row(
                "SELECT root_id,input_sha256 FROM managed_session_switch_prompts WHERE request_id=?1",
                [request], |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if original.0 != root || original.1 != fingerprint {
                return Err("SESSION_REQUEST_ID_CONFLICT".into());
            }
        }
        if tx.execute(
            "UPDATE managed_session_switches SET intent_json=?2 WHERE root_id=?1",
            params![root, serde_json::to_string(intent)?],
        )? != 1
        {
            return Err("SESSION_SWITCH_SELECTION_CHANGED".into());
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn switch_prompt_matches(
        &self,
        root: &str,
        request: &str,
        fingerprint: &str,
    ) -> Result<bool, Box<dyn Error>> {
        let stored: Option<(String, String)> = self.connection()?.query_row(
            "SELECT root_id,input_sha256 FROM managed_session_switch_prompts WHERE request_id=?1",
            [request], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        match stored {
            Some((owner, input)) if owner == root && input == fingerprint => Ok(true),
            Some(_) => Err("SESSION_REQUEST_ID_CONFLICT".into()),
            None => Ok(false),
        }
    }

    pub(crate) fn session_segment_root(&self, id: &str) -> Result<Option<String>, Box<dyn Error>> {
        Ok(segment_root(&self.connection()?, id)?)
    }

    pub(crate) fn session_segment_created_by(
        &self,
        root: &str,
        segment: &str,
        request: &str,
    ) -> Result<bool, Box<dyn Error>> {
        Ok(self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_segments WHERE root_id=?1 AND internal_id=?2 AND activation_request=?3)",
            params![root, segment, request], |row| row.get(0),
        )?)
    }

    pub(crate) fn current_session_segment(
        &self,
        root: &str,
    ) -> Result<Option<String>, Box<dyn Error>> {
        Ok(self.connection()?.query_row(
            "SELECT internal_id FROM managed_session_segments WHERE root_id=?1 ORDER BY number DESC LIMIT 1",
            [root], |row| row.get(0),
        ).optional()?)
    }

    pub(crate) fn codex_conversation_segments(
        &self,
        root: &str,
    ) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT 0 AS segment_number, s.session_id, s.provider_session_id
             FROM managed_sessions s WHERE s.session_id=?1 AND s.runtime_provider=?2
             UNION ALL
             SELECT g.number, s.session_id, s.provider_session_id
             FROM managed_session_segments g JOIN managed_sessions s ON s.session_id=g.internal_id
             WHERE g.root_id=?1 AND s.runtime_provider=?2 ORDER BY segment_number",
        )?;
        let rows = statement
            .query_map(params![root, crate::runtime::PROVIDER_CODEX], |row| {
                Ok((row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub(crate) fn conversation_session_ids(
        &self,
        root: &str,
    ) -> Result<Vec<String>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT ?1 UNION ALL SELECT internal_id FROM managed_session_segments WHERE root_id=?1",
        )?;
        let rows = statement
            .query_map([root], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub(crate) fn session_switch(
        &self,
        root: &str,
    ) -> Result<Option<SwitchIntent>, Box<dyn Error>> {
        let data: Option<String> = self
            .connection()?
            .query_row(
                "SELECT intent_json FROM managed_session_switches WHERE root_id=?1",
                [root],
                |row| row.get(0),
            )
            .optional()?;
        data.map(|data| serde_json::from_str(&data).map_err(Into::into))
            .transpose()
    }

    pub(crate) fn save_session_switch(
        &self,
        root: &str,
        intent: Option<&SwitchIntent>,
    ) -> Result<(), Box<dyn Error>> {
        let connection = self.connection()?;
        if let Some(intent) = intent {
            connection.execute(
                "INSERT INTO managed_session_switches(root_id,intent_json) VALUES(?1,?2)
                 ON CONFLICT(root_id) DO UPDATE SET intent_json=excluded.intent_json",
                params![root, serde_json::to_string(intent)?],
            )?;
        } else {
            connection.execute(
                "DELETE FROM managed_session_switches WHERE root_id=?1",
                [root],
            )?;
        }
        Ok(())
    }

    pub(crate) fn activate_session_segment(
        &self,
        root: &str,
        child: &str,
        intent: &SwitchIntent,
    ) -> Result<(), Box<dyn Error>> {
        self.activate_segment(root, child, intent, None)
    }

    pub(crate) fn activate_service_segment(
        &self,
        root: &str,
        child: &str,
        intent: &SwitchIntent,
        source: &str,
        item: &str,
        owner: &str,
    ) -> Result<(), Box<dyn Error>> {
        self.activate_segment(root, child, intent, Some((source, item, owner)))
    }

    fn activate_segment(
        &self,
        root: &str,
        child: &str,
        intent: &SwitchIntent,
        claimed: Option<(&str, &str, &str)>,
    ) -> Result<(), Box<dyn Error>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if segment_root(&tx, child)?.as_deref() == Some(root) {
            return Ok(());
        }
        let (provider, native, workspace): (String, String, String) = tx.query_row(
            "SELECT runtime_provider,provider_session_id,workspace_ref FROM managed_sessions WHERE session_id=?1",
            [child], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        )?;
        let original: String = tx.query_row(
            "SELECT workspace_ref FROM managed_sessions WHERE session_id=?1",
            [root],
            |row| row.get(0),
        )?;
        if provider != intent.provider
            || !crate::workspace_registry::paths_equal(&original, &workspace)
        {
            return Err("SESSION_SWITCH_BINDING_CHANGED".into());
        }
        let number: u64 = tx.query_row(
            "SELECT COALESCE(MAX(number),0)+1 FROM managed_session_segments WHERE root_id=?1",
            [root],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO managed_session_segments(root_id,number,internal_id,activation_request) VALUES(?1,?2,?3,?4)",
            params![root, number, child, intent.create_request],
        )?;
        if let Some((source, item, owner)) = claimed {
            super::managed_session_inbox::move_service_dispatch(&tx, source, child, item, owner)?;
        }
        let boundary = SessionRuntimeEvent {
            runtime_provider: provider.clone(),
            provider_session_id: native,
            provider_event_id: format!("host:executor-switch:{number}"),
            provider_sequence: None,
            turn_id: None,
            event_type: if claimed.is_some() {
                "host.service.switched"
            } else {
                "host.executor.switched"
            }
            .into(),
            occurred_at_ms: None,
            payload: json!({"from":intent.from,"to":provider,"segment":number,
                            "previous_access":intent.approval.as_ref().map(|approval| &approval.source_access),
                            "execution_access":intent.access}),
        };
        Self::append_session_event_for(&tx, root, &boundary)?;
        tx.commit()?;
        crate::session_service::changes::notify(root);
        Ok(())
    }

    pub(crate) fn conversation_segments(&self, root: &str) -> Result<Vec<Value>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT g.number,s.runtime_provider,s.provider_session_id,e.binding_json
             FROM managed_session_segments g JOIN managed_sessions s ON s.session_id=g.internal_id
             LEFT JOIN managed_session_executors e ON e.session_id=s.session_id WHERE g.root_id=?1 ORDER BY g.number",
        )?;
        let result = statement
            .query_map([root], |row| {
                let binding: Option<String> = row.get(3)?;
                Ok(
                    json!({"number":row.get::<_, u64>(0)?,"provider":row.get::<_, String>(1)?,
                "native_session_id":row.get::<_, String>(2)?,
                "executor":binding.and_then(|value| serde_json::from_str::<Value>(&value).ok())}),
                )
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(result)
    }
}
