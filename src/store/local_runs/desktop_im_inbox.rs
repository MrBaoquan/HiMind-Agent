//! Read model over the durable stream ledger. Only the local read receipt is new storage.
use super::LocalRunLedger;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::error::Error;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS desktop_im_read(
    provider TEXT NOT NULL,
    account TEXT NOT NULL,
    event_id TEXT NOT NULL,
    PRIMARY KEY(provider,account,event_id)
);
";

#[derive(Serialize)]
pub(crate) struct InboxScope<'a> {
    pub instance_id: &'a str,
    pub provider: &'a str,
    pub account: String,
    pub kind: crate::channels::contracts::ConversationKind,
    pub routes: &'a [crate::channels::stream::Route],
}

#[derive(Clone, Serialize)]
pub(crate) struct StreamNotice {
    #[serde(skip)]
    pub instance_id: String,
    #[serde(skip)]
    pub row_id: i64,
    pub identity: String,
    pub request_id: String,
    pub provider: String,
    pub kind: String,
    pub received_at: i64,
    pub unread: bool,
    pub conversation_key: String,
    pub preview: Option<String>,
}

#[derive(Default, Serialize)]
pub(crate) struct UnreadSummary {
    pub group: bool,
    pub direct: bool,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OutcomeRef {
    pub subscription_id: String,
    pub request_id: String,
}

const SCOPED: &str = "
WITH scoped AS NOT MATERIALIZED (
    SELECT i.rowid AS row_id, i.instance_id, i.request_id, i.external_event_id,
        i.received_at, c.provider_id AS provider, c.external_account_id AS account,
        json_extract(s.value,'$.kind') AS kind, i.event_json
    FROM json_each(?1) s
    JOIN channel_instances c ON c.instance_id=json_extract(s.value,'$.instance_id')
      AND c.provider_id=json_extract(s.value,'$.provider')
      AND c.external_account_id=json_extract(s.value,'$.account')
    JOIN channel_inbox i ON i.instance_id=c.instance_id
    JOIN channel_stream_origins o ON o.instance_id=i.instance_id
      AND o.external_event_id=i.external_event_id
    WHERE json_extract(i.event_json,'$.conversation_kind')=json_extract(s.value,'$.kind')
      AND (json_array_length(s.value,'$.routes')=0 OR EXISTS (
        SELECT 1 FROM json_each(s.value,'$.routes') route,
                      json_each(route.value,'$.sender_ids') sender
        WHERE json_extract(route.value,'$.conversation_id')=json_extract(i.event_json,'$.external_conversation_id')
          AND sender.value=json_extract(i.event_json,'$.external_sender_id')
      ))
)";

const NOTICE_COLUMNS: &str = "
    n.instance_id,n.row_id,n.request_id,n.provider,n.kind,n.received_at,
    r.event_id IS NULL,n.account,json_extract(n.event_json,'$.external_conversation_id'),
    CASE WHEN n.kind='group' THEN substr(json_extract(n.event_json,'$.text'),1,140) END,
    n.external_event_id
";

const READ_JOIN: &str = "
    LEFT JOIN desktop_im_read r ON r.provider=n.provider AND r.account=n.account
      AND r.event_id=n.external_event_id
";

fn notice(row: &rusqlite::Row<'_>) -> rusqlite::Result<StreamNotice> {
    use sha2::{Digest, Sha256};
    let account: String = row.get(7)?;
    let conversation: String = row.get(8)?;
    let provider: String = row.get(3)?;
    let kind: String = row.get(4)?;
    let event_id: String = row.get(10)?;
    let identity = Sha256::digest(format!("{provider}\0{account}\0{event_id}").as_bytes());
    let key = Sha256::digest(format!("{provider}\0{account}\0{kind}\0{conversation}").as_bytes());
    Ok(StreamNotice {
        instance_id: row.get(0)?,
        row_id: row.get(1)?,
        identity: format!("{identity:x}"),
        request_id: row.get(2)?,
        provider,
        kind,
        received_at: row.get(5)?,
        unread: row.get(6)?,
        conversation_key: format!("{key:x}"),
        preview: row.get(9)?,
    })
}

impl LocalRunLedger {
    pub(crate) fn desktop_im_unread(&self, scopes: &[InboxScope<'_>]) -> Result<UnreadSummary> {
        if scopes.is_empty() {
            return Ok(UnreadSummary::default());
        }
        let query = format!(
            "{SCOPED}
             SELECT EXISTS(SELECT 1 FROM scoped n {READ_JOIN} WHERE kind='group' AND r.event_id IS NULL),
                    EXISTS(SELECT 1 FROM scoped n {READ_JOIN} WHERE kind='direct' AND r.event_id IS NULL)"
        );
        Ok(self
            .connection()?
            .query_row(&query, [serde_json::to_string(scopes)?], |row| {
                Ok(UnreadSummary {
                    group: row.get(0)?,
                    direct: row.get(1)?,
                })
            })?)
    }

    pub(crate) fn desktop_im_page(
        &self,
        scopes: &[InboxScope<'_>],
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<StreamNotice>> {
        let query = format!(
            "{SCOPED}, ranked AS (
                SELECT *, row_number() OVER (PARTITION BY provider,account,external_event_id
                  ORDER BY row_id) AS rank FROM scoped
             )
             SELECT {NOTICE_COLUMNS} FROM ranked n {READ_JOIN}
             WHERE rank=1 AND n.row_id < ?2 ORDER BY n.row_id DESC LIMIT ?3"
        );
        let cx = self.connection()?;
        let mut statement = cx.prepare(&query)?;
        let rows = statement.query_map(
            params![
                serde_json::to_string(scopes)?,
                before.unwrap_or(i64::MAX),
                limit
            ],
            notice,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn desktop_im_find(
        &self,
        scopes: &[InboxScope<'_>],
        sources: &[OutcomeRef],
    ) -> Result<Vec<StreamNotice>> {
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        let keys: Vec<_> = sources.iter().map(|source| &source.request_id).collect();
        let query = format!(
            "{SCOPED} SELECT {NOTICE_COLUMNS} FROM json_each(?2) k
             JOIN scoped n ON n.request_id=k.value {READ_JOIN}"
        );
        let cx = self.connection()?;
        let mut statement = cx.prepare(&query)?;
        let rows = statement.query_map(
            params![
                serde_json::to_string(scopes)?,
                serde_json::to_string(&keys)?
            ],
            notice,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn mark_desktop_im_read(
        &self,
        scope: &InboxScope<'_>,
        request_id: &str,
    ) -> Result<()> {
        let query = format!(
            "{SCOPED} INSERT OR IGNORE INTO desktop_im_read(provider,account,event_id)
             SELECT provider,account,external_event_id FROM scoped WHERE request_id=?2"
        );
        self.connection()?.execute(
            &query,
            params![serde_json::to_string(&[scope])?, request_id],
        )?;
        Ok(())
    }

    pub(crate) fn desktop_im_source(
        &self,
        scopes: &[InboxScope<'_>],
        request_id: &str,
    ) -> Result<Option<StreamNotice>> {
        let query = format!(
            "{SCOPED} SELECT {NOTICE_COLUMNS} FROM scoped n {READ_JOIN} WHERE n.request_id=?2"
        );
        Ok(self
            .connection()?
            .query_row(
                &query,
                params![serde_json::to_string(scopes)?, request_id],
                notice,
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{
        ChannelInstance, ChannelRealm, ConversationKind, LOCAL_PLUGIN_STREAM_INSTALLATION,
    };
    use crate::channels::stream::{Receiver, Scope, VERSION};
    use crate::store::local_runs::channel_work_queue::ChannelInboxOutcome;

    #[test]
    fn desktop_im_replay_keeps_one_notice_and_read_receipt_across_restart() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("desktop-im-replay-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root)?;
        struct TempRoot(std::path::PathBuf);
        impl Drop for TempRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = TempRoot(root);
        let path = root.0.join("ledger.sqlite3");
        let ledger = LocalRunLedger::new(&path);
        let scope = |kind: ConversationKind, account: &str| Scope {
            version: VERSION,
            kind,
            organization_id: "fixture-org".into(),
            account_id: account.into(),
            peer_id: None,
            account_mentions: kind == ConversationKind::Group,
            account_direct: kind == ConversationKind::Direct,
            routes: vec![],
        };
        let group = scope(ConversationKind::Group, "account");
        let direct = scope(ConversationKind::Direct, "account");
        let other = scope(ConversationKind::Group, "different-account");
        let mut sources = Vec::new();
        let mut first = None;
        for (id, scope) in [
            ("group-a", &group),
            ("group-b", &group),
            ("direct", &direct),
            ("other", &other),
        ] {
            let account = scope.account_key()?;
            ledger.register_channel_instance(&ChannelInstance {
                instance_id: id.into(),
                installation_id: LOCAL_PLUGIN_STREAM_INSTALLATION.into(),
                provider_id: "fixture-im".into(),
                external_account_id: account.clone(),
                generation: 1,
                realm: ChannelRealm::Personal,
                enabled: true,
                credential_handle: None,
            })?;
            let lease = ledger.acquire_channel_receiver(id, 1, "replay-fixture", 100, 60)?;
            let mut receiver = Receiver::default();
            receiver.record(
                br#"{"version":1,"type":"ready"}"#,
                scope,
                &lease,
                &ledger,
                101,
            )?;
            let event = serde_json::to_vec(&serde_json::json!({
                "version":1, "type":"event", "event":{
                    "kind":scope.kind, "conversation_id":if scope.account_direct {"direct-room"} else {"group-room"},
                    "sender_id":"fixture-sender", "event_id":"message-1","message_id":"message-1",
                    "text":if scope.account_direct {"fixture-private-secret"} else {"fixture group mention"}
                }
            }))?;
            let recorded = receiver
                .record(&event, scope, &lease, &ledger, 102)?
                .unwrap();
            let duplicate = receiver
                .record(&event, scope, &lease, &ledger, 103)?
                .unwrap();
            assert_eq!(duplicate.request_id, recorded.request_id);
            if id == "group-a" {
                ledger.finish_channel_inbox(
                    &lease,
                    103,
                    &recorded.event.external_event_id,
                    ChannelInboxOutcome::Completed,
                )?;
                first = Some(recorded.request_id);
            }
            sources.push(InboxScope {
                instance_id: id,
                provider: "fixture-im",
                account,
                kind: scope.kind,
                routes: &scope.routes,
            });
        }
        let summary = ledger.desktop_im_unread(&sources)?;
        assert!(summary.group && summary.direct);
        let rows = ledger.desktop_im_page(&sources, None, 50)?;
        assert_eq!(rows.len(), 3);
        let direct_row = rows.iter().find(|row| row.kind == "direct").unwrap();
        assert!(direct_row.preview.is_none());
        let wire = serde_json::to_string(&rows)?;
        assert!(!wire.contains("fixture-private-secret") && !wire.contains("fixture-sender"));
        assert_eq!(
            ledger
                .desktop_im_page(&sources, Some(rows[0].row_id), 50)?
                .len(),
            2
        );
        let request_id = first.unwrap();
        ledger.mark_desktop_im_read(&sources[0], &request_id)?;
        drop(ledger);
        let reopened = LocalRunLedger::new(path);
        let scoped = reopened.desktop_im_page(&sources[..3], None, 50)?;
        assert_eq!(scoped.len(), 2);
        assert!(
            !scoped
                .iter()
                .find(|row| row.kind == "group")
                .unwrap()
                .unread
        );
        let summary = reopened.desktop_im_unread(&sources[..3])?;
        assert!(!summary.group && summary.direct);
        assert!(reopened.desktop_im_unread(&sources[3..])?.group);
        assert!(reopened
            .desktop_im_source(&sources[3..], &request_id)?
            .is_none());
        let group = reopened.desktop_im_page(&sources[0..1], None, 50)?;
        assert_eq!(group[0].request_id, request_id);
        let wrong_routes = [crate::channels::stream::Route {
            conversation_id: "group-room".into(),
            sender_ids: vec!["different-sender".into()],
        }];
        let allowed_routes = [crate::channels::stream::Route {
            conversation_id: "group-room".into(),
            sender_ids: vec!["fixture-sender".into()],
        }];
        let scoped_group = |routes| InboxScope {
            instance_id: sources[0].instance_id,
            provider: sources[0].provider,
            account: sources[0].account.clone(),
            kind: sources[0].kind,
            routes,
        };
        assert!(reopened
            .desktop_im_source(&[scoped_group(&wrong_routes)], &request_id)?
            .is_none());
        assert!(reopened
            .desktop_im_source(&[scoped_group(&allowed_routes)], &request_id)?
            .is_some());
        Ok(())
    }
}
