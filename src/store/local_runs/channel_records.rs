//! Durable channel transport facts. This module never calls an executor or sends a message.
use super::{
    personal_mission_request_store::{read_purpose_on, PersonalInboxPurpose},
    LocalRunLedger,
};
use crate::channels::contracts::{
    inbound_request_id, require_identifier, validate_realm, ChannelAction, ChannelInstance,
    ChannelRealm, ConversationKind, EndpointBinding, InboundEvent, ReplyTarget,
    CHANNEL_PROTOCOL_VERSION, LOCAL_PLUGIN_STREAM_INSTALLATION,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::error::Error;

#[path = "weixin_question_notice.rs"]
pub(crate) mod weixin_question_notice;
#[path = "weixin_result_notice.rs"]
pub(crate) mod weixin_result_notice;

type StoreResult<T> = Result<T, Box<dyn Error>>;
const MAX_BATCH_EVENTS: usize = 256;
const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
const MAX_EVENT_BYTES: usize = 256 * 1024;
const MAX_LEASE_SECONDS: i64 = 3600;
pub(super) const STREAM_METADATA_SCHEMA: &str =
    "CREATE TABLE IF NOT EXISTS channel_stream_metadata(
        instance_id TEXT NOT NULL, external_event_id TEXT NOT NULL,
        sender TEXT NOT NULL, quote_json TEXT,
        PRIMARY KEY(instance_id,external_event_id),
        FOREIGN KEY(instance_id,external_event_id)
            REFERENCES channel_inbox(instance_id,external_event_id) ON DELETE CASCADE
    );";
// octop-gateway (MIT), f7b419dc: channels/weixin/channel.py and
// constraints.py. The local account window survives receiver handoff.
const WEIXIN_SEND_LIMIT: u32 = 5;
const WEIXIN_SEND_WINDOW_SECONDS: i64 = 60;

/// Called only by the parent ledger's formal schema migration transaction.
pub(super) fn migrate(connection: &Connection) -> StoreResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_instances(
            instance_id TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            external_account_id TEXT NOT NULL,
            generation INTEGER NOT NULL CHECK(generation>0),
            record_json TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS channel_inbox(
            instance_id TEXT NOT NULL REFERENCES channel_instances(instance_id),
            external_event_id TEXT NOT NULL,
            request_id TEXT NOT NULL UNIQUE,
            fingerprint TEXT NOT NULL,
            event_json TEXT NOT NULL,
            received_at INTEGER NOT NULL,
            PRIMARY KEY(instance_id,external_event_id)
         );
         CREATE TABLE IF NOT EXISTS channel_skipped_events(
            instance_id TEXT NOT NULL REFERENCES channel_instances(instance_id),
            external_event_id TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            record_json TEXT NOT NULL,
            received_at INTEGER NOT NULL,
            PRIMARY KEY(instance_id,external_event_id)
         );
         CREATE TABLE IF NOT EXISTS channel_inbox_reply_contexts(
            instance_id TEXT NOT NULL,
            external_event_id TEXT NOT NULL,
            context_handle TEXT NOT NULL,
            PRIMARY KEY(instance_id,external_event_id),
            FOREIGN KEY(instance_id,external_event_id)
                REFERENCES channel_inbox(instance_id,external_event_id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS channel_stream_origins(
            instance_id TEXT NOT NULL,
            external_event_id TEXT NOT NULL,
            message_id TEXT NOT NULL,
            occurred_at_ms INTEGER,
            PRIMARY KEY(instance_id,external_event_id),
            FOREIGN KEY(instance_id,external_event_id)
                REFERENCES channel_inbox(instance_id,external_event_id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS channel_cursors(
            instance_id TEXT PRIMARY KEY REFERENCES channel_instances(instance_id),
            generation INTEGER NOT NULL CHECK(generation>0),
            revision INTEGER NOT NULL CHECK(revision>0),
            cursor_handle TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS channel_receiver_leases(
            provider_id TEXT NOT NULL,
            external_account_id TEXT NOT NULL,
            instance_id TEXT NOT NULL REFERENCES channel_instances(instance_id),
            generation INTEGER NOT NULL CHECK(generation>0),
            owner TEXT NOT NULL,
            fence INTEGER NOT NULL CHECK(fence>0),
            expires_at INTEGER NOT NULL,
            PRIMARY KEY(provider_id,external_account_id)
         );
         CREATE TABLE IF NOT EXISTS channel_deliveries(
            delivery_id TEXT PRIMARY KEY,
            instance_id TEXT NOT NULL REFERENCES channel_instances(instance_id),
            client_message_id TEXT NOT NULL,
            logical_key TEXT NOT NULL UNIQUE,
            fingerprint TEXT NOT NULL,
            intent_json TEXT NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('pending','sending','accepted','rejected','unknown')),
            attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0),
            platform_receipt_id TEXT,
            failure_code TEXT,
            UNIQUE(instance_id,client_message_id)
         );
         CREATE INDEX IF NOT EXISTS idx_channel_delivery_state
            ON channel_deliveries(instance_id,state,delivery_id);
         CREATE TABLE IF NOT EXISTS channel_weixin_send_slots(
            delivery_id TEXT NOT NULL REFERENCES channel_deliveries(delivery_id),
            attempt INTEGER NOT NULL CHECK(attempt>0),
            external_account_id TEXT NOT NULL,
            reserved_at INTEGER NOT NULL CHECK(reserved_at>=0),
            finished_at INTEGER CHECK(finished_at>=reserved_at),
            PRIMARY KEY(delivery_id,attempt)
         );
         CREATE INDEX IF NOT EXISTS idx_channel_weixin_send_slots_account
            ON channel_weixin_send_slots(external_account_id,finished_at);",
    )?;
    Ok(())
}

pub(super) fn backfill_weixin_send_slots(connection: &Connection) -> StoreResult<()> {
    // Legacy attempts have no submission timestamps. Keep up to one window
    // of that account's recorded usage without changing its delivery records.
    connection.execute(
        "WITH offsets(n) AS (VALUES(0),(1),(2),(3),(4)),
         recent AS (
            SELECT d.delivery_id, d.attempts-o.n AS attempt, i.external_account_id,
                   ROW_NUMBER() OVER (
                       PARTITION BY i.external_account_id ORDER BY d.rowid DESC,o.n
                   ) AS slot
            FROM channel_deliveries d
            JOIN channel_instances i ON i.instance_id=d.instance_id
            JOIN offsets o ON o.n<d.attempts
            WHERE i.provider_id='weixin'
         )
         INSERT OR IGNORE INTO channel_weixin_send_slots(
            delivery_id,attempt,external_account_id,reserved_at,finished_at
         )
         SELECT delivery_id,attempt,external_account_id,unixepoch(),unixepoch()
         FROM recent WHERE slot<=?1",
        params![WEIXIN_SEND_LIMIT],
    )?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelReceiverLease {
    pub provider_id: String,
    pub external_account_id: String,
    pub instance_id: String,
    pub generation: u64,
    pub owner: String,
    pub fence: u64,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelCursor {
    pub instance_id: String,
    pub generation: u64,
    pub revision: u64,
    /// Broker handle for the sealed platform cursor, never the cursor/token itself.
    pub cursor_handle: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChannelBatchResult {
    pub inserted: usize,
    pub skipped: usize,
    pub replayed: usize,
    pub cursor: ChannelCursor,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChannelSkippedKind {
    Unsupported,
    Ignored,
}

/// A durable receive disposition with no executable request or provider body.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelSkippedEvent {
    pub instance_id: String,
    pub generation: u64,
    pub external_event_id: String,
    pub kind: ChannelSkippedKind,
    pub reason_code: String,
    pub payload_fingerprint: String,
}

pub(crate) enum ChannelIngressItem {
    Event(InboundEvent),
    EventWithReplyContext(InboundEvent, String),
    Skipped(ChannelSkippedEvent),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelInboxRecord {
    pub event: InboundEvent,
    pub request_id: String,
    pub received_at: i64,
    pub reply_context_handle: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct StreamInboxEntry {
    pub request_id: String,
    pub conversation_id: String,
    pub sender_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sender: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<crate::channels::stream::StreamQuote>,
    pub message_id: String,
    pub occurred_at_ms: Option<i64>,
    pub received_at: i64,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelDeliveryIntent {
    pub delivery_id: String,
    pub client_message_id: String,
    pub source_event_id: String,
    pub part_index: u32,
    pub instance_generation: u64,
    pub target: ReplyTarget,
    pub text: String,
    pub attachment_handles: Vec<String>,
    /// The host broker seals any provider send-context token before reservation.
    pub sealed_context_handle: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChannelDeliveryState {
    Pending,
    Sending,
    Accepted,
    Rejected,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelDeliveryRecord {
    pub intent: ChannelDeliveryIntent,
    pub state: ChannelDeliveryState,
    pub attempts: u64,
    pub platform_receipt_id: Option<String>,
    pub failure_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChannelDeliveryOutcome {
    Accepted { receipt_id: Option<String> },
    Rejected { code: String },
    Unknown { code: String },
}

/// An authenticated host may terminally deny a frozen part without a platform attempt.
pub(super) enum ChannelDeliveryAuthorization {
    Submit,
    NoLongerAuthorized,
    WeixinPreflightDenied(WeixinPreflightDenial),
}

/// A known local cause before any Weixin submission. Codes contain no provider data.
#[derive(Clone, Copy)]
pub(crate) enum WeixinPreflightDenial {
    Context,
    Account,
    ClientSetup,
}

impl WeixinPreflightDenial {
    fn code(self) -> &'static str {
        match self {
            Self::Context => "WEIXIN_DELIVERY_CONTEXT_UNAVAILABLE",
            Self::Account => "WEIXIN_DELIVERY_ACCOUNT_UNAVAILABLE",
            Self::ClientSetup => "WEIXIN_DELIVERY_TRANSPORT_UNAVAILABLE",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeliveryLane {
    DirectReply,
    MissionQuestion,
    MissionResult,
}

fn delivery_lane(id: &str) -> DeliveryLane {
    if id.starts_with(weixin_question_notice::DELIVERY_PREFIX) {
        DeliveryLane::MissionQuestion
    } else if id.starts_with(weixin_result_notice::DELIVERY_PREFIX) {
        DeliveryLane::MissionResult
    } else {
        DeliveryLane::DirectReply
    }
}

pub(crate) const DELIVERY_POLICY_DENIAL: &str = "CHANNEL_DELIVERY_AUTHORIZATION_REVOKED";

impl LocalRunLedger {
    /// Exact replay is harmless; every different replacement needs the explicit CAS API.
    pub(crate) fn register_channel_instance(
        &self,
        instance: &ChannelInstance,
    ) -> StoreResult<bool> {
        validate_instance(instance)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(prior) = read_instance(&transaction, &instance.instance_id)? {
            if prior != *instance {
                return Err(invalid("CHANNEL_INSTANCE_ID_CONFLICT"));
            }
            transaction.commit()?;
            return Ok(false);
        }
        transaction.execute(
            "INSERT INTO channel_instances(instance_id,provider_id,external_account_id,generation,record_json)
             VALUES(?1,?2,?3,?4,?5)",
            params![instance.instance_id,instance.provider_id,instance.external_account_id,
                instance.generation,serde_json::to_string(instance)?],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    pub(crate) fn channel_instance(
        &self,
        instance_id: &str,
    ) -> StoreResult<Option<ChannelInstance>> {
        identifier("INSTANCE_ID", instance_id)?;
        read_instance(&self.connection()?, instance_id)
    }

    /// Account, installation and management ownership are immutable for an instance ID.
    pub(crate) fn update_channel_instance(
        &self,
        expected_generation: u64,
        replacement: &ChannelInstance,
    ) -> StoreResult<()> {
        validate_instance(replacement)?;
        positive(expected_generation, "CHANNEL_GENERATION_INVALID")?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior = read_instance(&transaction, &replacement.instance_id)?
            .ok_or_else(|| invalid("CHANNEL_INSTANCE_NOT_FOUND"))?;
        if prior.generation != expected_generation || replacement.generation <= expected_generation
        {
            return Err(invalid("CHANNEL_INSTANCE_STALE"));
        }
        if prior.provider_id != replacement.provider_id
            || prior.external_account_id != replacement.external_account_id
            || prior.installation_id != replacement.installation_id
            || prior.realm != replacement.realm
        {
            return Err(invalid("CHANNEL_INSTANCE_ACCOUNT_OR_OWNER_CONFLICT"));
        }
        transaction.execute(
            "UPDATE channel_instances SET generation=?2,record_json=?3 WHERE instance_id=?1 AND generation=?4",
            params![replacement.instance_id,replacement.generation,serde_json::to_string(replacement)?,expected_generation],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn acquire_channel_receiver(
        &self,
        instance_id: &str,
        generation: u64,
        owner: &str,
        now: i64,
        ttl_seconds: i64,
    ) -> StoreResult<ChannelReceiverLease> {
        identifier("LEASE_OWNER", owner)?;
        let expires_at = lease_expiry(now, ttl_seconds)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let instance = live_instance(&transaction, instance_id, generation)?;
        let slot = receiver_account_slot(&instance);
        let existing = read_lease(&transaction, &instance, &slot)?;
        if existing
            .as_ref()
            .is_some_and(|lease| lease.expires_at > now)
        {
            return Err(invalid("CHANNEL_RECEIVER_LEASE_BUSY"));
        }
        let fence = existing
            .map_or(Some(1), |lease| lease.fence.checked_add(1))
            .ok_or_else(|| invalid("CHANNEL_LEASE_FENCE_EXHAUSTED"))?;
        positive(fence, "CHANNEL_LEASE_FENCE_EXHAUSTED")?;
        let lease = ChannelReceiverLease {
            provider_id: instance.provider_id,
            external_account_id: instance.external_account_id,
            instance_id: instance.instance_id,
            generation,
            owner: owner.into(),
            fence,
            expires_at,
        };
        transaction.execute(
            "INSERT INTO channel_receiver_leases(provider_id,external_account_id,instance_id,generation,owner,fence,expires_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(provider_id,external_account_id) DO UPDATE SET instance_id=excluded.instance_id,
             generation=excluded.generation,owner=excluded.owner,fence=excluded.fence,expires_at=excluded.expires_at",
            params![lease.provider_id,slot,lease.instance_id,lease.generation,
                lease.owner,lease.fence,lease.expires_at],
        )?;
        transaction.commit()?;
        Ok(lease)
    }

    pub(crate) fn renew_channel_receiver(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        ttl_seconds: i64,
    ) -> StoreResult<ChannelReceiverLease> {
        let expires_at = lease_expiry(now, ttl_seconds)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let slot = require_live_lease(&transaction, lease, now)?;
        if expires_at <= lease.expires_at {
            return Err(invalid("CHANNEL_LEASE_RENEWAL_NOT_LATER"));
        }
        transaction.execute(
            "UPDATE channel_receiver_leases SET expires_at=?3 WHERE provider_id=?1 AND external_account_id=?2",
            params![lease.provider_id,slot,expires_at],
        )?;
        transaction.commit()?;
        let mut renewed = lease.clone();
        renewed.expires_at = expires_at;
        Ok(renewed)
    }

    /// Recheck a receiver snapshot immediately before an external transport call.
    pub(crate) fn validate_channel_receiver(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> StoreResult<()> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        require_live_lease(&transaction, lease, now)?;
        transaction.commit()?;
        Ok(())
    }

    /// Preserve the fence row; deleting it would allow an old receiver token to become valid again.
    pub(crate) fn release_channel_receiver(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> StoreResult<bool> {
        if now < 0 {
            return Err(invalid("CHANNEL_CLOCK_INVALID"));
        }
        let connection = self.connection()?;
        let Some(instance) = read_instance(&connection, &lease.instance_id)? else {
            return Ok(false);
        };
        if instance.provider_id != lease.provider_id
            || instance.external_account_id != lease.external_account_id
        {
            return Ok(false);
        }
        let changed = connection.execute(
            "UPDATE channel_receiver_leases SET expires_at=?7 WHERE provider_id=?1 AND external_account_id=?2
             AND instance_id=?3 AND generation=?4 AND owner=?5 AND fence=?6 AND expires_at>?7
             AND expires_at=?8",
            params![lease.provider_id,receiver_account_slot(&instance),lease.instance_id,lease.generation,
                lease.owner,lease.fence,now,lease.expires_at],
        )?;
        Ok(changed == 1)
    }

    pub(crate) fn channel_cursor(&self, instance_id: &str) -> StoreResult<Option<ChannelCursor>> {
        identifier("INSTANCE_ID", instance_id)?;
        read_cursor(&self.connection()?, instance_id)
    }

    /// Text-only callers use the same ingress transaction and identity checks.
    pub(crate) fn commit_channel_batch(
        &self,
        lease: &ChannelReceiverLease,
        expected_cursor: Option<&ChannelCursor>,
        next_cursor_handle: &str,
        events: &[InboundEvent],
        now: i64,
    ) -> StoreResult<ChannelBatchResult> {
        if events.len() > MAX_BATCH_EVENTS {
            return Err(invalid("CHANNEL_BATCH_TOO_LARGE"));
        }
        let items: Vec<_> = events
            .iter()
            .cloned()
            .map(ChannelIngressItem::Event)
            .collect();
        self.commit_channel_ingress(lease, expected_cursor, next_cursor_handle, &items, now)
    }

    /// Check a batch before the caller seals candidate values. The writer repeats
    /// every check because the lease, cursor and IDs can change after this read.
    /// The returned flags mark rows that are already represented in this snapshot.
    pub(crate) fn preflight_channel_ingress(
        &self,
        lease: &ChannelReceiverLease,
        expected_cursor: Option<&ChannelCursor>,
        items: &[ChannelIngressItem],
        now: i64,
    ) -> StoreResult<Vec<bool>> {
        let rows = prepare_ingress(lease, items)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let (_, already_present) =
            validate_ingress_snapshot(&transaction, lease, expected_cursor, &rows, now)?;
        transaction.commit()?;
        Ok(already_present)
    }

    /// The inbox, skipped dispositions and sealed cursor become visible together.
    pub(crate) fn commit_channel_ingress(
        &self,
        lease: &ChannelReceiverLease,
        expected_cursor: Option<&ChannelCursor>,
        next_cursor_handle: &str,
        items: &[ChannelIngressItem],
        now: i64,
    ) -> StoreResult<ChannelBatchResult> {
        self.write_channel_ingress(lease, expected_cursor, next_cursor_handle, items, None, now)
    }

    pub(crate) fn commit_active_channel_ingress(
        &self,
        lease: &ChannelReceiverLease,
        expected_cursor: Option<&ChannelCursor>,
        next_cursor_handle: &str,
        items: &[ChannelIngressItem],
        endpoint: &EndpointBinding,
        now: i64,
    ) -> StoreResult<ChannelBatchResult> {
        self.write_channel_ingress(
            lease,
            expected_cursor,
            next_cursor_handle,
            items,
            Some(endpoint),
            now,
        )
    }

    /// A supervised push stream has no resume token. Keep the same durable
    /// inbox and receiver fence without inventing a transport cursor.
    pub(crate) fn commit_channel_stream_event(
        &self,
        lease: &ChannelReceiverLease,
        observed: crate::channels::stream::ObservedMessage,
        now: i64,
    ) -> StoreResult<ChannelInboxRecord> {
        let (event, message_id, occurred_at_ms, sender, quote) = observed.into_parts();
        validate_event(&event, lease)?;
        let serialized = serde_json::to_string(&event)?;
        if serialized.len() > MAX_EVENT_BYTES {
            return Err(invalid("CHANNEL_BATCH_TOO_LARGE"));
        }
        let event_id = &event.external_event_id;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&transaction, lease, now)?;
        let existing: Option<String> = transaction.query_row(
            "SELECT fingerprint FROM channel_inbox WHERE instance_id=?1 AND external_event_id=?2",
            params![lease.instance_id, event_id],
            |row| row.get(0),
        ).optional()?;
        let fingerprint = event_fingerprint(&event)?;
        if let Some(previous) = existing {
            let same_origin: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM channel_stream_origins WHERE instance_id=?1 AND external_event_id=?2 AND message_id=?3)",
                params![lease.instance_id, event_id, message_id],
                |row| row.get(0),
            )?;
            if previous != fingerprint || !same_origin {
                return Err(invalid("CHANNEL_EVENT_ID_CONFLICT"));
            }
        } else {
            let skipped: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM channel_skipped_events WHERE instance_id=?1 AND external_event_id=?2)",
                params![lease.instance_id, event_id],
                |row| row.get(0),
            )?;
            if skipped {
                return Err(invalid("CHANNEL_EVENT_ID_CONFLICT"));
            }
            let request_id =
                inbound_request_id(&event.instance_id, event_id).map_err(std::io::Error::other)?;
            transaction.execute(
                "INSERT INTO channel_inbox(instance_id,external_event_id,request_id,fingerprint,event_json,received_at)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                params![lease.instance_id, event_id, request_id, fingerprint, serialized, now],
            )?;
            transaction.execute(
                "INSERT INTO channel_stream_origins(instance_id,external_event_id,message_id,occurred_at_ms)
                 VALUES(?1,?2,?3,?4)",
                params![lease.instance_id, event_id, message_id, occurred_at_ms],
            )?;
            if !sender.is_empty() || quote.is_some() {
                transaction.execute(
                    "INSERT INTO channel_stream_metadata(instance_id,external_event_id,sender,quote_json)
                     VALUES(?1,?2,?3,?4)",
                    params![lease.instance_id, event_id, sender, quote.as_ref().map(serde_json::to_string).transpose()?],
                )?;
            }
        }
        let row = read_inbox_record(&transaction, &lease.instance_id, event_id)?
            .ok_or_else(|| invalid("CHANNEL_STREAM_WRITE_MISSING"))?;
        transaction.commit()?;
        Ok(row)
    }

    fn write_channel_ingress(
        &self,
        lease: &ChannelReceiverLease,
        expected_cursor: Option<&ChannelCursor>,
        next_cursor_handle: &str,
        items: &[ChannelIngressItem],
        endpoint: Option<&EndpointBinding>,
        now: i64,
    ) -> StoreResult<ChannelBatchResult> {
        opaque_handle(next_cursor_handle)?;
        let rows = prepare_ingress(lease, items)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (revision, replay_flags) =
            validate_ingress_snapshot(&transaction, lease, expected_cursor, &rows, now)?;
        if let Some(endpoint) = endpoint {
            validate_ingress_endpoint(&transaction, lease, endpoint, items, now)?;
        }
        let mut inserted = 0;
        let mut skipped = 0;
        let mut replayed = 0;
        for (row, replay) in rows.iter().zip(replay_flags) {
            if replay {
                replayed += 1;
            } else if let Some(request_id) = &row.request_id {
                transaction.execute(
                    "INSERT INTO channel_inbox(instance_id,external_event_id,request_id,fingerprint,event_json,received_at)
                     VALUES(?1,?2,?3,?4,?5,?6)",
                    params![lease.instance_id,row.event_id,request_id,row.fingerprint,row.json,now],
                )?;
                if let Some(handle) = row.reply_context_handle {
                    transaction.execute(
                        "INSERT INTO channel_inbox_reply_contexts(instance_id,external_event_id,context_handle)
                         VALUES(?1,?2,?3)",
                        params![lease.instance_id, row.event_id, handle],
                    )?;
                }
                inserted += 1;
            } else {
                transaction.execute(
                    "INSERT INTO channel_skipped_events(instance_id,external_event_id,fingerprint,record_json,received_at)
                     VALUES(?1,?2,?3,?4,?5)",
                    params![lease.instance_id,row.event_id,row.fingerprint,row.json,now],
                )?;
                skipped += 1;
            }
        }
        let cursor = ChannelCursor {
            instance_id: lease.instance_id.clone(),
            generation: lease.generation,
            revision,
            cursor_handle: next_cursor_handle.into(),
        };
        transaction.execute(
            "INSERT INTO channel_cursors(instance_id,generation,revision,cursor_handle) VALUES(?1,?2,?3,?4)
             ON CONFLICT(instance_id) DO UPDATE SET generation=excluded.generation,revision=excluded.revision,cursor_handle=excluded.cursor_handle",
            params![cursor.instance_id,cursor.generation,cursor.revision,cursor.cursor_handle],
        )?;
        transaction.commit()?;
        Ok(ChannelBatchResult {
            inserted,
            skipped,
            replayed,
            cursor,
        })
    }

    pub(crate) fn channel_skipped_event(
        &self,
        instance_id: &str,
        external_event_id: &str,
    ) -> StoreResult<Option<ChannelSkippedEvent>> {
        identifier("INSTANCE_ID", instance_id)?;
        identifier("EVENT_ID", external_event_id)?;
        let json: Option<String> = self.connection()?.query_row(
            "SELECT record_json FROM channel_skipped_events WHERE instance_id=?1 AND external_event_id=?2",
            params![instance_id,external_event_id], |row| row.get(0),
        ).optional()?;
        json.map(|json| Ok(serde_json::from_str(&json)?))
            .transpose()
    }

    pub(crate) fn channel_inbox_record(
        &self,
        instance_id: &str,
        external_event_id: &str,
    ) -> StoreResult<Option<ChannelInboxRecord>> {
        identifier("INSTANCE_ID", instance_id)?;
        identifier("EVENT_ID", external_event_id)?;
        read_inbox_record(&self.connection()?, instance_id, external_event_id)
    }

    #[cfg(test)]
    pub(crate) fn channel_stream_origin(
        &self,
        instance_id: &str,
        event_id: &str,
    ) -> StoreResult<Option<(String, Option<i64>)>> {
        Ok(self.connection()?.query_row(
            "SELECT message_id, occurred_at_ms FROM channel_stream_origins WHERE instance_id=?1 AND external_event_id=?2",
            params![instance_id, event_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?)
    }

    pub(crate) fn list_channel_stream_entries(
        &self,
        instance_id: &str,
        scope: &crate::channels::stream::Scope,
        limit: usize,
    ) -> StoreResult<Vec<StreamInboxEntry>> {
        self.read_stream_entries(instance_id, scope, limit, None)
    }

    pub(crate) fn channel_stream_context(
        &self,
        instance_id: &str,
        scope: &crate::channels::stream::Scope,
        message: &StreamInboxEntry,
        approved_at: i64,
        limit: usize,
    ) -> StoreResult<Vec<StreamInboxEntry>> {
        let mut history =
            self.read_stream_entries(instance_id, scope, limit, Some((message, approved_at)))?;
        history.reverse();
        Ok(history)
    }

    fn read_stream_entries(
        &self,
        instance_id: &str,
        scope: &crate::channels::stream::Scope,
        limit: usize,
        before: Option<(&StreamInboxEntry, i64)>,
    ) -> StoreResult<Vec<StreamInboxEntry>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT i.event_json,i.request_id,i.received_at,o.message_id,o.occurred_at_ms,coalesce(m.sender,''),m.quote_json
             FROM channel_inbox i JOIN channel_stream_origins o USING(instance_id,external_event_id)
             LEFT JOIN channel_stream_metadata m USING(instance_id,external_event_id)
             WHERE i.instance_id=?1 AND (?2 IS NULL OR (
                json_extract(i.event_json,'$.external_conversation_id')=?2
                AND i.rowid < (SELECT rowid FROM channel_inbox WHERE request_id=?3)
                AND o.occurred_at_ms BETWEEN ?4 - 86400000 AND ?4
                AND i.received_at >= ?5
                AND o.occurred_at_ms >= ?5 * 1000
             ))
             ORDER BY i.received_at DESC,i.rowid DESC",
        )?;
        let mut rows = statement.query(params![
            instance_id,
            before.map(|(m, _)| m.conversation_id.as_str()),
            before.map(|(m, _)| m.request_id.as_str()),
            before.and_then(|(m, _)| m.occurred_at_ms),
            before.map(|(_, approved_at)| approved_at)
        ])?;
        let mut entries = Vec::new();
        while entries.len() < limit {
            let Some(row) = rows.next()? else { break };
            let raw: String = row.get(0)?;
            let event: InboundEvent = serde_json::from_str(&raw)?;
            if event.conversation_kind != scope.kind
                || !scope.allows(&event.external_conversation_id, &event.external_sender_id)
            {
                continue;
            }
            entries.push(StreamInboxEntry {
                request_id: row.get(1)?,
                conversation_id: event.external_conversation_id,
                sender_id: event.external_sender_id,
                sender: row.get(5)?,
                quote: row
                    .get::<_, Option<String>>(6)?
                    .map(|raw| serde_json::from_str(&raw))
                    .transpose()?,
                received_at: row.get(2)?,
                message_id: row.get(3)?,
                occurred_at_ms: row.get(4)?,
                text: event.text,
            });
        }
        Ok(entries)
    }

    pub(crate) fn channel_stream_entry(
        &self,
        instance_id: &str,
        request_id: &str,
    ) -> StoreResult<Option<(ConversationKind, StreamInboxEntry)>> {
        let record = self
            .connection()?
            .query_row(
                "SELECT i.event_json,i.received_at,o.message_id,o.occurred_at_ms,coalesce(m.sender,''),m.quote_json
             FROM channel_inbox i JOIN channel_stream_origins o USING(instance_id,external_event_id)
             LEFT JOIN channel_stream_metadata m USING(instance_id,external_event_id)
             WHERE i.instance_id=?1 AND i.request_id=?2",
                params![instance_id, request_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((raw, received_at, message_id, occurred_at_ms, sender, quote)) = record else {
            return Ok(None);
        };
        let event: InboundEvent = serde_json::from_str(&raw)?;
        Ok(Some((
            event.conversation_kind,
            StreamInboxEntry {
                request_id: request_id.to_owned(),
                conversation_id: event.external_conversation_id,
                sender_id: event.external_sender_id,
                sender,
                quote: quote.map(|raw| serde_json::from_str(&raw)).transpose()?,
                received_at,
                message_id,
                occurred_at_ms,
                text: event.text,
            },
        )))
    }

    /// Reserve once. Outbound failures never create another model or Mission request.
    pub(crate) fn reserve_channel_delivery(
        &self,
        intent: &ChannelDeliveryIntent,
    ) -> StoreResult<(bool, ChannelDeliveryRecord)> {
        self.reserve_channel_delivery_for(intent, DeliveryLane::DirectReply)
    }

    fn reserve_channel_delivery_for(
        &self,
        intent: &ChannelDeliveryIntent,
        lane: DeliveryLane,
    ) -> StoreResult<(bool, ChannelDeliveryRecord)> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let reserved = Self::reserve_channel_delivery_on(&transaction, intent, lane)?;
        transaction.commit()?;
        Ok(reserved)
    }

    fn reserve_channel_delivery_on(
        transaction: &Transaction<'_>,
        intent: &ChannelDeliveryIntent,
        lane: DeliveryLane,
    ) -> StoreResult<(bool, ChannelDeliveryRecord)> {
        if delivery_lane(&intent.delivery_id) != lane {
            return Err(invalid("CHANNEL_DELIVERY_LANE_MISMATCH"));
        }
        validate_delivery(intent)?;
        let json = serde_json::to_string(intent)?;
        let fingerprint = sha256(json.as_bytes());
        let logical_key = sha256(&serde_json::to_vec(&(
            &intent.source_event_id,
            intent.part_index,
            &intent.target,
        ))?);
        live_instance(
            transaction,
            &intent.target.instance_id,
            intent.instance_generation,
        )?;
        let existing: Option<(String, String)> = transaction
            .query_row(
                "SELECT delivery_id,fingerprint FROM channel_deliveries WHERE delivery_id=?1
             OR (instance_id=?2 AND client_message_id=?3) OR logical_key=?4",
                params![
                    intent.delivery_id,
                    intent.target.instance_id,
                    intent.client_message_id,
                    logical_key
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((id, prior_fingerprint)) = existing {
            if id != intent.delivery_id || prior_fingerprint != fingerprint {
                return Err(invalid("CHANNEL_DELIVERY_ID_CONFLICT"));
            }
            let record = read_delivery(transaction, &id)?
                .ok_or_else(|| invalid("CHANNEL_DELIVERY_NOT_FOUND"))?;
            return Ok((false, record));
        }
        transaction.execute(
            "INSERT INTO channel_deliveries(delivery_id,instance_id,client_message_id,logical_key,fingerprint,intent_json,state,attempts)
             VALUES(?1,?2,?3,?4,?5,?6,'pending',0)",
            params![intent.delivery_id,intent.target.instance_id,intent.client_message_id,logical_key,fingerprint,json],
        )?;
        let record = read_delivery(transaction, &intent.delivery_id)?
            .ok_or_else(|| invalid("CHANNEL_DELIVERY_NOT_FOUND"))?;
        Ok((true, record))
    }

    pub(crate) fn channel_delivery(
        &self,
        delivery_id: &str,
    ) -> StoreResult<Option<ChannelDeliveryRecord>> {
        identifier("DELIVERY_ID", delivery_id)?;
        read_delivery(&self.connection()?, delivery_id)
    }

    pub(crate) fn begin_channel_delivery(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        delivery_id: &str,
        expected_attempt: u64,
    ) -> StoreResult<ChannelDeliveryRecord> {
        self.begin_channel_delivery_checked(lease, now, delivery_id, expected_attempt, |tx, row| {
            let request_id = inbound_request_id(&lease.instance_id, &row.intent.source_event_id)?;
            if row
                .intent
                .delivery_id
                .starts_with(super::personal_turn_control_reply::DELIVERY_PREFIX)
            {
                return Err(invalid("CHANNEL_TURN_DELIVERY_REQUIRES_AUTHORIZATION"));
            }
            if read_purpose_on(tx, &request_id)? == Some(PersonalInboxPurpose::MissionQuery) {
                return Err(invalid(
                    "CHANNEL_MISSION_QUERY_DELIVERY_REQUIRES_AUTHORIZATION",
                ));
            }
            Ok(ChannelDeliveryAuthorization::Submit)
        })
    }

    /// Authorize a host-owned payload at the same ledger boundary that claims it.
    pub(super) fn begin_channel_delivery_checked(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        delivery_id: &str,
        expected_attempt: u64,
        authorize: impl FnOnce(
            &Transaction<'_>,
            &ChannelDeliveryRecord,
        ) -> StoreResult<ChannelDeliveryAuthorization>,
    ) -> StoreResult<ChannelDeliveryRecord> {
        self.begin_channel_delivery_for(
            lease,
            now,
            delivery_id,
            expected_attempt,
            DeliveryLane::DirectReply,
            authorize,
        )
    }

    fn begin_host_notice_delivery(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        pending: &ChannelDeliveryRecord,
        authorized: bool,
        lane: DeliveryLane,
    ) -> StoreResult<ChannelDeliveryRecord> {
        self.begin_channel_delivery_for(
            lease,
            now,
            &pending.intent.delivery_id,
            pending.attempts,
            lane,
            |_, record| {
                Ok(
                    if authorized && record.intent == pending.intent && record.attempts == 0 {
                        ChannelDeliveryAuthorization::Submit
                    } else {
                        ChannelDeliveryAuthorization::NoLongerAuthorized
                    },
                )
            },
        )
    }

    pub(crate) fn begin_weixin_result_delivery(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        pending: &ChannelDeliveryRecord,
        authorized: bool,
    ) -> StoreResult<ChannelDeliveryRecord> {
        self.begin_host_notice_delivery(
            lease,
            now,
            pending,
            authorized,
            DeliveryLane::MissionResult,
        )
    }

    fn pending_host_notice_delivery(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        prefix: &str,
    ) -> StoreResult<Option<ChannelDeliveryRecord>> {
        let mut cx = self.connection()?;
        let tx = cx.transaction()?;
        require_live_lease(&tx, lease, now)?;
        let id: Option<String> = tx
            .query_row(
                "SELECT delivery_id FROM channel_deliveries
             WHERE instance_id=?1 AND state='pending'
               AND json_extract(intent_json,'$.instance_generation')=?2
               AND substr(delivery_id,1,length(?3))=?3 ORDER BY rowid LIMIT 1",
                params![lease.instance_id, lease.generation, prefix],
                |row| row.get(0),
            )
            .optional()?;
        let value = id.map(|id| read_delivery(&tx, &id)).transpose()?.flatten();
        tx.commit()?;
        Ok(value)
    }

    fn begin_channel_delivery_for(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        delivery_id: &str,
        expected_attempt: u64,
        lane: DeliveryLane,
        authorize: impl FnOnce(
            &Transaction<'_>,
            &ChannelDeliveryRecord,
        ) -> StoreResult<ChannelDeliveryAuthorization>,
    ) -> StoreResult<ChannelDeliveryRecord> {
        identifier("DELIVERY_ID", delivery_id)?;
        if delivery_lane(delivery_id) != lane {
            return Err(invalid("CHANNEL_DELIVERY_LANE_MISMATCH"));
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&transaction, lease, now)?;
        let record = read_delivery(&transaction, delivery_id)?
            .ok_or_else(|| invalid("CHANNEL_DELIVERY_NOT_FOUND"))?;
        if record.state != ChannelDeliveryState::Pending || record.attempts != expected_attempt {
            return Err(invalid("CHANNEL_DELIVERY_STATE_CONFLICT"));
        }
        if record.intent.target.instance_id != lease.instance_id
            || record.intent.instance_generation != lease.generation
        {
            return Err(invalid("CHANNEL_DELIVERY_LEASE_MISMATCH"));
        }
        let rejection = match authorize(&transaction, &record)? {
            ChannelDeliveryAuthorization::Submit => None,
            ChannelDeliveryAuthorization::NoLongerAuthorized => Some(DELIVERY_POLICY_DENIAL),
            ChannelDeliveryAuthorization::WeixinPreflightDenied(denial) => Some(denial.code()),
        };
        if let Some(code) = rejection {
            let changed = transaction.execute(
                "UPDATE channel_deliveries SET state='rejected',platform_receipt_id=NULL,failure_code=?3
                 WHERE delivery_id=?1 AND state='pending' AND attempts=?2",
                params![delivery_id, expected_attempt, code],
            )?;
            if changed != 1 {
                return Err(invalid("CHANNEL_DELIVERY_STATE_CONFLICT"));
            }
            let result = read_delivery(&transaction, delivery_id)?
                .ok_or_else(|| invalid("CHANNEL_DELIVERY_NOT_FOUND"))?;
            transaction.commit()?;
            return Ok(result);
        }
        let attempt = expected_attempt
            .checked_add(1)
            .ok_or_else(|| invalid("CHANNEL_DELIVERY_ATTEMPT_EXHAUSTED"))?;
        positive(attempt, "CHANNEL_DELIVERY_ATTEMPT_EXHAUSTED")?;
        if lease.provider_id == "weixin"
            && !reserve_weixin_send_slot(&transaction, lease, now, delivery_id, attempt)?
        {
            // The worker can continue polling. No provider attempt was started.
            transaction.commit()?;
            return Ok(record);
        }
        transaction.execute(
            "UPDATE channel_deliveries SET state='sending',attempts=?2,platform_receipt_id=NULL,failure_code=NULL
             WHERE delivery_id=?1 AND state='pending' AND attempts=?3",
            params![delivery_id,attempt,expected_attempt],
        )?;
        let result = read_delivery(&transaction, delivery_id)?
            .ok_or_else(|| invalid("CHANNEL_DELIVERY_NOT_FOUND"))?;
        transaction.commit()?;
        Ok(result)
    }

    /// Drop an immutable pending part from the send queue without consuming a
    /// submission attempt. The same lease, generation and record fence as a
    /// normal claim prevents an old worker from settling a replaced attempt.
    pub(crate) fn reject_weixin_delivery_preflight(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        intent: &ChannelDeliveryIntent,
        expected_attempt: u64,
        denial: WeixinPreflightDenial,
    ) -> StoreResult<ChannelDeliveryRecord> {
        if lease.provider_id != "weixin" {
            return Err(invalid("CHANNEL_DELIVERY_LEASE_MISMATCH"));
        }
        self.begin_channel_delivery_for(
            lease,
            now,
            &intent.delivery_id,
            expected_attempt,
            delivery_lane(&intent.delivery_id),
            |tx, record| {
                let instance = live_instance(tx, &lease.instance_id, lease.generation)?;
                if instance.realm != ChannelRealm::Personal || record.intent != *intent {
                    return Err(invalid("CHANNEL_DELIVERY_STATE_CONFLICT"));
                }
                Ok(ChannelDeliveryAuthorization::WeixinPreflightDenied(denial))
            },
        )
    }

    pub(crate) fn finish_channel_delivery(
        &self,
        delivery_id: &str,
        attempt: u64,
        outcome: &ChannelDeliveryOutcome,
        finished_at: i64,
    ) -> StoreResult<ChannelDeliveryRecord> {
        identifier("DELIVERY_ID", delivery_id)?;
        positive(attempt, "CHANNEL_DELIVERY_ATTEMPT_INVALID")?;
        let (state, receipt, code) = match outcome {
            ChannelDeliveryOutcome::Accepted { receipt_id } => {
                if let Some(receipt) = receipt_id {
                    identifier("RECEIPT_ID", receipt)?;
                }
                ("accepted", receipt_id.as_deref(), None)
            }
            ChannelDeliveryOutcome::Rejected { code } => {
                failure_code(code)?;
                ("rejected", None, Some(code.as_str()))
            }
            ChannelDeliveryOutcome::Unknown { code } => {
                failure_code(code)?;
                ("unknown", None, Some(code.as_str()))
            }
        };
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE channel_deliveries SET state=?3,platform_receipt_id=?4,failure_code=?5
             WHERE delivery_id=?1 AND attempts=?2 AND state='sending'",
            params![delivery_id, attempt, state, receipt, code],
        )?;
        if changed != 1 {
            return Err(invalid("CHANNEL_DELIVERY_STATE_CONFLICT"));
        }
        transaction.execute(
            "UPDATE channel_weixin_send_slots SET finished_at=MAX(reserved_at,?3)
             WHERE delivery_id=?1 AND attempt=?2 AND finished_at IS NULL",
            params![delivery_id, attempt, finished_at],
        )?;
        let record = read_delivery(&transaction, delivery_id)?
            .ok_or_else(|| invalid("CHANNEL_DELIVERY_NOT_FOUND"))?;
        transaction.commit()?;
        Ok(record)
    }

    /// Only a known rejection is eligible, and only after an explicit host retry decision.
    pub(crate) fn retry_rejected_channel_delivery(
        &self,
        delivery_id: &str,
        attempt: u64,
    ) -> StoreResult<bool> {
        identifier("DELIVERY_ID", delivery_id)?;
        positive(attempt, "CHANNEL_DELIVERY_ATTEMPT_INVALID")?;
        if delivery_lane(delivery_id) != DeliveryLane::DirectReply {
            return Ok(false);
        }
        Ok(self.connection()?.execute(
            "UPDATE channel_deliveries SET state='pending',failure_code=NULL
             WHERE delivery_id=?1 AND attempts=?2 AND state='rejected' AND failure_code IS NOT ?3",
            params![delivery_id, attempt, DELIVERY_POLICY_DENIAL],
        )? == 1)
    }

    /// Explicit startup recovery only, fenced by the current account receiver owner.
    /// The supervisor must use this same account lease to govern its sender and
    /// stop new submissions when that lease is lost. A companion or old owner
    /// cannot reset a live owner's sends. Possibly accepted submissions stay unknown.
    pub(crate) fn recover_channel_sending(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> StoreResult<usize> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&transaction, lease, now)?;
        let changed=transaction.execute(
            "UPDATE channel_deliveries SET state='unknown',failure_code='HOST_RECOVERY_OUTCOME_UNCERTAIN'
             WHERE state='sending' AND (instance_id=?1 OR (?2='weixin' AND instance_id IN (
                 SELECT instance_id FROM channel_instances
                 WHERE provider_id='weixin' AND external_account_id=?3)))",
            params![lease.instance_id, lease.provider_id, lease.external_account_id],
        )?;
        if lease.provider_id == "weixin" {
            transaction.execute(
                "UPDATE channel_weixin_send_slots SET finished_at=MAX(reserved_at,?2)
                 WHERE external_account_id=?1 AND finished_at IS NULL",
                params![lease.external_account_id, now],
            )?;
        }
        transaction.commit()?;
        Ok(changed)
    }
}

fn reserve_weixin_send_slot(
    tx: &Transaction<'_>,
    lease: &ChannelReceiverLease,
    now: i64,
    delivery_id: &str,
    attempt: u64,
) -> StoreResult<bool> {
    // Count in-flight attempts until they settle. A file can take time to
    // upload before the visible send. Counting from settlement keeps the full
    // window even after a delayed submission or a crash.
    tx.execute(
        "DELETE FROM channel_weixin_send_slots
         WHERE external_account_id=?1 AND finished_at<=?2",
        params![lease.external_account_id, now - WEIXIN_SEND_WINDOW_SECONDS],
    )?;
    let occupied: u32 = tx.query_row(
        "SELECT COUNT(*) FROM channel_weixin_send_slots WHERE external_account_id=?1",
        params![lease.external_account_id],
        |row| row.get(0),
    )?;
    if occupied >= WEIXIN_SEND_LIMIT {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO channel_weixin_send_slots(delivery_id,attempt,external_account_id,reserved_at)
         VALUES(?1,?2,?3,?4)",
        params![delivery_id, attempt, lease.external_account_id, now],
    )?;
    Ok(true)
}

fn validate_ingress_endpoint(
    connection: &Connection,
    lease: &ChannelReceiverLease,
    endpoint: &EndpointBinding,
    items: &[ChannelIngressItem],
    now: i64,
) -> StoreResult<()> {
    use super::channel_bindings::{read_endpoint, read_principal};
    let current = read_endpoint(
        connection,
        &lease.instance_id,
        &endpoint.external_conversation_id,
        endpoint.external_thread_id.as_deref(),
        &endpoint.external_sender_id,
    )?;
    let principal = read_principal(
        connection,
        &lease.instance_id,
        &endpoint.principal_binding_id,
    )?;
    if current.as_ref() != Some(endpoint)
        || !principal.is_some_and(|principal| {
            !principal.revoked
                && principal.external_sender_id == endpoint.external_sender_id
                && principal.revision == endpoint.principal_binding_revision
                && principal
                    .expires_at
                    .is_none_or(|expires_at| expires_at > now)
                && principal.allowed_actions.contains(&ChannelAction::Chat)
        })
    {
        return Err(invalid("CHANNEL_INGRESS_ENDPOINT_CHANGED"));
    }
    for item in items {
        let event = match item {
            ChannelIngressItem::Event(event)
            | ChannelIngressItem::EventWithReplyContext(event, _) => event,
            ChannelIngressItem::Skipped(_) => continue,
        };
        if event.external_conversation_id != endpoint.external_conversation_id
            || event.external_sender_id != endpoint.external_sender_id
            || event.external_thread_id != endpoint.external_thread_id
        {
            return Err(invalid("CHANNEL_INGRESS_ENDPOINT_MISMATCH"));
        }
    }
    Ok(())
}

pub(super) fn read_instance(
    connection: &Connection,
    id: &str,
) -> StoreResult<Option<ChannelInstance>> {
    let json: Option<String> = connection
        .query_row(
            "SELECT record_json FROM channel_instances WHERE instance_id=?1",
            params![id],
            |row| row.get(0),
        )
        .optional()?;
    json.map(|json| {
        let value: ChannelInstance = serde_json::from_str(&json)?;
        validate_instance(&value)?;
        Ok(value)
    })
    .transpose()
}

fn live_instance(
    connection: &Connection,
    id: &str,
    generation: u64,
) -> StoreResult<ChannelInstance> {
    identifier("INSTANCE_ID", id)?;
    positive(generation, "CHANNEL_GENERATION_INVALID")?;
    let instance =
        read_instance(connection, id)?.ok_or_else(|| invalid("CHANNEL_INSTANCE_NOT_FOUND"))?;
    if !instance.enabled || instance.generation != generation {
        return Err(invalid("CHANNEL_INSTANCE_STALE_OR_DISABLED"));
    }
    Ok(instance)
}

fn receiver_account_slot(instance: &ChannelInstance) -> String {
    if instance.installation_id == LOCAL_PLUGIN_STREAM_INSTALLATION {
        // External account IDs reject control characters, reserving this key for subscriptions.
        format!("\u{1f}stream:{}", instance.instance_id)
    } else {
        instance.external_account_id.clone()
    }
}

fn read_lease(
    connection: &Connection,
    instance: &ChannelInstance,
    slot: &str,
) -> StoreResult<Option<ChannelReceiverLease>> {
    Ok(connection.query_row(
        "SELECT instance_id,generation,owner,fence,expires_at FROM channel_receiver_leases WHERE provider_id=?1 AND external_account_id=?2",
        params![instance.provider_id,slot],|row|Ok(ChannelReceiverLease {
            provider_id:instance.provider_id.clone(),external_account_id:instance.external_account_id.clone(),instance_id:row.get(0)?,
            generation:row.get(1)?,owner:row.get(2)?,fence:row.get(3)?,expires_at:row.get(4)?,
        }),
    ).optional()?)
}

pub(super) fn require_live_lease(
    connection: &Connection,
    lease: &ChannelReceiverLease,
    now: i64,
) -> StoreResult<String> {
    if now < 0 || lease.expires_at <= now {
        return Err(invalid("CHANNEL_RECEIVER_LEASE_EXPIRED"));
    }
    let instance = live_instance(connection, &lease.instance_id, lease.generation)?;
    let slot = receiver_account_slot(&instance);
    if instance.provider_id != lease.provider_id
        || instance.external_account_id != lease.external_account_id
        || read_lease(connection, &instance, &slot)?.as_ref() != Some(lease)
    {
        return Err(invalid("CHANNEL_RECEIVER_LEASE_STALE"));
    }
    Ok(slot)
}

fn read_cursor(connection: &Connection, id: &str) -> StoreResult<Option<ChannelCursor>> {
    Ok(connection
        .query_row(
            "SELECT generation,revision,cursor_handle FROM channel_cursors WHERE instance_id=?1",
            params![id],
            |row| {
                Ok(ChannelCursor {
                    instance_id: id.into(),
                    generation: row.get(0)?,
                    revision: row.get(1)?,
                    cursor_handle: row.get(2)?,
                })
            },
        )
        .optional()?)
}

struct PreparedIngress<'a> {
    event_id: &'a str,
    request_id: Option<String>,
    fingerprint: String,
    json: String,
    reply_context_handle: Option<&'a str>,
}

fn prepare_ingress<'a>(
    lease: &ChannelReceiverLease,
    items: &'a [ChannelIngressItem],
) -> StoreResult<Vec<PreparedIngress<'a>>> {
    if items.len() > MAX_BATCH_EVENTS {
        return Err(invalid("CHANNEL_BATCH_TOO_LARGE"));
    }
    let mut bytes = 0usize;
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let reply_context_handle = match item {
            ChannelIngressItem::EventWithReplyContext(event, handle) => {
                opaque_handle(handle)?;
                if event.conversation_kind != crate::channels::contracts::ConversationKind::Direct
                    || event.external_thread_id.is_some()
                {
                    return Err(invalid("CHANNEL_REPLY_CONTEXT_ROUTE_INVALID"));
                }
                Some(handle.as_str())
            }
            _ => None,
        };
        let (event_id, request_id, fingerprint, json) = match item {
            ChannelIngressItem::Event(event)
            | ChannelIngressItem::EventWithReplyContext(event, _) => {
                validate_event(event, lease)?;
                let request_id = inbound_request_id(&event.instance_id, &event.external_event_id)
                    .map_err(std::io::Error::other)?;
                (
                    event.external_event_id.as_str(),
                    Some(request_id),
                    event_fingerprint(event)?,
                    serde_json::to_string(event)?,
                )
            }
            ChannelIngressItem::Skipped(event) => {
                validate_skipped_event(event, lease)?;
                (
                    event.external_event_id.as_str(),
                    None,
                    skipped_event_fingerprint(event)?,
                    serde_json::to_string(event)?,
                )
            }
        };
        bytes = bytes
            .checked_add(json.len())
            .ok_or_else(|| invalid("CHANNEL_BATCH_TOO_LARGE"))?;
        if json.len() > MAX_EVENT_BYTES || bytes > MAX_BATCH_BYTES {
            return Err(invalid("CHANNEL_BATCH_TOO_LARGE"));
        }
        rows.push(PreparedIngress {
            event_id,
            request_id,
            fingerprint,
            json,
            reply_context_handle,
        });
    }
    Ok(rows)
}

pub(super) fn skipped_event_fingerprint(event: &ChannelSkippedEvent) -> StoreResult<String> {
    Ok(sha256(&serde_json::to_vec(&(
        event.kind,
        &event.reason_code,
        &event.payload_fingerprint,
    ))?))
}

/// Return the next revision and one replay flag per row, using a single
/// transaction's view of the receiver lease, cursor and both ingress tables.
fn validate_ingress_snapshot(
    connection: &Connection,
    lease: &ChannelReceiverLease,
    expected_cursor: Option<&ChannelCursor>,
    rows: &[PreparedIngress<'_>],
    now: i64,
) -> StoreResult<(u64, Vec<bool>)> {
    require_live_lease(connection, lease, now)?;
    let prior_cursor = read_cursor(connection, &lease.instance_id)?;
    if prior_cursor.as_ref() != expected_cursor {
        return Err(invalid("CHANNEL_CURSOR_CONFLICT"));
    }
    let revision = prior_cursor
        .as_ref()
        .map_or(Some(1), |cursor| cursor.revision.checked_add(1))
        .ok_or_else(|| invalid("CHANNEL_CURSOR_REVISION_EXHAUSTED"))?;
    positive(revision, "CHANNEL_CURSOR_REVISION_EXHAUSTED")?;

    let mut lookup = connection.prepare(
        "SELECT
            (SELECT fingerprint FROM channel_inbox WHERE instance_id=?1 AND external_event_id=?2),
            (SELECT fingerprint FROM channel_skipped_events WHERE instance_id=?1 AND external_event_id=?2)",
    )?;
    let mut seen = HashMap::with_capacity(rows.len());
    let mut replay_flags = Vec::with_capacity(rows.len());
    for row in rows {
        let is_event = row.request_id.is_some();
        let identity = (is_event, row.fingerprint.as_str());
        if let Some(prior) = seen.insert(row.event_id, identity) {
            if prior != identity {
                return Err(invalid("CHANNEL_EVENT_ID_CONFLICT"));
            }
            replay_flags.push(true);
            continue;
        }
        let (event, skipped): (Option<String>, Option<String>) = lookup
            .query_row(params![lease.instance_id, row.event_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        let replay = match (event.as_deref(), skipped.as_deref()) {
            (None, None) => false,
            (Some(value), None) if is_event && value == row.fingerprint => true,
            (None, Some(value)) if !is_event && value == row.fingerprint => true,
            _ => return Err(invalid("CHANNEL_EVENT_ID_CONFLICT")),
        };
        replay_flags.push(replay);
    }
    Ok((revision, replay_flags))
}

pub(super) fn read_delivery(
    connection: &Connection,
    id: &str,
) -> StoreResult<Option<ChannelDeliveryRecord>> {
    let row:Option<(String,String,u64,Option<String>,Option<String>)>=connection.query_row(
        "SELECT intent_json,state,attempts,platform_receipt_id,failure_code FROM channel_deliveries WHERE delivery_id=?1",
        params![id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
    ).optional()?;
    row.map(
        |(json, state, attempts, platform_receipt_id, failure_code)| {
            Ok(ChannelDeliveryRecord {
                intent: serde_json::from_str(&json)?,
                state: match state.as_str() {
                    "pending" => ChannelDeliveryState::Pending,
                    "sending" => ChannelDeliveryState::Sending,
                    "accepted" => ChannelDeliveryState::Accepted,
                    "rejected" => ChannelDeliveryState::Rejected,
                    "unknown" => ChannelDeliveryState::Unknown,
                    _ => return Err(invalid("CHANNEL_DELIVERY_STATE_INVALID")),
                },
                attempts,
                platform_receipt_id,
                failure_code,
            })
        },
    )
    .transpose()
}

pub(super) fn validate_instance(instance: &ChannelInstance) -> StoreResult<()> {
    for (field, value) in [
        ("INSTANCE_ID", &instance.instance_id),
        ("INSTALLATION_ID", &instance.installation_id),
        ("PROVIDER_ID", &instance.provider_id),
        ("ACCOUNT_ID", &instance.external_account_id),
    ] {
        identifier(field, value)?;
    }
    let id = &instance.provider_id;
    if id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        || !id
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        || !id
            .bytes()
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        || id.contains("..")
    {
        return Err(invalid("CHANNEL_PROVIDER_INVALID_ID"));
    }
    validate_realm(&instance.realm).map_err(std::io::Error::other)?;
    positive(instance.generation, "CHANNEL_GENERATION_INVALID")?;
    if let Some(handle) = &instance.credential_handle {
        opaque_handle(handle)?;
    }
    Ok(())
}

fn validate_event(event: &InboundEvent, lease: &ChannelReceiverLease) -> StoreResult<()> {
    if event.protocol_version != CHANNEL_PROTOCOL_VERSION {
        return Err(invalid("CHANNEL_PROTOCOL_UNSUPPORTED"));
    }
    if event.instance_id != lease.instance_id || event.generation != lease.generation {
        return Err(invalid("CHANNEL_INSTANCE_STALE"));
    }
    for (field, value) in [
        ("EVENT_ID", &event.external_event_id),
        ("CONVERSATION_ID", &event.external_conversation_id),
        ("SENDER_ID", &event.external_sender_id),
    ] {
        identifier(field, value)?;
    }
    if let Some(thread) = &event.external_thread_id {
        identifier("THREAD_ID", thread)?;
    }
    if event.attachment_handles.len() > 32 {
        return Err(invalid("CHANNEL_ATTACHMENT_LIMIT_EXCEEDED"));
    }
    for handle in &event.attachment_handles {
        opaque_handle(handle)?;
    }
    Ok(())
}

fn validate_skipped_event(
    event: &ChannelSkippedEvent,
    lease: &ChannelReceiverLease,
) -> StoreResult<()> {
    if event.instance_id != lease.instance_id || event.generation != lease.generation {
        return Err(invalid("CHANNEL_INSTANCE_STALE"));
    }
    identifier("EVENT_ID", &event.external_event_id)?;
    if !(1..=80).contains(&event.reason_code.len())
        || !event
            .reason_code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        || event.payload_fingerprint.len() != 64
        || !event
            .payload_fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid("CHANNEL_SKIPPED_EVENT_INVALID"));
    }
    Ok(())
}

fn read_inbox_record(
    connection: &Connection,
    instance_id: &str,
    external_event_id: &str,
) -> StoreResult<Option<ChannelInboxRecord>> {
    let row: Option<(String, String, i64, Option<String>)> = connection.query_row(
        "SELECT i.event_json,i.request_id,i.received_at,c.context_handle
         FROM channel_inbox i LEFT JOIN channel_inbox_reply_contexts c USING(instance_id,external_event_id)
         WHERE i.instance_id=?1 AND i.external_event_id=?2",
        params![instance_id, external_event_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).optional()?;
    row.map(|(json, request_id, received_at, reply_context_handle)| {
        if let Some(handle) = reply_context_handle.as_deref() {
            opaque_handle(handle)?;
        }
        Ok(ChannelInboxRecord {
            event: serde_json::from_str(&json)?,
            request_id,
            received_at,
            reply_context_handle,
        })
    })
    .transpose()
}

fn event_fingerprint(event: &InboundEvent) -> StoreResult<String> {
    // Generation is receiver metadata: replay after a host reload must retain
    // the same platform-event identity when its actual content has not changed.
    Ok(sha256(&serde_json::to_vec(&(
        event.protocol_version,
        &event.external_event_id,
        &event.external_conversation_id,
        &event.external_thread_id,
        &event.external_sender_id,
        event.conversation_kind,
        &event.text,
        &event.attachment_handles,
    ))?))
}

fn validate_delivery(intent: &ChannelDeliveryIntent) -> StoreResult<()> {
    for (field, value) in [
        ("DELIVERY_ID", &intent.delivery_id),
        ("CLIENT_MESSAGE_ID", &intent.client_message_id),
        ("SOURCE_EVENT_ID", &intent.source_event_id),
        ("INSTANCE_ID", &intent.target.instance_id),
        ("CONVERSATION_ID", &intent.target.external_conversation_id),
        ("RECIPIENT_ID", &intent.target.external_recipient_id),
    ] {
        identifier(field, value)?;
    }
    positive(intent.instance_generation, "CHANNEL_GENERATION_INVALID")?;
    if let Some(thread) = &intent.target.external_thread_id {
        identifier("THREAD_ID", thread)?;
    }
    if intent.text.chars().count() > 32_000
        || intent.attachment_handles.len() > 32
        || (intent.text.trim().is_empty() && intent.attachment_handles.is_empty())
    {
        return Err(invalid("CHANNEL_DELIVERY_CONTENT_INVALID"));
    }
    for handle in &intent.attachment_handles {
        opaque_handle(handle)?;
    }
    if let Some(handle) = &intent.sealed_context_handle {
        opaque_handle(handle)?;
    }
    Ok(())
}

fn identifier(field: &str, value: &str) -> StoreResult<()> {
    require_identifier(field, value).map_err(|error| std::io::Error::other(error).into())
}

fn opaque_handle(value: &str) -> StoreResult<()> {
    if value.is_empty()
        || value.len() > 200
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(invalid("CHANNEL_BROKER_HANDLE_INVALID"));
    }
    Ok(())
}

fn positive(value: u64, code: &str) -> StoreResult<()> {
    if value == 0 || value > i64::MAX as u64 {
        return Err(invalid(code));
    }
    Ok(())
}

fn lease_expiry(now: i64, ttl: i64) -> StoreResult<i64> {
    if now < 0 || !(1..=MAX_LEASE_SECONDS).contains(&ttl) {
        return Err(invalid("CHANNEL_LEASE_TIME_INVALID"));
    }
    now.checked_add(ttl)
        .ok_or_else(|| invalid("CHANNEL_LEASE_TIME_INVALID"))
}

fn failure_code(code: &str) -> StoreResult<()> {
    if code.is_empty()
        || code.len() > 80
        || !code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(invalid("CHANNEL_FAILURE_CODE_INVALID"));
    }
    Ok(())
}

fn sha256(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}
fn invalid(code: &str) -> Box<dyn Error> {
    std::io::Error::other(code.to_string()).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{ChannelRealm, ConversationKind};
    use std::path::PathBuf;

    struct TestRoot(PathBuf);
    impl Drop for TestRoot {
        fn drop(&mut self) {
            // This path is generated only below the process's managed TEMP.
            if self.0.starts_with(std::env::temp_dir()) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn ledger() -> (TestRoot, LocalRunLedger) {
        let root = std::env::temp_dir().join(format!(
            "himind-channel-ledger-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        // Also exercises idempotence when the parent's schema migration has already run.
        migrate(&ledger.connection().unwrap()).unwrap();
        (TestRoot(root), ledger)
    }

    fn instance(id: &str, account: &str) -> ChannelInstance {
        ChannelInstance {
            instance_id: id.into(),
            installation_id: "install-private".into(),
            provider_id: "org.example.transport".into(),
            external_account_id: account.into(),
            realm: ChannelRealm::Personal,
            generation: 1,
            enabled: true,
            credential_handle: Some("sealed-credential-a".into()),
        }
    }

    fn event(instance_id: &str, event_id: &str) -> InboundEvent {
        InboundEvent {
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            instance_id: instance_id.into(),
            generation: 1,
            external_event_id: event_id.into(),
            external_conversation_id: "chat-owner".into(),
            external_thread_id: None,
            external_sender_id: "verified-owner".into(),
            conversation_kind: ConversationKind::Direct,
            text: "same independent text".into(),
            attachment_handles: vec![],
        }
    }

    fn delivery(id: &str) -> ChannelDeliveryIntent {
        ChannelDeliveryIntent {
            delivery_id: id.into(),
            client_message_id: format!("client-{id}"),
            source_event_id: format!("app-{id}"),
            part_index: 0,
            instance_generation: 1,
            target: ReplyTarget {
                instance_id: "personal-a".into(),
                external_conversation_id: "chat-owner".into(),
                external_thread_id: None,
                external_recipient_id: "verified-owner".into(),
            },
            text: "result only, never rerun the original task".into(),
            attachment_handles: vec![],
            sealed_context_handle: Some("sealed-send-context-a".into()),
        }
    }

    fn setup_receiver(ledger: &LocalRunLedger) -> ChannelReceiverLease {
        ledger
            .register_channel_instance(&instance("personal-a", "account-a"))
            .unwrap();
        ledger
            .acquire_channel_receiver("personal-a", 1, "host-a", 100, 10)
            .unwrap()
    }

    #[test]
    fn instance_registration_replay_and_explicit_generation_cas_preserve_account_ownership() {
        let (_root, ledger) = ledger();
        let first = instance("personal-a", "account-a");
        assert!(ledger.register_channel_instance(&first).unwrap());
        assert!(!ledger.register_channel_instance(&first).unwrap());
        let mut changed = first.clone();
        changed.external_account_id = "another-account".into();
        changed.generation = 2;
        assert!(ledger.register_channel_instance(&changed).is_err());
        assert!(ledger.update_channel_instance(1, &changed).is_err());
        changed = first.clone();
        changed.generation = 2;
        changed.realm = ChannelRealm::Organization {
            connection_id: "company-a".into(),
        };
        assert!(ledger.update_channel_instance(1, &changed).is_err());
        changed.realm = ChannelRealm::Personal;
        changed.enabled = false;
        ledger.update_channel_instance(1, &changed).unwrap();
        assert!(ledger.update_channel_instance(1, &changed).is_err());
        assert_eq!(
            ledger.channel_instance("personal-a").unwrap(),
            Some(changed)
        );
        assert!(ledger
            .acquire_channel_receiver("personal-a", 2, "host-a", 100, 10)
            .is_err());
    }

    #[test]
    fn malformed_instance_and_plain_context_urls_are_not_persisted() {
        let (_root, ledger) = ledger();
        let mut candidate = instance("personal-a", "account-a");
        candidate.generation = 0;
        assert!(ledger.register_channel_instance(&candidate).is_err());
        candidate.generation = 1;
        candidate.provider_id = "Upper.Invalid".into();
        assert!(ledger.register_channel_instance(&candidate).is_err());
        candidate.provider_id = "org.example.transport".into();
        candidate.credential_handle = Some("https://example.invalid/token".into());
        assert!(ledger.register_channel_instance(&candidate).is_err());
        assert!(ledger.channel_instance("personal-a").unwrap().is_none());
    }

    #[test]
    fn batch_replay_and_equal_text_distinct_ids_have_independent_requests() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        let first = event("personal-a", "platform-1");
        let result = ledger
            .commit_channel_batch(
                &lease,
                None,
                "sealed-cursor-1",
                &[first.clone(), first.clone()],
                101,
            )
            .unwrap();
        assert_eq!((result.inserted, result.replayed), (1, 1));
        let second = event("personal-a", "platform-2");
        let next = ledger
            .commit_channel_batch(
                &lease,
                Some(&result.cursor),
                "sealed-cursor-2",
                &[first, second],
                102,
            )
            .unwrap();
        assert_eq!((next.inserted, next.replayed), (1, 1));
        let one = ledger
            .channel_inbox_record("personal-a", "platform-1")
            .unwrap()
            .unwrap();
        let two = ledger
            .channel_inbox_record("personal-a", "platform-2")
            .unwrap()
            .unwrap();
        assert_eq!(one.event.text, two.event.text);
        assert_ne!(one.request_id, two.request_id);
        assert_eq!(
            one.request_id,
            inbound_request_id("personal-a", "platform-1").unwrap()
        );
        assert_eq!(
            ledger.channel_cursor("personal-a").unwrap(),
            Some(next.cursor)
        );
    }

    fn skipped_event(id: &str) -> ChannelSkippedEvent {
        ChannelSkippedEvent {
            instance_id: "personal-a".into(),
            generation: 1,
            external_event_id: id.into(),
            kind: ChannelSkippedKind::Unsupported,
            reason_code: "WEIXIN_CONTENT_UNSUPPORTED".into(),
            payload_fingerprint: "a".repeat(64),
        }
    }

    #[test]
    fn mixed_ingress_commits_skips_with_cursor_without_creating_requests() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        let skipped = skipped_event("platform-media");
        let items = [
            ChannelIngressItem::Event(event("personal-a", "platform-text")),
            ChannelIngressItem::Skipped(skipped.clone()),
            ChannelIngressItem::Skipped(skipped.clone()),
        ];
        ledger
            .preflight_channel_ingress(&lease, None, &items, 101)
            .unwrap();
        assert_eq!(ledger.channel_cursor("personal-a").unwrap(), None);
        assert_eq!(
            ledger
                .channel_skipped_event("personal-a", "platform-media")
                .unwrap(),
            None
        );
        let first = ledger
            .commit_channel_ingress(&lease, None, "sealed-cursor-1", &items, 101)
            .unwrap();
        assert_eq!((first.inserted, first.skipped, first.replayed), (1, 1, 1));
        let reopened = LocalRunLedger::new(ledger.path());
        assert_eq!(
            reopened
                .channel_skipped_event("personal-a", "platform-media")
                .unwrap(),
            Some(skipped)
        );
        assert_eq!(
            reopened
                .channel_inbox_record("personal-a", "platform-media")
                .unwrap(),
            None
        );
        let replay = reopened
            .commit_channel_ingress(&lease, Some(&first.cursor), "sealed-cursor-2", &items, 102)
            .unwrap();
        assert_eq!(
            (replay.inserted, replay.skipped, replay.replayed),
            (0, 0, 3)
        );
    }

    #[test]
    fn ingress_preflight_rejects_conflicts_and_final_commit_rechecks_lease() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        let skipped = skipped_event("platform-media");
        let same_batch_conflict = [
            ChannelIngressItem::Skipped(skipped.clone()),
            ChannelIngressItem::Event(event("personal-a", "platform-media")),
        ];
        assert_eq!(
            ledger
                .preflight_channel_ingress(&lease, None, &same_batch_conflict, 101)
                .unwrap_err()
                .to_string(),
            "CHANNEL_EVENT_ID_CONFLICT"
        );
        let first = ledger
            .commit_channel_ingress(
                &lease,
                None,
                "sealed-cursor-1",
                &[ChannelIngressItem::Skipped(skipped.clone())],
                101,
            )
            .unwrap();
        let mut changed = skipped;
        changed.payload_fingerprint = "b".repeat(64);
        let persisted_conflict = [
            ChannelIngressItem::Event(event("personal-a", "new-text")),
            ChannelIngressItem::Skipped(changed),
        ];
        assert_eq!(
            ledger
                .preflight_channel_ingress(&lease, Some(&first.cursor), &persisted_conflict, 102)
                .unwrap_err()
                .to_string(),
            "CHANNEL_EVENT_ID_CONFLICT"
        );
        assert_eq!(
            ledger
                .commit_channel_ingress(
                    &lease,
                    Some(&first.cursor),
                    "sealed-cursor-2",
                    &persisted_conflict,
                    102
                )
                .unwrap_err()
                .to_string(),
            "CHANNEL_EVENT_ID_CONFLICT"
        );
        let pending = [ChannelIngressItem::Event(event("personal-a", "new-text"))];
        ledger
            .preflight_channel_ingress(&lease, Some(&first.cursor), &pending, 102)
            .unwrap();
        let renewed = ledger.renew_channel_receiver(&lease, 102, 10).unwrap();
        assert_eq!(
            ledger
                .preflight_channel_ingress(&lease, Some(&first.cursor), &pending, 102)
                .unwrap_err()
                .to_string(),
            "CHANNEL_RECEIVER_LEASE_STALE"
        );
        assert_eq!(
            ledger
                .commit_channel_ingress(
                    &lease,
                    Some(&first.cursor),
                    "sealed-cursor-2",
                    &pending,
                    102
                )
                .unwrap_err()
                .to_string(),
            "CHANNEL_RECEIVER_LEASE_STALE"
        );
        assert_eq!(
            ledger
                .preflight_channel_ingress(&renewed, None, &pending, 102)
                .unwrap_err()
                .to_string(),
            "CHANNEL_CURSOR_CONFLICT"
        );
        assert_eq!(
            ledger.channel_cursor("personal-a").unwrap(),
            Some(first.cursor)
        );
        assert_eq!(
            ledger
                .channel_inbox_record("personal-a", "new-text")
                .unwrap(),
            None
        );
    }

    #[test]
    fn payload_conflict_rolls_back_all_new_events_and_cursor_advancement() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        let first = event("personal-a", "platform-1");
        let initial = ledger
            .commit_channel_batch(&lease, None, "sealed-cursor-1", &[first.clone()], 101)
            .unwrap();
        let mut conflicting = first;
        conflicting.text = "changed payload under the same platform identity".into();
        let error = ledger
            .commit_channel_batch(
                &lease,
                Some(&initial.cursor),
                "sealed-cursor-2",
                &[event("personal-a", "insert-before-conflict"), conflicting],
                102,
            )
            .unwrap_err();
        assert!(error.to_string().contains("CHANNEL_EVENT_ID_CONFLICT"));
        assert!(ledger
            .channel_inbox_record("personal-a", "insert-before-conflict")
            .unwrap()
            .is_none());
        assert_eq!(
            ledger.channel_cursor("personal-a").unwrap(),
            Some(initial.cursor)
        );
    }

    #[test]
    fn inbox_and_cursor_recover_from_failed_transaction_at_each_write_boundary() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        let initial = ledger
            .commit_channel_batch(&lease, None, "sealed-cursor-1", &[], 100)
            .unwrap();
        let event_a = event("personal-a", "platform-1");
        for (table, operation) in [
            ("channel_inbox", "BEFORE INSERT"),
            ("channel_cursors", "BEFORE UPDATE"),
            ("channel_cursors", "AFTER UPDATE"),
        ] {
            let db = ledger.connection().unwrap();
            db.execute_batch(&format!(
                "CREATE TRIGGER a10_fixture_fault {operation} ON {table}
                 BEGIN SELECT RAISE(ABORT, 'A10 fixture interrupted write'); END;"
            ))
            .unwrap();
            drop(db);
            let error = ledger
                .commit_channel_batch(
                    &lease,
                    Some(&initial.cursor),
                    "sealed-cursor-2",
                    std::slice::from_ref(&event_a),
                    101,
                )
                .unwrap_err();
            assert!(error.to_string().contains("A10 fixture interrupted write"));
            let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
            assert_eq!(
                reopened.channel_cursor("personal-a").unwrap(),
                Some(initial.cursor.clone())
            );
            assert!(reopened
                .channel_inbox_record("personal-a", "platform-1")
                .unwrap()
                .is_none());
            reopened
                .connection()
                .unwrap()
                .execute_batch("DROP TRIGGER a10_fixture_fault")
                .unwrap();
        }
        let committed = ledger
            .commit_channel_batch(
                &lease,
                Some(&initial.cursor),
                "sealed-cursor-2",
                std::slice::from_ref(&event_a),
                102,
            )
            .unwrap();
        assert_eq!(committed.inserted, 1);

        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        let original = reopened
            .channel_inbox_record("personal-a", "platform-1")
            .unwrap()
            .unwrap();
        let mut updates = vec![event_a.clone(); 10];
        let event_b = event("personal-a", "platform-2");
        assert_eq!(event_a.text, event_b.text);
        updates.push(event_b);
        let replayed = reopened
            .commit_channel_batch(
                &lease,
                Some(&committed.cursor),
                "sealed-cursor-3",
                &updates,
                103,
            )
            .unwrap();
        assert_eq!((replayed.inserted, replayed.replayed), (1, 10));
        assert_eq!(
            reopened
                .channel_inbox_record("personal-a", "platform-1")
                .unwrap(),
            Some(original.clone())
        );
        let independent = reopened
            .channel_inbox_record("personal-a", "platform-2")
            .unwrap()
            .unwrap();
        assert_ne!(original.request_id, independent.request_id);
    }

    #[test]
    fn stale_cursor_cas_cannot_insert_events_or_skip_a_receive_position() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        let initial = ledger
            .commit_channel_batch(&lease, None, "sealed-cursor-1", &[], 101)
            .unwrap();
        assert!(ledger
            .commit_channel_batch(
                &lease,
                None,
                "sealed-cursor-2",
                &[event("personal-a", "not-inserted")],
                102
            )
            .is_err());
        let mut fabricated = initial.cursor.clone();
        fabricated.revision += 1;
        assert!(ledger
            .commit_channel_batch(&lease, Some(&fabricated), "sealed-cursor-2", &[], 102)
            .is_err());
        assert!(ledger
            .channel_inbox_record("personal-a", "not-inserted")
            .unwrap()
            .is_none());
        assert_eq!(
            ledger.channel_cursor("personal-a").unwrap(),
            Some(initial.cursor)
        );
    }

    #[test]
    fn account_lease_fencing_prevents_two_receivers_and_stale_release_or_commit() {
        let (_root, ledger) = ledger();
        let first = setup_receiver(&ledger);
        ledger
            .register_channel_instance(&instance("alias-a", "account-a"))
            .unwrap();
        assert!(ledger
            .acquire_channel_receiver("alias-a", 1, "companion", 109, 10)
            .is_err());
        let next = ledger
            .acquire_channel_receiver("alias-a", 1, "host-b", 110, 10)
            .unwrap();
        assert!(next.fence > first.fence);
        assert!(!ledger.release_channel_receiver(&first, 111).unwrap());
        assert!(ledger
            .commit_channel_batch(&first, None, "sealed-old-cursor", &[], 111)
            .is_err());
        assert!(ledger.renew_channel_receiver(&first, 111, 10).is_err());
        let renewed = ledger.renew_channel_receiver(&next, 111, 10).unwrap();
        assert_eq!(renewed.fence, next.fence);
        assert!(renewed.expires_at > next.expires_at);
        assert!(ledger.release_channel_receiver(&renewed, 112).unwrap());
        let third = ledger
            .acquire_channel_receiver("personal-a", 1, "host-c", 112, 10)
            .unwrap();
        assert!(third.fence > renewed.fence);
    }

    #[test]
    fn plugin_stream_subscriptions_share_an_account_with_independent_receiver_leases() {
        let (_root, ledger) = ledger();
        for id in [
            "account-mentions",
            "account-direct",
            "selected-conversations",
        ] {
            let mut subscription = instance(id, "account-a");
            subscription.installation_id = LOCAL_PLUGIN_STREAM_INSTALLATION.into();
            ledger.register_channel_instance(&subscription).unwrap();
        }
        let group = ledger
            .acquire_channel_receiver("account-mentions", 1, "group-owner", 100, 10)
            .unwrap();
        let direct = ledger
            .acquire_channel_receiver("account-direct", 1, "direct-owner", 100, 10)
            .unwrap();
        let selected = ledger
            .acquire_channel_receiver("selected-conversations", 1, "routes-owner", 100, 10)
            .unwrap();
        assert_eq!(group.external_account_id, direct.external_account_id);
        assert!(ledger
            .acquire_channel_receiver("account-direct", 1, "second-direct-owner", 101, 10)
            .is_err());

        let direct = ledger.renew_channel_receiver(&direct, 102, 10).unwrap();
        assert!(ledger.release_channel_receiver(&group, 103).unwrap());
        assert!(ledger.validate_channel_receiver(&group, 103).is_err());
        ledger.validate_channel_receiver(&direct, 103).unwrap();
        ledger.validate_channel_receiver(&selected, 103).unwrap();
        let next = ledger
            .acquire_channel_receiver("account-mentions", 1, "next-group-owner", 103, 10)
            .unwrap();
        assert!(next.fence > group.fence);
        assert!(!ledger.release_channel_receiver(&group, 104).unwrap());
    }

    #[test]
    fn instance_and_provider_account_namespaces_keep_equal_platform_ids_separate() {
        let (_root, ledger) = ledger();
        let first = setup_receiver(&ledger);
        ledger
            .register_channel_instance(&instance("personal-b", "account-b"))
            .unwrap();
        let second = ledger
            .acquire_channel_receiver("personal-b", 1, "host-b", 100, 10)
            .unwrap();
        ledger
            .commit_channel_batch(
                &first,
                None,
                "sealed-cursor-a",
                &[event("personal-a", "same-platform-id")],
                101,
            )
            .unwrap();
        ledger
            .commit_channel_batch(
                &second,
                None,
                "sealed-cursor-b",
                &[event("personal-b", "same-platform-id")],
                101,
            )
            .unwrap();
        let a = ledger
            .channel_inbox_record("personal-a", "same-platform-id")
            .unwrap()
            .unwrap();
        let b = ledger
            .channel_inbox_record("personal-b", "same-platform-id")
            .unwrap()
            .unwrap();
        assert_ne!(a.request_id, b.request_id);
        assert_ne!(
            ledger.channel_cursor("personal-a").unwrap(),
            ledger.channel_cursor("personal-b").unwrap()
        );
        assert!(ledger.channel_instance("' OR 1=1 --").unwrap().is_none());
    }

    #[test]
    fn generation_change_rejects_old_receiver_but_deduplicates_unchanged_platform_content() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        let first = event("personal-a", "platform-1");
        let initial = ledger
            .commit_channel_batch(&lease, None, "sealed-cursor-1", &[first.clone()], 101)
            .unwrap();
        let mut replacement = instance("personal-a", "account-a");
        replacement.generation = 2;
        ledger.update_channel_instance(1, &replacement).unwrap();
        assert!(ledger
            .commit_channel_batch(&lease, Some(&initial.cursor), "sealed-cursor-old", &[], 102)
            .is_err());
        let next = ledger
            .acquire_channel_receiver("personal-a", 2, "new-generation", 110, 10)
            .unwrap();
        let mut replay = first;
        replay.generation = 2;
        let result = ledger
            .commit_channel_batch(
                &next,
                Some(&initial.cursor),
                "sealed-cursor-2",
                &[replay],
                111,
            )
            .unwrap();
        assert_eq!((result.inserted, result.replayed), (0, 1));
        assert_eq!(result.cursor.generation, 2);
    }

    #[test]
    fn delivery_reservation_binds_id_client_part_target_and_immutable_payload() {
        let (_root, ledger) = ledger();
        setup_receiver(&ledger);
        let first = delivery("delivery-1");
        assert!(ledger.reserve_channel_delivery(&first).unwrap().0);
        assert!(!ledger.reserve_channel_delivery(&first).unwrap().0);
        let mut conflict = first.clone();
        conflict.text = "changed body".into();
        assert!(ledger.reserve_channel_delivery(&conflict).is_err());
        conflict = first.clone();
        conflict.delivery_id = "different-id-same-client".into();
        assert!(ledger.reserve_channel_delivery(&conflict).is_err());
        conflict.client_message_id = "different-client-same-part".into();
        assert!(ledger.reserve_channel_delivery(&conflict).is_err());
        conflict.part_index = 1;
        assert!(ledger.reserve_channel_delivery(&conflict).unwrap().0);
        assert_eq!(
            ledger
                .channel_delivery("delivery-1")
                .unwrap()
                .unwrap()
                .intent,
            first
        );
    }

    #[test]
    fn weixin_window_survives_handoff_and_shares_slots_between_replies_and_notices() {
        let (_root, ledger) = ledger();
        let mut original = instance("personal-a", "account-a");
        original.provider_id = "weixin".into();
        ledger.register_channel_instance(&original).unwrap();
        let lease = ledger
            .acquire_channel_receiver("personal-a", 1, "host-a", 100, 400)
            .unwrap();
        let accepted = ChannelDeliveryOutcome::Accepted { receipt_id: None };
        let unknown = ChannelDeliveryOutcome::Unknown {
            code: "WEIXIN_SEND_RATE_LIMIT_UNCONFIRMED".into(),
        };
        for (index, outcome) in [&accepted, &unknown, &accepted, &accepted]
            .into_iter()
            .enumerate()
        {
            let intent = delivery(&format!("reply-{index}"));
            ledger.reserve_channel_delivery(&intent).unwrap();
            let claimed = ledger
                .begin_channel_delivery(&lease, 101, &intent.delivery_id, 0)
                .unwrap();
            assert_eq!(claimed.state, ChannelDeliveryState::Sending);
            let settled = ledger
                .finish_channel_delivery(&intent.delivery_id, 1, outcome, 180)
                .unwrap();
            if outcome == &unknown {
                assert_eq!(settled.state, ChannelDeliveryState::Unknown);
                assert!(!ledger
                    .retry_rejected_channel_delivery(&intent.delivery_id, 1)
                    .unwrap());
            }
        }
        let notice = delivery(&format!(
            "{}fixture-window",
            weixin_result_notice::DELIVERY_PREFIX
        ));
        let pending_notice = ledger
            .reserve_channel_delivery_for(&notice, DeliveryLane::MissionResult)
            .unwrap()
            .1;
        let sending = ledger
            .begin_weixin_result_delivery(&lease, 181, &pending_notice, true)
            .unwrap();
        assert_eq!(sending.state, ChannelDeliveryState::Sending);

        let deferred = delivery("reply-deferred");
        let pending = ledger.reserve_channel_delivery(&deferred).unwrap().1;
        let reopened = LocalRunLedger::new(ledger.path());
        assert_eq!(
            reopened
                .begin_channel_delivery(&lease, 239, &deferred.delivery_id, 0)
                .unwrap(),
            pending
        );
        assert_eq!(
            reopened
                .begin_channel_delivery(&lease, 240, &deferred.delivery_id, 0)
                .unwrap()
                .state,
            ChannelDeliveryState::Sending
        );

        // A fresh owner's recovery keeps uncertain old attempts in the window
        // even when the account acquired a new instance or generation.
        assert!(reopened.release_channel_receiver(&lease, 241).unwrap());
        let mut alias = instance("personal-new", "account-a");
        alias.provider_id = "weixin".into();
        reopened.register_channel_instance(&alias).unwrap();
        let new_lease = reopened
            .acquire_channel_receiver("personal-new", 1, "host-b", 242, 400)
            .unwrap();
        assert_eq!(
            reopened.recover_channel_sending(&new_lease, 242).unwrap(),
            2
        );
        assert_eq!(
            reopened.recover_channel_sending(&new_lease, 243).unwrap(),
            0
        );
        for id in [&notice.delivery_id, &deferred.delivery_id] {
            let record = reopened.channel_delivery(id).unwrap().unwrap();
            assert_eq!(record.state, ChannelDeliveryState::Unknown);
            assert_eq!(record.attempts, 1);
        }
        let mut next = delivery("new-route");
        next.target.instance_id = alias.instance_id.clone();
        for part in 0..3 {
            let intent = delivery(&format!("new-reply-{part}"));
            let intent = ChannelDeliveryIntent {
                target: next.target.clone(),
                ..intent
            };
            reopened.reserve_channel_delivery(&intent).unwrap();
            assert_eq!(
                reopened
                    .begin_channel_delivery(&new_lease, 244, &intent.delivery_id, 0)
                    .unwrap()
                    .state,
                ChannelDeliveryState::Sending
            );
        }
        let pending = reopened.reserve_channel_delivery(&next).unwrap().1;
        assert_eq!(
            reopened
                .begin_channel_delivery(&new_lease, 301, &next.delivery_id, 0)
                .unwrap(),
            pending
        );
        assert_eq!(
            reopened
                .begin_channel_delivery(&new_lease, 302, &next.delivery_id, 0)
                .unwrap()
                .state,
            ChannelDeliveryState::Sending
        );
    }

    #[test]
    fn upgrading_legacy_weixin_attempts_preserves_deliveries_and_applies_one_cooldown() {
        let (_root, ledger) = ledger();
        let mut original = instance("personal-a", "account-a");
        original.provider_id = "weixin".into();
        ledger.register_channel_instance(&original).unwrap();
        let mut replacement = instance("personal-new", "account-a");
        replacement.provider_id = "weixin".into();
        ledger.register_channel_instance(&replacement).unwrap();
        let intent = delivery("legacy-delivery");
        ledger.reserve_channel_delivery(&intent).unwrap();
        let mut next = delivery("new-delivery");
        next.target.instance_id = replacement.instance_id.clone();
        let pending = ledger.reserve_channel_delivery(&next).unwrap().1;
        let cx = Connection::open(ledger.path()).unwrap();
        cx.execute_batch(
            "DROP TABLE channel_weixin_send_slots;
             DELETE FROM local_schema_migrations;
             INSERT INTO local_schema_migrations(version) VALUES(18);
             UPDATE channel_deliveries SET state='sending',attempts=6
             WHERE delivery_id='legacy-delivery';",
        )
        .unwrap();
        let original = ledger
            .channel_delivery(&intent.delivery_id)
            .unwrap()
            .unwrap();
        super::super::initialize_schema(&cx).unwrap();
        assert_eq!(
            ledger.channel_delivery(&intent.delivery_id).unwrap(),
            Some(original)
        );
        let (count, stamp): (u32, i64) = cx
            .query_row(
                "SELECT COUNT(*),MIN(finished_at) FROM channel_weixin_send_slots
                 WHERE external_account_id='account-a'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, WEIXIN_SEND_LIMIT);
        let lease = ledger
            .acquire_channel_receiver("personal-new", 1, "host-b", stamp, 400)
            .unwrap();
        assert_eq!(ledger.recover_channel_sending(&lease, stamp).unwrap(), 1);
        let recovered = ledger
            .channel_delivery(&intent.delivery_id)
            .unwrap()
            .unwrap();
        assert_eq!(recovered.state, ChannelDeliveryState::Unknown);
        assert_eq!(recovered.attempts, 6);
        assert_eq!(recovered.intent, intent);
        assert_eq!(
            ledger
                .begin_channel_delivery(&lease, stamp + 59, &next.delivery_id, 0)
                .unwrap(),
            pending
        );
        assert_eq!(
            ledger
                .begin_channel_delivery(&lease, stamp + 60, &next.delivery_id, 0)
                .unwrap()
                .state,
            ChannelDeliveryState::Sending
        );
        super::super::initialize_schema(&cx).unwrap();
        let count: u32 = cx
            .query_row(
                "SELECT COUNT(*) FROM channel_weixin_send_slots",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn weixin_slots_are_claimed_atomically_and_isolated_by_account() {
        let (_root, ledger) = ledger();
        let mut weixin = instance("personal-a", "account-a");
        weixin.provider_id = "weixin".into();
        ledger.register_channel_instance(&weixin).unwrap();
        let lease = ledger
            .acquire_channel_receiver("personal-a", 1, "host-a", 100, 90)
            .unwrap();
        let ids: Vec<String> = (0..6).map(|n| format!("concurrent-{n}")).collect();
        for id in &ids {
            ledger.reserve_channel_delivery(&delivery(id)).unwrap();
        }
        let submitted: usize = std::thread::scope(|scope| {
            let attempts: Vec<_> = ids
                .iter()
                .map(|id| {
                    let ledger = &ledger;
                    let lease = &lease;
                    scope.spawn(move || ledger.begin_channel_delivery(lease, 110, id, 0).unwrap())
                })
                .collect();
            attempts
                .into_iter()
                .map(|attempt| attempt.join().unwrap())
                .filter(|record| record.state == ChannelDeliveryState::Sending)
                .count()
        });
        assert_eq!(submitted, 5);

        let mut second = instance("personal-b", "account-b");
        second.provider_id = "weixin".into();
        ledger.register_channel_instance(&second).unwrap();
        let other_lease = ledger
            .acquire_channel_receiver("personal-b", 1, "host-b", 110, 90)
            .unwrap();
        let mut other = delivery("another-account");
        other.target.instance_id = second.instance_id;
        ledger.reserve_channel_delivery(&other).unwrap();
        assert_eq!(
            ledger
                .begin_channel_delivery(&other_lease, 110, &other.delivery_id, 0)
                .unwrap()
                .state,
            ChannelDeliveryState::Sending
        );
    }

    #[test]
    fn unknown_delivery_never_becomes_pending_or_begins_an_automatic_retry() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        ledger
            .reserve_channel_delivery(&delivery("delivery-1"))
            .unwrap();
        let sending = ledger
            .begin_channel_delivery(&lease, 101, "delivery-1", 0)
            .unwrap();
        assert_eq!(sending.attempts, 1);
        assert!(ledger
            .begin_channel_delivery(&lease, 102, "delivery-1", 0)
            .is_err());
        assert!(ledger
            .finish_channel_delivery(
                "delivery-1",
                2,
                &ChannelDeliveryOutcome::Accepted { receipt_id: None },
                102,
            )
            .is_err());
        let unknown = ledger
            .finish_channel_delivery(
                "delivery-1",
                1,
                &ChannelDeliveryOutcome::Unknown {
                    code: "SEND_RESPONSE_LOST".into(),
                },
                102,
            )
            .unwrap();
        assert_eq!(unknown.state, ChannelDeliveryState::Unknown);
        assert!(!ledger
            .retry_rejected_channel_delivery("delivery-1", 1)
            .unwrap());
        assert!(ledger
            .begin_channel_delivery(&lease, 102, "delivery-1", 1)
            .is_err());
        assert!(
            !ledger
                .reserve_channel_delivery(&delivery("delivery-1"))
                .unwrap()
                .0
        );
        assert_eq!(
            ledger
                .channel_delivery("delivery-1")
                .unwrap()
                .unwrap()
                .attempts,
            1
        );
    }

    #[test]
    fn known_rejection_requires_explicit_retry_and_stale_attempt_cannot_settle_new_submission() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        ledger
            .reserve_channel_delivery(&delivery("delivery-1"))
            .unwrap();
        ledger
            .begin_channel_delivery(&lease, 101, "delivery-1", 0)
            .unwrap();
        ledger
            .finish_channel_delivery(
                "delivery-1",
                1,
                &ChannelDeliveryOutcome::Rejected {
                    code: "RATE_LIMIT_NOT_ACCEPTED".into(),
                },
                102,
            )
            .unwrap();
        assert!(ledger
            .begin_channel_delivery(&lease, 102, "delivery-1", 1)
            .is_err());
        assert!(ledger
            .retry_rejected_channel_delivery("delivery-1", 1)
            .unwrap());
        assert!(!ledger
            .retry_rejected_channel_delivery("delivery-1", 1)
            .unwrap());
        let retry = ledger
            .begin_channel_delivery(&lease, 103, "delivery-1", 1)
            .unwrap();
        assert_eq!(retry.attempts, 2);
        assert!(ledger
            .finish_channel_delivery(
                "delivery-1",
                1,
                &ChannelDeliveryOutcome::Accepted { receipt_id: None },
                102,
            )
            .is_err());
        let accepted = ledger
            .finish_channel_delivery(
                "delivery-1",
                2,
                &ChannelDeliveryOutcome::Accepted {
                    receipt_id: Some("platform-receipt-1".into()),
                },
                103,
            )
            .unwrap();
        assert_eq!(accepted.state, ChannelDeliveryState::Accepted);
        assert!(!ledger
            .retry_rejected_channel_delivery("delivery-1", 2)
            .unwrap());
    }

    #[test]
    fn reopen_preserves_inbox_cursor_and_inflight_until_explicit_uncertain_recovery() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        let batch = ledger
            .commit_channel_batch(
                &lease,
                None,
                "sealed-cursor-1",
                &[event("personal-a", "platform-1")],
                101,
            )
            .unwrap();
        ledger
            .reserve_channel_delivery(&delivery("sending-1"))
            .unwrap();
        ledger
            .reserve_channel_delivery(&delivery("pending-1"))
            .unwrap();
        ledger
            .begin_channel_delivery(&lease, 101, "sending-1", 0)
            .unwrap();
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            reopened.channel_cursor("personal-a").unwrap(),
            Some(batch.cursor)
        );
        assert!(reopened
            .channel_inbox_record("personal-a", "platform-1")
            .unwrap()
            .is_some());
        assert_eq!(
            reopened
                .channel_delivery("sending-1")
                .unwrap()
                .unwrap()
                .state,
            ChannelDeliveryState::Sending
        );
        assert_eq!(reopened.recover_channel_sending(&lease, 102).unwrap(), 1);
        assert_eq!(reopened.recover_channel_sending(&lease, 102).unwrap(), 0);
        assert_eq!(
            reopened
                .channel_delivery("sending-1")
                .unwrap()
                .unwrap()
                .state,
            ChannelDeliveryState::Unknown
        );
        assert_eq!(
            reopened
                .channel_delivery("pending-1")
                .unwrap()
                .unwrap()
                .state,
            ChannelDeliveryState::Pending
        );
        assert!(reopened
            .begin_channel_delivery(&lease, 103, "sending-1", 1)
            .is_err());
    }

    #[test]
    fn migration_is_idempotent_and_preserves_existing_sqlite_rows() {
        let (_root, ledger) = ledger();
        let connection = ledger.connection().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE legacy_channel_sentinel(id INTEGER PRIMARY KEY,value BLOB NOT NULL);",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO legacy_channel_sentinel VALUES(?1,?2)",
                params![1, b"unaltered legacy bytes".as_slice()],
            )
            .unwrap();
        migrate(&connection).unwrap();
        migrate(&connection).unwrap();
        let value: Vec<u8> = connection
            .query_row(
                "SELECT value FROM legacy_channel_sentinel WHERE id=?1",
                params![1],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(value.as_slice(), b"unaltered legacy bytes");
        assert!(ledger
            .register_channel_instance(&instance("personal-a", "account-a"))
            .unwrap());
    }

    #[test]
    fn invalid_or_oversized_batch_has_no_cursor_or_inbox_effect() {
        let (_root, ledger) = ledger();
        let lease = setup_receiver(&ledger);
        let mut wrong = event("personal-a", "platform-1");
        wrong.generation = 2;
        assert!(ledger
            .commit_channel_batch(&lease, None, "sealed-cursor-1", &[wrong], 101)
            .is_err());
        let mut huge = event("personal-a", "platform-1");
        huge.text = "x".repeat(MAX_EVENT_BYTES + 1);
        assert!(ledger
            .commit_channel_batch(&lease, None, "sealed-cursor-1", &[huge], 101)
            .is_err());
        assert!(ledger
            .commit_channel_batch(&lease, None, "raw/context/token", &[], 101)
            .is_err());
        assert!(ledger.channel_cursor("personal-a").unwrap().is_none());
        assert!(ledger
            .channel_inbox_record("personal-a", "platform-1")
            .unwrap()
            .is_none());
    }

    #[test]
    fn concurrent_receivers_acquire_only_one_account_lease() {
        let (_root, ledger) = ledger();
        ledger
            .register_channel_instance(&instance("personal-a", "account-a"))
            .unwrap();
        let contenders: Vec<_> = (0..8)
            .map(|index| {
                let ledger = ledger.clone();
                std::thread::spawn(move || {
                    ledger
                        .acquire_channel_receiver(
                            "personal-a",
                            1,
                            &format!("host-{index}"),
                            100,
                            10,
                        )
                        .is_ok()
                })
            })
            .collect();
        let winners = contenders
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1);
    }

    #[test]
    fn expired_or_stale_account_owners_cannot_recover_an_active_delivery() {
        let (_root, ledger) = ledger();
        let first = setup_receiver(&ledger);
        ledger
            .reserve_channel_delivery(&delivery("sending-1"))
            .unwrap();
        ledger
            .begin_channel_delivery(&first, 101, "sending-1", 0)
            .unwrap();
        assert!(ledger.recover_channel_sending(&first, 110).is_err());
        assert_eq!(
            ledger.channel_delivery("sending-1").unwrap().unwrap().state,
            ChannelDeliveryState::Sending
        );
        let next = ledger
            .acquire_channel_receiver("personal-a", 1, "new-host", 110, 10)
            .unwrap();
        let mut forged_old_fence = next.clone();
        forged_old_fence.fence = first.fence;
        assert!(ledger
            .recover_channel_sending(&forged_old_fence, 111)
            .is_err());
        let mut companion = next.clone();
        companion.owner = "companion".into();
        assert!(ledger.recover_channel_sending(&companion, 111).is_err());
        assert_eq!(
            ledger.channel_delivery("sending-1").unwrap().unwrap().state,
            ChannelDeliveryState::Sending
        );
        assert_eq!(ledger.recover_channel_sending(&next, 111).unwrap(), 1);
        assert_eq!(
            ledger.channel_delivery("sending-1").unwrap().unwrap().state,
            ChannelDeliveryState::Unknown
        );
    }

    #[test]
    fn submission_requires_a_live_account_lease_for_the_exact_delivery_instance() {
        let (_root, ledger) = ledger();
        let first = setup_receiver(&ledger);
        ledger
            .reserve_channel_delivery(&delivery("pending-1"))
            .unwrap();
        assert!(ledger
            .begin_channel_delivery(&first, 110, "pending-1", 0)
            .is_err());
        let next = ledger
            .acquire_channel_receiver("personal-a", 1, "new-host", 110, 10)
            .unwrap();
        assert!(ledger
            .begin_channel_delivery(&first, 111, "pending-1", 0)
            .is_err());
        let mut companion = next.clone();
        companion.owner = "companion".into();
        assert!(ledger
            .begin_channel_delivery(&companion, 111, "pending-1", 0)
            .is_err());
        let mut stale_fence = next.clone();
        stale_fence.fence = first.fence;
        assert!(ledger
            .begin_channel_delivery(&stale_fence, 111, "pending-1", 0)
            .is_err());
        ledger
            .register_channel_instance(&instance("personal-b", "account-b"))
            .unwrap();
        let different = ledger
            .acquire_channel_receiver("personal-b", 1, "another-account-host", 110, 10)
            .unwrap();
        assert!(ledger
            .begin_channel_delivery(&different, 111, "pending-1", 0)
            .is_err());
        assert_eq!(
            ledger.channel_delivery("pending-1").unwrap().unwrap().state,
            ChannelDeliveryState::Pending
        );
        assert_eq!(
            ledger
                .begin_channel_delivery(&next, 111, "pending-1", 0)
                .unwrap()
                .state,
            ChannelDeliveryState::Sending
        );
    }
}
