//! Durable user-message queue for managed sessions. This module owns inbox
//! records only; provider dispatch and channel transport are separate layers.
use super::LocalRunLedger;
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::error::Error;

type StoreResult<T> = Result<T, Box<dyn Error>>;
const MAX_ITEMS_PER_SESSION: i64 = 32;
const MAX_MESSAGE_BYTES: usize = 128 * 1024;
const MAX_CONTEXT_BYTES: usize = 16 * 1024;
const MAX_PAGE: usize = 100;
pub(crate) const QUEUED_EXECUTION: &str = "queued_execution";

fn execution_snapshot(connection: &rusqlite::Connection, session: &str) -> StoreResult<Value> {
    let (provider, access, instance): (String, Option<String>, Option<String>) = connection
        .query_row(
            "SELECT s.runtime_provider,COALESCE(n.execution_access,a.execution_access),
                    json_extract(e.binding_json,'$.instance.instance_id')
             FROM managed_sessions s
             LEFT JOIN managed_session_execution_access a ON a.session_id=s.session_id
             LEFT JOIN managed_session_next_access n ON n.session_id=s.session_id
             LEFT JOIN managed_session_executors e ON e.session_id=s.session_id
             WHERE s.session_id=?1",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
    let access = access.as_deref().or(match provider.as_str() {
        "personal.codex" => Some("text_suggestions"),
        "personal.claude" => Some(crate::session_service::runtime::claude::EXECUTION_ACCESS),
        "acp.opencode"
        | "acp.deepseek-harness"
        | crate::runtime::acp::managed::WORKBUDDY_PROVIDER => {
            Some(crate::session_service::runtime::deepseek_harness::EXECUTION_ACCESS)
        }
        _ => None,
    });
    Ok(json!({"provider":provider,"access":access,"instance":instance}))
}

fn execution_matches(
    connection: &rusqlite::Connection,
    session: &str,
    context: &Value,
) -> StoreResult<bool> {
    let Some(expected) = context.get(QUEUED_EXECUTION) else {
        return Ok(true);
    };
    let actual = execution_snapshot(connection, session)?;
    Ok(expected["provider"] == actual["provider"]
        && expected["access"] == actual["access"]
        && (expected["instance"].is_null() || expected["instance"] == actual["instance"]))
}

/// Called by the parent ledger migration under its existing schema transaction.
pub(super) fn migrate(connection: &rusqlite::Connection) -> StoreResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS managed_session_inbox(
            inbox_id INTEGER PRIMARY KEY AUTOINCREMENT,
            item_id TEXT NOT NULL UNIQUE,
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            request_id TEXT NOT NULL UNIQUE,
            fingerprint TEXT NOT NULL,
            content TEXT NOT NULL,
            model_id TEXT,
            context_json TEXT NOT NULL DEFAULT '{}',
            state TEXT NOT NULL CHECK(state IN ('queued','dispatching','accepted','running','completed','failed','canceled','delivery_unknown')),
            revision INTEGER NOT NULL DEFAULT 1 CHECK(revision>0),
            queue_position INTEGER,
            turn_id TEXT,
            claim_owner TEXT,
            claim_expires_at INTEGER,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_managed_session_inbox_order
            ON managed_session_inbox(session_id,inbox_id);
         CREATE INDEX IF NOT EXISTS idx_managed_session_inbox_pending
            ON managed_session_inbox(session_id,state,inbox_id);
         CREATE UNIQUE INDEX IF NOT EXISTS idx_managed_session_inbox_image_grant
            ON managed_session_inbox(json_extract(context_json,'$.image_grant_id'))
            WHERE json_extract(context_json,'$.durable_image')=1;
         CREATE INDEX IF NOT EXISTS idx_managed_event_request
            ON managed_session_events(session_id,json_extract(payload_json,'$.payload.request_id'),sequence);
         CREATE INDEX IF NOT EXISTS idx_managed_event_turn
            ON managed_session_events(session_id,json_extract(payload_json,'$.turn_id'),sequence);
         CREATE TABLE IF NOT EXISTS managed_session_inbox_control(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            paused_reason TEXT,
            active_item_id TEXT,
            active_turn_id TEXT,
            active_owner TEXT,
            active_expires_at INTEGER,
            updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_inbox_steer(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            item_id TEXT NOT NULL UNIQUE REFERENCES managed_session_inbox(item_id) ON DELETE CASCADE,
            request_id TEXT NOT NULL UNIQUE REFERENCES managed_session_requests(request_id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS managed_session_inbox_images(
            item_id TEXT PRIMARY KEY REFERENCES managed_session_inbox(item_id) ON DELETE CASCADE,
            encrypted_image TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_inbox_image_grants(
            grant_id TEXT PRIMARY KEY,
            item_id TEXT NOT NULL REFERENCES managed_session_inbox(item_id) ON DELETE CASCADE
         );
         CREATE INDEX IF NOT EXISTS idx_managed_inbox_image_grant_item
            ON managed_session_inbox_image_grants(item_id);
         DROP TRIGGER IF EXISTS managed_session_inbox_release_image;
         CREATE TRIGGER managed_session_inbox_release_image
            AFTER UPDATE OF state ON managed_session_inbox
            WHEN NEW.state IN ('completed','canceled')
              OR (NEW.state='failed'
                AND COALESCE(json_extract(NEW.context_json,'$.delivery_error'),'') != 'CODEX_IMAGE_INPUT_UNSUPPORTED'
                AND COALESCE(json_extract(NEW.context_json,'$.execution_error'),'') != 'CODEX_IMAGE_INPUT_UNSUPPORTED')
            BEGIN DELETE FROM managed_session_inbox_images WHERE item_id=NEW.item_id; END;",
    )?;
    let mut fields = connection.prepare("PRAGMA table_info(managed_session_inbox)")?;
    let fields = fields
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    if !fields.iter().any(|name| name == "queue_position") {
        connection.execute(
            "ALTER TABLE managed_session_inbox ADD COLUMN queue_position INTEGER",
            [],
        )?;
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedSessionInboxItem {
    pub inbox_id: i64,
    pub item_id: String,
    pub session_id: String,
    pub request_id: String,
    pub fingerprint: String,
    pub content: String,
    pub model_id: Option<String>,
    pub context: Value,
    pub state: String,
    pub revision: u64,
    pub turn_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn valid_request_id(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.'))
}

pub(crate) fn durable_image_grants(context: &Value) -> Result<Vec<&str>, &'static str> {
    if context["durable_image"] != true {
        return Ok(Vec::new());
    }
    if let Some(grant) = context["image_grant_id"].as_str() {
        if context.get("image_grant_ids").is_some() {
            return Err("CODEX_IMAGE_INVALID");
        }
        return Ok(vec![grant]);
    }
    let grants = context["image_grant_ids"]
        .as_array()
        .filter(|grants| (2..=4).contains(&grants.len()))
        .ok_or("CODEX_IMAGE_INVALID")?;
    let mut ids = Vec::with_capacity(grants.len());
    for grant in grants {
        let id = grant
            .as_str()
            .filter(|id| id.len() == 36 && !ids.contains(id))
            .ok_or("CODEX_IMAGE_INVALID")?;
        ids.push(id);
    }
    Ok(ids)
}

fn item_id(session_id: &str, request_id: &str) -> String {
    let digest = Sha256::digest(format!("{session_id}\0{request_id}").as_bytes());
    format!("inbox-{:x}", digest)
}

fn validate_input(
    session_id: &str,
    request_id: &str,
    fingerprint: &str,
    content: &str,
    model_id: Option<&str>,
    context: &Value,
) -> StoreResult<()> {
    if !session_id.starts_with("managed:")
        || session_id.len() > 512
        || session_id.chars().any(char::is_control)
        || !valid_request_id(request_id)
        || fingerprint.len() != 64
        || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit())
        || (content.trim().is_empty()
            && !context["skill_references"]
                .as_array()
                .is_some_and(|values| !values.is_empty()))
        || content.encode_utf16().count() > 32_000
        || content.len() > MAX_MESSAGE_BYTES
        || model_id.is_some_and(|model| {
            model.trim().is_empty() || model.len() > 256 || model.chars().any(char::is_control)
        })
        || !context.is_object()
        || serde_json::to_vec(context)?.len() > MAX_CONTEXT_BYTES
    {
        return Err("SESSION_INBOX_INPUT_INVALID".into());
    }
    Ok(())
}

pub(super) fn move_service_dispatch(
    transaction: &Transaction<'_>,
    source: &str,
    target: &str,
    item: &str,
    owner: &str,
) -> StoreResult<()> {
    if transaction.execute(
        "UPDATE managed_session_inbox_control SET session_id=?2
         WHERE session_id=?1 AND active_item_id=?3 AND active_owner=?4 AND active_turn_id IS NULL
           AND paused_reason IS NULL",
        params![source, target, item, owner],
    )? != 1
    {
        return Err("SESSION_AI_SERVICE_BINDING_CHANGED".into());
    }
    transaction.execute(
        "UPDATE managed_session_requests
         SET payload_json=json_set(payload_json,'$.session_id',?2,'$.admission_session_id',
                COALESCE(json_extract(payload_json,'$.admission_session_id'),?1))
         WHERE request_id IN (
             SELECT request_id FROM managed_session_inbox WHERE session_id=?1
               AND (state='queued' OR (item_id=?3 AND claim_owner=?4 AND state='dispatching'))
         )",
        params![source, target, item, owner],
    )?;
    transaction.execute(
        "UPDATE managed_session_inbox SET session_id=?2 WHERE session_id=?1
         AND (state='queued' OR (item_id=?3 AND claim_owner=?4 AND state='dispatching'))",
        params![source, target, item, owner],
    )?;
    Ok(())
}

fn read_item(
    transaction: &Transaction<'_>,
    session_id: &str,
    item_id: &str,
) -> StoreResult<Option<ManagedSessionInboxItem>> {
    let row: Option<(i64, String, String, String, String, Option<String>, String, String, String, Option<String>, i64, i64)> = transaction.query_row(
        "SELECT inbox_id,item_id,session_id,request_id,fingerprint,model_id,content,context_json,state,turn_id,created_at,updated_at
         FROM managed_session_inbox WHERE session_id=?1 AND item_id=?2",
        params![session_id,item_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?,row.get(9)?,row.get(10)?,row.get(11)?)),
    ).optional()?;
    row.map(
        |(
            inbox_id,
            item_id,
            session_id,
            request_id,
            fingerprint,
            model_id,
            content,
            context,
            state,
            turn_id,
            created_at,
            updated_at,
        )| {
            let revision: i64 = transaction.query_row(
                "SELECT revision FROM managed_session_inbox WHERE item_id=?1",
                params![item_id],
                |row| row.get(0),
            )?;
            Ok(ManagedSessionInboxItem {
                inbox_id,
                item_id,
                session_id,
                request_id,
                fingerprint,
                content,
                model_id,
                context: serde_json::from_str(&context)?,
                state,
                revision: revision as u64,
                turn_id,
                created_at,
                updated_at,
            })
        },
    )
    .transpose()
}

impl LocalRunLedger {
    pub(crate) fn is_plugin_proposal_session(&self, session_id: &str) -> StoreResult<bool> {
        Ok(self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_requests
             WHERE operation='create' AND state='accepted' AND request_id GLOB 'plugin-conversation:*'
               AND json_extract(payload_json,'$.session.session_id')=?1)",
            params![session_id], |row| row.get(0),
        )?)
    }

    pub(crate) fn managed_session_inbox_request(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> StoreResult<Option<ManagedSessionInboxItem>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let item: Option<String> = transaction
            .query_row(
                "SELECT item_id FROM managed_session_inbox WHERE session_id=?1 AND request_id=?2",
                params![session_id, request_id],
                |row| row.get(0),
            )
            .optional()?;
        item.map(|item| read_item(&transaction, session_id, &item))
            .transpose()
            .map(Option::flatten)
    }

    pub(crate) fn touch_managed_session_inbox(&self, session_id: &str) -> StoreResult<()> {
        self.connection()?.execute(
            "INSERT INTO managed_session_inbox_control(session_id,updated_at) VALUES(?1,?2)
             ON CONFLICT(session_id) DO UPDATE SET updated_at=excluded.updated_at",
            params![session_id, super::unix_now_i64()],
        )?;
        Ok(())
    }

    pub(crate) fn managed_session_inbox_work(&self, limit: usize) -> StoreResult<Vec<String>> {
        if !(1..=100).contains(&limit) {
            return Err("SESSION_LIMIT_INVALID".into());
        }
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT s.session_id FROM managed_sessions s
             WHERE NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=s.session_id)
               AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)
               AND (EXISTS(SELECT 1 FROM managed_session_inbox i WHERE i.session_id=s.session_id
                 AND i.state IN ('queued','dispatching','accepted','running','delivery_unknown'))
                 OR EXISTS(SELECT 1 FROM managed_session_inbox_control c WHERE c.session_id=s.session_id AND c.active_item_id IS NOT NULL))
             ORDER BY COALESCE((SELECT c.updated_at FROM managed_session_inbox_control c WHERE c.session_id=s.session_id),0),s.session_id LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit as i64], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub(crate) fn managed_session_inbox_snapshot(&self, session_id: &str) -> StoreResult<Value> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let control: Option<(Option<String>,Option<String>,Option<String>)> = transaction.query_row(
            "SELECT paused_reason,active_item_id,active_turn_id FROM managed_session_inbox_control WHERE session_id=?1",
            params![session_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).optional()?;
        let promotion: Option<(String, String, String)> = transaction
            .query_row(
                "SELECT s.item_id,s.request_id,r.state FROM managed_session_inbox_steer s
             JOIN managed_session_requests r ON r.request_id=s.request_id WHERE s.session_id=?1",
                [session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let ids = {
            let mut statement = transaction.prepare(
                "SELECT item_id FROM managed_session_inbox WHERE session_id=?1
                 AND (state IN ('queued','dispatching','accepted','running','delivery_unknown') OR
                 (state='failed' AND (item_id=(SELECT active_item_id FROM managed_session_inbox_control WHERE session_id=?1)
                     OR EXISTS(SELECT 1 FROM managed_session_inbox_images i WHERE i.item_id=managed_session_inbox.item_id))))
                 ORDER BY (state='queued'), COALESCE(queue_position,inbox_id) LIMIT 64",
            )?;
            let rows = statement.query_map(params![session_id], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let items = ids
            .iter()
            .map(|id| {
                let item =
                    read_item(&transaction, session_id, id)?.ok_or("SESSION_INBOX_ITEM_MISSING")?;
                let mut view = crate::session_service::inbox_item_view(&item);
                if item.state == "failed" && item.context["durable_image"] == true {
                    view["image_recoverable"] = json!(transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM managed_session_inbox_images WHERE item_id=?1)",
                        [id],
                        |row| row.get::<_, bool>(0),
                    )?);
                }
                if let Some((_, request, state)) =
                    promotion.as_ref().filter(|(item, _, _)| item == id)
                {
                    view["state"] = json!(if state == "prepared" {
                        "dispatching"
                    } else {
                        "delivery_unknown"
                    });
                    view["steer_request_id"] = json!(request);
                    view["editable"] = json!(false);
                }
                Ok(view)
            })
            .collect::<StoreResult<Vec<_>>>()?;
        let (paused_reason, active_item_id, active_turn_id) = control.unwrap_or_default();
        transaction.commit()?;
        Ok(
            json!({"items":items,"paused_reason":paused_reason,"active_item_id":active_item_id,"active_turn_id":active_turn_id}),
        )
    }

    /// Save the native history boundary immediately before RPC submission.
    pub(crate) fn prepare_managed_compaction(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> StoreResult<()> {
        let now = super::unix_now_i64();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let head = super::session_window::head(&transaction, session_id)?;
        let turn = super::session_window::turn_state(&transaction, session_id, head)?;
        if turn["active_turn"] != "" || turn["outcome_detail"] == "unknown" {
            return Err("SESSION_COMPACTION_BUSY".into());
        }
        let changed = transaction.execute(
            "UPDATE managed_session_inbox SET context_json=json_set(context_json,'$.after_sequence',?3)
             WHERE session_id=?1 AND request_id=?2 AND state='dispatching' AND claim_expires_at>?4
               AND json_extract(context_json,'$.native_command')='compact'
               AND item_id=(SELECT active_item_id FROM managed_session_inbox_control WHERE session_id=?1)",
            params![session_id, request_id, head, now],
        )?;
        if changed != 1 {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        }
        transaction.commit()?;
        Ok(())
    }

    /// Identify a unique compaction turn after the reservation boundary.
    pub(crate) fn managed_compaction_turn(
        &self,
        reference: &crate::session_service::runtime::control::SessionRuntimeReference,
        after: u64,
    ) -> StoreResult<Option<String>> {
        use crate::session_service::runtime::codex_events::{
            COMPACTION_COMPLETED, COMPACTION_STARTED,
        };
        let connection = self.connection()?;
        let mut query = connection.prepare(
            "SELECT DISTINCT json_extract(e.payload_json,'$.turn_id') FROM managed_session_events e
             WHERE e.session_id=?1 AND e.sequence>?2
               AND json_extract(e.payload_json,'$.runtime_provider')=?3
               AND json_extract(e.payload_json,'$.provider_session_id')=?4
               AND json_extract(e.payload_json,'$.event_type') IN (?5,?6)
               AND EXISTS(SELECT 1 FROM managed_session_events s WHERE s.session_id=e.session_id
                   AND s.sequence>?2 AND json_extract(s.payload_json,'$.turn_id')=json_extract(e.payload_json,'$.turn_id')
                   AND json_extract(s.payload_json,'$.event_type')='turn.started')
               AND NOT EXISTS(SELECT 1 FROM managed_session_events u WHERE u.session_id=e.session_id
                   AND json_extract(u.payload_json,'$.turn_id')=json_extract(e.payload_json,'$.turn_id')
                   AND json_extract(u.payload_json,'$.event_type')='message.user')
             LIMIT 2",
        )?;
        let mut turns = query.query_map(
            params![
                reference.session_id,
                after,
                reference.runtime_provider,
                reference.provider_session_id,
                COMPACTION_STARTED,
                COMPACTION_COMPLETED
            ],
            |row| row.get::<_, String>(0),
        )?;
        let first = turns.next().transpose()?;
        if turns.next().transpose()?.is_some() {
            return Err("SESSION_COMPACTION_AMBIGUOUS".into());
        }
        Ok(first)
    }

    /// A provider user event can recover an accepted turn ID when the RPC
    /// receipt was lost. Never infer delivery from lease age or elapsed time.
    pub(crate) fn reconcile_managed_session_inbox_receipt(
        &self,
        session_id: &str,
        request_id: &str,
        receipt: &Value,
    ) -> StoreResult<bool> {
        let turn = receipt["turn_id"]
            .as_str()
            .filter(|turn| !turn.is_empty())
            .ok_or("SESSION_TURN_REQUIRED")?;
        if receipt["request_id"].as_str() != Some(request_id)
            || receipt["session"]["session_id"].as_str() != Some(session_id)
        {
            return Err("SESSION_INBOX_RECEIPT_MISMATCH".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<(String, String)> = transaction.query_row(
            "SELECT state,payload_json FROM managed_session_requests WHERE request_id=?1 AND operation IN ('send','compact','acp_command')",
            params![request_id], |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional()?;
        let Some((state, payload)) = previous else {
            return Err("SESSION_REQUEST_NOT_FOUND".into());
        };
        let payload: Value = serde_json::from_str(&payload)?;
        if !matches!(
            state.as_str(),
            "accepted" | "prepared" | "dispatching" | "indeterminate"
        ) || payload["turn_id"]
            .as_str()
            .is_some_and(|previous| previous != turn)
        {
            return Err("SESSION_REQUEST_STATE_CHANGED".into());
        }
        transaction.execute(
            "UPDATE managed_session_requests SET state='accepted',payload_json=?2,updated_at=?3 WHERE request_id=?1",
            params![request_id,serde_json::to_string(receipt)?,super::unix_now_i64()],
        )?;
        let item_id: Option<String> = transaction
            .query_row(
                "SELECT item_id FROM managed_session_inbox WHERE session_id=?1 AND request_id=?2
             AND state IN ('dispatching','accepted','delivery_unknown')",
                params![session_id, request_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(item_id) = item_id {
            if state != "accepted" {
                super::session_service_routes::record_accepted_route(
                    &transaction,
                    session_id,
                    &item_id,
                    request_id,
                )?;
            }
            transaction.execute(
                "UPDATE managed_session_inbox SET state='accepted',turn_id=?3,claim_owner=NULL,
                claim_expires_at=NULL,updated_at=?4 WHERE session_id=?1 AND item_id=?2",
                params![session_id, item_id, turn, super::unix_now_i64()],
            )?;
            transaction.execute("UPDATE managed_session_inbox_control SET active_turn_id=?3,active_owner=NULL,
                active_expires_at=NULL,paused_reason=CASE WHEN paused_reason='delivery_unknown' THEN NULL ELSE paused_reason END
                WHERE session_id=?1 AND active_item_id=?2",params![session_id,item_id,turn])?;
        }
        transaction.commit()?;
        Ok(true)
    }

    pub(crate) fn pause_managed_session_inbox(
        &self,
        session_id: &str,
        reason: &str,
    ) -> StoreResult<()> {
        if !matches!(
            reason,
            "interrupted" | "context_stale" | "permission_revoked" | "failed" | "outcome_unknown"
        ) {
            return Err("SESSION_INBOX_PAUSE_INVALID".into());
        }
        self.connection()?.execute(
            "INSERT INTO managed_session_inbox_control(session_id,paused_reason,updated_at) VALUES(?1,?2,?3)
             ON CONFLICT(session_id) DO UPDATE SET paused_reason=excluded.paused_reason,updated_at=excluded.updated_at
             WHERE managed_session_inbox_control.paused_reason IS NULL OR managed_session_inbox_control.paused_reason NOT IN ('delivery_unknown','outcome_unknown')",
            params![session_id,reason,super::unix_now_i64()],
        )?;
        Ok(())
    }

    pub(crate) fn pause_managed_session_inbox_for_interrupt(
        &self,
        session_id: &str,
        expected_turn: Option<&str>,
    ) -> StoreResult<String> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let head = super::session_window::head(&transaction, session_id)?;
        let state = super::session_window::turn_state(&transaction, session_id, head)?;
        let active = state["active_turn"]
            .as_str()
            .filter(|turn| !turn.is_empty())
            .ok_or("SESSION_TURN_CHANGED")?;
        if expected_turn.is_some_and(|expected| expected != active) {
            return Err("SESSION_TURN_CHANGED".into());
        }
        transaction.execute(
            "INSERT INTO managed_session_inbox_control(session_id,paused_reason,updated_at)
             VALUES(?1,'interrupted',?2) ON CONFLICT(session_id) DO UPDATE SET
               paused_reason='interrupted',updated_at=excluded.updated_at
             WHERE paused_reason IS NULL OR paused_reason NOT IN ('delivery_unknown','outcome_unknown')",
            params![session_id, super::unix_now_i64()],
        )?;
        transaction.commit()?;
        Ok(active.to_owned())
    }

    /// Persist an exclusive FIFO dispatch claim. An expired dispatch is
    /// quarantined as unknown and never returned to the queue automatically.
    pub(crate) fn claim_next_managed_session_inbox_item(
        &self,
        session_id: &str,
        owner: &str,
        now: i64,
        lease_seconds: i64,
        desktop_attachments: bool,
    ) -> StoreResult<Option<ManagedSessionInboxItem>> {
        if !session_id.starts_with("managed:")
            || owner.trim().is_empty()
            || owner.len() > 256
            || owner.chars().any(char::is_control)
            || now < 0
            || !(1..=300).contains(&lease_seconds)
        {
            return Err("SESSION_INBOX_CLAIM_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let available: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_sessions s WHERE s.session_id=?1
             AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=COALESCE(
                 (SELECT root_id FROM managed_session_segments WHERE internal_id=s.session_id),s.session_id))
             AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id))",
            params![session_id], |row| row.get(0),
        )?;
        if !available {
            return Err("SESSION_NOT_FOUND".into());
        }
        let rewinding: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_history_revert WHERE session_id=?1)",
            [session_id],
            |row| row.get(0),
        )?;
        if rewinding {
            return Ok(None);
        }
        transaction.execute(
            "INSERT OR IGNORE INTO managed_session_inbox_control(session_id,updated_at) VALUES(?1,?2)",
            params![session_id,now],
        )?;
        let (paused, active_item, active_turn, active_owner, active_expires): (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
        ) = transaction.query_row(
            "SELECT paused_reason,active_item_id,active_turn_id,active_owner,active_expires_at
             FROM managed_session_inbox_control WHERE session_id=?1",
            params![session_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
        if active_owner.is_some() && active_expires.is_some_and(|expires| expires <= now) {
            if let Some(item_id) = active_item.as_deref() {
                transaction.execute(
                    "UPDATE managed_session_inbox SET state='delivery_unknown',claim_owner=NULL,
                     claim_expires_at=NULL,updated_at=?3 WHERE session_id=?1 AND item_id=?2 AND state='dispatching'",
                    params![session_id,item_id,now],
                )?;
                transaction.execute(
                    "UPDATE managed_session_requests SET state='indeterminate',
                     payload_json=json_set(payload_json,'$.delivery','delivery_unknown'),updated_at=?2
                     WHERE request_id=(SELECT request_id FROM managed_session_inbox WHERE item_id=?1)
                       AND state IN ('queued','dispatching')",
                    params![item_id,now],
                )?;
            }
            transaction.execute(
                "UPDATE managed_session_inbox_control SET paused_reason='delivery_unknown',
                 active_owner=NULL,active_expires_at=NULL,updated_at=?2 WHERE session_id=?1",
                params![session_id, now],
            )?;
            transaction.commit()?;
            return Ok(None);
        }
        if paused.is_some() || active_item.is_some() || active_turn.is_some() {
            transaction.commit()?;
            return Ok(None);
        }
        // The native activity check is inside the same write transaction as
        // the claim, so already recorded turns cannot race FIFO admission.
        let head = super::session_window::head(&transaction, session_id)?;
        let turn = super::session_window::turn_state(&transaction, session_id, head)?;
        if turn["active_turn"]
            .as_str()
            .is_some_and(|turn| !turn.is_empty())
            || turn["outcome_detail"] == "unknown"
        {
            transaction.commit()?;
            return Ok(None);
        }
        let item_id: Option<String> = transaction
            .query_row(
                "SELECT item_id FROM managed_session_inbox WHERE session_id=?1 AND state='queued'
             AND NOT EXISTS(SELECT 1 FROM managed_session_inbox_steer WHERE session_id=?1)
             ORDER BY COALESCE(queue_position,inbox_id) LIMIT 1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(item_id) = item_id else {
            transaction.commit()?;
            return Ok(None);
        };
        let item =
            read_item(&transaction, session_id, &item_id)?.ok_or("SESSION_INBOX_ITEM_MISSING")?;
        if !desktop_attachments
            && (item.context["file_grant_id"].is_string()
                || item.context["image_grant_id"].is_string()
                    && item.context["durable_image"] != true)
        {
            transaction.commit()?;
            return Ok(None);
        }
        let expires_at = now.saturating_add(lease_seconds);
        let changed = transaction.execute(
            "UPDATE managed_session_inbox SET state='dispatching',claim_owner=?3,
             claim_expires_at=?4,updated_at=?5 WHERE session_id=?1 AND item_id=?2 AND state='queued'",
            params![session_id,item_id,owner,expires_at,now],
        )?;
        if changed != 1 {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        }
        transaction.execute(
            "UPDATE managed_session_inbox_control SET active_item_id=?2,active_turn_id=NULL,
             active_owner=?3,active_expires_at=?4,updated_at=?5 WHERE session_id=?1",
            params![session_id, item_id, owner, expires_at, now],
        )?;
        transaction.execute(
            "UPDATE managed_session_requests SET state='dispatching',
             payload_json=json_set(payload_json,'$.delivery','dispatching'),updated_at=?2
             WHERE request_id=(SELECT request_id FROM managed_session_inbox WHERE item_id=?1)
               AND state='queued'",
            params![item_id, now],
        )?;
        let item =
            read_item(&transaction, session_id, &item_id)?.ok_or("SESSION_INBOX_ITEM_MISSING")?;
        transaction.commit()?;
        Ok(Some(item))
    }

    /// Release a claim only after the adapter proves it never submitted the request.
    pub(crate) fn defer_unsubmitted_managed_inbox_claim(
        &self,
        session_id: &str,
        item_id: &str,
        owner: &str,
    ) -> StoreResult<()> {
        let now = super::unix_now_i64();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE managed_session_inbox SET state='queued',claim_owner=NULL,
               claim_expires_at=NULL,updated_at=?4 WHERE session_id=?1 AND item_id=?2
               AND state='dispatching' AND claim_owner=?3",
            params![session_id, item_id, owner, now],
        )?;
        if changed != 1 {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        }
        let request_changed = transaction.execute(
            "UPDATE managed_session_requests SET state='queued',updated_at=?2,
               payload_json=json_set(payload_json,'$.delivery','queued')
             WHERE state='dispatching' AND request_id=(SELECT request_id FROM managed_session_inbox WHERE item_id=?1)",
            params![item_id, now],
        )?;
        let control_changed = transaction.execute(
            "UPDATE managed_session_inbox_control SET active_item_id=NULL,active_turn_id=NULL,
               active_owner=NULL,active_expires_at=NULL,updated_at=?4
             WHERE session_id=?1 AND active_item_id=?2 AND active_owner=?3",
            params![session_id, item_id, owner, now],
        )?;
        if request_changed != 1 || control_changed != 1 {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        }
        transaction.commit()?;
        Ok(())
    }

    /// Settle the exact claimed item from a provider receipt.
    pub(crate) fn settle_managed_session_inbox_claim(
        &self,
        session_id: &str,
        item_id: &str,
        owner: &str,
        outcome: &str,
        turn_id: Option<&str>,
        receipt: Option<&Value>,
    ) -> StoreResult<bool> {
        if !matches!(outcome, "accepted" | "rejected" | "delivery_unknown")
            || owner.trim().is_empty()
            || (outcome == "accepted" && receipt.is_none_or(|value| !value.is_object()))
            || turn_id.is_some_and(|turn| {
                turn.trim().is_empty() || turn.len() > 512 || turn.chars().any(char::is_control)
            })
        {
            return Err("SESSION_INBOX_RECEIPT_INVALID".into());
        }
        let now = super::unix_now_i64();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let request_id: Option<String> = transaction
            .query_row(
                "SELECT request_id FROM managed_session_inbox WHERE session_id=?1 AND item_id=?2
             AND state='dispatching' AND claim_owner=?3",
                params![session_id, item_id, owner],
                |row| row.get(0),
            )
            .optional()?;
        let Some(request_id) = request_id else {
            transaction.commit()?;
            return Ok(false);
        };
        if outcome == "accepted"
            && receipt.and_then(|value| value["request_id"].as_str()) != Some(request_id.as_str())
        {
            return Err("SESSION_INBOX_RECEIPT_MISMATCH".into());
        }
        let state = if outcome == "accepted" {
            "accepted"
        } else if outcome == "rejected" {
            "failed"
        } else {
            "delivery_unknown"
        };
        let diagnostic = receipt.and_then(|value| {
            value["delivery_error"]
                .as_str()
                .or_else(|| value["command_error"].as_str())
        });
        let unknown_diagnostic = diagnostic.filter(|code| {
            outcome == "delivery_unknown"
                && crate::session_service::runtime::deepseek_harness::prompt_dispatch_diagnostic(
                    code,
                ) == Some(false)
        });
        let changed = transaction.execute(
            "UPDATE managed_session_inbox SET state=?4,turn_id=?5,claim_owner=NULL,
             claim_expires_at=NULL,updated_at=?6,
             context_json=json_patch(context_json,?7)
             WHERE session_id=?1 AND item_id=?2
               AND state='dispatching' AND claim_owner=?3",
            params![
                session_id,
                item_id,
                owner,
                state,
                turn_id,
                now,
                serde_json::to_string(&if outcome == "rejected" {
                    json!({
                        "command_error":receipt.and_then(|receipt| receipt["command_error"].as_str()),
                        "delivery_error":receipt.and_then(|receipt| receipt["delivery_error"].as_str())
                    })
                } else if let Some(code) = unknown_diagnostic {
                    json!({"delivery_error":code})
                } else {
                    json!({})
                })?
            ],
        )?;
        if changed != 1 {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        }
        if outcome == "accepted" {
            super::session_service_routes::record_accepted_route(
                &transaction,
                session_id,
                item_id,
                &request_id,
            )?;
            transaction.execute(
                "UPDATE managed_session_requests SET state='accepted',payload_json=?2,updated_at=?3
                 WHERE request_id=?1 AND state='dispatching'",
                params![
                    request_id,
                    serde_json::to_string(receipt.ok_or("SESSION_INBOX_RECEIPT_INVALID")?)?,
                    now
                ],
            )?;
            transaction.execute(
                "UPDATE managed_session_inbox_control SET active_turn_id=?3,active_owner=NULL,
                 active_expires_at=NULL,updated_at=?4 WHERE session_id=?1 AND active_item_id=?2 AND active_owner=?5",
                params![session_id,item_id,turn_id,now,owner],
            )?;
        } else {
            transaction.execute(
                "UPDATE managed_session_requests SET state=?2,
                 payload_json=json_patch(json_set(payload_json,'$.delivery',?3),?5),updated_at=?4 WHERE request_id=?1 AND state='dispatching'",
                params![request_id,if outcome == "rejected" {"rejected"} else {"indeterminate"},state,now,
                    serde_json::to_string(&json!({"delivery_error":receipt
                        .filter(|_| outcome == "rejected").and_then(|receipt| receipt["delivery_error"].as_str()).or(unknown_diagnostic)}))?],
            )?;
            transaction.execute(
                "UPDATE managed_session_inbox_control SET paused_reason=?3,active_owner=NULL,
                 active_expires_at=NULL,updated_at=?4 WHERE session_id=?1 AND active_item_id=?2 AND active_owner=?5",
                params![session_id,item_id,if outcome == "rejected" {"failed"} else {"delivery_unknown"},now,owner],
            )?;
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Terminal provider events release the session fence. Failures and user
    /// interruptions keep the remaining queue paused until explicit resume.
    pub(crate) fn finish_managed_session_inbox_turn(
        &self,
        session_id: &str,
        item_id: &str,
        turn_id: &str,
        outcome: &str,
    ) -> StoreResult<bool> {
        if !matches!(outcome, "completed" | "failed" | "canceled")
            || turn_id.trim().is_empty()
            || turn_id.len() > 512
            || turn_id.chars().any(char::is_control)
        {
            return Err("SESSION_INBOX_TERMINAL_INVALID".into());
        }
        let now = super::unix_now_i64();
        let state = outcome;
        let pause = match outcome {
            "completed" => None,
            "failed" => Some("failed"),
            "canceled" => Some("interrupted"),
            _ => unreachable!(),
        };
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE managed_session_inbox SET state=?4,updated_at=?5 WHERE session_id=?1
             AND item_id=?2 AND state IN ('accepted','running') AND turn_id=?3",
            params![session_id, item_id, turn_id, state, now],
        )?;
        if changed != 1 {
            transaction.commit()?;
            return Ok(false);
        }
        transaction.execute(
            "UPDATE managed_session_inbox_control SET paused_reason=CASE WHEN paused_reason IN ('delivery_unknown','outcome_unknown') THEN ?4 ELSE COALESCE(paused_reason,?4) END,active_item_id=NULL,
             active_turn_id=NULL,active_owner=NULL,active_expires_at=NULL,updated_at=?5
             WHERE session_id=?1 AND active_item_id=?2 AND active_turn_id=?3",
            params![session_id, item_id, turn_id, pause, now],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Reconcile the durable queue fence from the session's event projection.
    /// Only the exact active managed turn can settle its queue item.
    pub(crate) fn finish_managed_session_turn_from_state(
        &self,
        session_id: &str,
        turn_state: &Value,
    ) -> StoreResult<bool> {
        if !turn_state["active_turn"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
        {
            return Ok(false);
        }
        let Some(turn_id) = turn_state["turn_id"]
            .as_str()
            .filter(|turn| !turn.is_empty())
        else {
            return Ok(false);
        };
        let outcome = turn_state["outcome"].as_str().unwrap_or_default();
        let detail = turn_state["outcome_detail"].as_str();
        let item_state = match (outcome, detail) {
            ("turn.completed", _) => "completed",
            ("turn.canceled", _) => "canceled",
            ("turn.failed", Some("unknown")) => "delivery_unknown",
            ("turn.failed", Some("authentication_required")) => "failed",
            ("turn.failed", _) => "failed",
            _ => return Ok(false),
        };
        let pause = match (outcome, detail) {
            ("turn.completed", _) => None,
            ("turn.canceled", _) => Some("interrupted"),
            ("turn.failed", Some("unknown")) => Some("outcome_unknown"),
            ("turn.failed", _) => Some("failed"),
            _ => None,
        };
        let now = super::unix_now_i64();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let control: Option<(Option<String>, Option<String>)> = transaction
            .query_row(
                "SELECT active_item_id,active_turn_id FROM managed_session_inbox_control WHERE session_id=?1",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((active_item, active_turn)) = control else {
            transaction.commit()?;
            return Ok(false);
        };
        if active_turn.as_deref() != Some(turn_id) {
            transaction.commit()?;
            return Ok(false);
        }
        if let Some(item_id) = active_item.as_deref() {
            let execution_error = (item_state == "failed"
                && turn_state["failure"]["kind"] == "image_input_unsupported")
                .then_some(crate::session_service::runtime::codex_images::UNSUPPORTED);
            let changed = transaction.execute(
                "UPDATE managed_session_inbox SET state=?4,updated_at=?5,
                    context_json=json_patch(context_json,json_object('execution_error',?6))
                 WHERE session_id=?1 AND item_id=?2
                 AND state IN ('accepted','running','delivery_unknown') AND turn_id=?3",
                params![
                    session_id,
                    item_id,
                    turn_id,
                    item_state,
                    now,
                    execution_error
                ],
            )?;
            if changed == 0 {
                transaction.commit()?;
                return Ok(false);
            }
        }
        if detail == Some("unknown") {
            transaction.execute(
                "UPDATE managed_session_inbox_control SET paused_reason='outcome_unknown',updated_at=?3
                 WHERE session_id=?1 AND active_turn_id=?2",params![session_id,turn_id,now],
            )?;
            transaction.commit()?;
            return Ok(true);
        }
        transaction.execute(
            "UPDATE managed_session_inbox_control SET paused_reason=CASE WHEN paused_reason IN ('delivery_unknown','outcome_unknown') THEN ?4 ELSE COALESCE(paused_reason,?4) END,active_item_id=NULL,
             active_turn_id=NULL,active_owner=NULL,active_expires_at=NULL,updated_at=?5
             WHERE session_id=?1 AND active_turn_id=?2 AND active_item_id IS ?3",
            params![session_id, turn_id, active_item, pause, now],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// An explicit operator resume cannot clear a delivery-unknown fence.
    pub(crate) fn resume_managed_session_inbox(&self, session_id: &str) -> StoreResult<bool> {
        let now = super::unix_now_i64();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let control: Option<(Option<String>, Option<String>, Option<String>)> = transaction.query_row(
            "SELECT paused_reason,active_item_id,active_turn_id FROM managed_session_inbox_control
             WHERE session_id=?1",
            params![session_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).optional()?;
        let Some((paused, item_id, active_turn)) = control else {
            transaction.commit()?;
            return Ok(false);
        };
        if matches!(
            paused.as_deref(),
            Some("delivery_unknown" | "outcome_unknown")
        ) {
            return Err("SESSION_DELIVERY_RECONCILE_REQUIRED".into());
        }
        if active_turn.is_some() {
            return Err("SESSION_TURN_ACTIVE".into());
        }
        let queued: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_inbox WHERE session_id=?1 AND state='queued')",
            [session_id],
            |row| row.get(0),
        )?;
        if !queued {
            transaction.commit()?;
            return Ok(false);
        }
        if let Some(item_id) = item_id.as_deref() {
            let state: Option<String> = transaction
                .query_row(
                    "SELECT state FROM managed_session_inbox WHERE session_id=?1 AND item_id=?2",
                    params![session_id, item_id],
                    |row| row.get(0),
                )
                .optional()?;
            if state
                .as_deref()
                .is_some_and(|state| !matches!(state, "failed" | "canceled"))
            {
                return Err("SESSION_INBOX_ITEM_ACTIVE".into());
            }
        }
        transaction.execute(
            "UPDATE managed_session_inbox_control SET paused_reason=NULL,active_item_id=NULL,
             active_turn_id=NULL,active_owner=NULL,active_expires_at=NULL,updated_at=?2 WHERE session_id=?1",
            params![session_id,now],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Atomically creates an idempotent queue item and its existing request receipt.
    pub(crate) fn enqueue_managed_session_message(
        &self,
        session_id: &str,
        request_id: &str,
        fingerprint: &str,
        content: &str,
        model_id: Option<&str>,
        context: &Value,
    ) -> StoreResult<(bool, ManagedSessionInboxItem)> {
        self.enqueue_managed_session_with_image(
            session_id,
            request_id,
            fingerprint,
            content,
            model_id,
            context,
            |_| Ok(None),
        )
    }

    pub(crate) fn enqueue_managed_session_with_image(
        &self,
        session_id: &str,
        request_id: &str,
        fingerprint: &str,
        content: &str,
        model_id: Option<&str>,
        context: &Value,
        new_image: impl FnOnce(&rusqlite::Connection) -> StoreResult<Option<String>>,
    ) -> StoreResult<(bool, ManagedSessionInboxItem)> {
        validate_input(
            session_id,
            request_id,
            fingerprint,
            content,
            model_id,
            context,
        )?;
        let operation = inbox_operation(context);
        let item_id = item_id(session_id, request_id);
        let now = super::unix_now_i64();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: Option<(String, String, String)> = transaction.query_row(
            "SELECT operation,fingerprint,state FROM managed_session_requests WHERE request_id=?1",
            params![request_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).optional()?;
        if let Some((stored_operation, stored_fingerprint, _state)) = existing {
            if stored_operation != operation || stored_fingerprint != fingerprint {
                return Err("SESSION_REQUEST_ID_CONFLICT".into());
            }
            let owner: String = transaction.query_row(
                "SELECT session_id FROM managed_session_inbox WHERE item_id=?1 AND request_id=?2",
                params![item_id,request_id], |row| row.get(0),
            ).optional()?.ok_or("SESSION_REQUEST_ID_CONFLICT")?;
            let item =
                read_item(&transaction, &owner, &item_id)?.ok_or("SESSION_REQUEST_ID_CONFLICT")?;
            transaction.commit()?;
            return Ok((false, item));
        }

        let image_grants = durable_image_grants(context)?;
        for grant in &image_grants {
            let used: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM managed_session_inbox
                 WHERE json_extract(context_json,'$.durable_image')=1
                   AND json_extract(context_json,'$.image_grant_id')=?1)
                   OR EXISTS(SELECT 1 FROM managed_session_inbox_image_grants WHERE grant_id=?1)",
                [grant],
                |row| row.get(0),
            )?;
            if used {
                return Err("CODEX_IMAGE_SELECTION_EXPIRED".into());
            }
        }

        let exists: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_sessions s
             WHERE s.session_id=?1
               AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=COALESCE(
                   (SELECT root_id FROM managed_session_segments WHERE internal_id=s.session_id),s.session_id))
               AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id))",
            params![session_id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err("SESSION_NOT_FOUND".into());
        }
        let pending: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM managed_session_inbox WHERE session_id=?1
             AND state IN ('queued','dispatching','delivery_unknown')",
            params![session_id],
            |row| row.get(0),
        )?;
        if pending >= MAX_ITEMS_PER_SESSION {
            return Err("SESSION_INBOX_FULL".into());
        }
        if !image_grants.is_empty() {
            let images: i64 = transaction.query_row(
                "SELECT COALESCE(SUM(COALESCE(json_array_length(m.context_json,'$.image_grant_ids'),1)),0)
                 FROM managed_session_inbox m
                 JOIN managed_session_inbox_images i USING(item_id) WHERE m.session_id=?1",
                [session_id],
                |row| row.get(0),
            )?;
            if images + image_grants.len() as i64 > MAX_ITEMS_PER_SESSION {
                return Err("SESSION_INBOX_FULL".into());
            }
        }
        if matches!(operation, "compact" | "acp_command") {
            let active: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM managed_session_inbox_control
                  WHERE session_id=?1 AND (active_item_id IS NOT NULL OR active_turn_id IS NOT NULL OR paused_reason IS NOT NULL))",
                params![session_id], |row| row.get(0),
            )?;
            let head = super::session_window::head(&transaction, session_id)?;
            let turn = super::session_window::turn_state(&transaction, session_id, head)?;
            if pending != 0
                || active
                || turn["active_turn"] != ""
                || turn["outcome_detail"] == "unknown"
            {
                return Err(if operation == "compact" {
                    "SESSION_COMPACTION_BUSY"
                } else {
                    "SESSION_COMMAND_BUSY"
                }
                .into());
            }
            if operation == "compact" && turn["turn_id"].is_null() {
                return Err("SESSION_COMPACTION_NO_HISTORY".into());
            }
        }

        // A fresh prompt after a definite failure may start when it is the
        // only item to dispatch. Preserve the pause when it would also release
        // older queued messages, or when any delivery is still uncertain.
        if operation == "send" && pending == 0 && !context["plugin_id"].is_string() {
            transaction.execute(
                "UPDATE managed_session_inbox_control SET paused_reason=NULL,active_item_id=NULL,
                 active_turn_id=NULL,active_owner=NULL,active_expires_at=NULL,updated_at=?2
                 WHERE session_id=?1 AND paused_reason='failed' AND active_turn_id IS NULL AND active_owner IS NULL
                 AND (active_item_id IS NULL OR EXISTS(SELECT 1 FROM managed_session_inbox item
                     WHERE item.item_id=managed_session_inbox_control.active_item_id
                       AND item.session_id=?1 AND item.state='failed' AND item.turn_id IS NULL))",
                params![session_id, now],
            )?;
        }

        let provider_request_id = format!(
            "himind-{:x}",
            Sha256::digest(format!("{session_id}:{request_id}").as_bytes())
        );
        let payload = json!({"session_id":session_id,"inbox_item_id":item_id,
            "provider_request_id":provider_request_id,"delivery":"queued"});
        if serde_json::to_vec(&payload)?.len() > 65_536 {
            return Err("SESSION_INBOX_INPUT_INVALID".into());
        }
        let mut stored_context = context.clone();
        if operation == "send" && !context["plugin_id"].is_string() {
            let mut execution = execution_snapshot(&transaction, session_id)?;
            if let Some(model) = context[QUEUED_EXECUTION].get("native_model") {
                execution["native_model"] = model.clone();
            }
            stored_context[QUEUED_EXECUTION] = execution;
        }
        transaction.execute(
            "INSERT INTO managed_session_requests(request_id,operation,fingerprint,state,payload_json,updated_at)
             VALUES(?1,?2,?3,'queued',?4,?5)",
            params![request_id,operation,fingerprint,serde_json::to_string(&payload)?,now],
        )?;
        transaction.execute(
            "INSERT INTO managed_session_inbox(item_id,session_id,request_id,fingerprint,content,model_id,context_json,state,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,'queued',?8,?8)",
            params![item_id,session_id,request_id,fingerprint,content,model_id,serde_json::to_string(&stored_context)?,now],
        )?;
        if operation == "send" {
            transaction.execute(
                "DELETE FROM managed_session_completion WHERE session_id=COALESCE(
                    (SELECT root_id FROM managed_session_segments WHERE internal_id=?1),?1)",
                [session_id],
            )?;
        }
        if !image_grants.is_empty() {
            let image = new_image(&transaction)?.ok_or("CODEX_IMAGE_SELECTION_EXPIRED")?;
            if image.is_empty() || image.len() > image_grants.len() * 384 * 1024 {
                return Err("CODEX_IMAGE_INVALID".into());
            }
            transaction.execute(
                "INSERT INTO managed_session_inbox_images(item_id,encrypted_image) VALUES(?1,?2)",
                params![item_id, image],
            )?;
            let draft_session = super::session_segments::segment_root(&transaction, session_id)?;
            for grant in &image_grants {
                super::session_image_drafts::remove(
                    &transaction,
                    draft_session.as_deref().unwrap_or(session_id),
                    grant,
                )?;
                if image_grants.len() > 1 {
                    transaction.execute(
                        "INSERT INTO managed_session_inbox_image_grants(grant_id,item_id) VALUES(?1,?2)",
                        params![grant, item_id],
                    )?;
                }
            }
        }
        let item =
            read_item(&transaction, session_id, &item_id)?.ok_or("SESSION_INBOX_ITEM_MISSING")?;
        transaction.commit()?;
        Ok((true, item))
    }

    pub(crate) fn recoverable_inbox_image(
        &self,
        session_id: &str,
        item_id: &str,
        revision: u64,
    ) -> StoreResult<Option<String>> {
        Ok(self.connection()?.query_row(
            "SELECT i.encrypted_image FROM managed_session_inbox_images i
             JOIN managed_session_inbox m USING(item_id)
             WHERE m.session_id=?1 AND m.item_id=?2 AND m.revision=?3 AND m.state='failed'
               AND NOT EXISTS (SELECT 1 FROM managed_session_deletions d WHERE d.session_id=m.session_id)
               AND NOT EXISTS (SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=m.session_id)
               AND NOT EXISTS (SELECT 1 FROM managed_session_inbox_control c WHERE c.session_id=m.session_id
                  AND c.paused_reason IN ('delivery_unknown','outcome_unknown'))",
            params![session_id, item_id, i64::try_from(revision)?],
            |row| row.get(0),
        ).optional()?)
    }

    pub(crate) fn verify_queued_execution(
        &self,
        session: &str,
        context: &Value,
    ) -> StoreResult<bool> {
        execution_matches(&self.connection()?, session, context)
    }

    pub(crate) fn claimed_inbox_image(
        &self,
        session: &str,
        item: &str,
        owner: &str,
    ) -> StoreResult<Option<String>> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT i.encrypted_image FROM managed_session_inbox_images i
             JOIN managed_session_inbox q ON q.item_id=i.item_id
             WHERE q.session_id=?1 AND q.item_id=?2 AND q.state='dispatching' AND q.claim_owner=?3",
                params![session, item, owner],
                |row| row.get(0),
            )
            .optional()?)
    }
    /// Read a stable FIFO page. Terminal entries may be included for the UI history.
    pub(crate) fn managed_session_inbox_page(
        &self,
        session_id: &str,
        after_inbox_id: i64,
        limit: usize,
    ) -> StoreResult<Vec<ManagedSessionInboxItem>> {
        if after_inbox_id < 0 || limit == 0 || limit > MAX_PAGE {
            return Err("SESSION_INBOX_CURSOR_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let ids = {
            let mut statement = transaction.prepare(
                "SELECT item_id FROM managed_session_inbox
                 WHERE session_id=?1 AND inbox_id>?2 ORDER BY inbox_id LIMIT ?3",
            )?;
            let rows = statement
                .query_map(params![session_id, after_inbox_id, limit as i64], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let items = ids
            .iter()
            .map(|id| {
                read_item(&transaction, session_id, id)?.ok_or("SESSION_INBOX_ITEM_MISSING".into())
            })
            .collect::<StoreResult<Vec<_>>>()?;
        transaction.commit()?;
        Ok(items)
    }

    pub(crate) fn reserve_inbox_steer(
        &self,
        session_id: &str,
        item_id: &str,
        revision: u64,
        request_id: &str,
        fingerprint: &str,
        intent: &Value,
    ) -> StoreResult<Option<String>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, String)> = transaction
            .query_row(
                "SELECT operation,fingerprint FROM managed_session_requests WHERE request_id=?1",
                [request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((operation, existing_fingerprint)) = existing {
            if operation != "steer" || existing_fingerprint != fingerprint {
                return Err("SESSION_REQUEST_ID_CONFLICT".into());
            }
            return Ok(None);
        }
        let item = read_item(&transaction, session_id, item_id)?
            .filter(|item| item.state == "queued" && item.revision == revision)
            .ok_or("SESSION_INBOX_STATE_CHANGED")?;
        if item.content.trim().is_empty()
            || item
                .context
                .as_object()
                .is_none_or(|context| context.keys().any(|key| key != QUEUED_EXECUTION))
            || !execution_matches(&transaction, session_id, &item.context)?
        {
            return Err("SESSION_INBOX_STEER_UNSUPPORTED".into());
        }
        if super::session_catalog::session_is_deleted_in(&transaction, session_id)? {
            return Err("SESSION_DELETED".into());
        }
        let blocked: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_inbox_steer WHERE session_id=?1)
              OR EXISTS(SELECT 1 FROM managed_session_inbox_control c
                LEFT JOIN managed_session_inbox i ON i.item_id=c.active_item_id
                WHERE c.session_id=?1 AND (c.paused_reason IS NOT NULL OR c.active_owner IS NOT NULL
                  OR json_extract(i.context_json,'$.native_command') IS NOT NULL))",
            [session_id],
            |row| row.get(0),
        )?;
        if blocked {
            return Err("SESSION_INBOX_STEER_PENDING".into());
        }
        let head = super::session_window::head(&transaction, session_id)?;
        let turn = super::session_window::turn_state(&transaction, session_id, head)?;
        if turn["active_turn"] != intent["expected_turn_id"] || turn["outcome_detail"] == "unknown"
        {
            return Err("SESSION_TURN_CHANGED".into());
        }
        let now = super::unix_now_i64();
        transaction.execute(
            "INSERT INTO managed_session_requests VALUES(?1,'steer',?2,'prepared',?3,?4)",
            params![request_id, fingerprint, serde_json::to_string(intent)?, now],
        )?;
        transaction.execute(
            "INSERT INTO managed_session_inbox_steer(session_id,item_id,request_id) VALUES(?1,?2,?3)",
            params![session_id, item_id, request_id],
        )?;
        transaction.execute(
            "UPDATE managed_session_inbox SET revision=revision+1,updated_at=?2 WHERE item_id=?1",
            params![item_id, now],
        )?;
        transaction.commit()?;
        crate::session_service::changes::notify(session_id);
        Ok(Some(item.content))
    }

    pub(crate) fn settle_inbox_steer(
        &self,
        request_id: &str,
        expected: &str,
        state: &str,
        payload: &Value,
    ) -> StoreResult<()> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = super::unix_now_i64();
        let changed = transaction.execute(
            "UPDATE managed_session_requests SET state=?3,payload_json=?4,updated_at=?5
             WHERE request_id=?1 AND operation='steer' AND state=?2",
            params![
                request_id,
                expected,
                state,
                serde_json::to_string(payload)?,
                now
            ],
        )?;
        if changed != 1 {
            if state == "accepted" && transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM managed_session_requests WHERE request_id=?1 AND operation='steer'
                              AND state='accepted' AND json_extract(payload_json,'$.turn_id')=?2)",
                params![request_id, payload["turn_id"].as_str()],
                |row| row.get::<_, bool>(0),
            )? {
                return Ok(());
            }
            return Err("SESSION_REQUEST_STATE_CHANGED".into());
        }
        let (session_id, item_id, original_request): (String, String, String) = transaction
            .query_row(
                "SELECT s.session_id,s.item_id,i.request_id FROM managed_session_inbox_steer s
             JOIN managed_session_inbox i ON i.item_id=s.item_id WHERE s.request_id=?1",
                [request_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
        if state == "accepted" {
            if transaction.execute(
                "UPDATE managed_session_inbox SET state='completed',turn_id=?2,updated_at=?3
                 WHERE item_id=?1 AND state='queued'",
                params![
                    item_id,
                    payload["turn_id"].as_str().ok_or("SESSION_TURN_REQUIRED")?,
                    now
                ],
            )? != 1
                || transaction.execute(
                    "UPDATE managed_session_requests SET state='promoted',updated_at=?2,
                 payload_json=json_set(payload_json,'$.delivery','promoted','$.steer_request_id',?3)
                 WHERE request_id=?1 AND state='queued'",
                    params![original_request, now, request_id],
                )? != 1
            {
                return Err("SESSION_INBOX_STATE_CHANGED".into());
            }
        }
        if matches!(state, "accepted" | "rejected") {
            transaction.execute(
                "DELETE FROM managed_session_inbox_steer WHERE request_id=?1",
                [request_id],
            )?;
        }
        transaction.commit()?;
        crate::session_service::changes::notify(&session_id);
        Ok(())
    }

    pub(crate) fn swap_managed_session_inbox_neighbors(
        &self,
        session_id: &str,
        first: (&str, u64),
        second: (&str, u64),
    ) -> StoreResult<()> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = {
            let mut statement = transaction.prepare(
                "SELECT item_id,revision,COALESCE(queue_position,inbox_id),context_json
                 FROM managed_session_inbox WHERE session_id=?1 AND state='queued'
                 AND NOT EXISTS(SELECT 1 FROM managed_session_inbox_steer s WHERE s.item_id=managed_session_inbox.item_id)
                 ORDER BY COALESCE(queue_position,inbox_id)",
            )?;
            let rows = statement
                .query_map([session_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, u64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let first_index = rows.iter().position(|row| (row.0.as_str(), row.1) == first);
        let second_index = rows
            .iter()
            .position(|row| (row.0.as_str(), row.1) == second);
        let (Some(first_index), Some(second_index)) = (first_index, second_index) else {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        };
        let first = &rows[first_index];
        let second = &rows[second_index];
        if first_index.abs_diff(second_index) != 1
            || [&first.3, &second.3].into_iter().any(|raw| {
                serde_json::from_str::<Value>(raw)
                    .map_or(true, |context| context["native_command"].is_string())
            })
        {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        }
        let now = super::unix_now_i64();
        for (item, position) in [(first, second.2), (second, first.2)] {
            transaction.execute(
                "UPDATE managed_session_inbox SET queue_position=?2,revision=revision+1,updated_at=?3 WHERE item_id=?1",
                params![item.0,position,now],
            )?;
        }
        transaction.commit()?;
        crate::session_service::changes::notify(session_id);
        Ok(())
    }

    /// Optimistic edits are accepted only while the item is still queued.
    pub(crate) fn edit_managed_session_inbox_item(
        &self,
        session_id: &str,
        item_id: &str,
        expected_revision: u64,
        content: &str,
        model_id: Option<&str>,
    ) -> StoreResult<Option<ManagedSessionInboxItem>> {
        if content.trim().is_empty()
            || content.encode_utf16().count() > 32_000
            || content.len() > MAX_MESSAGE_BYTES
            || model_id.is_some_and(|model| {
                model.trim().is_empty() || model.len() > 256 || model.chars().any(char::is_control)
            })
            || expected_revision == 0
        {
            return Err("SESSION_INBOX_INPUT_INVALID".into());
        }
        let now = super::unix_now_i64();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let context: Option<String> = transaction
            .query_row(
                "SELECT context_json FROM managed_session_inbox WHERE session_id=?1 AND item_id=?2",
                params![session_id, item_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(context) = context {
            let context: Value = serde_json::from_str(&context)?;
            if !context.as_object().is_some_and(|context| {
                context.keys().all(|key| {
                    matches!(
                        key.as_str(),
                        "file_references" | "skill_references" | QUEUED_EXECUTION
                    )
                })
            }) {
                return Err("SESSION_INBOX_CONTEXT_IMMUTABLE".into());
            }
        }
        let changed = transaction.execute(
            "UPDATE managed_session_inbox SET content=?4,model_id=?5,revision=revision+1,updated_at=?6
             WHERE session_id=?1 AND item_id=?2 AND revision=?3 AND state='queued'
               AND NOT EXISTS(SELECT 1 FROM managed_session_inbox_steer WHERE item_id=?2)",
            params![session_id,item_id,expected_revision as i64,content,model_id,now],
        )?;
        let item = if changed == 1 {
            read_item(&transaction, session_id, item_id)?
        } else {
            None
        };
        transaction.commit()?;
        Ok(item)
    }

    /// The caller has already resolved the request within its trusted plugin view.
    pub(crate) fn edit_plugin_inbox_message(
        &self,
        session_id: &str,
        request_id: &str,
        revision: u64,
        message: &str,
    ) -> StoreResult<u64> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let item = read_item(&transaction, session_id, &item_id(session_id, request_id))?
            .filter(|item| item.state == "queued" && item.revision == revision)
            .ok_or("SESSION_INBOX_STATE_CHANGED")?;
        if !item.context["plugin_id"].is_string() {
            return Err("PLUGIN_CONVERSATION_REQUEST_INVALID".into());
        }
        let previous = item.context["user_message"]
            .as_str()
            .ok_or("SESSION_INBOX_CONTEXT_IMMUTABLE")?;
        let prefix = item
            .content
            .strip_suffix(previous)
            .filter(|prefix| prefix.ends_with("\n\nUser request:\n"))
            .ok_or("SESSION_INBOX_CONTEXT_IMMUTABLE")?;
        let content = format!("{prefix}{message}");
        let mut context = item.context;
        context["user_message"] = json!(message);
        validate_input(
            session_id,
            request_id,
            &item.fingerprint,
            &content,
            item.model_id.as_deref(),
            &context,
        )?;
        let changed = transaction.execute(
            "UPDATE managed_session_inbox SET content=?2,context_json=?3,revision=revision+1,updated_at=?4
             WHERE item_id=?1 AND revision=?5 AND state='queued'",
            params![item.item_id, content, serde_json::to_string(&context)?, super::unix_now_i64(),revision],
        )?;
        if changed != 1 {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        }
        transaction.commit()?;
        Ok(revision + 1)
    }

    /// Cancels only an undispatched item and changes its durable receipt atomically.
    pub(crate) fn cancel_managed_session_inbox_item(
        &self,
        session_id: &str,
        item_id: &str,
        expected_revision: u64,
    ) -> StoreResult<bool> {
        self.remove_managed_session_inbox_item(session_id, item_id, expected_revision, "queued")
    }

    /// Removes a definite failure from the desktop inbox without rewriting the attempt receipt.
    pub(crate) fn dismiss_failed_managed_session_inbox_item(
        &self,
        session_id: &str,
        item_id: &str,
        expected_revision: u64,
    ) -> StoreResult<bool> {
        self.remove_managed_session_inbox_item(session_id, item_id, expected_revision, "failed")
    }

    fn remove_managed_session_inbox_item(
        &self,
        session_id: &str,
        item_id: &str,
        expected_revision: u64,
        state: &str,
    ) -> StoreResult<bool> {
        if expected_revision == 0 {
            return Err("SESSION_INBOX_REVISION_INVALID".into());
        }
        let now = super::unix_now_i64();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let request_id: Option<String> = transaction
            .query_row(
                "SELECT request_id FROM managed_session_inbox
             WHERE session_id=?1 AND item_id=?2 AND revision=?3 AND state=?4
               AND NOT EXISTS(SELECT 1 FROM managed_session_inbox_steer WHERE item_id=?2)",
                params![session_id, item_id, expected_revision as i64, state],
                |row| row.get(0),
            )
            .optional()?;
        let Some(request_id) = request_id else {
            return Ok(false);
        };
        let changed = transaction.execute(
            "UPDATE managed_session_inbox SET state='canceled',updated_at=?4
             WHERE session_id=?1 AND item_id=?2 AND revision=?3 AND state=?5",
            params![session_id, item_id, expected_revision as i64, now, state],
        )?;
        if changed != 1 {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        }
        if state == "queued" {
            transaction.execute(
                "UPDATE managed_session_requests SET state='canceled',payload_json=json_set(payload_json,'$.delivery','canceled'),updated_at=?2
             WHERE request_id=?1 AND state='queued'",
                params![request_id,now],
            )?;
        } else {
            transaction.execute(
                "UPDATE managed_session_inbox_control SET active_item_id=NULL,updated_at=?3
             WHERE session_id=?1 AND active_item_id=?2 AND paused_reason='failed'
               AND active_owner IS NULL AND active_turn_id IS NULL",
                params![session_id, item_id, now],
            )?;
        }
        transaction.commit()?;
        Ok(true)
    }
}

pub(crate) fn inbox_operation(context: &Value) -> &'static str {
    match context["native_command"].as_str() {
        Some("compact") => "compact",
        Some("acp") => "acp_command",
        _ => "send",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture() -> (LocalRunLedger, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "himind-managed-inbox-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        ledger.connection().unwrap().execute(
            "INSERT INTO managed_sessions(session_id,runtime_provider,provider_session_id,workspace_ref,project_id,created_at,updated_at)
             VALUES('managed:fixture','personal.codex','native-fixture','C:/fixture','', '1','1')",
            [],
        ).unwrap();
        (ledger, root)
    }

    #[test]
    fn encrypted_image_drafts_reopen_and_transfer_only_on_committed_admission() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let grant = "ed401a2a-c746-4cea-ba06-a4fe6dbce511";
        let other = "ed401a2a-c746-4cea-ba06-a4fe6dbce522";
        let encrypted = "protected-draft";
        ledger
            .save_session_image_drafts(
                session,
                &[(grant, encrypted.into()), (other, "later".into())],
            )
            .unwrap();
        drop(ledger);
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        assert_eq!(
            ledger.session_image_drafts(session).unwrap(),
            [
                (grant.into(), encrypted.into()),
                (other.into(), "later".into())
            ]
        );
        assert!(ledger
            .session_image_drafts("managed:foreign")
            .unwrap()
            .is_empty());
        ledger
            .remove_session_image_draft("managed:foreign", grant)
            .unwrap();
        assert!(!ledger.session_workspace_idle(session).unwrap());

        let context = json!({"image_grant_id":grant,"durable_image":true});
        let failed = ledger.enqueue_managed_session_with_image(
            session,
            "image-draft-request",
            &"a".repeat(64),
            "next",
            None,
            &context,
            |_| Err("fixture admission failed".into()),
        );
        assert!(failed.is_err());
        assert_eq!(ledger.session_image_drafts(session).unwrap().len(), 2);
        let send = |image: fn(&rusqlite::Connection) -> StoreResult<Option<String>>| {
            ledger.enqueue_managed_session_with_image(
                session,
                "image-draft-request",
                &"a".repeat(64),
                "next",
                None,
                &context,
                image,
            )
        };
        let (created, item) = send(|transaction| {
            assert_eq!(
                super::super::session_image_drafts::lookup(
                    transaction,
                    "managed:fixture",
                    "ed401a2a-c746-4cea-ba06-a4fe6dbce511"
                )?
                .as_deref(),
                Some("protected-draft")
            );
            Ok(Some("protected-inbox".into()))
        })
        .unwrap();
        assert!(created);
        assert_eq!(
            ledger.session_image_drafts(session).unwrap(),
            [(other.into(), "later".into())]
        );
        let (created, replay) =
            send(|_| panic!("replay must not read or consume a draft")).unwrap();
        assert!(!created);
        assert_eq!(replay.item_id, item.item_id);
    }

    fn enqueue(
        ledger: &LocalRunLedger,
        request: &str,
        content: &str,
    ) -> StoreResult<(bool, ManagedSessionInboxItem)> {
        let fingerprint = format!("{:x}", Sha256::digest(content.as_bytes()));
        ledger.enqueue_managed_session_message(
            "managed:fixture",
            request,
            &fingerprint,
            content,
            None,
            &json!({}),
        )
    }

    #[test]
    fn native_revert_holds_fifo_until_exact_history_is_observed_after_reopen() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let request = "native-revert-fixture";
        let turns = vec!["turn-kept".into(), "turn-removed".into()];
        ledger
            .reserve_session_request(
                request,
                "native_revert",
                &"c".repeat(64),
                &json!({"session_id":session,"before_turn_id":"turn-removed"}),
            )
            .unwrap();
        ledger
            .stage_history_revert(session, request, "turn-removed", &turns)
            .unwrap();
        let (_, first) = enqueue(&ledger, "post-revert-first", "next").unwrap();
        enqueue(&ledger, "post-revert-second", "later").unwrap();

        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            reopened.history_revert_request(session).unwrap().as_deref(),
            Some(request)
        );
        assert!(reopened
            .finish_history_revert(session, request, &turns, false)
            .is_err());
        assert!(reopened
            .claim_next_managed_session_inbox_item(session, "worker", 100, 30, true)
            .unwrap()
            .is_none());
        assert_eq!(
            reopened
                .finish_history_revert(session, request, &turns[..1], false)
                .unwrap()["removed_count"],
            1
        );
        assert_eq!(reopened.history_revision(session).unwrap(), 1);
        assert_eq!(
            reopened
                .claim_next_managed_session_inbox_item(session, "worker", 100, 30, true)
                .unwrap()
                .unwrap()
                .item_id,
            first.item_id
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stopping_pause_survives_late_success_and_requires_explicit_resume() {
        let (ledger, root) = fixture();
        let (_, item) = enqueue(&ledger, "request-stopped-1", "first").unwrap();
        enqueue(&ledger, "request-stopped-2", "later").unwrap();
        ledger
            .claim_next_managed_session_inbox_item("managed:fixture", "worker", 100, 30, true)
            .unwrap()
            .unwrap();
        ledger
            .settle_managed_session_inbox_claim(
                "managed:fixture",
                &item.item_id,
                "worker",
                "accepted",
                Some("turn-1"),
                Some(&json!({"request_id":item.request_id,"turn_id":"turn-1"})),
            )
            .unwrap();
        ledger
            .pause_managed_session_inbox("managed:fixture", "interrupted")
            .unwrap();
        ledger
            .finish_managed_session_turn_from_state(
                "managed:fixture",
                &json!({"active_turn":null,"turn_id":"turn-1","outcome":"turn.completed"}),
            )
            .unwrap();
        assert_eq!(
            ledger
                .managed_session_inbox_snapshot("managed:fixture")
                .unwrap()["paused_reason"],
            "interrupted"
        );
        assert!(ledger
            .claim_next_managed_session_inbox_item("managed:fixture", "worker-next", 200, 30, true)
            .unwrap()
            .is_none());
        ledger
            .resume_managed_session_inbox("managed:fixture")
            .unwrap();
        assert!(ledger
            .claim_next_managed_session_inbox_item("managed:fixture", "worker-next", 201, 30, true)
            .unwrap()
            .is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plugin_queue_edit_keeps_frozen_prompt_and_requires_matching_revision() {
        let (ledger, root) = fixture();
        let id = "managed:fixture";
        let context =
            json!({"plugin_id":"fixture","user_message":"original","target":{"version":"3"}});
        let (_, item) = ledger
            .enqueue_managed_session_message(
                id,
                "plugin-queue-edit",
                &"a".repeat(64),
                "frozen context\n\nUser request:\noriginal",
                None,
                &context,
            )
            .unwrap();
        assert!(ledger
            .edit_managed_session_inbox_item(id, &item.item_id, 1, "raw prompt", None)
            .is_err());
        assert_eq!(
            ledger
                .edit_plugin_inbox_message(id, &item.request_id, 1, "revised")
                .unwrap(),
            2
        );
        assert!(ledger
            .edit_plugin_inbox_message(id, &item.request_id, 1, "stale edit")
            .is_err());
        let item = ledger
            .claim_next_managed_session_inbox_item(id, "worker", 100, 30, true)
            .unwrap()
            .unwrap();
        assert_eq!(item.content, "frozen context\n\nUser request:\nrevised");
        assert_eq!(item.context["target"]["version"], "3");
        assert!(ledger
            .edit_plugin_inbox_message(id, &item.request_id, 2, "too late")
            .is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn headless_worker_cannot_overtake_a_desktop_attachment() {
        let (ledger, root) = fixture();
        let id = "managed:fixture";
        let (_, first) = ledger
            .enqueue_managed_session_message(
                id,
                "attachment-head",
                &"b".repeat(64),
                "with attachment",
                None,
                &json!({"image_grant_id":"fixture-grant"}),
            )
            .unwrap();
        enqueue(&ledger, "request-after-image", "second").unwrap();
        assert!(ledger
            .claim_next_managed_session_inbox_item(id, "mcp", 100, 30, false)
            .unwrap()
            .is_none());
        let claimed = ledger
            .claim_next_managed_session_inbox_item(id, "desktop", 100, 30, true)
            .unwrap()
            .unwrap();
        assert_eq!(claimed.item_id, first.item_id);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn enqueue_is_idempotent_and_persists_across_reopen() {
        let (ledger, root) = fixture();
        let (created, first) = enqueue(&ledger, "request-0001", "hello").unwrap();
        assert!(created);
        assert_eq!(first.state, "queued");
        let (created_again, replay) = enqueue(&ledger, "request-0001", "hello").unwrap();
        assert!(!created_again);
        assert_eq!(first.item_id, replay.item_id);
        assert!(enqueue(&ledger, "request-0001", "changed")
            .unwrap_err()
            .to_string()
            .contains("SESSION_REQUEST_ID_CONFLICT"));
        drop(ledger);
        let reopened = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let page = reopened
            .managed_session_inbox_page("managed:fixture", 0, 10)
            .unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].request_id, "request-0001");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inbox_is_fifo_and_edits_or_cancels_use_revision_fences() {
        let (ledger, root) = fixture();
        let (_, first) = enqueue(&ledger, "request-0001", "first").unwrap();
        let (_, second) = enqueue(&ledger, "request-0002", "second").unwrap();
        let page = ledger
            .managed_session_inbox_page("managed:fixture", 0, 10)
            .unwrap();
        assert_eq!(
            page.iter()
                .map(|item| item.item_id.as_str())
                .collect::<Vec<_>>(),
            vec![first.item_id.as_str(), second.item_id.as_str()]
        );
        let edited = ledger
            .edit_managed_session_inbox_item("managed:fixture", &first.item_id, 1, "edited", None)
            .unwrap()
            .unwrap();
        assert_eq!(edited.revision, 2);
        assert!(ledger
            .edit_managed_session_inbox_item("managed:fixture", &first.item_id, 1, "stale", None)
            .unwrap()
            .is_none());
        assert!(ledger
            .cancel_managed_session_inbox_item("managed:fixture", &second.item_id, 1)
            .unwrap());
        assert!(!ledger
            .cancel_managed_session_inbox_item("managed:fixture", &first.item_id, 1)
            .unwrap());
        let request = ledger.session_request("request-0002").unwrap().unwrap();
        assert_eq!(request.state, "canceled");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reordered_neighbors_are_durable_and_only_current_queued_items_move() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let (_, first) = enqueue(&ledger, "request-0001", "first").unwrap();
        let (_, second) = enqueue(&ledger, "request-0002", "second").unwrap();
        let (_, third) = enqueue(&ledger, "request-0003", "third").unwrap();
        let a = (&*first.item_id, first.revision);
        let b = (&*second.item_id, second.revision);
        let c = (&*third.item_id, third.revision);
        assert!(ledger
            .swap_managed_session_inbox_neighbors(session, a, c)
            .is_err());
        ledger
            .swap_managed_session_inbox_neighbors(session, a, b)
            .unwrap();
        assert!(ledger
            .swap_managed_session_inbox_neighbors(session, b, a)
            .is_err());
        let snapshot = ledger
            .clone()
            .managed_session_inbox_snapshot(session)
            .unwrap();
        assert_eq!(snapshot["items"][0]["request_id"], "request-0002");
        assert_eq!(snapshot["items"][1]["request_id"], "request-0001");
        assert_eq!(snapshot["items"][2]["request_id"], "request-0003");
        let claimed = ledger
            .claim_next_managed_session_inbox_item(session, "worker", 100, 30, true)
            .unwrap()
            .unwrap();
        assert_eq!(claimed.item_id, second.item_id);
        assert!(ledger
            .swap_managed_session_inbox_neighbors(session, (&claimed.item_id, claimed.revision), c)
            .is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_duplicate_enqueues_create_one_item() {
        let (ledger, root) = fixture();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let ledger = ledger.clone();
                std::thread::spawn(move || enqueue(&ledger, "request-0001", "same input").unwrap())
            })
            .collect();
        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|(created, _)| *created).count(), 1);
        assert!(results
            .iter()
            .all(|(_, item)| item.item_id == results[0].1.item_id));
        assert_eq!(
            ledger
                .managed_session_inbox_page("managed:fixture", 0, 10)
                .unwrap()
                .len(),
            1
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fresh_message_after_reopen_can_dispatch_after_only_a_definite_failure() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let (_, failed) = enqueue(&ledger, "failed-original", "first").unwrap();
        let now = super::super::unix_now_i64();
        ledger
            .claim_next_managed_session_inbox_item(session, "worker", now, 30, true)
            .unwrap()
            .unwrap();
        ledger
            .settle_managed_session_inbox_claim(
                session,
                &failed.item_id,
                "worker",
                "rejected",
                None,
                Some(&json!({"delivery_error":"CODEX_THREAD_UNAVAILABLE"})),
            )
            .unwrap();
        drop(ledger);
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        assert!(!ledger.resume_managed_session_inbox(session).unwrap());
        assert_eq!(
            ledger.managed_session_inbox_snapshot(session).unwrap()["paused_reason"],
            "failed"
        );
        assert!(!enqueue(&ledger, "failed-original", "first").unwrap().0);
        let (_, next) = enqueue(&ledger, "fresh-attempt", "first").unwrap();
        assert_ne!(next.item_id, failed.item_id);
        assert_eq!(
            ledger
                .claim_next_managed_session_inbox_item(session, "worker", now, 30, true)
                .unwrap()
                .unwrap()
                .item_id,
            next.item_id
        );
        assert!(!ledger
            .cancel_managed_session_inbox_item(session, &failed.item_id, 1)
            .unwrap());
        assert!(ledger
            .dismiss_failed_managed_session_inbox_item(session, &failed.item_id, 1)
            .unwrap());
        let receipt = ledger.session_request("failed-original").unwrap().unwrap();
        assert_eq!(receipt.state, "rejected");
        assert_eq!(
            receipt.payload["delivery_error"],
            "CODEX_THREAD_UNAVAILABLE"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn queued_execution_detects_changed_access_without_modifying_the_original_item() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let (_, item) = ledger
            .enqueue_managed_session_message(
                session,
                "request-frozen-access",
                &"b".repeat(64),
                "Check this.",
                Some("fixture-model"),
                &json!({QUEUED_EXECUTION:{"native_model":{"model":"fixture-model","reasoning_effort":"low"}}}),
            )
            .unwrap();
        assert_eq!(item.context[QUEUED_EXECUTION]["access"], "text_suggestions");
        assert_eq!(item.model_id.as_deref(), Some("fixture-model"));
        assert_eq!(
            item.context[QUEUED_EXECUTION]["native_model"]["reasoning_effort"],
            "low"
        );
        drop(ledger);
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let (created, recovered) = ledger.enqueue_managed_session_message(
            session,
            "request-frozen-access",
            &"b".repeat(64),
            "Check this.",
            Some("fixture-model"),
            &json!({QUEUED_EXECUTION:{"native_model":{"model":"fixture-model","reasoning_effort":"high"}}}),
        ).unwrap();
        assert!(!created);
        assert_eq!(
            recovered.context[QUEUED_EXECUTION],
            item.context[QUEUED_EXECUTION]
        );
        assert!(ledger
            .verify_queued_execution(session, &item.context)
            .unwrap());
        ledger.connection().unwrap().execute(
            "INSERT INTO managed_session_next_access(session_id,execution_access) VALUES(?1,'full_access')", [session],
        ).unwrap();
        assert!(!ledger
            .verify_queued_execution(session, &item.context)
            .unwrap());
        let updated = ledger
            .edit_managed_session_inbox_item(
                session,
                &item.item_id,
                item.revision,
                "Check just this.",
                Some("fixture-model"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            updated.context[QUEUED_EXECUTION],
            item.context[QUEUED_EXECUTION]
        );
        assert!(!ledger
            .verify_queued_execution(session, &updated.context)
            .unwrap());
        drop(ledger);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn multi_image_admission_preserves_order_and_prevents_partial_grant_reuse() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let first = "b5f859fb-a3f3-4465-a612-6ae43e5bf75d";
        let second = "11b95c89-1339-4641-b320-de968947e36c";
        let fingerprint = "b".repeat(64);
        let context = json!({"image_grant_ids":[first,second],"durable_image":true});
        let (_, item) = ledger
            .enqueue_managed_session_with_image(
                session,
                "request-multiple-images",
                &fingerprint,
                "describe two images",
                None,
                &context,
                |_| Ok(Some("protected-image-bundle".into())),
            )
            .unwrap();
        drop(ledger);
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let (created, replay) = ledger
            .enqueue_managed_session_with_image(
                session,
                "request-multiple-images",
                &fingerprint,
                "describe two images",
                None,
                &context,
                |_| panic!("replay must not read attachment grants"),
            )
            .unwrap();
        assert!(!created);
        assert_eq!(replay.item_id, item.item_id);
        assert_eq!(
            durable_image_grants(&replay.context).unwrap(),
            [first, second]
        );
        let reused = ledger.enqueue_managed_session_with_image(
            session,
            "request-reused-grant",
            &fingerprint,
            "describe one image",
            None,
            &json!({"image_grant_id":second,"durable_image":true}),
            |_| panic!("spent grants cannot be resolved"),
        );
        assert_eq!(
            reused.unwrap_err().to_string(),
            "CODEX_IMAGE_SELECTION_EXPIRED"
        );
        let duplicate = json!({"image_grant_ids":[first,first],"durable_image":true});
        assert_eq!(durable_image_grants(&duplicate), Err("CODEX_IMAGE_INVALID"));
        drop(ledger);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn expired_dispatch_becomes_unknown_and_cannot_be_replayed() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let request = "request-0001";
        let fingerprint = "a".repeat(64);
        let context = json!({"image_grant_id":"fixture-grant","durable_image":true});
        let (_, item) = ledger
            .enqueue_managed_session_with_image(
                session,
                request,
                &fingerprint,
                "do not duplicate",
                None,
                &context,
                |_| Ok(Some("protected-image".into())),
            )
            .unwrap();
        drop(ledger);
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let (created, replay) = ledger
            .enqueue_managed_session_with_image(
                session,
                request,
                &fingerprint,
                "do not duplicate",
                None,
                &context,
                |_| panic!("admitted retries do not resolve image grants"),
            )
            .unwrap();
        assert!(!created);
        assert_eq!(replay.item_id, item.item_id);
        let reused = ledger.enqueue_managed_session_with_image(
            session,
            "request-other",
            &fingerprint,
            "do not duplicate",
            None,
            &context,
            |_| panic!("admitted grants cannot be reused"),
        );
        assert_eq!(
            reused.unwrap_err().to_string(),
            "CODEX_IMAGE_SELECTION_EXPIRED"
        );
        let claimed = ledger
            .claim_next_managed_session_inbox_item("managed:fixture", "worker-a", 100, 10, true)
            .unwrap()
            .unwrap();
        assert_eq!(claimed.item_id, item.item_id);
        assert_eq!(claimed.state, "dispatching");
        assert_eq!(
            ledger
                .claimed_inbox_image(session, &item.item_id, "worker-a")
                .unwrap()
                .as_deref(),
            Some("protected-image")
        );
        assert!(ledger
            .claimed_inbox_image("managed:other", &item.item_id, "worker-a")
            .unwrap()
            .is_none());
        assert!(ledger
            .claimed_inbox_image(session, &item.item_id, "worker-b")
            .unwrap()
            .is_none());
        assert!(ledger
            .claim_next_managed_session_inbox_item("managed:fixture", "worker-b", 109, 10, true)
            .unwrap()
            .is_none());
        assert!(ledger
            .claim_next_managed_session_inbox_item("managed:fixture", "worker-b", 110, 10, true)
            .unwrap()
            .is_none());
        let page = ledger
            .managed_session_inbox_page("managed:fixture", 0, 10)
            .unwrap();
        assert_eq!(page[0].state, "delivery_unknown");
        assert!(ledger
            .claimed_inbox_image(session, &item.item_id, "worker-a")
            .unwrap()
            .is_none());
        assert_eq!(
            ledger
                .session_request("request-0001")
                .unwrap()
                .unwrap()
                .state,
            "indeterminate"
        );
        assert!(ledger
            .resume_managed_session_inbox("managed:fixture")
            .unwrap_err()
            .to_string()
            .contains("SESSION_DELIVERY_RECONCILE_REQUIRED"));
        assert!(!ledger
            .dismiss_failed_managed_session_inbox_item(session, &item.item_id, page[0].revision)
            .unwrap());
        enqueue(&ledger, "fresh-while-unknown", "leave queued").unwrap();
        assert!(ledger
            .claim_next_managed_session_inbox_item(session, "worker-b", 111, 10, true)
            .unwrap()
            .is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn image_recovery_requires_a_definite_rejection_and_survives_reopen() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let mut sequence = 0;
        let mut admit = |ledger: &LocalRunLedger| {
            sequence += 1;
            let (created, item) = ledger
                .enqueue_managed_session_with_image(
                    session,
                    &format!("image-recovery-{sequence}"),
                    &"a".repeat(64),
                    "查看截图",
                    None,
                    &json!({"durable_image":true,"image_grant_id":format!("grant-{sequence}")}),
                    |_| Ok(Some("protected-image".into())),
                )
                .unwrap();
            assert!(created);
            let claim = ledger
                .claim_next_managed_session_inbox_item(session, "worker", 100, 30, true)
                .unwrap()
                .unwrap();
            assert_eq!(claim.item_id, item.item_id);
            item
        };
        let rejected = admit(&ledger);
        ledger
            .settle_managed_session_inbox_claim(
                session,
                &rejected.item_id,
                "worker",
                "rejected",
                None,
                Some(&json!({"delivery_error":"CODEX_IMAGE_INPUT_UNSUPPORTED"})),
            )
            .unwrap();
        assert_eq!(
            ledger
                .recoverable_inbox_image(session, &rejected.item_id, rejected.revision)
                .unwrap()
                .as_deref(),
            Some("protected-image")
        );
        ledger
            .dismiss_failed_managed_session_inbox_item(
                session,
                &rejected.item_id,
                rejected.revision,
            )
            .unwrap();
        assert!(ledger
            .recoverable_inbox_image(session, &rejected.item_id, rejected.revision)
            .unwrap()
            .is_none());

        let accepted = admit(&ledger);
        ledger
            .settle_managed_session_inbox_claim(
                session,
                &accepted.item_id,
                "worker",
                "accepted",
                Some("image-turn"),
                Some(&json!({"request_id":accepted.request_id,"turn_id":"image-turn"})),
            )
            .unwrap();
        assert!(ledger
            .recoverable_inbox_image(session, &accepted.item_id, accepted.revision)
            .unwrap()
            .is_none());
        ledger
            .finish_managed_session_turn_from_state(
                session,
                &json!({
                    "active_turn":"","turn_id":"image-turn","outcome":"turn.failed",
                    "failure":{"kind":"image_input_unsupported","http_status":400}
                }),
            )
            .unwrap();
        drop(ledger);

        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let snapshot = ledger.managed_session_inbox_snapshot(session).unwrap();
        assert_eq!(snapshot["items"][0]["image_recoverable"], true);
        assert_eq!(
            snapshot["items"][0]["execution_error"],
            "CODEX_IMAGE_INPUT_UNSUPPORTED"
        );
        assert_eq!(snapshot["items"][0]["turn_id"], "image-turn");
        assert_eq!(
            ledger
                .session_request(&accepted.request_id)
                .unwrap()
                .unwrap()
                .state,
            "accepted"
        );
        assert!(ledger
            .recoverable_inbox_image("managed:other", &accepted.item_id, accepted.revision)
            .unwrap()
            .is_none());
        assert!(ledger
            .recoverable_inbox_image(session, &accepted.item_id, accepted.revision + 1)
            .unwrap()
            .is_none());
        assert_eq!(
            ledger
                .recoverable_inbox_image(session, &accepted.item_id, accepted.revision)
                .unwrap()
                .as_deref(),
            Some("protected-image")
        );

        let uncertain = admit(&ledger);
        ledger
            .settle_managed_session_inbox_claim(
                session,
                &uncertain.item_id,
                "worker",
                "delivery_unknown",
                None,
                None,
            )
            .unwrap();
        assert!(ledger
            .recoverable_inbox_image(session, &uncertain.item_id, uncertain.revision)
            .unwrap()
            .is_none());
        assert!(ledger
            .recoverable_inbox_image(session, &accepted.item_id, accepted.revision)
            .unwrap()
            .is_none());
        assert_eq!(
            ledger
                .session_request(&uncertain.request_id)
                .unwrap()
                .unwrap()
                .state,
            "indeterminate"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancel_queued_image_removes_payload_and_preserves_receipt() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let request = "request-image-cancel";
        let fingerprint = "a".repeat(64);
        let context = json!({"image_grant_id":"canceled-grant","durable_image":true});
        let (_, item) = ledger
            .enqueue_managed_session_with_image(
                session,
                request,
                &fingerprint,
                "with image",
                None,
                &context,
                |_| Ok(Some("protected-image".into())),
            )
            .unwrap();
        assert!(ledger
            .cancel_managed_session_inbox_item(session, &item.item_id, item.revision)
            .unwrap());
        let count: i64 = ledger
            .connection()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM managed_session_inbox_images",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        let (created, replay) = ledger
            .enqueue_managed_session_with_image(
                session,
                request,
                &fingerprint,
                "with image",
                None,
                &context,
                |_| panic!("canceled receipts remain idempotent"),
            )
            .unwrap();
        assert!(!created);
        assert_eq!(replay.state, "canceled");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn acp_catalog_reads_defer_fifo_without_releasing_the_order_or_admitting_another_command() {
        let (ledger, root) = fixture();
        let session = "managed:fixture";
        let fingerprint = "a".repeat(64);
        let context = json!({"native_command":"acp","catalog_revision":"b".repeat(64)});
        let enqueue_command = |id| {
            ledger.enqueue_managed_session_message(
                session,
                id,
                &fingerprint,
                "/command",
                None,
                &context,
            )
        };
        let (_, command) = enqueue_command("acp-command-first").unwrap();
        let (_, second) = enqueue(&ledger, "ordinary-second", "after the command").unwrap();
        assert!(!enqueue_command("acp-command-first").unwrap().0);
        assert_eq!(
            enqueue_command("acp-command-busy").unwrap_err().to_string(),
            "SESSION_COMMAND_BUSY"
        );
        let now = super::super::unix_now_i64();
        let first_claim = ledger
            .claim_next_managed_session_inbox_item(session, "first-owner", now, 30, true)
            .unwrap()
            .unwrap();
        assert_eq!(command.item_id, first_claim.item_id);
        assert!(ledger
            .defer_unsubmitted_managed_inbox_claim(session, &command.item_id, "wrong-owner")
            .is_err());
        ledger
            .defer_unsubmitted_managed_inbox_claim(session, &command.item_id, "first-owner")
            .unwrap();
        let request = ledger
            .session_request("acp-command-first")
            .unwrap()
            .unwrap();
        assert_eq!(request.operation, "acp_command");
        assert_eq!(request.state, "queued");
        assert_eq!(request.payload["delivery"], "queued");
        let next_claim = ledger
            .claim_next_managed_session_inbox_item(session, "next-owner", now, 30, true)
            .unwrap()
            .unwrap();
        assert_eq!(command.item_id, next_claim.item_id);
        assert_ne!(second.item_id, next_claim.item_id);
        ledger
            .settle_managed_session_inbox_claim(
                session,
                &command.item_id,
                "next-owner",
                "rejected",
                None,
                Some(&json!({"command_error":"SESSION_COMMAND_STALE"})),
            )
            .unwrap();
        let inbox = ledger.managed_session_inbox_snapshot(session).unwrap();
        assert_eq!(inbox["paused_reason"], "failed");
        assert_eq!(inbox["items"][0]["command_error"], "SESSION_COMMAND_STALE");
        enqueue(&ledger, "third-while-paused", "after the second message").unwrap();
        assert!(ledger
            .claim_next_managed_session_inbox_item(session, "last-owner", now, 30, true)
            .unwrap()
            .is_none());
        assert!(ledger.resume_managed_session_inbox(session).unwrap());
        assert_eq!(
            ledger
                .claim_next_managed_session_inbox_item(session, "last-owner", now, 30, true)
                .unwrap()
                .unwrap()
                .item_id,
            second.item_id
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn accepted_turn_holds_fifo_until_terminal_then_next_item_can_be_claimed() {
        let (ledger, root) = fixture();
        let (_, first) = enqueue(&ledger, "request-0001", "first").unwrap();
        let (_, second) = enqueue(&ledger, "request-0002", "second").unwrap();
        let claimed = ledger
            .claim_next_managed_session_inbox_item("managed:fixture", "worker-a", 100, 30, true)
            .unwrap()
            .unwrap();
        let receipt = json!({"request_id":first.request_id,"turn_id":"turn-1"});
        assert!(ledger
            .settle_managed_session_inbox_claim(
                "managed:fixture",
                &claimed.item_id,
                "worker-a",
                "accepted",
                Some("turn-1"),
                Some(&receipt),
            )
            .unwrap());
        assert!(ledger
            .claim_next_managed_session_inbox_item("managed:fixture", "worker-b", 101, 30, true)
            .unwrap()
            .is_none());
        assert!(ledger
            .finish_managed_session_inbox_turn(
                "managed:fixture",
                &first.item_id,
                "turn-1",
                "completed"
            )
            .unwrap());
        let next = ledger
            .claim_next_managed_session_inbox_item("managed:fixture", "worker-b", 102, 30, true)
            .unwrap()
            .unwrap();
        assert_eq!(next.item_id, second.item_id);
        std::fs::remove_dir_all(root).unwrap();
    }
}
