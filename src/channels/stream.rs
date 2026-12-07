//! Supervised plugin message stream. The host owns the account lease, scope,
//! lifecycle and storage, and verifies a record again before using it.
mod reply_drafts;
mod reply_replay;
pub(crate) mod supervisor;
use super::contracts::{ConversationKind, InboundEvent, CHANNEL_PROTOCOL_VERSION};
use crate::store::local_runs::channel_records::{ChannelInboxRecord, ChannelReceiverLease};
use crate::store::local_runs::LocalRunLedger;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::error::Error;

pub(crate) const VERSION: u16 = 1;
pub(crate) const MAX_RECORD_BYTES: usize = 256 * 1024;
pub(crate) const CONNECTOR_PERMISSION: &str = "channel.message.stream";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    pub version: u16,
    pub kind: ConversationKind,
    pub organization_id: String,
    pub account_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account_mentions: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account_direct: bool,
    pub routes: Vec<Route>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    pub conversation_id: String,
    pub sender_ids: Vec<String>,
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.starts_with('-')
        && !value.contains(',')
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

impl Scope {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.version != VERSION
            || !identifier(&self.organization_id)
            || !identifier(&self.account_id)
        {
            return Err("CHANNEL_STREAM_SCOPE_INVALID");
        }
        if self.account_wide() {
            let matches_kind = match self.kind {
                ConversationKind::Group => self.account_mentions && !self.account_direct,
                ConversationKind::Direct => self.account_direct && !self.account_mentions,
            };
            return if matches_kind && self.peer_id.is_none() && self.routes.is_empty() {
                Ok(())
            } else {
                Err("CHANNEL_STREAM_ACCOUNT_MENTIONS_INVALID")
            };
        }
        if !(1..=64).contains(&self.routes.len()) {
            return Err("CHANNEL_STREAM_SCOPE_INVALID");
        }
        let valid_kind = match self.kind {
            ConversationKind::Group => self.peer_id.is_none(),
            ConversationKind::Direct => {
                self.peer_id.as_deref().is_some_and(identifier)
                    && self.routes.len() == 1
                    && self.routes[0].sender_ids.len() == 1
            }
        };
        if !valid_kind {
            return Err("CHANNEL_STREAM_PEER_INVALID");
        }
        let mut conversations = HashSet::new();
        for route in &self.routes {
            if !identifier(&route.conversation_id)
                || !conversations.insert(&route.conversation_id)
                || !(1..=64).contains(&route.sender_ids.len())
                || !route.sender_ids.iter().all(|id| identifier(id))
            {
                return Err("CHANNEL_STREAM_ROUTE_INVALID");
            }
        }
        Ok(())
    }

    pub(crate) fn account_key(&self) -> Result<String, serde_json::Error> {
        let bytes = serde_json::to_vec(&(&self.organization_id, &self.account_id))?;
        Ok(format!("account-{:x}", Sha256::digest(bytes)))
    }

    pub(crate) fn allows(&self, conversation: &str, sender: &str) -> bool {
        self.account_wide() || self.allows_explicit_route(conversation, sender)
    }

    pub(crate) fn account_wide(&self) -> bool {
        self.account_mentions || self.account_direct
    }

    pub(crate) fn allows_explicit_route(&self, conversation: &str, sender: &str) -> bool {
        self.routes.iter().any(|route| {
            route.conversation_id == conversation && route.sender_ids.iter().any(|id| id == sender)
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u16,
    #[serde(rename = "type")]
    record_type: RecordType,
    event: Option<Message>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RecordType {
    Ready,
    Event,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    kind: ConversationKind,
    conversation_id: String,
    sender_id: String,
    #[serde(default)]
    sender: String,
    event_id: String,
    message_id: String,
    text: String,
    occurred_at: Option<String>,
    #[serde(default)]
    quote: Option<StreamQuote>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StreamQuote {
    pub message_id: String,
    pub sender_id: String,
    pub text: String,
}

pub(crate) struct ObservedMessage {
    pub(super) event: InboundEvent,
    pub(super) message_id: String,
    pub(super) occurred_at_ms: Option<i64>,
    pub(super) sender: String,
    pub(super) quote: Option<StreamQuote>,
}

impl ObservedMessage {
    pub(crate) fn into_parts(
        self,
    ) -> (
        InboundEvent,
        String,
        Option<i64>,
        String,
        Option<StreamQuote>,
    ) {
        (
            self.event,
            self.message_id,
            self.occurred_at_ms,
            self.sender,
            self.quote,
        )
    }
}

#[derive(Default)]
pub(crate) struct Receiver {
    ready: bool,
}

impl Receiver {
    pub(crate) fn is_ready(&self) -> bool {
        self.ready
    }

    pub(crate) fn record(
        &mut self,
        bytes: &[u8],
        scope: &Scope,
        lease: &ChannelReceiverLease,
        ledger: &LocalRunLedger,
        now: i64,
    ) -> Result<Option<ChannelInboxRecord>, Box<dyn Error>> {
        if bytes.is_empty() || bytes.len() > MAX_RECORD_BYTES {
            return Err("CHANNEL_STREAM_RECORD_LIMIT".into());
        }
        if scope.account_key()? != lease.external_account_id {
            return Err("CHANNEL_STREAM_ACCOUNT_MISMATCH".into());
        }
        let record: Record =
            serde_json::from_slice(bytes).map_err(|_| "CHANNEL_STREAM_RECORD_INVALID")?;
        if record.version != VERSION {
            return Err("CHANNEL_STREAM_PROTOCOL_UNSUPPORTED".into());
        }
        match (record.record_type, record.event) {
            (RecordType::Ready, None) if !self.ready => {
                ledger.validate_channel_receiver(lease, now)?;
                self.ready = true;
                Ok(None)
            }
            (RecordType::Event, Some(message)) if self.ready => {
                let observed = normalize(message, scope, lease)?;
                Ok(Some(
                    ledger.commit_channel_stream_event(lease, observed, now)?,
                ))
            }
            _ => Err("CHANNEL_STREAM_SEQUENCE_INVALID".into()),
        }
    }
}

fn normalize(
    message: Message,
    scope: &Scope,
    lease: &ChannelReceiverLease,
) -> Result<ObservedMessage, Box<dyn Error>> {
    if message.kind != scope.kind
        || !identifier(&message.sender_id)
        || !identifier(&message.message_id)
        || message.message_id != message.event_id
        || message.text.trim().is_empty()
        || message.text.chars().count() > 16_000
        || !scope.allows(&message.conversation_id, &message.sender_id)
    {
        return Err("CHANNEL_STREAM_SCOPE_MISMATCH".into());
    }
    let identity = serde_json::to_vec(&(&message.conversation_id, &message.message_id))?;
    let external_event_id = format!("message-{:x}", Sha256::digest(identity));
    Ok(ObservedMessage {
        sender: message
            .sender
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect(),
        quote: message.quote.filter(|quote| {
            identifier(&quote.message_id)
                && quote.message_id != message.message_id
                && identifier(&quote.sender_id)
                && !quote.text.trim().is_empty()
                && quote.text.chars().count() <= 1200
        }),
        event: InboundEvent {
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            instance_id: lease.instance_id.clone(),
            generation: lease.generation,
            external_event_id,
            external_conversation_id: message.conversation_id,
            external_thread_id: None,
            external_sender_id: message.sender_id,
            conversation_kind: scope.kind,
            text: message.text,
            attachment_handles: Vec::new(),
        },
        message_id: message.message_id,
        occurred_at_ms: message
            .occurred_at
            .as_deref()
            .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
            .map(|time| time.timestamp_millis())
            .filter(|time| *time > 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{ChannelInstance, ChannelRealm};

    #[test]
    fn stream_scope_and_lease_precede_inbox_and_replay_is_stable() -> Result<(), Box<dyn Error>> {
        let root = std::env::temp_dir().join(format!(
            "channel-stream-test-{:032x}",
            rand::random::<u128>()
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn Error>> {
            let path = root.join("inbox.sqlite3");
            let ledger = LocalRunLedger::new(path.clone());
            let scope = Scope {
                version: VERSION,
                kind: ConversationKind::Group,
                organization_id: "fixture-org".into(),
                account_id: "fixture-reader".into(),
                peer_id: None,
                account_mentions: false,
                account_direct: false,
                routes: vec![Route {
                    conversation_id: "allowed-room".into(),
                    sender_ids: vec!["authorized-sender".into()],
                }],
            };
            scope.validate()?;
            let instance = ChannelInstance {
                instance_id: "fixture-stream".into(),
                installation_id: "fixture-machine".into(),
                provider_id: "test.loopback".into(),
                external_account_id: scope.account_key()?,
                realm: ChannelRealm::Personal,
                generation: 1,
                enabled: true,
                credential_handle: None,
            };
            ledger.register_channel_instance(&instance)?;
            let lease =
                ledger.acquire_channel_receiver(&instance.instance_id, 1, "first", 100, 50)?;
            let mut receiver = Receiver::default();
            let ready = br#"{"version":1,"type":"ready"}"#;
            let event = r#"{"version":1,"type":"event","event":{"kind":"group","conversation_id":"allowed-room","event_id":"message-1","message_id":"message-1","sender_id":"authorized-sender","text":"核对测试交付","occurred_at":"1970-01-01T00:01:39Z"}}"#.as_bytes();
            let foreign = std::str::from_utf8(event)?.replace("authorized-sender", "unknown");
            assert!(receiver
                .record(event, &scope, &lease, &ledger, 101)
                .is_err());
            assert!(receiver
                .record(ready, &scope, &lease, &ledger, 101)?
                .is_none());
            assert!(receiver
                .record(foreign.as_bytes(), &scope, &lease, &ledger, 101)
                .is_err());
            let first = receiver
                .record(event, &scope, &lease, &ledger, 102)?
                .unwrap();
            assert_eq!(
                ledger
                    .channel_stream_origin(&instance.instance_id, &first.event.external_event_id)?,
                Some(("message-1".into(), Some(99_000)))
            );
            assert!(ledger.channel_cursor(&instance.instance_id)?.is_none());
            assert!(ledger.release_channel_receiver(&lease, 105)?);

            let restarted = LocalRunLedger::new(path);
            let current =
                restarted.acquire_channel_receiver(&instance.instance_id, 1, "second", 106, 50)?;
            assert!(receiver
                .record(event, &scope, &lease, &restarted, 107)
                .is_err());
            let mut receiver = Receiver::default();
            receiver.record(ready, &scope, &current, &restarted, 107)?;
            let replay = receiver
                .record(event, &scope, &current, &restarted, 108)?
                .unwrap();
            assert_eq!(first, replay);
            let altered = std::str::from_utf8(event)?.replace("核对测试交付", "不同材料");
            assert!(receiver
                .record(altered.as_bytes(), &scope, &current, &restarted, 109)
                .is_err());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(root);
        result
    }
}
