//! Local reconciliation of completed Mission occurrences for personal IM.
//! Outbound promotion requires an approved route and a verified provider policy.
use super::super::Schedule;
use crate::store::local_runs::channel_records::{
    weixin_result_notice::{scheduled_delivery_status, ScheduledDeliveryStatus},
    ChannelDeliveryState,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::error::Error;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const HOLD_REASON: &str = "WEIXIN_PROACTIVE_QUALIFICATION_UNVERIFIED";
const PAGE_SIZE: u32 = 32;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ResultNotification {
    PersonalWeixin,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct WeixinSubscription {
    pub instance_id: String,
    pub generation: u64,
    revision: String,
}

impl WeixinSubscription {
    pub(super) fn validate(&self) -> Result<()> {
        crate::channels::contracts::require_identifier("INSTANCE_ID", &self.instance_id)?;
        if self.generation == 0
            || self.revision.len() != 36
            || !self.revision.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
        {
            return Err("SCHEDULE_PERSONAL_NOTIFICATION_ROUTE_INVALID".into());
        }
        Ok(())
    }
}

pub(super) fn snapshot(schedule: &Schedule) -> Option<String> {
    let approval = schedule.input.get("approval_policy")?.as_str()?;
    if schedule.input.get("result_notification")?.as_str()? != "personal_weixin"
        || !(approval == "human_confirm"
            || (approval == "preauthorized"
                && schedule.input["execution_mode"] == "native_tools"
                && schedule.input["permission_mode"] == "read_only"))
    {
        return None;
    }
    let identity = serde_json::json!({
        "schema": "schedule-personal-weixin-v1",
        "id": schedule.id,
        "target": schedule.target_id,
        "root": schedule.mission_workspace_root,
        "cron": schedule.cron,
        "input": schedule.input,
    });
    Some(format!("{:x}", Sha256::digest(identity.to_string())))
}

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_mission_notice(
            occurrence_id TEXT PRIMARY KEY,
            mission_id TEXT NOT NULL,
            terminal_event_id TEXT NOT NULL,
            schedule_snapshot TEXT NOT NULL,
            notice_id TEXT NOT NULL UNIQUE,
            provider_id TEXT NOT NULL,
            reason TEXT NOT NULL,
            observed_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS scheduled_mission_notice_scan(
            id INTEGER PRIMARY KEY CHECK(id = 1),
            cursor INTEGER NOT NULL CHECK(cursor >= 0)
         );
         CREATE INDEX IF NOT EXISTS idx_scheduled_mission_notice_pending
           ON scheduled_mission(cursor)
           WHERE trigger = 'automatic' AND status IN ('created','completed')
             AND json_extract(frozen_target, '$.notification_snapshot') IS NOT NULL;",
    )?;
    Ok(())
}

pub(super) fn reconcile(
    db: &Connection,
    now: i64,
    mut completion: impl FnMut(&str, &str) -> Result<Option<String>>,
) -> Result<()> {
    let after: i64 = db
        .query_row(
            "SELECT cursor FROM scheduled_mission_notice_scan WHERE id=1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let mut query = db.prepare(
        "SELECT o.cursor, o.id, o.mission_id, json_extract(o.frozen_target, '$.notification_snapshot')
         FROM scheduled_mission o
         WHERE o.cursor > ?1 AND o.trigger = 'automatic' AND o.status IN ('created','completed')
           AND json_extract(o.frozen_target, '$.notification_snapshot') IS NOT NULL
           AND NOT EXISTS (
               SELECT 1 FROM scheduled_mission_notice n WHERE n.occurrence_id = o.id
           )
         ORDER BY o.cursor LIMIT ?2",
    )?;
    let rows = query
        .query_map(params![after, PAGE_SIZE], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.is_empty() && after == 0 {
        return Ok(());
    }
    let next = if rows.len() == PAGE_SIZE as usize {
        rows.last().map_or(0, |row| row.0)
    } else {
        0
    };
    let mut first_error = None;
    for (_, occurrence, mission, fingerprint) in rows {
        let event = match completion(&occurrence, &mission) {
            Ok(Some(event)) => event,
            Ok(None) => continue,
            Err(error) => {
                first_error.get_or_insert(error);
                continue;
            }
        };
        let identity = serde_json::to_vec(&(&occurrence, &mission, &event, &fingerprint))?;
        let notice_id = format!("scheduled-weixin-{:x}", Sha256::digest(identity));
        db.execute(
            "INSERT INTO scheduled_mission_notice(
                occurrence_id,mission_id,terminal_event_id,schedule_snapshot,notice_id,provider_id,reason,observed_at
             ) VALUES(?1,?2,?3,?4,?5,'weixin',?6,?7)
             ON CONFLICT(occurrence_id) DO NOTHING",
            params![occurrence, mission, event, fingerprint, notice_id, HOLD_REASON, now],
        )?;
    }
    db.execute(
        "INSERT INTO scheduled_mission_notice_scan(id,cursor) VALUES(1,?1)
         ON CONFLICT(id) DO UPDATE SET cursor=excluded.cursor",
        [next],
    )?;
    first_error.map_or(Ok(()), Err)
}

#[derive(Serialize)]
pub(super) struct Notice {
    notice_id: String,
    provider_id: String,
    terminal_event_id: String,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    observed_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery: Option<ScheduledDeliveryStatus>,
}

impl Notice {
    pub(super) fn with_delivery_status(mut self) -> Self {
        let ledger_path =
            crate::store::paths::agent_home().join(crate::store::local_runs::LOCAL_RUN_DB_FILE);
        match scheduled_delivery_status(&ledger_path, &self.notice_id) {
            Ok(Some(delivery)) => {
                self.state = match delivery.state {
                    ChannelDeliveryState::Pending => "pending",
                    ChannelDeliveryState::Sending => "sending",
                    ChannelDeliveryState::Accepted => "accepted",
                    ChannelDeliveryState::Rejected => "rejected",
                    ChannelDeliveryState::Unknown => "unknown",
                };
                self.reason = None;
                self.delivery = Some(delivery);
            }
            Ok(None) => {}
            Err(_) => {
                self.state = "delivery_status_unavailable";
                self.reason = None;
            }
        }
        self
    }
}

pub(super) fn read(
    db: &Connection,
    occurrence_id: &str,
    mission_id: &str,
) -> Result<Option<Notice>> {
    Ok(db
        .query_row(
            "SELECT notice_id, provider_id, terminal_event_id, reason, observed_at
             FROM scheduled_mission_notice WHERE occurrence_id=?1 AND mission_id=?2",
            params![occurrence_id, mission_id],
            |r| {
                Ok(Notice {
                    notice_id: r.get(0)?,
                    provider_id: r.get(1)?,
                    terminal_event_id: r.get(2)?,
                    state: "not_submitted",
                    reason: Some(r.get(3)?),
                    observed_at: r.get(4)?,
                    delivery: None,
                })
            },
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconciliation_waits_for_exact_terminal_event_and_replays_without_duplicate() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE scheduled_mission(
                cursor INTEGER PRIMARY KEY, id TEXT, mission_id TEXT,
                trigger TEXT, status TEXT, frozen_target TEXT
            );
            INSERT INTO scheduled_mission VALUES
              (1,'tick-1','mission-1','automatic','created','{"notification_snapshot":"hash-a"}'),
              (2,'tick-2','mission-2','automatic','completed','{"notification_snapshot":"hash-a"}'),
              (3,'manual','mission-3','manual','created','{"notification_snapshot":"hash-a"}'),
              (4,'ordinary','mission-4','automatic','created','{}'),
              (5,'canceled','mission-5','automatic','canceled','{"notification_snapshot":"hash-a"}');"#,
        )
        .unwrap();
        migrate(&db).unwrap();
        reconcile(&db, 1, |_, _| Ok(None)).unwrap();
        assert!(read(&db, "tick-1", "mission-1").unwrap().is_none());
        reconcile(&db, 2, |occurrence, mission| match (occurrence, mission) {
            ("tick-1", "mission-1") => Ok(Some("event-1".into())),
            ("tick-2", "mission-2") => Ok(Some("event-2".into())),
            pair => panic!("scope mismatch: {pair:?}"),
        })
        .unwrap();
        reconcile(&db, 3, |_, _| panic!("already reconciled")).unwrap();
        let one = read(&db, "tick-1", "mission-1").unwrap().unwrap();
        let two = read(&db, "tick-2", "mission-2").unwrap().unwrap();
        assert_ne!(one.notice_id, two.notice_id);
        assert_eq!(one.observed_at, 2);
        assert_eq!(one.state, "not_submitted");
        assert_eq!(one.reason.as_deref(), Some(HOLD_REASON));
        assert!(read(&db, "tick-1", "mission-2").unwrap().is_none());
    }
}
