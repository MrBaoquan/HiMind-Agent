//! The desktop can exercise the real chat path using built-in example messages.
//! Replay has its own inbox and workspace-free sessions, even on production.
use super::{reply_drafts, Receiver, Route, Scope, VERSION};
use crate::channels::contracts::{ChannelInstance, ChannelRealm, ConversationKind};
use crate::store::{
    atomic_file,
    local_runs::{channel_records::StreamInboxEntry, LocalRunLedger},
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{error::Error, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const CONNECTOR: &str = "local-draft-replay";
const GRANT: &str = "desktop-draft-replay";
const ORG: &str = "example-org";
const ACCOUNT: &str = "example-account";
const PRIVATE: &str = "example-private";
const GROUP: &str = "example-group";
const LIN: &str = "lin";
const CHEN: &str = "chen";
const FIRST: &str = "direct-first";
const SECOND: &str = "direct-second";
const MENTION: &str = "group-mention";
const QUOTED: &str = "group-quote";
const QUOTED_TEXT: &str = "周末想去看看城北公园的荷花。";

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Step {
    DirectFirst,
    DirectSecond,
    GroupMention,
}

impl Step {
    fn message_id(self) -> &'static str {
        match self {
            Self::DirectFirst => FIRST,
            Self::DirectSecond => SECOND,
            Self::GroupMention => MENTION,
        }
    }

    fn scope(self) -> Scope {
        let group = matches!(self, Self::GroupMention);
        Scope {
            version: VERSION,
            organization_id: ORG.into(),
            account_id: ACCOUNT.into(),
            kind: if group {
                ConversationKind::Group
            } else {
                ConversationKind::Direct
            },
            peer_id: (!group).then(|| LIN.into()),
            account_mentions: false,
            account_direct: false,
            routes: vec![Route {
                conversation_id: if group { GROUP.into() } else { PRIVATE.into() },
                sender_ids: if group {
                    vec![LIN.into(), CHEN.into()]
                } else {
                    vec![LIN.into()]
                },
            }],
        }
    }
}

pub(super) fn run(owner: &str, replay_id: &str, step: Step) -> Result<Value> {
    if replay_id.len() != 32
        || !replay_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("CHANNEL_DRAFT_REPLAY_ID_INVALID".into());
    }
    let identity = format!("{:x}", Sha256::digest(format!("{owner}:{replay_id}")));
    let root = crate::store::paths::agent_home()
        .join("channel-draft-replays")
        .join(&identity);
    let now = chrono::Utc::now().timestamp();
    run_at(&root, owner, step, now)
}

fn run_at(root: &Path, owner: &str, step: Step, now: i64) -> Result<Value> {
    let _lock = atomic_file::lock(&root.join("replay"))?;
    let ledger = LocalRunLedger::new(root.join("replay.sqlite3"));
    let scope = step.scope();
    scope.validate()?;
    let conversation = &scope.routes[0].conversation_id;
    let instance = ChannelInstance {
        instance_id: conversation.clone(),
        installation_id: crate::channels::contracts::LOCAL_PLUGIN_STREAM_INSTALLATION.into(),
        provider_id: CONNECTOR.into(),
        external_account_id: scope.account_key()?,
        realm: ChannelRealm::Personal,
        generation: 1,
        enabled: true,
        credential_handle: None,
    };
    if matches!(step, Step::DirectSecond | Step::GroupMention) {
        let previous = if matches!(step, Step::DirectSecond) {
            FIRST
        } else {
            SECOND
        };
        let direct = Step::DirectFirst.scope();
        let entry =
            entry(&ledger, &direct, previous)?.ok_or("CHANNEL_DRAFT_REPLAY_PREVIOUS_REQUIRED")?;
        let Some(draft) = reply_drafts::projection(
            &ledger,
            owner,
            CONNECTOR,
            &direct.routes[0].conversation_id,
            &direct,
            &entry,
        )?
        else {
            return Err("CHANNEL_DRAFT_REPLAY_PREVIOUS_REQUIRED".into());
        };
        if !draft.ready_for_review() {
            return Err("CHANNEL_DRAFT_REPLAY_PREVIOUS_REQUIRED".into());
        }
    }
    ledger.register_channel_instance(&instance)?;
    let lease = ledger.acquire_channel_receiver(conversation, 1, "desktop-replay", now, 300)?;
    let result = (|| {
        let message = match entry(&ledger, &scope, step.message_id())? {
            Some(message) => message,
            None => admit(&ledger, &lease, &scope, step, now)?,
        };
        let finished = reply_drafts::process(
            &ledger,
            owner,
            CONNECTOR,
            conversation,
            GRANT,
            0,
            &scope,
            &message,
            now,
            || Ok(json!({"state":"chat_draft"})),
            || ledger.validate_channel_receiver(&lease, chrono::Utc::now().timestamp()),
        )?;
        let draft =
            reply_drafts::projection(&ledger, owner, CONNECTOR, conversation, &scope, &message)?;
        Ok(json!({
            "simulated": true,
            "finished": finished,
            "step": step.message_id(),
            "message": message,
            "response_draft": draft,
        }))
    })();
    let _ = ledger.release_channel_receiver(&lease, chrono::Utc::now().timestamp());
    result
}

fn entry(
    ledger: &LocalRunLedger,
    scope: &Scope,
    message_id: &str,
) -> Result<Option<StreamInboxEntry>> {
    let conversation = &scope.routes[0].conversation_id;
    let identity = serde_json::to_vec(&(conversation, message_id))?;
    let event_id = format!("message-{:x}", Sha256::digest(identity));
    let request_id = crate::channels::contracts::inbound_request_id(conversation, &event_id)?;
    Ok(ledger
        .channel_stream_entry(conversation, &request_id)?
        .map(|(_, message)| message))
}

fn admit(
    ledger: &LocalRunLedger,
    lease: &crate::store::local_runs::channel_records::ChannelReceiverLease,
    scope: &Scope,
    step: Step,
    now: i64,
) -> Result<StreamInboxEntry> {
    let mut receiver = Receiver::default();
    receiver.record(
        br#"{"version":1,"type":"ready"}"#,
        scope,
        lease,
        ledger,
        now,
    )?;
    let (sender_id, sender, text, quote) = match step {
        Step::DirectFirst => (
            LIN,
            "林同学",
            "我今天去了城北公园，看到一大片荷花。",
            Value::Null,
        ),
        Step::DirectSecond => (LIN, "林同学", "你还记得我在哪里看到了荷花吗？", Value::Null),
        Step::GroupMention => (
            CHEN,
            "陈同学",
            "@我 你觉得林同学想去公园看什么？",
            json!({"message_id":QUOTED,"sender_id":LIN,"text":QUOTED_TEXT}),
        ),
    };
    let id = step.message_id();
    let occurred =
        chrono::DateTime::from_timestamp(now, 0).ok_or("CHANNEL_DRAFT_REPLAY_TIME_INVALID")?;
    let event = json!({"version":1,"type":"event","event":{
        "kind":scope.kind,"conversation_id":scope.routes[0].conversation_id,"event_id":id,"message_id":id,
        "sender_id":sender_id,"sender":sender,"text":text,"quote":quote,"occurred_at":occurred.to_rfc3339()
    }});
    let record = receiver
        .record(&serde_json::to_vec(&event)?, scope, lease, ledger, now)?
        .ok_or("CHANNEL_DRAFT_REPLAY_EVENT_UNAVAILABLE")?;
    let (_, message) = ledger
        .channel_stream_entry(&lease.instance_id, &record.request_id)?
        .ok_or("CHANNEL_DRAFT_REPLAY_EVENT_UNAVAILABLE")?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_example_steps_are_admitted_and_projected_into_their_own_scope() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("channel-replay-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&root)?;
        let result = (|| {
            let now = chrono::Utc::now().timestamp();
            assert!(run("example/view", "../live", Step::DirectFirst).is_err());
            assert_eq!(
                run_at(&root, "example/view", Step::DirectSecond, now)
                    .unwrap_err()
                    .to_string(),
                "CHANNEL_DRAFT_REPLAY_PREVIOUS_REQUIRED"
            );
            let ledger = LocalRunLedger::new(root.join("admission.sqlite3"));
            let scope = Step::GroupMention.scope();
            ledger.register_channel_instance(&ChannelInstance {
                instance_id: GROUP.into(),
                installation_id: crate::channels::contracts::LOCAL_PLUGIN_STREAM_INSTALLATION
                    .into(),
                provider_id: CONNECTOR.into(),
                external_account_id: scope.account_key()?,
                realm: ChannelRealm::Personal,
                generation: 1,
                enabled: true,
                credential_handle: None,
            })?;
            let lease = ledger.acquire_channel_receiver(GROUP, 1, "test", now, 60)?;
            let message = admit(&ledger, &lease, &scope, Step::GroupMention, now)?;
            let reopened = LocalRunLedger::new(root.join("admission.sqlite3"));
            let again = entry(&reopened, &scope, MENTION)?.unwrap();
            assert_eq!(message.request_id, again.request_id);
            assert_eq!(again.sender_id, CHEN);
            assert_eq!(again.quote.unwrap().sender_id, LIN);
            assert!(entry(&reopened, &Step::DirectSecond.scope(), MENTION)?.is_none());
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(root);
        result
    }
}
