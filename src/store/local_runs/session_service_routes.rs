use super::LocalRunLedger;
type StoreResult<T> = Result<T, Box<dyn std::error::Error>>;
use crate::session_service::service_routes::ServiceRoute;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

impl LocalRunLedger {
    pub(crate) fn session_service_selection(
        &self,
        root: &str,
    ) -> StoreResult<Option<ServiceRoute>> {
        let stored: Option<String> = self
            .connection()?
            .query_row(
                "SELECT route_json FROM managed_session_service_selection WHERE root_id=?1",
                [root],
                |row| row.get(0),
            )
            .optional()?;
        decode(stored)
    }

    pub(crate) fn set_session_service_selection(
        &self,
        root: &str,
        selection: Option<&ServiceRoute>,
    ) -> StoreResult<()> {
        let db = self.connection()?;
        if let Some(route) = selection {
            db.execute(
                "INSERT INTO managed_session_service_selection(root_id,route_json) VALUES(?1,?2)
                 ON CONFLICT(root_id) DO UPDATE SET route_json=excluded.route_json",
                params![root, serde_json::to_string(route)?],
            )?;
        } else {
            db.execute(
                "DELETE FROM managed_session_service_selection WHERE root_id=?1",
                [root],
            )?;
        }
        Ok(())
    }

    pub(crate) fn native_session_service_route(
        &self,
        id: &str,
    ) -> StoreResult<Option<ServiceRoute>> {
        let stored: Option<String> = self
            .connection()?
            .query_row(
                "SELECT route_json FROM managed_session_service_route WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        decode(stored)
    }

    pub(crate) fn register_native_session_service_route(
        &self,
        id: &str,
        route: &ServiceRoute,
    ) -> StoreResult<()> {
        self.register_native_session_service_route_with_selection(id, route, false)
    }

    pub(crate) fn register_native_session_service_route_with_selection(
        &self,
        id: &str,
        route: &ServiceRoute,
        select: bool,
    ) -> StoreResult<()> {
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        let encoded = serde_json::to_string(route)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO managed_session_service_route(session_id,route_json) VALUES(?1,?2)",
            params![id, encoded],
        )?;
        let existing: String = tx.query_row(
            "SELECT route_json FROM managed_session_service_route WHERE session_id=?1",
            [id],
            |row| row.get(0),
        )?;
        if decode(Some(existing))?.as_ref() != Some(route) {
            return Err("SESSION_AI_SERVICE_BINDING_CHANGED".into());
        }
        if select && inserted == 1 {
            tx.execute(
                "INSERT OR IGNORE INTO managed_session_service_selection(root_id,route_json) VALUES(?1,?2)",
                params![id, encoded],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn session_service_accepted_request(
        &self,
        root: &str,
    ) -> StoreResult<Option<String>> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT request_id FROM managed_session_service_acceptance WHERE root_id=?1",
                [root],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(crate) fn session_service_state(&self, root: &str) -> StoreResult<Value> {
        let selected = self.session_service_selection(root)?;
        let (request, accepted): (Option<String>, Option<String>) = self.connection()?.query_row(
            "SELECT request_id,route_json FROM managed_session_service_acceptance WHERE root_id=?1",
            [root], |row| Ok((Some(row.get(0)?), Some(row.get(1)?))),
        ).optional()?.unwrap_or_default();
        let accepted = decode(accepted)?;
        Ok(
            json!({"selected":selected,"accepted":accepted,"accepted_request":request,
            "pending":selected != accepted}),
        )
    }

    pub(crate) fn apply_session_service_to_queue(
        &self,
        id: &str,
        item: &str,
        revision: u64,
        route: Option<&ServiceRoute>,
    ) -> StoreResult<bool> {
        let changed = self.connection()?.execute(
            "UPDATE managed_session_inbox
             SET context_json=json_set(context_json,'$.service_route',json(?4)),
                 revision=revision+1,updated_at=?5
             WHERE session_id=?1 AND item_id=?2 AND revision=?3 AND state='queued'
               AND json_extract(context_json,'$.native_command') IS NULL
               AND NOT EXISTS(SELECT 1 FROM managed_session_inbox_steer WHERE item_id=?2)",
            params![
                id,
                item,
                revision,
                serde_json::to_string(&route)?,
                super::unix_now_i64()
            ],
        )?;
        Ok(changed == 1)
    }
}

fn decode(stored: Option<String>) -> StoreResult<Option<ServiceRoute>> {
    match stored {
        Some(stored) => Ok(serde_json::from_str(&stored)?),
        None => Ok(None),
    }
}

pub(super) fn record_accepted_route(
    db: &Connection,
    id: &str,
    item: &str,
    request: &str,
) -> StoreResult<()> {
    db.execute(
        "INSERT INTO managed_session_service_acceptance(root_id,request_id,route_json)
         SELECT COALESCE((SELECT root_id FROM managed_session_segments WHERE internal_id=?1),?1),
                ?3, COALESCE(json_extract(context_json,'$.service_route'),'null')
         FROM managed_session_inbox WHERE session_id=?1 AND item_id=?2
           AND json_extract(context_json,'$.native_command') IS NULL
         ON CONFLICT(root_id) DO UPDATE SET request_id=excluded.request_id, route_json=excluded.route_json",
        params![id, item, request],
    )?;
    Ok(())
}
