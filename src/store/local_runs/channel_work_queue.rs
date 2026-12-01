//! Work recovery for the sole live receiver of a channel instance.

use std::error::Error;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::channel_records::{
    read_delivery, require_live_lease, ChannelDeliveryRecord, ChannelDeliveryState,
    ChannelInboxRecord, ChannelReceiverLease,
};
use super::LocalRunLedger;
use crate::channels::contracts::{inbound_request_id, require_identifier, InboundEvent};

type StoreResult<T> = Result<T, Box<dyn Error>>;
const MAX_WORK_PAGE: usize = 64;
pub(crate) const INDEX_FILES_DELIVERY_PREFIX: &str = "imindexfiles-";

pub(super) fn migrate(connection: &Connection) -> StoreResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_inbox_processing(
            instance_id TEXT NOT NULL,
            external_event_id TEXT NOT NULL,
            generation INTEGER NOT NULL CHECK(generation>0),
            outcome TEXT NOT NULL CHECK(outcome IN ('completed','ignored')),
            processed_at INTEGER NOT NULL CHECK(processed_at>=0),
            PRIMARY KEY(instance_id,external_event_id),
            FOREIGN KEY(instance_id,external_event_id)
                REFERENCES channel_inbox(instance_id,external_event_id)
         );
         CREATE INDEX IF NOT EXISTS idx_channel_inbox_generation
            ON channel_inbox(instance_id,json_extract(event_json,'$.generation'));
         CREATE INDEX IF NOT EXISTS idx_channel_delivery_source_part
            ON channel_deliveries(instance_id,json_extract(intent_json,'$.instance_generation'),
                json_extract(intent_json,'$.source_event_id'),json_extract(intent_json,'$.part_index'));",
    )?;
    Ok(())
}

pub(crate) struct PendingChannelInbox {
    pub(crate) rowid: i64,
    pub(crate) record: ChannelInboxRecord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChannelInboxOutcome {
    Completed,
    Ignored,
}

impl ChannelInboxOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Ignored => "ignored",
        }
    }
}

impl LocalRunLedger {
    /// Read pending inbox events under the current account fence. The cursor is
    /// local to one scan; begin a new scan without it to revisit unfinished work.
    pub(crate) fn pending_channel_inbox(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        after_rowid: Option<i64>,
        limit: usize,
    ) -> StoreResult<Vec<PendingChannelInbox>> {
        self.pending_channel_inbox_filtered(lease, now, after_rowid, limit, None)
    }

    /// Select one reserved control event independently of the oldest pending
    /// chat. The receiver can then advance one normal event in the same pass.
    pub(crate) fn pending_personal_turn_command(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> StoreResult<Option<PendingChannelInbox>> {
        Ok(self
            .pending_channel_inbox_filtered(lease, now, None, 1, Some("turn"))?
            .pop())
    }

    pub(crate) fn pending_personal_mission_answer(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> StoreResult<Option<PendingChannelInbox>> {
        Ok(self
            .pending_channel_inbox_filtered(lease, now, None, 1, Some("answer"))?
            .pop())
    }

    fn pending_channel_inbox_filtered(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        after_rowid: Option<i64>,
        limit: usize,
        control_kind: Option<&str>,
    ) -> StoreResult<Vec<PendingChannelInbox>> {
        let limit = page_limit(limit)?;
        let after_rowid = after_rowid.unwrap_or(0);
        if after_rowid < 0 {
            return Err("CHANNEL_INBOX_PAGE_CURSOR_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        require_live_lease(&transaction, lease, now)?;
        let records = {
            let mut statement = transaction.prepare(
                "WITH pending AS (
                    SELECT i.rowid,i.external_event_id,i.event_json,i.request_id,i.received_at,c.context_handle,
                           ltrim(json_extract(i.event_json,'$.text'),char(9,10,12,13,32)) AS command
                    FROM channel_inbox i
                    LEFT JOIN channel_inbox_processing p USING(instance_id,external_event_id)
                    LEFT JOIN channel_inbox_reply_contexts c USING(instance_id,external_event_id)
                    WHERE i.instance_id=?1 AND json_extract(i.event_json,'$.generation')=?2
                      AND i.rowid>?3 AND p.instance_id IS NULL
                 )
                 SELECT rowid,external_event_id,event_json,request_id,received_at,context_handle
                 FROM pending
                 WHERE ?5 IS NULL
                    OR (?5='answer' AND substr(command,1,7)='/answer'
                        AND (substr(command,8,1)='' OR instr(char(9,10,12,13,32),substr(command,8,1))>0))
                    OR (?5='turn' AND ((substr(command,1,5) IN ('/turn','/stop','/list')
                        AND (substr(command,6,1)='' OR instr(char(9,10,12,13,32),substr(command,6,1))>0))
                    OR (substr(command,1,8)='/context'
                        AND (substr(command,9,1)='' OR instr(char(9,10,12,13,32),substr(command,9,1))>0))
                    OR (substr(command,1,7) IN ('/switch','/resume')
                        AND (substr(command,8,1)='' OR instr(char(9,10,12,13,32),substr(command,8,1))>0))
                    OR (substr(command,1,4)='/new'
                        AND (substr(command,5,1)='' OR instr(char(9,10,12,13,32),substr(command,5,1))>0))))
                 ORDER BY rowid LIMIT ?4",
            )?;
            let rows = statement.query_map(
                params![
                    lease.instance_id,
                    lease.generation,
                    after_rowid,
                    limit,
                    control_kind
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                },
            )?;
            let mut records = Vec::new();
            for row in rows {
                let (rowid, source_id, json, request_id, received_at, reply_context_handle) = row?;
                records.push(PendingChannelInbox {
                    rowid,
                    record: ChannelInboxRecord {
                        event: parse_source(lease, &source_id, &json, &request_id)?,
                        request_id,
                        received_at,
                        reply_context_handle,
                    },
                });
            }
            records
        };
        transaction.commit()?;
        Ok(records)
    }

    /// Mark the exact source terminal after processing, with its reply intents
    /// already reserved if applicable. An identical replay writes nothing.
    pub(crate) fn finish_channel_inbox(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        source_event_id: &str,
        outcome: ChannelInboxOutcome,
    ) -> StoreResult<bool> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let written = finish_channel_inbox_on(&transaction, lease, now, source_event_id, outcome)?;
        transaction.commit()?;
        Ok(written)
    }

    pub(crate) fn channel_inbox_outcome(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        source_event_id: &str,
    ) -> StoreResult<Option<ChannelInboxOutcome>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        require_live_lease(&transaction, lease, now)?;
        let result = read_inbox_outcome(&transaction, lease, source_event_id)?;
        transaction.commit()?;
        Ok(result)
    }

    /// Ordinary replies wait for accepted predecessors. The explicit Weixin
    /// index export sends independently useful parts in submission order.
    /// A finished attempt with uncertain delivery cannot be submitted again.
    pub(crate) fn pending_channel_outbox(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        limit: usize,
    ) -> StoreResult<Vec<ChannelDeliveryRecord>> {
        let limit = page_limit(limit)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        require_live_lease(&transaction, lease, now)?;
        let candidates = {
            let mut statement = transaction.prepare(
                "SELECT d.delivery_id,d.client_message_id,i.external_event_id,i.event_json,i.request_id,
                        c.context_handle,json_extract(d.intent_json,'$.part_index')
                 FROM channel_deliveries d
                 JOIN channel_inbox i ON i.instance_id=d.instance_id
                   AND i.external_event_id=json_extract(d.intent_json,'$.source_event_id')
                 JOIN channel_inbox_processing p ON p.instance_id=i.instance_id
                   AND p.external_event_id=i.external_event_id
                 LEFT JOIN channel_inbox_reply_contexts c ON c.instance_id=i.instance_id
                   AND c.external_event_id=i.external_event_id
                 WHERE d.instance_id=?1 AND d.state='pending' AND p.outcome='completed' AND p.generation=?2
                   AND json_extract(i.event_json,'$.generation')=?2
                   AND json_extract(d.intent_json,'$.instance_generation')=?2
                   AND json_extract(d.intent_json,'$.part_index')=(
                       SELECT COUNT(DISTINCT json_extract(predecessor.intent_json,'$.part_index'))
                       FROM channel_deliveries predecessor
                       WHERE predecessor.instance_id=d.instance_id
                         AND (predecessor.state='accepted' OR (
                             ?4='weixin' AND d.delivery_id GLOB (?5 || '*')
                             AND predecessor.delivery_id GLOB (?5 || '*')
                             AND predecessor.state IN ('unknown','rejected')
                             AND predecessor.attempts>0
                         ))
                         AND json_extract(predecessor.intent_json,'$.instance_generation')=?2
                         AND json_extract(predecessor.intent_json,'$.source_event_id')=i.external_event_id
                         AND json_extract(predecessor.intent_json,'$.target')=json_extract(d.intent_json,'$.target')
                         AND json_extract(predecessor.intent_json,'$.part_index')>=0
                         AND json_extract(predecessor.intent_json,'$.part_index')<json_extract(d.intent_json,'$.part_index')
                   )
                 ORDER BY i.rowid,json_extract(d.intent_json,'$.part_index'),d.rowid LIMIT ?3",
            )?;
            let rows = statement.query_map(
                params![
                    lease.instance_id,
                    lease.generation,
                    limit,
                    lease.provider_id,
                    INDEX_FILES_DELIVERY_PREFIX
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, u32>(6)?,
                    ))
                },
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut records = Vec::with_capacity(candidates.len());
        for (id, client_id, source_id, json, request_id, reply_context, part_index) in candidates {
            let event = parse_source(lease, &source_id, &json, &request_id)?;
            let record = read_delivery(&transaction, &id)?.ok_or("CHANNEL_OUTBOX_NOT_FOUND")?;
            let intent = &record.intent;
            if record.state != ChannelDeliveryState::Pending
                || intent.delivery_id != id
                || intent.client_message_id != client_id
                || intent.source_event_id != source_id
                || intent.instance_generation != lease.generation
                || intent.part_index != part_index
                || intent.target.instance_id != event.instance_id
                || intent.target.external_conversation_id != event.external_conversation_id
                || intent.target.external_thread_id != event.external_thread_id
                || intent.target.external_recipient_id != event.external_sender_id
                || intent.sealed_context_handle != reply_context
            {
                return Err("CHANNEL_OUTBOX_SOURCE_MISMATCH".into());
            }
            records.push(record);
        }
        transaction.commit()?;
        Ok(records)
    }
}

pub(super) fn finish_channel_inbox_on(
    connection: &Connection,
    lease: &ChannelReceiverLease,
    now: i64,
    source_event_id: &str,
    outcome: ChannelInboxOutcome,
) -> StoreResult<bool> {
    require_live_lease(connection, lease, now)?;
    if let Some(previous) = read_inbox_outcome(connection, lease, source_event_id)? {
        if previous != outcome {
            return Err("CHANNEL_INBOX_PROCESSING_CONFLICT".into());
        }
        return Ok(false);
    }
    connection.execute(
        "INSERT INTO channel_inbox_processing(instance_id,external_event_id,generation,outcome,processed_at)
         VALUES(?1,?2,?3,?4,?5)",
        params![lease.instance_id, source_event_id, lease.generation, outcome.as_str(), now],
    )?;
    Ok(true)
}

pub(super) fn read_inbox_outcome(
    connection: &Connection,
    lease: &ChannelReceiverLease,
    source_event_id: &str,
) -> StoreResult<Option<ChannelInboxOutcome>> {
    require_identifier("SOURCE_EVENT_ID", source_event_id).map_err(std::io::Error::other)?;
    let (json, request_id, generation, outcome): (String, String, Option<u64>, Option<String>) =
        connection
            .query_row(
                "SELECT i.event_json,i.request_id,p.generation,p.outcome FROM channel_inbox i
                 LEFT JOIN channel_inbox_processing p USING(instance_id,external_event_id)
                 WHERE i.instance_id=?1 AND i.external_event_id=?2",
                params![lease.instance_id, source_event_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?
            .ok_or("CHANNEL_INBOX_SOURCE_NOT_FOUND")?;
    parse_source(lease, source_event_id, &json, &request_id)?;
    match (generation, outcome.as_deref()) {
        (None, None) => Ok(None),
        (Some(generation), Some(outcome)) if generation == lease.generation => match outcome {
            "completed" => Ok(Some(ChannelInboxOutcome::Completed)),
            "ignored" => Ok(Some(ChannelInboxOutcome::Ignored)),
            _ => Err("CHANNEL_INBOX_PROCESSING_CONFLICT".into()),
        },
        _ => Err("CHANNEL_INBOX_PROCESSING_CONFLICT".into()),
    }
}

fn page_limit(limit: usize) -> StoreResult<i64> {
    if !(1..=MAX_WORK_PAGE).contains(&limit) {
        return Err("CHANNEL_WORK_PAGE_LIMIT_INVALID".into());
    }
    Ok(limit as i64)
}

fn parse_source(
    lease: &ChannelReceiverLease,
    source_event_id: &str,
    json: &str,
    request_id: &str,
) -> StoreResult<InboundEvent> {
    let event: InboundEvent = serde_json::from_str(json)?;
    if event.instance_id != lease.instance_id
        || event.generation != lease.generation
        || event.external_event_id != source_event_id
        || inbound_request_id(&lease.instance_id, source_event_id).map_err(std::io::Error::other)?
            != request_id
    {
        return Err("CHANNEL_INBOX_SOURCE_MISMATCH".into());
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{
        ChannelInstance, ChannelRealm, ConversationKind, ReplyTarget, CHANNEL_PROTOCOL_VERSION,
    };
    use crate::store::local_runs::channel_records::{
        ChannelDeliveryIntent, ChannelDeliveryOutcome, ChannelIngressItem,
    };
    use std::path::PathBuf;

    const ACCOUNT: &str = "fixture-private-account";
    const INSTANCE: &str = "fixture-queue-instance";

    struct Fixture {
        root: PathBuf,
        ledger: LocalRunLedger,
        instance: ChannelInstance,
        lease: ChannelReceiverLease,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_provider("fixture-transport")
        }

        fn with_provider(provider: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("himind-channel-queue-{:x}", rand::random::<u128>()));
            let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
            let instance = ChannelInstance {
                instance_id: INSTANCE.into(),
                installation_id: "fixture-queue-installation".into(),
                provider_id: provider.into(),
                external_account_id: ACCOUNT.into(),
                realm: ChannelRealm::Personal,
                generation: 1,
                enabled: true,
                credential_handle: None,
            };
            ledger.register_channel_instance(&instance).unwrap();
            let lease = ledger
                .acquire_channel_receiver(INSTANCE, 1, "host-a", 100, 30)
                .unwrap();
            Self {
                root,
                ledger,
                instance,
                lease,
            }
        }

        fn inbox(&self, event_ids: &[&str]) {
            let items = event_ids
                .iter()
                .map(|id| {
                    ChannelIngressItem::EventWithReplyContext(
                        InboundEvent {
                            protocol_version: CHANNEL_PROTOCOL_VERSION,
                            instance_id: INSTANCE.into(),
                            generation: self.lease.generation,
                            external_event_id: (*id).into(),
                            external_conversation_id: "fixture-peer".into(),
                            external_thread_id: None,
                            external_sender_id: "fixture-sender".into(),
                            conversation_kind: ConversationKind::Direct,
                            text: "fixture message".into(),
                            attachment_handles: vec![],
                        },
                        "sealed-fixture-context".into(),
                    )
                })
                .collect::<Vec<_>>();
            self.ledger
                .commit_channel_ingress(&self.lease, None, "sealed-fixture-cursor", &items, 101)
                .unwrap();
        }

        fn part(&self, event_id: &str, part_index: u32) -> String {
            self.part_with_prefix(event_id, part_index, "fixture-")
        }

        fn part_with_prefix(&self, event_id: &str, part_index: u32, prefix: &str) -> String {
            let id = format!("{prefix}{event_id}-{part_index}");
            self.ledger
                .reserve_channel_delivery(&ChannelDeliveryIntent {
                    delivery_id: id.clone(),
                    client_message_id: format!("client-{id}"),
                    source_event_id: event_id.into(),
                    part_index,
                    instance_generation: self.lease.generation,
                    target: ReplyTarget {
                        instance_id: INSTANCE.into(),
                        external_conversation_id: "fixture-peer".into(),
                        external_thread_id: None,
                        external_recipient_id: "fixture-sender".into(),
                    },
                    text: "fixture response".into(),
                    attachment_handles: vec![],
                    sealed_context_handle: Some("sealed-fixture-context".into()),
                })
                .unwrap();
            id
        }

        fn pending_delivery_ids(&self) -> Vec<String> {
            self.ledger
                .pending_channel_outbox(&self.lease, 104, 32)
                .unwrap()
                .into_iter()
                .map(|record| record.intent.delivery_id)
                .collect()
        }

        fn delivery_result(&self, id: &str, outcome: ChannelDeliveryOutcome) {
            self.ledger
                .begin_channel_delivery(&self.lease, 104, id, 0)
                .unwrap();
            self.ledger
                .finish_channel_delivery(id, 1, &outcome, 104)
                .unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.root.starts_with(std::env::temp_dir()) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }
    }

    #[test]
    fn inbox_page_and_immutable_receipt_survive_reopen_and_reject_stale_lease() {
        let fixture = Fixture::new();
        fixture.inbox(&["event-z", "event-a", "event-b"]);
        let first = fixture
            .ledger
            .pending_channel_inbox(&fixture.lease, 102, None, 1)
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].record.event.external_event_id, "event-z");
        assert_eq!(
            first[0].record.reply_context_handle.as_deref(),
            Some("sealed-fixture-context")
        );
        let second = fixture
            .ledger
            .pending_channel_inbox(&fixture.lease, 102, Some(first[0].rowid), 1)
            .unwrap();
        assert_eq!(second[0].record.event.external_event_id, "event-a");
        assert!(fixture
            .ledger
            .finish_channel_inbox(&fixture.lease, 102, "event-z", ChannelInboxOutcome::Ignored)
            .unwrap());

        let reopened = LocalRunLedger::new(fixture.root.join("local-runs.sqlite3"));
        assert!(!reopened
            .finish_channel_inbox(&fixture.lease, 103, "event-z", ChannelInboxOutcome::Ignored)
            .unwrap());
        assert!(reopened
            .finish_channel_inbox(
                &fixture.lease,
                103,
                "event-z",
                ChannelInboxOutcome::Completed
            )
            .is_err());
        assert!(reopened
            .finish_channel_inbox(&fixture.lease, 103, "missing", ChannelInboxOutcome::Ignored)
            .is_err());
        let remaining = reopened
            .pending_channel_inbox(&fixture.lease, 103, None, 16)
            .unwrap();
        let ids = remaining
            .iter()
            .map(|item| item.record.event.external_event_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["event-a", "event-b"]);

        let takeover = reopened
            .acquire_channel_receiver(INSTANCE, 1, "host-b", 130, 30)
            .unwrap();
        assert!(reopened
            .pending_channel_inbox(&fixture.lease, 130, None, 16)
            .is_err());
        assert!(reopened
            .finish_channel_inbox(
                &fixture.lease,
                130,
                "event-b",
                ChannelInboxOutcome::Completed
            )
            .is_err());
        assert!(reopened
            .pending_channel_outbox(&fixture.lease, 130, 16)
            .is_err());
        assert_eq!(
            reopened
                .pending_channel_inbox(&takeover, 131, None, 16)
                .unwrap()
                .len(),
            2
        );

        let replacement = ChannelInstance {
            generation: 2,
            ..fixture.instance.clone()
        };
        reopened.update_channel_instance(1, &replacement).unwrap();
        let new_lease = reopened
            .acquire_channel_receiver(INSTANCE, 2, "host-b", 160, 30)
            .unwrap();
        assert!(reopened
            .pending_channel_inbox(&new_lease, 161, None, 16)
            .unwrap()
            .is_empty());
        assert!(reopened
            .finish_channel_inbox(&new_lease, 161, "event-b", ChannelInboxOutcome::Completed)
            .is_err());
    }

    #[test]
    fn completed_replies_follow_ingress_order_and_wait_for_accepted_predecessors() {
        let fixture = Fixture::new();
        fixture.inbox(&["source-z", "source-a", "source-gap", "source-ignored"]);
        let a1 = fixture.part("source-a", 1);
        let a0 = fixture.part("source-a", 0);
        let z2 = fixture.part("source-z", 2);
        let z1 = fixture.part("source-z", 1);
        let z0 = fixture.part("source-z", 0);
        fixture.part("source-gap", 1);
        fixture.part("source-ignored", 0);
        assert!(fixture.pending_delivery_ids().is_empty());
        for source in ["source-z", "source-a", "source-gap"] {
            fixture
                .ledger
                .finish_channel_inbox(&fixture.lease, 103, source, ChannelInboxOutcome::Completed)
                .unwrap();
        }
        fixture
            .ledger
            .finish_channel_inbox(
                &fixture.lease,
                103,
                "source-ignored",
                ChannelInboxOutcome::Ignored,
            )
            .unwrap();
        assert_eq!(fixture.pending_delivery_ids(), [z0.clone(), a0.clone()]);

        fixture.delivery_result(&z0, ChannelDeliveryOutcome::Accepted { receipt_id: None });
        assert_eq!(fixture.pending_delivery_ids(), [z1.clone(), a0.clone()]);
        fixture.delivery_result(
            &z1,
            ChannelDeliveryOutcome::Unknown {
                code: "FIXTURE_UNKNOWN".into(),
            },
        );
        fixture.delivery_result(
            &a0,
            ChannelDeliveryOutcome::Rejected {
                code: "FIXTURE_REJECTED".into(),
            },
        );
        assert!(fixture.pending_delivery_ids().is_empty());
        assert_eq!(
            fixture.ledger.channel_delivery(&z2).unwrap().unwrap().state,
            ChannelDeliveryState::Pending
        );
        assert_eq!(
            fixture.ledger.channel_delivery(&a1).unwrap().unwrap().state,
            ChannelDeliveryState::Pending
        );
    }

    #[test]
    fn weixin_index_files_continue_once_after_an_unconfirmed_summary() {
        let fixture = Fixture::with_provider("weixin");
        fixture.inbox(&["index-export"]);
        let [summary, csv, markdown] = [0, 1, 2].map(|part| {
            fixture.part_with_prefix("index-export", part, INDEX_FILES_DELIVERY_PREFIX)
        });
        fixture
            .ledger
            .finish_channel_inbox(
                &fixture.lease,
                103,
                "index-export",
                ChannelInboxOutcome::Completed,
            )
            .unwrap();
        assert_eq!(fixture.pending_delivery_ids(), [summary.clone()]);
        fixture
            .ledger
            .begin_channel_delivery(&fixture.lease, 104, &summary, 0)
            .unwrap();
        assert!(fixture.pending_delivery_ids().is_empty());
        fixture
            .ledger
            .finish_channel_delivery(
                &summary,
                1,
                &ChannelDeliveryOutcome::Unknown {
                    code: "WEIXIN_SEND_MISSING_STATUS".into(),
                },
                104,
            )
            .unwrap();
        assert_eq!(fixture.pending_delivery_ids(), [csv.clone()]);
        fixture.delivery_result(
            &csv,
            ChannelDeliveryOutcome::Rejected {
                code: "FIXTURE_UPLOAD_REJECTED".into(),
            },
        );
        assert_eq!(fixture.pending_delivery_ids(), [markdown.clone()]);
        fixture.delivery_result(
            &markdown,
            ChannelDeliveryOutcome::Accepted { receipt_id: None },
        );
        assert!(fixture.pending_delivery_ids().is_empty());
        let summary = fixture.ledger.channel_delivery(&summary).unwrap().unwrap();
        assert_eq!(summary.state, ChannelDeliveryState::Unknown);
        assert_eq!(summary.attempts, 1);
    }
}
