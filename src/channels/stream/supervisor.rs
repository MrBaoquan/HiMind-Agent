use super::{reply_drafts, reply_replay, Receiver, Scope, CONNECTOR_PERMISSION, MAX_RECORD_BYTES};
use crate::approval::{
    manager::{ApprovalManager, CHANNEL_ACTION_SUBJECT},
    types::ApprovalSubject,
};
use crate::capability::{
    capability_broker::{CapabilityBrokerSession, Dispatcher, BROKER_TOKEN_ENV, BROKER_URL_ENV},
    plugin::{self, PluginRegistryItem},
    service::CapabilityGateway,
};
use crate::channels::contracts::{ChannelInstance, ChannelRealm, LOCAL_PLUGIN_STREAM_INSTALLATION};
use crate::channels::workflow_trigger::{self, host as workflows};
use crate::store::local_runs::channel_records::{
    ChannelDeliveryAuthorization, ChannelDeliveryIntent, ChannelDeliveryOutcome,
    ChannelDeliveryState, StreamInboxEntry,
};
use crate::store::{
    atomic_file,
    local_runs::{
        channel_records::ChannelReceiverLease, channel_work_queue::ChannelInboxOutcome,
        LocalRunLedger,
    },
};
use fs4::fs_std::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "desktop_inbox.rs"]
pub(crate) mod desktop_inbox;

pub(crate) const ENTRY: &str = "host.channel.stream.v1";
const SUBJECT: &str = "channel.receiver.scope";
const SMALL_TALK_ACTION: &str = "small_talk_mention_reply";
const PILOT_ACTION: &str = "workbench_low_risk_reply";
pub(crate) const PILOT_SEND_CAPABILITY: &str = "work-log.feedback.response.pilot-send";
const ORGANIZE_PERMISSION: &str = "channel.message.organize";
const ACCOUNT_MENTIONS_PERMISSION: &str = "channel.message.stream.account-mentions";
const ACCOUNT_DIRECT_PERMISSION: &str = "channel.message.stream.account-direct";
const TICK: Duration = Duration::from_secs(1);
const LEASE_TTL: i64 = 60;
const RETRY: Duration = Duration::from_secs(15);
const MAX_DIAGNOSTIC_LINE_BYTES: u64 = 96;
const WORKBENCH_ORGANIZER: &str = "work-log.feedback.stream.organize";
const WORKBENCH_TEXT_MODEL: &str = "media.text.generate";
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Contract {
    connector_id: String,
    connector_version: String,
    connector_sha256: String,
    scopes: Vec<Scope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    organizer: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reply_drafts: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Subscription {
    id: String,
    owner: String,
    revision: u64,
    contract: Contract,
    approval_id: String,
    enabled: bool,
}

impl Subscription {
    fn subject(&self) -> Result<ApprovalSubject> {
        Ok(ApprovalSubject {
            kind: SUBJECT.into(),
            id: self.id.clone(),
            revision: self.revision,
            sha256: digest(&serde_json::to_vec(&(&self.owner, &self.contract))?),
        })
    }

    fn approved(&self) -> Result<()> {
        if !self.enabled {
            return Err("CHANNEL_STREAM_DISABLED".into());
        }
        ApprovalManager::global().verify_subject_approval(&self.approval_id, &self.subject()?)?;
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Configure {
        connector_id: String,
        scopes: Vec<Scope>,
        organizer: Option<String>,
        #[serde(default)]
        reply_drafts: bool,
    },
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    List,
    DraftReplay {
        replay_id: String,
        step: reply_replay::Step,
    },
    Inbox {
        id: String,
    },
    Material {
        id: String,
        request_id: String,
        #[serde(default)]
        excerpt: Option<String>,
    },
    ReadMessage {
        id: String,
        request_id: String,
        #[serde(default)]
        mark_read: bool,
    },
    WorkflowConfigure {
        id: String,
        rule: workflows::Configure,
    },
    WorkflowChange {
        id: String,
        rule_id: String,
        enable: bool,
    },
    WorkflowList {
        id: String,
    },
    ActionStatus {
        id: String,
        conversation_id: String,
        parent_capability: String,
        reply_capability: String,
    },
    ActionConfigure {
        id: String,
        conversation_id: String,
        parent_capability: String,
        reply_capability: String,
        enabled: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActionContract {
    pub(crate) owner: String,
    pub(crate) subscription_id: String,
    pub(crate) subscription_revision: u64,
    pub(crate) organization_id: String,
    pub(crate) account_id: String,
    pub(crate) conversation_id: String,
    pub(crate) category: String,
    pub(crate) parent_capability: String,
    pub(crate) reply_capability: String,
    pub(crate) parent_plugin_version: String,
    pub(crate) parent_plugin_path: String,
    pub(crate) parent_contract: Value,
    pub(crate) reply_plugin_id: String,
    pub(crate) reply_plugin_version: String,
    pub(crate) reply_plugin_path: String,
    pub(crate) reply_contract: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audience: Option<ActionAudience>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audience_capability: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audience_contract: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_plugin_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_plugin_sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum ActionAudience {
    All,
    Selected { sender_ids: Vec<String> },
}

impl ActionAudience {
    fn allows(&self, sender: &str) -> bool {
        match self {
            Self::All => true,
            Self::Selected { sender_ids } => sender_ids.iter().any(|candidate| candidate == sender),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActionAuthorization {
    pub(crate) id: String,
    pub(crate) revision: u64,
    pub(crate) enabled: bool,
    pub(crate) approval_id: String,
    pub(crate) contract: ActionContract,
}

impl ActionAuthorization {
    fn subject(&self) -> Result<ApprovalSubject> {
        Ok(ApprovalSubject {
            kind: CHANNEL_ACTION_SUBJECT.into(),
            id: self.id.clone(),
            revision: self.revision,
            sha256: digest(&serde_json::to_vec(&self.contract)?),
        })
    }

    fn approved(&self) -> Result<crate::approval::types::ApprovalFact> {
        if !self.enabled {
            return Err("CHANNEL_ACTION_DISABLED".into());
        }
        Ok(ApprovalManager::global()
            .verify_subject_approval(&self.approval_id, &self.subject()?)?)
    }
}

fn message_after_action_approval(message: &StreamInboxEntry, approved_at: u64) -> bool {
    i64::try_from(approved_at).is_ok_and(|approved_at| {
        message.received_at >= approved_at
            && message
                .occurred_at_ms
                .is_some_and(|at| at.div_euclid(1000) >= approved_at)
    })
}

#[derive(Clone, Debug)]
pub(crate) struct ChannelActionGrant {
    pub(crate) authorization: ActionAuthorization,
    pub(crate) lease: ChannelReceiverLease,
    pub(crate) message: crate::store::local_runs::channel_records::StreamInboxEntry,
    pub(crate) auto_send_eligible: bool,
    reply_kind: String,
    policy_revision: u64,
    approved_text: String,
}

fn action_category(parent_capability: &str) -> &'static str {
    if parent_capability == PILOT_SEND_CAPABILITY {
        PILOT_ACTION
    } else {
        SMALL_TALK_ACTION
    }
}

pub(in crate::channels) fn subscriptions_path() -> PathBuf {
    crate::store::paths::agent_home().join("data/channel-streams.json")
}

fn action_authorizations_path() -> PathBuf {
    crate::store::paths::agent_home().join("data/channel-action-authorizations.json")
}

fn action_authorization_id(
    owner: &str,
    subscription_id: &str,
    conversation_id: &str,
    category: &str,
) -> Result<String> {
    Ok(format!(
        "channel-action-{}",
        digest(&serde_json::to_vec(&(
            owner,
            subscription_id,
            conversation_id,
            category
        ))?)
    ))
}

fn action_authorizations(path: &Path) -> Result<BTreeMap<String, ActionAuthorization>> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

fn save_action_authorizations(
    path: &Path,
    rows: &BTreeMap<String, ActionAuthorization>,
) -> Result<()> {
    Ok(atomic_file::atomic_write(
        path,
        &serde_json::to_vec_pretty(rows)?,
    )?)
}

fn action_contract(
    record: &Subscription,
    conversation_id: &str,
    parent_capability: &str,
    reply_capability: &str,
    capture_audit_digests: bool,
) -> Result<ActionContract> {
    let scope = record
        .contract
        .scopes
        .first()
        .ok_or("CHANNEL_STREAM_SCOPE_REQUIRED")?;
    if !record.enabled
        || !scope.account_mentions
        || scope.kind != crate::channels::contracts::ConversationKind::Group
    {
        return Err("CHANNEL_ACTION_REQUIRES_ENABLED_ACCOUNT_GROUP_MENTIONS".into());
    }
    if !super::identifier(conversation_id) {
        return Err("CHANNEL_ACTION_CONVERSATION_INVALID".into());
    }
    let (owner_plugin, view_id) = record
        .owner
        .split_once('/')
        .ok_or("CHANNEL_STREAM_OWNER_INVALID")?;
    if parent_capability == PILOT_SEND_CAPABILITY && owner_plugin != "com.himind.work-log" {
        return Err("CHANNEL_ACTION_CALLER_UNAVAILABLE".into());
    }
    let (caller, contribution, _) = plugin::plugin_view_entry(owner_plugin, view_id)?
        .ok_or("CHANNEL_STREAM_OWNER_UNAVAILABLE")?;
    if caller.id != owner_plugin
        || !contribution
            .external_capabilities
            .iter()
            .any(|id| id == ENTRY)
        || !caller
            .permissions
            .iter()
            .any(|permission| permission == ORGANIZE_PERMISSION)
        || !caller
            .permissions
            .iter()
            .any(|permission| permission == plugin::BROKER_EXTERNAL_WRITE_PERMISSION)
    {
        return Err("CHANNEL_ACTION_CALLER_UNAVAILABLE".into());
    }
    let parent = caller
        .capabilities
        .iter()
        .find(|capability| capability.id == parent_capability)
        .ok_or("CHANNEL_ACTION_PARENT_UNAVAILABLE")?;
    let write_scope = parent
        .broker_write_scope
        .as_ref()
        .ok_or("CHANNEL_ACTION_PARENT_MUST_DECLARE_WRITE_SCOPE")?;
    if parent.risk_level != "network_write"
        || parent.availability != "local"
        || write_scope.capability != reply_capability
        || write_scope.input_field != "reply"
        || !caller
            .capability_dependencies
            .iter()
            .any(|dependency| dependency == reply_capability)
    {
        return Err("CHANNEL_ACTION_PARENT_CONTRACT_INVALID".into());
    }
    let reply_provider = plugin::scan_plugins()?
        .into_iter()
        .find(|provider| {
            provider.enabled
                && provider.status == "installed"
                && provider.runtime == "process-jsonrpc-stdio"
                && provider
                    .permissions
                    .iter()
                    .any(|permission| permission == plugin::BROKER_EXTERNAL_WRITE_PERMISSION)
                && provider.capabilities.iter().any(|capability| {
                    capability.id == reply_capability
                        && capability.broker_export
                        && capability.risk_level == "network_write"
                        && capability.availability == "local"
                })
        })
        .ok_or("CHANNEL_ACTION_REPLY_PROVIDER_UNAVAILABLE")?;
    let reply = reply_provider
        .capabilities
        .iter()
        .find(|capability| capability.id == reply_capability)
        .ok_or("CHANNEL_ACTION_REPLY_PROVIDER_UNAVAILABLE")?;
    let (_, audience_capability, audience_declaration) =
        current_action_audience_declaration(record)?;
    let (parent_plugin_sha256, reply_plugin_sha256) = if capture_audit_digests {
        (
            Some(digest(&fs::read(plugin::plugin_manifest_entry(&caller)?)?)),
            Some(digest(&fs::read(plugin::plugin_manifest_entry(
                &reply_provider,
            )?)?)),
        )
    } else {
        (None, None)
    };
    Ok(ActionContract {
        owner: record.owner.clone(),
        subscription_id: record.id.clone(),
        subscription_revision: record.revision,
        organization_id: scope.organization_id.clone(),
        account_id: scope.account_id.clone(),
        conversation_id: conversation_id.to_owned(),
        category: action_category(parent_capability).into(),
        parent_capability: parent_capability.to_owned(),
        reply_capability: reply_capability.to_owned(),
        parent_plugin_version: caller.version.clone(),
        parent_plugin_path: caller.path.clone(),
        parent_contract: serde_json::to_value(parent)?,
        reply_plugin_id: reply_provider.id,
        reply_plugin_version: reply_provider.version,
        reply_plugin_path: reply_provider.path,
        reply_contract: serde_json::to_value(reply)?,
        audience: None,
        audience_capability: Some(audience_capability),
        audience_contract: Some(serde_json::to_value(audience_declaration)?),
        parent_plugin_sha256,
        reply_plugin_sha256,
    })
}

fn current_action_audience_declaration(
    record: &Subscription,
) -> Result<(PluginRegistryItem, String, plugin::PluginCapabilityManifest)> {
    let (plugin, organizer) = stream_organizer(record)?;
    let capability = format!("{organizer}.action-scope");
    let declaration = plugin
        .capabilities
        .iter()
        .find(|entry| entry.id == capability)
        .cloned()
        .ok_or("CHANNEL_ACTION_AUDIENCE_UNAVAILABLE")?;
    if declaration.risk_level != "read_only"
        || declaration.availability != "local"
        || declaration.broker_export
        || declaration.broker_write_scope.is_some()
        || declaration.timeout_seconds > 10
    {
        return Err("CHANNEL_ACTION_AUDIENCE_UNAVAILABLE".into());
    }
    Ok((plugin, capability, declaration))
}

fn current_action_audience(record: &Subscription, conversation_id: &str) -> Result<ActionAudience> {
    let (plugin, capability, _) = current_action_audience_declaration(record)?;
    let scope = record
        .contract
        .scopes
        .first()
        .ok_or("CHANNEL_STREAM_SCOPE_REQUIRED")?;
    let current = plugin::invoke_plugin_capability_for_item(
        &plugin,
        &capability,
        json!({"response_scope": {
            "kind": scope.kind, "organization_id": scope.organization_id,
            "account_id": scope.account_id, "conversation_id": conversation_id,
        }}),
        None,
        &[("HIMIND_CHANNEL_ORGANIZER".into(), capability.clone())],
    )?;
    let mut audience: ActionAudience = serde_json::from_value(current)?;
    if let ActionAudience::Selected { sender_ids } = &mut audience {
        if !(1..=64).contains(&sender_ids.len())
            || !sender_ids.iter().all(|id| super::identifier(id))
        {
            return Err("CHANNEL_ACTION_AUDIENCE_INVALID".into());
        }
        sender_ids.sort_unstable();
        sender_ids.dedup();
    }
    Ok(audience)
}

impl ActionContract {
    fn allows_sender(&self, sender: &str) -> bool {
        self.audience
            .as_ref()
            .is_some_and(|audience| audience.allows(sender))
    }
}

fn verify_action_audience(record: &Subscription, contract: &ActionContract) -> Result<()> {
    let (_, capability, declaration) = current_action_audience_declaration(record)?;
    let declaration = serde_json::to_value(declaration)?;
    if contract.audience_capability.as_deref() != Some(capability.as_str())
        || contract.audience_contract.as_ref().is_none_or(|approved| {
            capability_semantics(approved) != capability_semantics(&declaration)
        })
    {
        return Err("CHANNEL_ACTION_AUDIENCE_CAPABILITY_CHANGED".into());
    }
    let current = current_action_audience(record, &contract.conversation_id)?;
    if contract.audience.as_ref() != Some(&current) {
        return Err("CHANNEL_ACTION_AUDIENCE_CHANGED".into());
    }
    Ok(())
}

pub(crate) fn verify_channel_action_audience(grant: &ChannelActionGrant) -> Result<()> {
    let contract = &grant.authorization.contract;
    let record = subscriptions(&subscriptions_path())?
        .remove(&contract.subscription_id)
        .ok_or("CHANNEL_ACTION_SUBSCRIPTION_UNAVAILABLE")?;
    verify_action_audience(&record, contract)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActionContractChange {
    TargetOrSenderScope,
    CapabilitySemantics,
    MissingApprovedAudience,
    MissingApprovedAudienceCapability,
}

impl ActionContractChange {
    fn reason_code(self) -> &'static str {
        match self {
            Self::TargetOrSenderScope => "target_or_sender_scope_changed",
            Self::CapabilitySemantics => "capability_contract_changed",
            Self::MissingApprovedAudience => "approved_audience_missing",
            Self::MissingApprovedAudienceCapability => "approved_audience_capability_missing",
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::TargetOrSenderScope => {
                "群、账号、接收范围、发送人范围或回复类别已变化，需要重新审批。"
            }
            Self::CapabilitySemantics => "回复能力、输入规则或风险范围已变化，需要重新审批。",
            Self::MissingApprovedAudience => {
                "旧授权未记录批准的群成员范围，请核对当前范围并重新审批。"
            }
            Self::MissingApprovedAudienceCapability => {
                "旧授权未绑定群成员范围读取能力，需要重新审批。"
            }
        }
    }
}

fn capability_semantics(contract: &Value) -> Value {
    let mut semantics = contract.clone();
    if let Some(fields) = semantics.as_object_mut() {
        // Human-readable copy can change between compatible plugin releases.
        // Keep every executable declaration field, including IDs, schemas,
        // risk, availability, timeout and Broker write/export scope.
        fields.remove("description");
    }
    semantics
}

fn action_contract_change(
    approved: &ActionContract,
    current: &ActionContract,
) -> Option<ActionContractChange> {
    if approved.audience.is_none() {
        return Some(ActionContractChange::MissingApprovedAudience);
    }
    if approved.audience_capability.is_none() || approved.audience_contract.is_none() {
        return Some(ActionContractChange::MissingApprovedAudienceCapability);
    }
    if approved.audience != current.audience {
        return Some(ActionContractChange::TargetOrSenderScope);
    }
    action_target_or_capability_change(approved, current)
}

fn action_target_or_capability_change(
    approved: &ActionContract,
    current: &ActionContract,
) -> Option<ActionContractChange> {
    // Plugin versions and installation paths are retained on the approved
    // contract for audit, but do not revoke an authorization when the scoped
    // action and capability declarations remain identical.
    if approved.owner != current.owner
        || approved.subscription_id != current.subscription_id
        || approved.subscription_revision != current.subscription_revision
        || approved.organization_id != current.organization_id
        || approved.account_id != current.account_id
        || approved.conversation_id != current.conversation_id
        || approved.category != current.category
    {
        return Some(ActionContractChange::TargetOrSenderScope);
    }
    if approved.parent_capability != current.parent_capability
        || approved.reply_capability != current.reply_capability
        || approved.reply_plugin_id != current.reply_plugin_id
        || approved.audience_capability != current.audience_capability
        || capability_semantics(&approved.parent_contract)
            != capability_semantics(&current.parent_contract)
        || capability_semantics(&approved.reply_contract)
            != capability_semantics(&current.reply_contract)
        || approved
            .audience_contract
            .as_ref()
            .zip(current.audience_contract.as_ref())
            .is_none_or(|(approved, current)| {
                capability_semantics(approved) != capability_semantics(current)
            })
    {
        return Some(ActionContractChange::CapabilitySemantics);
    }
    None
}

#[cfg(test)]
fn fixture_action_contract() -> ActionContract {
    ActionContract {
        owner: "work-log.timeline".into(),
        subscription_id: "account-at-subscription".into(),
        subscription_revision: 4,
        organization_id: "org".into(),
        account_id: "reader".into(),
        conversation_id: "approved-group".into(),
        category: SMALL_TALK_ACTION.into(),
        parent_capability: "work-log.feedback.response.send".into(),
        reply_capability: "dingtalk.feedback.reply".into(),
        parent_plugin_version: "0.33.6".into(),
        parent_plugin_path: "plugins/work-log/0.33.6".into(),
        parent_contract: json!({
            "id":"work-log.feedback.response.send",
            "description":"Generate an approved group chat reply",
            "input_schema":{"type":"object","required":["reply"]},
            "risk_level":"network_write",
            "availability":"local",
            "timeout_seconds":10,
            "broker_export":false,
            "broker_write_scope":{"capability":"dingtalk.feedback.reply","input_field":"reply"}
        }),
        reply_plugin_id: "com.himind.dingtalk-inbox".into(),
        reply_plugin_version: "0.5.4".into(),
        reply_plugin_path: "plugins/dingtalk-inbox/0.5.4".into(),
        reply_contract: json!({
            "id":"dingtalk.feedback.reply",
            "description":"Send a quoted DingTalk reply",
            "input_schema":{"type":"object","required":["conversation_id","message_id","sender_id","text"]},
            "risk_level":"network_write",
            "availability":"local",
            "timeout_seconds":10,
            "broker_export":true,
            "broker_write_scope":null
        }),
        audience: Some(ActionAudience::Selected {
            sender_ids: vec!["approved-sender".into()],
        }),
        audience_capability: Some("work-log.feedback.stream.organize.action-scope".into()),
        audience_contract: Some(json!({
            "id":"work-log.feedback.stream.organize.action-scope",
            "description":"Read the current group audience",
            "input_schema":{"type":"object","required":["response_scope"]},
            "risk_level":"read_only",
            "availability":"local",
            "timeout_seconds":5,
            "broker_export":false,
            "broker_write_scope":null
        })),
        parent_plugin_sha256: None,
        reply_plugin_sha256: None,
    }
}

#[cfg(test)]
#[test]
fn action_authorization_survives_patch_upgrades_with_unchanged_semantics() {
    let approved = fixture_action_contract();
    let mut current = approved.clone();
    current.parent_plugin_version = "0.33.7".into();
    current.parent_plugin_path = "plugin-development-versions/work-log/new-path".into();
    current.reply_plugin_version = "0.5.5".into();
    current.reply_plugin_path = "plugin-development-versions/dingtalk/new-path".into();
    current.parent_plugin_sha256 = Some("new-parent-digest".into());
    current.reply_plugin_sha256 = Some("new-reply-digest".into());
    current.parent_contract["description"] = json!("Updated reply drafting description");
    current.reply_contract["description"] = json!("Updated connector description");
    current.audience_contract.as_mut().unwrap()["description"] =
        json!("Updated audience description");

    assert_eq!(approved.parent_plugin_version, "0.33.6");
    assert_eq!(current.parent_plugin_version, "0.33.7");
    assert_eq!(
        action_contract_change(&approved, &current),
        None,
        "plugin version/path and descriptive copy are audit/display metadata"
    );
}

#[cfg(test)]
#[test]
fn action_authorization_legacy_contract_preserves_approval_digest_and_requires_review() {
    let mut legacy = fixture_action_contract();
    legacy.audience = None;
    legacy.audience_capability = None;
    legacy.audience_contract = None;
    let bytes = serde_json::to_vec(&legacy).unwrap();
    let parsed: ActionContract = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(serde_json::to_vec(&parsed).unwrap(), bytes);
    assert!(!parsed.allows_sender("approved-sender"));
    let reason = action_contract_change(&parsed, &fixture_action_contract()).unwrap();
    assert_eq!(reason.reason_code(), "approved_audience_missing");
    assert!(reason.reason().contains("重新审批"));
}

#[cfg(test)]
#[test]
fn action_authorization_requires_review_when_sender_or_capability_scope_changes() {
    let approved = fixture_action_contract();

    let mut changed_sender_scope = approved.clone();
    changed_sender_scope.audience = Some(ActionAudience::All);
    assert_eq!(
        action_contract_change(&approved, &changed_sender_scope),
        Some(ActionContractChange::TargetOrSenderScope)
    );
    assert_eq!(
        action_contract_change(&changed_sender_scope, &approved),
        Some(ActionContractChange::TargetOrSenderScope)
    );
    assert!(!approved.allows_sender("another-sender"));
    assert!(approved.allows_sender("approved-sender"));
    assert!(changed_sender_scope.allows_sender("another-sender"));

    let mut changed_member = approved.clone();
    changed_member.audience = Some(ActionAudience::Selected {
        sender_ids: vec!["another-sender".into()],
    });
    assert_eq!(
        action_contract_change(&approved, &changed_member),
        Some(ActionContractChange::TargetOrSenderScope)
    );

    let mut legacy = approved.clone();
    legacy.audience = None;
    assert_eq!(
        action_contract_change(&legacy, &changed_sender_scope),
        Some(ActionContractChange::MissingApprovedAudience)
    );
    let mut legacy = approved.clone();
    legacy.audience_capability = None;
    legacy.audience_contract = None;
    assert_eq!(
        action_contract_change(&legacy, &approved),
        Some(ActionContractChange::MissingApprovedAudienceCapability)
    );

    let mut changed_group = approved.clone();
    changed_group.conversation_id = "another-group".into();
    assert_eq!(
        action_contract_change(&approved, &changed_group),
        Some(ActionContractChange::TargetOrSenderScope)
    );

    let mut changed_account = approved.clone();
    changed_account.account_id = "another-reader".into();
    assert_eq!(
        action_contract_change(&approved, &changed_account),
        Some(ActionContractChange::TargetOrSenderScope)
    );

    let mut changed_category = approved.clone();
    changed_category.category = "product_answer".into();
    assert_eq!(
        action_contract_change(&approved, &changed_category),
        Some(ActionContractChange::TargetOrSenderScope)
    );

    let mut changed_organization = approved.clone();
    changed_organization.organization_id = "another-organization".into();
    assert_eq!(
        action_contract_change(&approved, &changed_organization),
        Some(ActionContractChange::TargetOrSenderScope)
    );

    for field in [
        "parent_capability",
        "reply_capability",
        "reply_plugin_id",
        "audience_capability",
    ] {
        let mut changed = serde_json::to_value(&approved).unwrap();
        changed[field] = json!("another-capability-or-provider");
        let changed = serde_json::from_value(changed).unwrap();
        assert_eq!(
            action_contract_change(&approved, &changed),
            Some(ActionContractChange::CapabilitySemantics),
            "changed {field} requires confirmation"
        );
    }

    let mut widened_schema = approved.clone();
    widened_schema.parent_contract["input_schema"]["properties"] = json!({
        "reply":{"type":"object"},
        "all_groups":{"type":"boolean"}
    });
    assert_eq!(
        action_contract_change(&approved, &widened_schema),
        Some(ActionContractChange::CapabilitySemantics)
    );

    let mut widened_audience_schema = approved.clone();
    widened_audience_schema.audience_contract.as_mut().unwrap()["input_schema"] = json!({
        "type":"object",
        "properties":{"all_groups":{"type":"boolean"}}
    });
    assert_eq!(
        action_contract_change(&approved, &widened_audience_schema),
        Some(ActionContractChange::CapabilitySemantics)
    );

    let mut changed_risk = approved.clone();
    changed_risk.reply_contract["risk_level"] = json!("process");
    assert_eq!(
        action_contract_change(&approved, &changed_risk),
        Some(ActionContractChange::CapabilitySemantics)
    );

    let mut widened_write_scope = approved.clone();
    widened_write_scope.parent_contract["broker_write_scope"]["capability"] =
        json!("dingtalk.message.send");
    assert_eq!(
        action_contract_change(&approved, &widened_write_scope),
        Some(ActionContractChange::CapabilitySemantics)
    );
}

fn action_status(
    record: &Subscription,
    conversation_id: &str,
    parent_capability: &str,
    reply_capability: &str,
    authorization: Option<&ActionAuthorization>,
) -> Result<Value> {
    if let Some(authorization) = authorization {
        let subject = authorization.subject()?;
        let fact = ApprovalManager::global()
            .subject_approval_fact(&authorization.approval_id)?
            .filter(|fact| fact.subject.as_ref() == Some(&subject));
        let current_contract = (|| {
            let mut contract = action_contract(
                record,
                conversation_id,
                parent_capability,
                reply_capability,
                false,
            )?;
            contract.audience = Some(current_action_audience(record, conversation_id)?);
            Ok::<_, Box<dyn Error>>(contract)
        })();
        let contract_change = current_contract
            .as_ref()
            .ok()
            .and_then(|current| action_contract_change(&authorization.contract, current));
        let state = if !authorization.enabled {
            "disabled"
        } else if current_contract.is_err() || contract_change.is_some() {
            "stale"
        } else {
            match fact.map(|fact| fact.status) {
                Some(crate::approval::types::ApprovalFactStatus::Approved) => "approved",
                Some(crate::approval::types::ApprovalFactStatus::Pending) => "pending",
                Some(crate::approval::types::ApprovalFactStatus::Rejected) => "rejected",
                Some(crate::approval::types::ApprovalFactStatus::Expired) => "expired",
                Some(crate::approval::types::ApprovalFactStatus::Interrupted) => "interrupted",
                None => "missing",
            }
        };
        let (reason_code, reason) = if !authorization.enabled {
            (
                Some("authorization_disabled"),
                Some("群闲聊自动回复已关闭。"),
            )
        } else if let Some(change) = contract_change {
            (Some(change.reason_code()), Some(change.reason()))
        } else if current_contract.is_err() {
            (
                Some("reply_capability_unavailable"),
                Some("当前无法核对回复能力或群成员范围，请检查个人工作台和钉钉连接器。"),
            )
        } else {
            match state {
                "pending" => (Some("approval_pending"), Some("宿主审批尚未完成。")),
                "rejected" => (
                    Some("approval_rejected"),
                    Some("宿主审批未通过，请重新检查授权范围。"),
                ),
                "expired" => (
                    Some("approval_expired"),
                    Some("宿主审批已过期，需要重新审批。"),
                ),
                "interrupted" => (
                    Some("approval_interrupted"),
                    Some("宿主审批被中断，需要重新审批。"),
                ),
                "missing" => (
                    Some("approval_missing"),
                    Some("找不到对应的宿主审批记录，需要重新审批。"),
                ),
                _ => (None, None),
            }
        };
        return Ok(
            json!({"supported":true,"enabled":authorization.enabled,"state":state,
            "conversation_id":authorization.contract.conversation_id,
            "category":authorization.contract.category,"approval_id":authorization.approval_id,
            "reason_code":reason_code,"reason":reason}),
        );
    }
    match action_contract(
        record,
        conversation_id,
        parent_capability,
        reply_capability,
        false,
    )
    .and_then(|_| current_action_audience(record, conversation_id))
    {
        Ok(_) => Ok(
            json!({"supported":true,"enabled":false,"state":"not_configured",
            "conversation_id":conversation_id,"category":action_category(parent_capability)}),
        ),
        Err(_) => Ok(
            json!({"supported":false,"enabled":false,"state":"unavailable",
            "conversation_id":conversation_id,"category":action_category(parent_capability),
            "reason":"当前无法核对回复能力或群成员范围，请检查个人工作台和钉钉连接器。"}),
        ),
    }
}

fn configure_action_authorization(
    record: &Subscription,
    owner: &str,
    conversation_id: &str,
    parent_capability: &str,
    reply_capability: &str,
    enabled: bool,
) -> Result<Value> {
    if record.owner != owner {
        return Err("CHANNEL_STREAM_NOT_FOUND".into());
    }
    let category = action_category(parent_capability);
    let id = action_authorization_id(owner, &record.id, conversation_id, category)?;
    let path = action_authorizations_path();
    let _lock = atomic_file::lock(&path)?;
    let mut rows = action_authorizations(&path)?;
    let current = rows.get(&id).cloned();
    if !enabled {
        if let Some(mut authorization) = current {
            if authorization.enabled || !authorization.approval_id.is_empty() {
                authorization.revision = authorization
                    .revision
                    .checked_add(1)
                    .ok_or("CHANNEL_ACTION_REVISION_OVERFLOW")?;
                authorization.enabled = false;
                authorization.approval_id.clear();
                rows.insert(id.clone(), authorization);
                save_action_authorizations(&path, &rows)?;
            }
        }
        return action_status(
            record,
            conversation_id,
            parent_capability,
            reply_capability,
            rows.get(&id),
        );
    }
    let mut contract = action_contract(
        record,
        conversation_id,
        parent_capability,
        reply_capability,
        true,
    )?;
    contract.audience = Some(current_action_audience(record, conversation_id)?);
    if let Some(existing) = current
        .as_ref()
        .filter(|item| item.enabled && action_contract_change(&item.contract, &contract).is_none())
    {
        let subject = existing.subject()?;
        let pending_or_approved = ApprovalManager::global()
            .subject_approval_fact(&existing.approval_id)?
            .filter(|fact| fact.subject.as_ref() == Some(&subject));
        if pending_or_approved.as_ref().is_some_and(|fact| {
            matches!(
                fact.status,
                crate::approval::types::ApprovalFactStatus::Pending
                    | crate::approval::types::ApprovalFactStatus::Approved
            )
        }) {
            return action_status(
                record,
                conversation_id,
                parent_capability,
                reply_capability,
                Some(existing),
            );
        }
    }
    let revision = current
        .as_ref()
        .map_or(Some(1), |item| item.revision.checked_add(1))
        .ok_or("CHANNEL_ACTION_REVISION_OVERFLOW")?;
    let mut authorization = ActionAuthorization {
        id: id.clone(),
        revision,
        enabled: true,
        approval_id: String::new(),
        contract,
    };
    let (title, explanation) = if category == PILOT_ACTION {
        (
            "批准工作台低风险自动回复",
            "允许对指定账号和群的核准 FAQ、版本与复现澄清、收件确认进行引用回复。",
        )
    } else {
        (
            "批准群闲聊自动回复",
            "只允许对指定群的闲聊类 @ 消息引用回复。产品答疑和工作请求需本人处理。",
        )
    };
    let fact = ApprovalManager::global().begin_action_subject_approval(
        authorization.subject()?,
        title.into(),
        format!(
            "{explanation}\n{}",
            serde_json::to_string_pretty(&authorization.contract)?
        ),
    )?;
    authorization.approval_id = fact.id;
    rows.insert(id.clone(), authorization.clone());
    save_action_authorizations(&path, &rows)?;
    action_status(
        record,
        conversation_id,
        parent_capability,
        reply_capability,
        rows.get(&id),
    )
}

fn action_grant_for_message(
    record: &Subscription,
    lease: &ChannelReceiverLease,
    message: &crate::store::local_runs::channel_records::StreamInboxEntry,
    draft: &reply_drafts::Draft,
) -> Result<Option<ChannelActionGrant>> {
    if !draft.can_start_delivery()
        || !record.enabled
        || !record.contract.scopes.first().is_some_and(|scope| {
            scope.account_mentions
                && scope.kind == crate::channels::contracts::ConversationKind::Group
        })
    {
        return Ok(None);
    }
    let category = if draft.reply_kind.is_empty() {
        SMALL_TALK_ACTION
    } else {
        PILOT_ACTION
    };
    let id = action_authorization_id(
        &record.owner,
        &record.id,
        &message.conversation_id,
        category,
    )?;
    let Some(authorization) = action_authorizations(&action_authorizations_path())?.remove(&id)
    else {
        return Ok(None);
    };
    let Ok(fact) = authorization.approved() else {
        return Ok(None);
    };
    if !message_after_action_approval(message, fact.resolved_at_unix)
        || authorization.contract.subscription_revision != record.revision
        || authorization.contract.owner != record.owner
        || authorization.contract.conversation_id != message.conversation_id
    {
        return Ok(None);
    }
    Ok(Some(ChannelActionGrant {
        authorization,
        lease: lease.clone(),
        message: message.clone(),
        auto_send_eligible: true,
        reply_kind: draft.reply_kind.clone(),
        policy_revision: draft.policy_revision,
        approved_text: draft.text.clone(),
    }))
}

pub(crate) fn verify_channel_action_grant(
    grant: &ChannelActionGrant,
    parent_capability: &str,
    input: &Value,
) -> Result<()> {
    let (record, text) = verify_channel_action_contract(grant, parent_capability, input)?;
    if text.trim().is_empty() {
        return Err("CHANNEL_ACTION_REPLY_TEXT_REQUIRED".into());
    }
    let ledger = LocalRunLedger::open_default()?;
    let (kind, current_message) = ledger
        .channel_stream_entry(&record.id, &grant.message.request_id)?
        .ok_or("CHANNEL_ACTION_SOURCE_MESSAGE_UNAVAILABLE")?;
    if kind != crate::channels::contracts::ConversationKind::Group
        || current_message.conversation_id != grant.message.conversation_id
        || current_message.message_id != grant.message.message_id
        || current_message.sender_id != grant.message.sender_id
        || current_message.text != grant.message.text
    {
        return Err("CHANNEL_ACTION_SOURCE_MESSAGE_CHANGED".into());
    }
    ledger.validate_channel_receiver(&grant.lease, now())?;
    Ok(())
}

fn verify_channel_action_contract(
    grant: &ChannelActionGrant,
    parent_capability: &str,
    input: &Value,
) -> Result<(Subscription, String)> {
    if !grant.auto_send_eligible
        || grant.authorization.contract.parent_capability != parent_capability
        || grant.authorization.contract.category != action_category(parent_capability)
        || !grant
            .authorization
            .contract
            .allows_sender(&grant.message.sender_id)
    {
        return Err("CHANNEL_ACTION_SCOPE_MISMATCH".into());
    }
    let persisted = action_authorizations(&action_authorizations_path())?
        .remove(&grant.authorization.id)
        .ok_or("CHANNEL_ACTION_AUTHORIZATION_REVOKED")?;
    if persisted != grant.authorization || !persisted.enabled {
        return Err("CHANNEL_ACTION_AUTHORIZATION_REVOKED".into());
    }
    let fact = grant.authorization.approved()?;
    if !message_after_action_approval(&grant.message, fact.resolved_at_unix) {
        return Err("CHANNEL_ACTION_MESSAGE_PREDATES_APPROVAL".into());
    }
    let path = subscriptions_path();
    let record = subscriptions(&path)?
        .remove(&grant.authorization.contract.subscription_id)
        .ok_or("CHANNEL_ACTION_SUBSCRIPTION_UNAVAILABLE")?;
    ensure_current(&path, &record)?;
    verified_connector(&record)?;
    if record.revision != grant.authorization.contract.subscription_revision
        || record.owner != grant.authorization.contract.owner
        || !record.contract.scopes.first().is_some_and(|scope| {
            scope.account_mentions
                && scope.kind == crate::channels::contracts::ConversationKind::Group
                && scope.organization_id == grant.authorization.contract.organization_id
                && scope.account_id == grant.authorization.contract.account_id
        })
        || grant.message.conversation_id != grant.authorization.contract.conversation_id
        || grant.message.message_id.is_empty()
        || grant.message.sender_id.is_empty()
    {
        return Err("CHANNEL_ACTION_SUBSCRIPTION_SCOPE_CHANGED".into());
    }
    let parent = grant.authorization.contract.parent_capability.as_str();
    let reply = grant.authorization.contract.reply_capability.as_str();
    let current = action_contract(
        &record,
        &grant.authorization.contract.conversation_id,
        parent,
        reply,
        false,
    )?;
    // Live audience checks run before the ledger transaction and again before
    // Broker delegation, so the transaction never waits on a plugin process.
    if let Some(change) =
        action_target_or_capability_change(&grant.authorization.contract, &current)
    {
        return Err(match change {
            ActionContractChange::TargetOrSenderScope => "CHANNEL_ACTION_SCOPE_CHANGED",
            ActionContractChange::CapabilitySemantics => "CHANNEL_ACTION_CAPABILITY_CHANGED",
            ActionContractChange::MissingApprovedAudience
            | ActionContractChange::MissingApprovedAudienceCapability => {
                "CHANNEL_ACTION_AUDIENCE_UNAVAILABLE"
            }
        }
        .into());
    }
    let reply_input = input.get("reply").ok_or("CHANNEL_ACTION_REPLY_REQUIRED")?;
    for (field, expected) in [
        (
            "organization_id",
            grant.authorization.contract.organization_id.as_str(),
        ),
        (
            "account_id",
            grant.authorization.contract.account_id.as_str(),
        ),
        ("conversation_id", grant.message.conversation_id.as_str()),
        ("message_id", grant.message.message_id.as_str()),
        ("sender_id", grant.message.sender_id.as_str()),
    ] {
        if reply_input[field].as_str() != Some(expected) {
            return Err("CHANNEL_ACTION_REPLY_TARGET_CHANGED".into());
        }
    }
    let text = reply_input["text"]
        .as_str()
        .ok_or("CHANNEL_ACTION_REPLY_TEXT_REQUIRED")?;
    if grant.authorization.contract.category == PILOT_ACTION {
        let parent_input =
            input.get("reply_kind").is_some() || input.get("policy_revision").is_some();
        if (parent_input
            && (input["reply_kind"].as_str() != Some(grant.reply_kind.as_str())
                || input["policy_revision"].as_u64() != Some(grant.policy_revision)))
            || text != grant.approved_text
            || !pilot_reply_allowed(&grant.reply_kind, &grant.message.text, text)
        {
            return Err("CHANNEL_ACTION_PILOT_REPLY_INVALID".into());
        }
    } else if !small_talk_reply_allowed(&grant.message.text, text) {
        return Err("CHANNEL_ACTION_SMALL_TALK_ONLY".into());
    }
    Ok((record, text.to_owned()))
}

fn pilot_reply_allowed(kind: &str, message: &str, reply: &str) -> bool {
    if reply.trim().is_empty()
        || reply.chars().count() > 900
        || reply.contains(['\0', '@'])
        || reply.contains("http://")
        || reply.contains("https://")
        || [
            "承诺",
            "赔偿",
            "退款",
            "报价",
            "合同",
            "排期",
            "上线时间",
            "密码",
            "密钥",
            "绕过",
            "保密",
        ]
        .iter()
        .any(|term| message.contains(term))
    {
        return false;
    }
    match kind {
        "approved_faq" => true,
        "clarify_version" => reply == "请问你使用的是哪个版本？",
        "clarify_reproduction" => reply == "能补充一下发生问题时的操作步骤和错误提示吗？",
        "acknowledge_receipt" => reply == "已收到，谢谢。",
        _ => false,
    }
}

fn small_talk_reply_allowed(message: &str, reply: &str) -> bool {
    let message = message.to_lowercase();
    let reply = reply.trim();
    let blocked = [
        "svn", "himind", "unity", "ue4", "ue5", "产品", "版本", "仓库", "提交", "通知", "权限",
        "安装", "配置", "检出", "上传", "修复", "需求", "项目", "工作", "调试", "发布", "验收",
        "故障", "报错",
    ];
    !reply.is_empty()
        && reply.chars().count() <= 1500
        && !reply.contains("[待人工]")
        && !reply.contains("http://")
        && !reply.contains("https://")
        && !blocked
            .iter()
            .any(|term| message.contains(term) || reply.to_lowercase().contains(term))
}

fn subscriptions(path: &Path) -> Result<BTreeMap<String, Subscription>> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

// Receive and organize under the same revision fence, concurrently. The
// exclusive configure/enable/disable path still waits for authorized writes.
fn read_policy(path: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(atomic_file::lock_path(path))?;
    FileExt::lock_shared(&file)?;
    Ok(file)
}

fn save(path: &Path, records: &BTreeMap<String, Subscription>) -> Result<()> {
    Ok(atomic_file::atomic_write(
        path,
        &serde_json::to_vec_pretty(records)?,
    )?)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn connector(id: &str) -> Result<(PluginRegistryItem, PathBuf, String)> {
    let (plugin, binary) = connector_entry(id)?;
    let sha256 = digest(&fs::read(&binary)?);
    Ok((plugin, binary, sha256))
}

fn connector_entry(id: &str) -> Result<(PluginRegistryItem, PathBuf)> {
    let plugin = plugin::find_plugin(id)?
        .filter(|plugin| {
            plugin.enabled
                && plugin.status == "installed"
                && plugin.runtime == "process-jsonrpc-stdio"
                && plugin
                    .permissions
                    .iter()
                    .any(|permission| permission == CONNECTOR_PERMISSION)
        })
        .ok_or("CHANNEL_STREAM_CONNECTOR_UNAVAILABLE")?;
    let binary = plugin::plugin_manifest_entry(&plugin)?;
    Ok((plugin, binary))
}

fn validate_scopes(scopes: &[Scope]) -> Result<()> {
    let first = scopes.first().ok_or("CHANNEL_STREAM_SCOPE_REQUIRED")?;
    if scopes.len() > 16 {
        return Err("CHANNEL_STREAM_SCOPE_LIMIT".into());
    }
    if scopes.iter().any(Scope::account_wide) && scopes.len() != 1 {
        return Err("CHANNEL_STREAM_ACCOUNT_SCOPE_MUST_BE_INDEPENDENT".into());
    }
    let mut groups = 0;
    let mut peers = BTreeSet::new();
    let mut conversations = BTreeSet::new();
    for scope in scopes {
        scope.validate()?;
        if scope.account_id != first.account_id || scope.organization_id != first.organization_id {
            return Err("CHANNEL_STREAM_ACCOUNT_MISMATCH".into());
        }
        if let Some(peer) = &scope.peer_id {
            if !peers.insert(peer) {
                return Err("CHANNEL_STREAM_PEER_DUPLICATE".into());
            }
        } else {
            groups += 1;
        }
        for route in &scope.routes {
            if !conversations.insert(&route.conversation_id) {
                return Err("CHANNEL_STREAM_ROUTE_DUPLICATE".into());
            }
        }
    }
    if groups > 1 {
        return Err("CHANNEL_STREAM_GROUP_SCOPE_DUPLICATE".into());
    }
    Ok(())
}

fn subscription_id(owner: &str, connector_id: &str, scope: &Scope) -> Result<String> {
    let account = scope.account_key()?;
    let identity = match (scope.account_mentions, scope.account_direct) {
        (true, false) => serde_json::to_vec(&(owner, connector_id, account, "account-mentions"))?,
        (false, true) => serde_json::to_vec(&(owner, connector_id, account, "account-direct"))?,
        _ => serde_json::to_vec(&(owner, connector_id, account))?,
    };
    Ok(format!("stream-{}", digest(&identity)))
}

fn owned<'a>(
    records: &'a BTreeMap<String, Subscription>,
    id: &str,
    owner: &str,
) -> Result<&'a Subscription> {
    records
        .get(id)
        .filter(|record| record.owner == owner)
        .ok_or_else(|| "CHANNEL_STREAM_NOT_FOUND".into())
}

fn view(record: &Subscription) -> Result<Value> {
    let subject = record.subject()?;
    let approval = ApprovalManager::global()
        .subject_approval_fact(&record.approval_id)?
        .filter(|fact| fact.subject.as_ref() == Some(&subject));
    Ok(json!({
        "id": record.id, "revision": record.revision, "connector_id": record.contract.connector_id,
        "scopes": record.contract.scopes, "enabled": record.enabled,
        "reply_drafts": record.contract.reply_drafts,
        "approval": approval.map(|fact| fact.status),
        "status": stream_status(&record.id),
    }))
}

pub(crate) fn invoke(
    gateway: &CapabilityGateway,
    plugin_id: &str,
    view_id: &str,
    input: Value,
) -> Result<Value> {
    let owner = format!("{plugin_id}/{view_id}");
    let request: Request = serde_json::from_value(input)?;
    if let Request::DraftReplay { replay_id, step } = request {
        let view = plugin::plugin_view_entry(plugin_id, view_id)?
            .filter(|(plugin, _, _)| {
                plugin
                    .permissions
                    .iter()
                    .any(|permission| permission == ORGANIZE_PERMISSION)
            })
            .ok_or("CHANNEL_DRAFT_REPLAY_DENIED")?;
        if !view
            .1
            .external_capabilities
            .iter()
            .any(|capability| capability == ENTRY)
        {
            return Err("CHANNEL_DRAFT_REPLAY_DENIED".into());
        }
        return reply_replay::run(&owner, &replay_id, step);
    }
    let path = subscriptions_path();
    // The file is replaced atomically. Only subscription writers serialize;
    // reading a message must not queue behind receiver or approval writes.
    let _lock = match &request {
        Request::Configure { .. }
        | Request::Enable { .. }
        | Request::Disable { .. }
        | Request::ActionConfigure { .. } => Some(atomic_file::lock(&path)?),
        _ => None,
    };
    let mut records = subscriptions(&path)?;
    match request {
        Request::Configure {
            connector_id,
            scopes,
            organizer,
            reply_drafts,
        } => {
            validate_scopes(&scopes)?;
            if (scopes[0].account_wide() && reply_drafts)
                || ((scopes[0].account_wide() || reply_drafts) != organizer.is_some())
            {
                return Err("CHANNEL_STREAM_ORGANIZER_SCOPE_INVALID".into());
            }
            let (connector, _, sha256) = self::connector(&connector_id)?;
            check_account_connector(&connector, &scopes[0])?;
            let id = subscription_id(&owner, &connector_id, &scopes[0])?;
            let revision = records
                .get(&id)
                .map_or(Some(1), |old| old.revision.checked_add(1))
                .ok_or("CHANNEL_STREAM_REVISION_OVERFLOW")?;
            let mut record = Subscription {
                id: id.clone(),
                owner,
                revision,
                enabled: false,
                approval_id: String::new(),
                contract: Contract {
                    connector_id,
                    connector_version: connector.version,
                    connector_sha256: sha256,
                    scopes,
                    organizer,
                    reply_drafts,
                },
            };
            if record.contract.organizer.is_some() {
                stream_organizer(&record)?;
            }
            let subject = record.subject()?;
            let description = if record.contract.reply_drafts {
                format!(
                    "允许 {} 接收以下指定会话和发送者的消息。启用会话闲聊时，HiMind 受管 AI 对话可使用当前消息、引用及有限同会话前文生成本地审阅草稿。\n{}",
                    connector.name, serde_json::to_string_pretty(&record.contract.scopes)?
                )
            } else if let Some(handler) = &record.contract.organizer {
                let scope = if record.contract.scopes[0].account_direct {
                    "全部单聊消息。原文留在个人收件箱，本地待办只保存行动摘要和出处。"
                } else {
                    "全部群内个人 @"
                };
                format!(
                    "允许 {} 接收所选账号的{}\n由 {} 整理成本地待办或待确认。此授权不包含回复或 Workflow 执行。\n{}",
                    connector.name, scope, handler, serde_json::to_string_pretty(&record.contract.scopes)?
                )
            } else {
                format!(
                    "允许 {} 接收以下明确选择的会话和发送者。\n此授权只允许接收。\n{}",
                    connector.name,
                    serde_json::to_string_pretty(&record.contract.scopes)?
                )
            };
            let fact = ApprovalManager::global().begin_subject_approval(
                subject,
                "接收实时会话消息".into(),
                description,
            )?;
            record.approval_id = fact.id;
            records.insert(id, record.clone());
            save(&path, &records)?;
            view(&record)
        }
        Request::Enable { id } => {
            let mut record = owned(&records, &id, &owner)?.clone();
            record.enabled = true;
            record.approved()?;
            verified_connector(&record)?;
            records.insert(id, record.clone());
            save(&path, &records)?;
            view(&record)
        }
        Request::Disable { id } => {
            let mut record = owned(&records, &id, &owner)?.clone();
            let current_subject = record.subject()?;
            let has_grant = ApprovalManager::global()
                .subject_approval_fact(&record.approval_id)?
                .is_some_and(|fact| fact.subject.as_ref() == Some(&current_subject));
            if has_grant || record.enabled {
                record.enabled = false;
                record.revision = record
                    .revision
                    .checked_add(1)
                    .ok_or("CHANNEL_STREAM_REVISION_OVERFLOW")?;
                records.insert(id, record.clone());
                save(&path, &records)?;
            }
            view(&record)
        }
        Request::List => Ok(
            json!({"account_mentions_supported":true,"account_direct_supported":true,"reply_drafts_supported":true,"draft_replay_supported":true,"subscriptions": records.values()
            .filter(|record| record.owner == owner).map(view).collect::<Result<Vec<_>>>()?}),
        ),
        Request::DraftReplay { .. } => unreachable!("replay is separate from subscription state"),
        Request::Inbox { id } => {
            let record = owned(&records, &id, &owner)?;
            // Pausing receipt does not make already admitted messages disappear.
            let ledger = LocalRunLedger::open_default()?;
            let mut groups = Vec::new();
            for scope in &record.contract.scopes {
                let mut messages = ledger.list_channel_stream_entries(&id, scope, 50)?;
                if scope.kind == crate::channels::contracts::ConversationKind::Direct {
                    // Raw DM is a desktop-only review surface. It is not shared
                    // through the capability registry, Broker or background logs.
                    for message in &mut messages {
                        message
                            .text
                            .truncate(message.text.floor_char_boundary(24_000));
                    }
                }
                let messages = messages
                    .into_iter()
                    .map(|message| -> Result<Value> {
                        let mut value = serde_json::to_value(&message)?;
                        if let Some(draft) = reply_drafts::projection(
                            &ledger,
                            &owner,
                            &record.contract.connector_id,
                            &record.id,
                            scope,
                            &message,
                        )? {
                            value["response_draft"] = serde_json::to_value(draft)?;
                        }
                        // The quoted text is used locally for drafting. The review surface shows
                        // the original inbox message and which context actually made it into scope.
                        value
                            .as_object_mut()
                            .ok_or("CHANNEL_STREAM_MESSAGE_INVALID")?
                            .remove("quote");
                        Ok(value)
                    })
                    .collect::<Result<Vec<_>>>()?;
                groups.push(json!({"kind":scope.kind,"messages":messages}));
            }
            Ok(json!({"id":id,"inbox":groups}))
        }
        Request::Material {
            id,
            request_id,
            excerpt,
        } => {
            let record = owned(&records, &id, &owner)?;
            let ledger = LocalRunLedger::open_default()?;
            let (kind, mut message) = ledger
                .channel_stream_entry(&id, &request_id)?
                .ok_or("CHANNEL_STREAM_MESSAGE_NOT_FOUND")?;
            let scope = record
                .contract
                .scopes
                .iter()
                .find(|scope| {
                    scope.kind == kind && scope.allows(&message.conversation_id, &message.sender_id)
                })
                .ok_or("CHANNEL_STREAM_SCOPE_CHANGED")?;
            match kind {
                crate::channels::contracts::ConversationKind::Direct => {
                    message.text = selected_excerpt(&message.text, excerpt.as_deref())?.to_owned();
                    message.sender_id.clear();
                }
                crate::channels::contracts::ConversationKind::Group => {
                    if excerpt.is_some() {
                        return Err("CHANNEL_STREAM_GROUP_EXCERPT_UNEXPECTED".into());
                    }
                }
            }
            message.quote = None;
            Ok(json!({"kind":kind, "organization_id":scope.organization_id,
                "account_id":scope.account_id, "message":message}))
        }
        Request::ReadMessage {
            id,
            request_id,
            mark_read,
        } => {
            let record = owned(&records, &id, &owner)?;
            let ledger = LocalRunLedger::open_default()?;
            let (kind, mut message) = ledger
                .channel_stream_entry(&id, &request_id)?
                .ok_or("CHANNEL_STREAM_MESSAGE_NOT_FOUND")?;
            let scope = record
                .contract
                .scopes
                .iter()
                .find(|scope| {
                    scope.kind == kind && scope.allows(&message.conversation_id, &message.sender_id)
                })
                .ok_or("CHANNEL_STREAM_SCOPE_CHANGED")?;
            let draft = reply_drafts::projection(
                &ledger,
                &owner,
                &record.contract.connector_id,
                &record.id,
                scope,
                &message,
            )?;
            message
                .text
                .truncate(message.text.floor_char_boundary(24_000));
            message.quote = None;
            let workflow_runs = workflows::message_status(&ledger, &owner, &id, kind, &message)?;
            if mark_read && record.enabled {
                let _policy = read_policy(&path)?;
                ensure_current(&path, record)?;
                ledger.mark_desktop_im_read(&desktop_inbox::scope(record, scope)?, &request_id)?;
            }
            let mut message = serde_json::to_value(message)?;
            if let Some(draft) = draft {
                message["response_draft"] = serde_json::to_value(draft)?;
            }
            Ok(
                json!({"kind":kind,"organization_id":scope.organization_id,"account_id":scope.account_id,
                "message":message,"workflow_runs":workflow_runs}),
            )
        }
        Request::WorkflowConfigure { id, rule } => {
            let record = owned(&records, &id, &owner)?;
            record.approved()?;
            verified_connector(record)?;
            group_scope(record, &rule.conversation_id, &rule.sender_ids)?;
            workflows::configure(gateway, &owner, id, record.revision, rule)
        }
        Request::WorkflowChange {
            id,
            rule_id,
            enable,
        } => {
            let record = owned(&records, &id, &owner)?;
            if enable {
                record.approved()?;
                verified_connector(record)?;
            }
            workflows::change(gateway, &owner, &id, &rule_id, enable)
        }
        Request::WorkflowList { id } => {
            owned(&records, &id, &owner)?;
            Ok(json!({"rules": workflows::list(&owner, &id)?}))
        }
        Request::ActionStatus {
            id,
            conversation_id,
            parent_capability,
            reply_capability,
        } => {
            let record = owned(&records, &id, &owner)?;
            record.approved()?;
            let auth_path = action_authorizations_path();
            let rows = action_authorizations(&auth_path)?;
            let action_id = action_authorization_id(
                &owner,
                &record.id,
                &conversation_id,
                action_category(&parent_capability),
            )?;
            action_status(
                record,
                &conversation_id,
                &parent_capability,
                &reply_capability,
                rows.get(&action_id),
            )
        }
        Request::ActionConfigure {
            id,
            conversation_id,
            parent_capability,
            reply_capability,
            enabled,
        } => {
            let record = owned(&records, &id, &owner)?;
            record.approved()?;
            verified_connector(record)?;
            configure_action_authorization(
                record,
                &owner,
                &conversation_id,
                &parent_capability,
                &reply_capability,
                enabled,
            )
        }
    }
}

fn group_scope(
    record: &Subscription,
    conversation_id: &str,
    sender_ids: &[String],
) -> Result<Scope> {
    let mut scope = record
        .contract
        .scopes
        .iter()
        .find(|scope| {
            scope.kind == crate::channels::contracts::ConversationKind::Group
                && !sender_ids.is_empty()
                && sender_ids
                    .iter()
                    .all(|sender| scope.allows_explicit_route(conversation_id, sender))
        })
        .cloned()
        .ok_or("CHANNEL_WORKFLOW_GROUP_SENDER_NOT_ALLOWED")?;
    scope.routes = vec![super::Route {
        conversation_id: conversation_id.to_owned(),
        sender_ids: sender_ids.to_vec(),
    }];
    Ok(scope)
}

#[cfg(test)]
#[test]
fn account_mentions_has_its_own_subscription_and_cannot_grant_workflow_scope() {
    use crate::channels::contracts::ConversationKind;
    let account = Scope {
        version: super::VERSION,
        kind: ConversationKind::Group,
        organization_id: "org".into(),
        account_id: "reader".into(),
        peer_id: None,
        account_mentions: true,
        account_direct: false,
        routes: vec![],
    };
    let mut explicit = account.clone();
    explicit.account_mentions = false;
    explicit.routes.push(super::Route {
        conversation_id: "group".into(),
        sender_ids: vec!["sender".into()],
    });
    assert!(validate_scopes(&[account.clone(), explicit.clone()]).is_err());
    assert!(account.allows("group", "sender"));
    assert!(!account.allows_explicit_route("group", "sender"));
    assert_ne!(
        subscription_id("fixture/view", "fixture.connector", &account).unwrap(),
        subscription_id("fixture/view", "fixture.connector", &explicit).unwrap()
    );
    let record = Subscription {
        id: "fixture".into(),
        owner: "fixture/view".into(),
        enabled: true,
        approval_id: "fixture-approval".into(),
        revision: 1,
        contract: Contract {
            connector_id: "fixture.connector".into(),
            connector_version: "1.0.0".into(),
            connector_sha256: "fixture".into(),
            scopes: vec![account],
            organizer: Some("fixture.message.organize".into()),
            reply_drafts: false,
        },
    };
    assert!(group_scope(&record, "group", &["sender".into()]).is_err());
    let before = record.subject().unwrap();
    let mut changed = record;
    changed.contract.organizer = Some("fixture.other.organize".into());
    assert_ne!(before, changed.subject().unwrap());
}

pub(in crate::channels) fn workflow_scope(rule: &workflow_trigger::Contract) -> Result<Scope> {
    let records = subscriptions(&subscriptions_path())?;
    let record = owned(&records, &rule.subscription_id, &rule.owner)?;
    if record.revision != rule.subscription_revision {
        return Err("CHANNEL_WORKFLOW_RECEIVE_SCOPE_CHANGED".into());
    }
    record.approved()?;
    group_scope(record, &rule.conversation_id, &rule.sender_ids)
}

pub(in crate::channels) fn check_workflow_subscription(
    rule: &workflow_trigger::Contract,
) -> Result<()> {
    workflow_scope(rule)?;
    let records = subscriptions(&subscriptions_path())?;
    let record = owned(&records, &rule.subscription_id, &rule.owner)?;
    verified_connector(record)?;
    Ok(())
}

fn selected_excerpt<'a>(original: &str, selected: Option<&'a str>) -> Result<&'a str> {
    let excerpt = selected
        .map(str::trim)
        .filter(|text| !text.is_empty() && text.chars().count() <= 600 && original.contains(text))
        .ok_or("CHANNEL_STREAM_EXACT_PRIVATE_SELECTION_REQUIRED")?;
    let lower = excerpt.to_ascii_lowercase();
    if [
        "-----begin ",
        "password=",
        "password:",
        "token=",
        "token:",
        "api_key",
        "private_key",
        "密码",
        "私钥",
        "访问令牌",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return Err("CHANNEL_STREAM_PRIVATE_CREDENTIAL_MATERIAL".into());
    }
    Ok(excerpt)
}

#[cfg(test)]
#[test]
fn account_group_action_identity_and_small_talk_classification_are_narrow() {
    let first = action_authorization_id(
        "work-log.timeline",
        "stream-account",
        "approved-group",
        SMALL_TALK_ACTION,
    )
    .unwrap();
    assert_eq!(
        first,
        action_authorization_id(
            "work-log.timeline",
            "stream-account",
            "approved-group",
            SMALL_TALK_ACTION
        )
        .unwrap()
    );
    assert_ne!(
        first,
        action_authorization_id(
            "work-log.timeline",
            "other-stream",
            "approved-group",
            SMALL_TALK_ACTION
        )
        .unwrap()
    );
    assert_ne!(
        first,
        action_authorization_id(
            "work-log.timeline",
            "stream-account",
            "other-group",
            SMALL_TALK_ACTION
        )
        .unwrap()
    );
    assert_ne!(
        first,
        action_authorization_id(
            "work-log.timeline",
            "stream-account",
            "approved-group",
            PILOT_ACTION,
        )
        .unwrap()
    );
    assert_eq!(action_category(PILOT_SEND_CAPABILITY), PILOT_ACTION);
    assert!(pilot_reply_allowed(
        "acknowledge_receipt",
        "谢谢",
        "已收到，谢谢。"
    ));
    assert!(!pilot_reply_allowed(
        "acknowledge_receipt",
        "谢谢",
        "已收到，今天会修好。"
    ));
    assert!(!pilot_reply_allowed(
        "approved_faq",
        "请告诉我密码",
        "在设置中查看。"
    ));
    assert!(small_talk_reply_allowed(
        "@我 周末过得怎么样？",
        "周末挺好的，谢谢你！"
    ));
    assert!(!small_talk_reply_allowed(
        "@我 周末过得怎么样？",
        "我已经修好工作台了。"
    ));
    assert!(!small_talk_reply_allowed(
        "@我 SVN 通知没收到",
        "周末挺好的，谢谢你！"
    ));
    assert!(!small_talk_reply_allowed(
        "@我 周末过得怎么样？",
        "请看 https://example.invalid"
    ));
    let mut message = StreamInboxEntry {
        request_id: "request".into(),
        conversation_id: "approved-group".into(),
        sender_id: "sender".into(),
        sender: String::new(),
        quote: None,
        message_id: "message".into(),
        occurred_at_ms: Some(101_000),
        received_at: 102,
        text: "早上好".into(),
    };
    assert!(message_after_action_approval(&message, 100));
    assert!(!message_after_action_approval(&message, 102));
    message.occurred_at_ms = None;
    assert!(!message_after_action_approval(&message, 100));
}

#[cfg(test)]
#[test]
fn private_material_requires_exact_bounded_selection() {
    let source = "项目交接：验收素材 v2\npassword: fixture-secret";
    assert_eq!(
        selected_excerpt(source, Some("验收素材 v2")).unwrap(),
        "验收素材 v2"
    );
    assert!(selected_excerpt(source, None).is_err());
    assert!(selected_excerpt(source, Some("并不存在的原文")).is_err());
    assert!(selected_excerpt(source, Some("password: fixture-secret")).is_err());
}

static STATUS: std::sync::LazyLock<std::sync::Mutex<BTreeMap<String, String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(BTreeMap::new()));

fn stream_status(id: &str) -> String {
    STATUS
        .lock()
        .ok()
        .and_then(|statuses| statuses.get(id).cloned())
        .unwrap_or_else(|| "stopped".into())
}

fn status(id: &str, value: &str) {
    if let Ok(mut statuses) = STATUS.lock() {
        statuses.insert(id.into(), value.into());
    }
}

fn verified_connector(record: &Subscription) -> Result<(PluginRegistryItem, PathBuf)> {
    let (connector, binary, digest) = connector(&record.contract.connector_id)?;
    if connector.version != record.contract.connector_version
        || digest != record.contract.connector_sha256
    {
        return Err("CHANNEL_STREAM_CONNECTOR_CHANGED".into());
    }
    check_account_connector(&connector, &record.contract.scopes[0])?;
    let (id, view) = record
        .owner
        .split_once('/')
        .ok_or("CHANNEL_STREAM_OWNER_INVALID")?;
    let Some((_, contribution, _)) = plugin::plugin_view_entry(id, view)? else {
        return Err("CHANNEL_STREAM_OWNER_UNAVAILABLE".into());
    };
    if !contribution
        .external_capabilities
        .iter()
        .any(|id| id == ENTRY)
    {
        return Err("CHANNEL_STREAM_OWNER_UNAVAILABLE".into());
    }
    Ok((connector, binary))
}

fn check_account_connector(connector: &PluginRegistryItem, scope: &Scope) -> Result<()> {
    for (enabled, permission) in [
        (scope.account_mentions, ACCOUNT_MENTIONS_PERMISSION),
        (scope.account_direct, ACCOUNT_DIRECT_PERMISSION),
    ] {
        if enabled && !connector.permissions.iter().any(|id| id == permission) {
            return Err("CHANNEL_STREAM_CONNECTOR_ACCOUNT_SCOPE_UNSUPPORTED".into());
        }
    }
    Ok(())
}

fn stream_organizer(record: &Subscription) -> Result<(PluginRegistryItem, &str)> {
    let capability = record
        .contract
        .organizer
        .as_deref()
        .ok_or("CHANNEL_STREAM_ORGANIZER_REQUIRED")?;
    let (owner, view) = record
        .owner
        .split_once('/')
        .ok_or("CHANNEL_STREAM_OWNER_INVALID")?;
    let (plugin, contribution, _) =
        plugin::plugin_view_entry(owner, view)?.ok_or("CHANNEL_STREAM_OWNER_UNAVAILABLE")?;
    if !contribution
        .external_capabilities
        .iter()
        .any(|id| id == ENTRY)
        || !plugin
            .permissions
            .iter()
            .any(|id| id == ORGANIZE_PERMISSION)
        || !plugin.capabilities.iter().any(|entry| {
            entry.id == capability
                && entry.risk_level == "local_write"
                && entry.availability == "local"
                && !entry.broker_export
                && entry.broker_write_scope.is_none()
                && entry.timeout_seconds <= 10
        })
    {
        return Err("CHANNEL_STREAM_ORGANIZER_UNAVAILABLE".into());
    }
    Ok((plugin, capability))
}

fn decide_stream_response(
    plugin: &PluginRegistryItem,
    capability: &str,
    path: &Path,
    record: &Subscription,
    ledger: &LocalRunLedger,
    lease: &Mutex<ChannelReceiverLease>,
    scope: &Scope,
    message: &StreamInboxEntry,
    check: &dyn Fn() -> Result<()>,
) -> Result<Value> {
    check()?;
    let mut environment = vec![("HIMIND_CHANNEL_ORGANIZER".into(), capability.into())];
    let broker = if scope.kind == crate::channels::contracts::ConversationKind::Group
        && plugin.id == "com.himind.work-log"
        && capability == WORKBENCH_ORGANIZER
        && plugin
            .capability_dependencies
            .iter()
            .any(|dependency| dependency == WORKBENCH_TEXT_MODEL)
    {
        let path = path.to_owned();
        let record = record.clone();
        let ledger = ledger.clone();
        let receiver = lease
            .lock()
            .map_err(|_| "CHANNEL_STREAM_LEASE_UNAVAILABLE")?
            .clone();
        let used = std::sync::atomic::AtomicBool::new(false);
        let dispatch: Dispatcher = Arc::new(move |_, input, _call_id| {
            let _policy = read_policy(&path).map_err(|error| error.to_string())?;
            ensure_current(&path, &record).map_err(|error| error.to_string())?;
            ledger
                .validate_channel_receiver(&receiver, now())
                .map_err(|error| error.to_string())?;
            if used.swap(true, std::sync::atomic::Ordering::AcqRel) {
                return Err("CHANNEL_RESPONSE_MODEL_ALREADY_USED".into());
            }
            crate::app::ai_capability_bus::execute_channel_text(&input, Duration::from_secs(7))
                .map_err(|error| error.to_string())
        });
        CapabilityBrokerSession::start(
            &plugin.id,
            capability,
            &message.request_id,
            &[WORKBENCH_TEXT_MODEL.into()],
            vec![capability.into()],
            Duration::from_secs(10),
            dispatch,
        )?
    } else {
        None
    };
    if let Some(broker) = &broker {
        environment.push((BROKER_URL_ENV.into(), broker.url.clone()));
        environment.push((BROKER_TOKEN_ENV.into(), broker.token.clone()));
    }
    plugin::invoke_plugin_capability_checked(
        plugin,
        capability,
        json!({"operation":"response", "material":{
            "subscription_id":record.id, "kind":scope.kind, "organization_id":scope.organization_id,
            "account_id":scope.account_id, "message": {
                "conversation_id":message.conversation_id, "sender_id":message.sender_id,
                "message_id":message.message_id, "request_id":message.request_id,
                "occurred_at_ms":message.occurred_at_ms, "received_at":message.received_at,
                "text":message.text.chars().take(1501).collect::<String>()
            }
        }}),
        None,
        &environment,
        false,
        Some(check),
    )
}

fn organize_pending(
    path: &Path,
    record: &Subscription,
    ledger: &LocalRunLedger,
    lease: &Mutex<ChannelReceiverLease>,
    after: &mut Option<i64>,
    gateway: &CapabilityGateway,
) -> Result<()> {
    let scope = &record.contract.scopes[0];
    let pending = {
        let lease = lease
            .lock()
            .map_err(|_| "CHANNEL_STREAM_LEASE_UNAVAILABLE")?;
        ledger
            .pending_channel_inbox(&lease, now(), *after, 1)?
            .pop()
    };
    let Some(pending) = pending else {
        *after = None;
        return Ok(());
    };
    *after = Some(pending.rowid);
    let event = &pending.record.event;
    let finish = |outcome| -> Result<()> {
        let lease = lease
            .lock()
            .map_err(|_| "CHANNEL_STREAM_LEASE_UNAVAILABLE")?;
        ledger.finish_channel_inbox(&lease, now(), &event.external_event_id, outcome)?;
        Ok(())
    };
    let check = || -> Result<()> {
        ensure_current(path, record)?;
        let lease = lease
            .lock()
            .map_err(|_| "CHANNEL_STREAM_LEASE_UNAVAILABLE")?;
        ledger.validate_channel_receiver(&lease, now())?;
        Ok(())
    };
    if record.contract.reply_drafts {
        let Some(scope) = record.contract.scopes.iter().find(|scope| {
            scope.kind == event.conversation_kind
                && scope.allows_explicit_route(
                    &event.external_conversation_id,
                    &event.external_sender_id,
                )
        }) else {
            return finish(ChannelInboxOutcome::Ignored);
        };
        check()?;
        let (plugin, capability) = stream_organizer(record)?;
        let (_, message) = ledger
            .channel_stream_entry(&record.id, &pending.record.request_id)?
            .ok_or("CHANNEL_STREAM_MESSAGE_NOT_FOUND")?;
        let fact = ApprovalManager::global()
            .subject_approval_fact(&record.approval_id)?
            .ok_or("CHANNEL_STREAM_APPROVAL_UNAVAILABLE")?;
        let approved_at = i64::try_from(fact.resolved_at_unix.max(fact.created_at_unix))?;
        if message.received_at < approved_at
            || message
                .occurred_at_ms
                .is_none_or(|at| at.div_euclid(1000) < approved_at)
        {
            return finish(ChannelInboxOutcome::Ignored);
        }
        let decide = || {
            decide_stream_response(
                &plugin, capability, path, record, ledger, lease, scope, &message, &check,
            )
        };
        if reply_drafts::process(
            ledger,
            &record.owner,
            &record.contract.connector_id,
            &record.id,
            &record.approval_id,
            approved_at,
            scope,
            &message,
            now(),
            decide,
            check,
        )? {
            return finish(ChannelInboxOutcome::Completed);
        }
        return Ok(());
    }
    let _policy = read_policy(path)?;
    ensure_current(path, record)?;
    if event.conversation_kind != scope.kind || !scope.account_wide() {
        return finish(ChannelInboxOutcome::Ignored);
    }
    let (plugin, capability) = stream_organizer(record)?;
    let (_, mut message) = ledger
        .channel_stream_entry(&record.id, &pending.record.request_id)?
        .ok_or("CHANNEL_STREAM_MESSAGE_NOT_FOUND")?;
    if scope.account_direct && message.text.chars().count() > 160 {
        message.text.clear();
    }
    message.quote = None;
    plugin::invoke_plugin_capability_checked(
        &plugin,
        capability,
        json!({"material": {
            "subscription_id": record.id, "kind": scope.kind,
            "organization_id": scope.organization_id, "account_id": scope.account_id,
            "message": message
        }}),
        None,
        &[("HIMIND_CHANNEL_ORGANIZER".into(), capability.into())],
        false,
        Some(&check),
    )?;
    drop(_policy);
    if scope.account_mentions
        && event.conversation_kind == crate::channels::contracts::ConversationKind::Group
    {
        let Some((_, message)) =
            ledger.channel_stream_entry(&record.id, &pending.record.request_id)?
        else {
            return Err("CHANNEL_STREAM_MESSAGE_NOT_FOUND".into());
        };
        let Some(reply_scope) = message_route_scope(scope, &message)? else {
            return finish(ChannelInboxOutcome::Ignored);
        };
        let fact = ApprovalManager::global()
            .subject_approval_fact(&record.approval_id)?
            .ok_or("CHANNEL_STREAM_APPROVAL_UNAVAILABLE")?;
        let approved_at = i64::try_from(fact.resolved_at_unix.max(fact.created_at_unix))?;
        let decide = || {
            decide_stream_response(
                &plugin,
                capability,
                path,
                record,
                ledger,
                lease,
                &reply_scope,
                &message,
                &check,
            )
        };
        if reply_drafts::process(
            ledger,
            &record.owner,
            &record.contract.connector_id,
            &record.id,
            &record.approval_id,
            approved_at,
            &reply_scope,
            &message,
            now(),
            decide,
            check,
        )? {
            if let Some(draft) = reply_drafts::projection(
                ledger,
                &record.owner,
                &record.contract.connector_id,
                &record.id,
                &reply_scope,
                &message,
            )? {
                if draft.can_start_delivery() {
                    let receiver = lease
                        .lock()
                        .map_err(|_| "CHANNEL_STREAM_LEASE_UNAVAILABLE")?
                        .clone();
                    if let Some(grant) =
                        action_grant_for_message(record, &receiver, &message, &draft)?
                    {
                        deliver_channel_reply(
                            record,
                            ledger,
                            &receiver,
                            &reply_scope,
                            &message,
                            grant,
                            gateway,
                            &check,
                        )?;
                    }
                }
            }
            return finish(ChannelInboxOutcome::Completed);
        }
        return Ok(());
    }
    ensure_current(path, record)?;
    finish(ChannelInboxOutcome::Completed)
}

fn message_route_scope(
    account_scope: &Scope,
    message: &crate::store::local_runs::channel_records::StreamInboxEntry,
) -> Result<Option<Scope>> {
    if !account_scope.account_mentions
        || account_scope.kind != crate::channels::contracts::ConversationKind::Group
        || message.conversation_id.is_empty()
        || message.sender_id.is_empty()
    {
        return Ok(None);
    }
    let scope = Scope {
        version: super::VERSION,
        kind: account_scope.kind,
        organization_id: account_scope.organization_id.clone(),
        account_id: account_scope.account_id.clone(),
        peer_id: None,
        account_mentions: false,
        account_direct: false,
        routes: vec![super::Route {
            conversation_id: message.conversation_id.clone(),
            sender_ids: vec![message.sender_id.clone()],
        }],
    };
    scope.validate()?;
    Ok(Some(scope))
}

pub(super) fn reply_delivery_digest(
    subscription: &str,
    message: &crate::store::local_runs::channel_records::StreamInboxEntry,
) -> Result<String> {
    // Keep the original delivery key across both authorization categories.
    Ok(digest(&serde_json::to_vec(&(
        subscription,
        &message.conversation_id,
        &message.message_id,
        SMALL_TALK_ACTION,
    ))?))
}

fn deliver_channel_reply(
    record: &Subscription,
    ledger: &LocalRunLedger,
    lease: &ChannelReceiverLease,
    scope: &Scope,
    message: &StreamInboxEntry,
    grant: ChannelActionGrant,
    gateway: &CapabilityGateway,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let draft = reply_drafts::projection(
        ledger,
        &record.owner,
        &record.contract.connector_id,
        &record.id,
        scope,
        message,
    )?
    .ok_or("CHANNEL_DRAFT_NOT_FOUND")?;
    let pilot = grant.authorization.contract.category == PILOT_ACTION;
    let allowed = if pilot {
        pilot_reply_allowed(&draft.reply_kind, &message.text, &draft.text)
    } else {
        small_talk_reply_allowed(&message.text, &draft.text)
    };
    if !draft.can_start_delivery() {
        return Ok(());
    }
    if !allowed {
        return reply_drafts::mark_auto_send(
            ledger,
            &record.owner,
            &record.contract.connector_id,
            scope,
            message,
            "rejected",
            None,
        );
    }
    let digest = reply_delivery_digest(&record.id, message)?;
    let intent = ChannelDeliveryIntent {
        delivery_id: format!("channel-auto-reply-{digest}"),
        client_message_id: format!("auto-{digest}"),
        source_event_id: message.request_id.clone(),
        part_index: 0,
        instance_generation: lease.generation,
        target: crate::channels::contracts::ReplyTarget {
            instance_id: record.id.clone(),
            external_conversation_id: message.conversation_id.clone(),
            external_thread_id: None,
            external_recipient_id: message.sender_id.clone(),
        },
        text: draft.text.clone(),
        attachment_handles: Vec::new(),
        sealed_context_handle: None,
    };
    let (_, existing) = ledger.reserve_channel_delivery(&intent)?;
    match existing.state {
        ChannelDeliveryState::Accepted => {
            reply_drafts::mark_auto_send(
                ledger,
                &record.owner,
                &record.contract.connector_id,
                scope,
                message,
                "sent",
                existing.platform_receipt_id.as_deref(),
            )?;
            return Ok(());
        }
        ChannelDeliveryState::Unknown | ChannelDeliveryState::Sending => {
            reply_drafts::mark_auto_send(
                ledger,
                &record.owner,
                &record.contract.connector_id,
                scope,
                message,
                "unknown",
                None,
            )?;
            return Ok(());
        }
        ChannelDeliveryState::Rejected => {
            reply_drafts::mark_auto_send(
                ledger,
                &record.owner,
                &record.contract.connector_id,
                scope,
                message,
                "rejected",
                None,
            )?;
            return Ok(());
        }
        ChannelDeliveryState::Pending => {}
    }
    check()?;
    reply_drafts::mark_auto_send(
        ledger,
        &record.owner,
        &record.contract.connector_id,
        scope,
        message,
        "sending",
        None,
    )?;
    let audience_matches = verify_action_audience(record, &grant.authorization.contract).is_ok();
    let mut action_input = json!({"reply": {
        "organization_id":grant.authorization.contract.organization_id,
        "account_id":grant.authorization.contract.account_id,
        "conversation_id":message.conversation_id,
        "message_id":message.message_id,
        "sender_id":message.sender_id,
        "text":draft.text,
    }});
    if pilot {
        action_input["reply_kind"] = json!(draft.reply_kind);
        action_input["policy_revision"] = json!(draft.policy_revision);
    }
    let claimed = ledger.begin_channel_delivery_checked(
        lease,
        now(),
        &intent.delivery_id,
        existing.attempts,
        |_, current| {
            if !audience_matches
                || current.intent != intent
                || verify_channel_action_contract(
                    &grant,
                    &grant.authorization.contract.parent_capability,
                    &action_input,
                )
                .is_err()
            {
                return Ok(ChannelDeliveryAuthorization::NoLongerAuthorized);
            }
            Ok(ChannelDeliveryAuthorization::Submit)
        },
    )?;
    if claimed.state != ChannelDeliveryState::Sending || claimed.attempts == existing.attempts {
        let status = if claimed.state == ChannelDeliveryState::Rejected {
            "rejected"
        } else {
            "unknown"
        };
        reply_drafts::mark_auto_send(
            ledger,
            &record.owner,
            &record.contract.connector_id,
            scope,
            message,
            status,
            None,
        )?;
        return Ok(());
    }
    check()?;
    let response = gateway.invoke_channel_action(grant, &intent.delivery_id, action_input);
    let outcome = match response {
        Ok(receipt) if receipt["sent"] == true => ChannelDeliveryOutcome::Accepted {
            receipt_id: receipt["message_id"].as_str().map(str::to_owned),
        },
        _ => ChannelDeliveryOutcome::Unknown {
            code: "CHANNEL_AUTO_REPLY_OUTCOME_UNKNOWN".into(),
        },
    };
    let settled =
        ledger.finish_channel_delivery(&intent.delivery_id, claimed.attempts, &outcome, now())?;
    match settled.state {
        ChannelDeliveryState::Accepted => reply_drafts::mark_auto_send(
            ledger,
            &record.owner,
            &record.contract.connector_id,
            scope,
            message,
            "sent",
            settled.platform_receipt_id.as_deref(),
        )?,
        ChannelDeliveryState::Unknown => reply_drafts::mark_auto_send(
            ledger,
            &record.owner,
            &record.contract.connector_id,
            scope,
            message,
            "unknown",
            None,
        )?,
        _ => {}
    }
    Ok(())
}

pub(crate) fn start(gateway: CapabilityGateway) {
    let _ = thread::Builder::new()
        .name("himind-channel-streams".into())
        .spawn(move || {
            let path = subscriptions_path();
            let mut active: BTreeMap<String, thread::JoinHandle<()>> = BTreeMap::new();
            let mut retry_at = BTreeMap::new();
            loop {
                if let Ok(records) = subscriptions(&path) {
                    active.retain(|id, worker| {
                        if worker.is_finished() {
                            retry_at.insert(id.clone(), Instant::now() + RETRY);
                            false
                        } else {
                            true
                        }
                    });
                    for (id, record) in records.into_iter().filter(|(_, record)| record.enabled) {
                        if active.contains_key(&id)
                            || retry_at.get(&id).is_some_and(|at| *at > Instant::now())
                        {
                            continue;
                        }
                        let worker_path = path.clone();
                        let worker_record = record.clone();
                        let worker_gateway = gateway.clone();
                        if let Ok(worker) = thread::Builder::new()
                            .name("himind-channel-receiver".into())
                            .spawn(move || {
                                let id = worker_record.id.clone();
                                status(&id, "connecting");
                                let result = run(&worker_path, &worker_record, worker_gateway);
                                let current = subscriptions(&worker_path).ok();
                                if let Err(error) = result {
                                    if current.as_ref().and_then(|rows| rows.get(&id))
                                        == Some(&worker_record)
                                    {
                                        let message = error.to_string();
                                        let code = stream_diagnostic_code(&message)
                                            .unwrap_or("CHANNEL_STREAM_RECEIVER_FAILED");
                                        let scope_kind = worker_record
                                            .contract
                                            .scopes
                                            .first()
                                            .map(|scope| scope.kind);
                                        eprintln!(
                                            "channel receiver stopped ({scope_kind:?}): {code}"
                                        );
                                        status(&id, "unavailable");
                                        return;
                                    }
                                }
                                status(&id, "stopped");
                            })
                        {
                            active.insert(id, worker);
                        }
                    }
                }
                thread::sleep(TICK);
            }
        });
}

fn ensure_current(path: &Path, original: &Subscription) -> Result<()> {
    let records = subscriptions(path)?;
    if records.get(&original.id) != Some(original) {
        return Err("CHANNEL_STREAM_SCOPE_CHANGED".into());
    }
    original.approved()
}

fn now() -> i64 {
    crate::scheduler::now_epoch()
}

fn run(path: &Path, record: &Subscription, gateway: CapabilityGateway) -> Result<()> {
    ensure_current(path, record)?;
    let (connector, binary) = verified_connector(record)?;
    let ledger = LocalRunLedger::open_default()?;
    let account = record.contract.scopes[0].account_key()?;
    let instance = ChannelInstance {
        instance_id: record.id.clone(),
        installation_id: LOCAL_PLUGIN_STREAM_INSTALLATION.into(),
        provider_id: connector.id.clone(),
        external_account_id: account,
        realm: ChannelRealm::Personal,
        generation: 1,
        enabled: true,
        credential_handle: None,
    };
    ledger.register_channel_instance(&instance)?;
    let lease = Arc::new(Mutex::new(ledger.acquire_channel_receiver(
        &instance.instance_id,
        instance.generation,
        &format!("stream-{:032x}", rand::random::<u128>()),
        now(),
        LEASE_TTL,
    )?));
    let recovered = {
        let lease = lease
            .lock()
            .map_err(|_| "CHANNEL_STREAM_LEASE_UNAVAILABLE")?;
        ledger.recover_channel_sending(&lease, now())?
    };
    if recovered > 0 {
        eprintln!("channel send recovery marked {recovered} uncertain delivery(ies) as unknown");
    }
    let (stop_organizer, organizer_stop) = mpsc::channel::<()>();
    let organizer = if record.contract.organizer.is_some() {
        let path = path.to_owned();
        let record = record.clone();
        let ledger = ledger.clone();
        let lease = Arc::clone(&lease);
        let organizer_gateway = gateway.clone();
        Some(
            thread::Builder::new()
                .name("himind-channel-inbox-organizer".into())
                .spawn(move || {
                    let mut after = None;
                    while matches!(
                        organizer_stop.recv_timeout(TICK),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        if ensure_current(&path, &record).is_err() {
                            break;
                        }
                        if organize_pending(
                            &path,
                            &record,
                            &ledger,
                            &lease,
                            &mut after,
                            &organizer_gateway,
                        )
                        .is_err()
                        {
                            eprintln!("channel inbox organization deferred for {}", record.id);
                        }
                    }
                }),
        )
    } else {
        None
    };
    let result = (|| -> Result<()> {
        let (send, receive) = mpsc::sync_channel(32);
        let mut children = Vec::new();
        for (index, scope) in record.contract.scopes.iter().enumerate() {
            children.push(start_child(
                &connector,
                &binary,
                scope,
                index,
                send.clone(),
            )?);
        }
        drop(send);
        let mut receivers: Vec<_> = children.iter().map(|_| Receiver::default()).collect();
        let mut next_check = Instant::now();
        loop {
            if Instant::now() >= next_check {
                ensure_current(path, record)?;
                let (current, current_binary) = connector_entry(&record.contract.connector_id)?;
                if current.version != connector.version || current_binary != binary {
                    return Err("CHANNEL_STREAM_CONNECTOR_CHANGED".into());
                }
                let stamp = now();
                let mut lease = lease
                    .lock()
                    .map_err(|_| "CHANNEL_STREAM_LEASE_UNAVAILABLE")?;
                if lease.expires_at - stamp < LEASE_TTL / 2 {
                    *lease = ledger.renew_channel_receiver(&lease, stamp, LEASE_TTL)?;
                }
                next_check = Instant::now() + TICK;
            }
            match receive.recv_timeout(TICK) {
                Ok((index, Some(line))) => {
                    let _policy = read_policy(path)?;
                    ensure_current(path, record)?;
                    let lease = lease
                        .lock()
                        .map_err(|_| "CHANNEL_STREAM_LEASE_UNAVAILABLE")?;
                    receivers[index].record(
                        &line,
                        &record.contract.scopes[index],
                        &lease,
                        &ledger,
                        now(),
                    )?;
                    if receivers.iter().all(Receiver::is_ready) {
                        status(&record.id, "listening");
                    }
                }
                Ok((index, None)) => {
                    let code = children[index]
                        .stderr_code
                        .recv_timeout(Duration::from_millis(250))
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "CHANNEL_STREAM_DISCONNECTED".into());
                    return Err(code.into());
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("CHANNEL_STREAM_DISCONNECTED".into())
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if organizer
                .as_ref()
                .is_some_and(|worker| worker.as_ref().map_or(true, |thread| thread.is_finished()))
            {
                return Err("CHANNEL_STREAM_ORGANIZER_STOPPED".into());
            }
        }
    })();
    drop(stop_organizer);
    if let Ok(lease) = lease.lock() {
        let _ = ledger.release_channel_receiver(&lease, now());
    }
    result
}

// Only a standalone machine-readable code can be published from plugin stderr.
// Stderr can otherwise contain command arguments, credentials or message text.
fn stream_diagnostic_code(line: &str) -> Option<&str> {
    let code = line
        .strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line);
    let mut words = code.split('_');
    let valid = (12..MAX_DIAGNOSTIC_LINE_BYTES as usize).contains(&code.len())
        && words.clone().count() >= 3
        && code.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && words.all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        });
    valid.then_some(code)
}

struct Consumer {
    child: Child,
    stderr_code: mpsc::Receiver<Option<String>>,
}

impl Drop for Consumer {
    fn drop(&mut self) {
        self.child.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_child(
    connector: &PluginRegistryItem,
    binary: &Path,
    scope: &Scope,
    index: usize,
    sender: mpsc::SyncSender<(usize, Option<Vec<u8>>)>,
) -> Result<Consumer> {
    let mut command = crate::runtime::process::hidden_command(binary);
    command
        .arg("--channel-stream-v1")
        .current_dir(plugin::plugin_execution_dir(connector))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.envs(crate::environment::plugin_environment(
        &connector.environment,
    ));
    for key in [
        "HIMIND_VERIFIED_BINDING",
        "HIMIND_CAPABILITY_BROKER_URL",
        "HIMIND_CAPABILITY_BROKER_TOKEN",
        "HIMIND_CONTROL_PLANE_URL",
        "HIMIND_DASHBOARD_URL",
        "HIMIND_API_BASE",
        "DWS_COMMAND",
        "DWS_JS",
    ] {
        command.env_remove(key);
    }
    command
        .env_remove(crate::capability::credential_broker::BROKER_URL_ENV)
        .env_remove(crate::capability::credential_broker::BROKER_TOKEN_ENV);
    plugin::storage::configure_process(&mut command, connector)
        .map_err(|error| format!("CHANNEL_STREAM_STORAGE: {error}"))?;
    let (send_code, stderr_code) = mpsc::sync_channel(1);
    let mut child = Consumer {
        child: command.spawn()?,
        stderr_code,
    };
    let stderr = child
        .child
        .stderr
        .take()
        .ok_or("CHANNEL_STREAM_STDERR_MISSING")?;
    thread::Builder::new()
        .name("himind-channel-stream-stderr".into())
        .spawn(move || {
            let mut stderr = BufReader::new(stderr);
            let mut line = String::new();
            let code = (&mut stderr)
                .take(MAX_DIAGNOSTIC_LINE_BYTES)
                .read_line(&mut line)
                .ok()
                .filter(|size| (*size as u64) < MAX_DIAGNOSTIC_LINE_BYTES)
                .and_then(|_| stream_diagnostic_code(&line))
                .map(str::to_owned);
            let _ = send_code.send(code);
            let _ = io::copy(&mut stderr, &mut io::sink());
        })?;
    let stdin = child
        .child
        .stdin
        .as_mut()
        .ok_or("CHANNEL_STREAM_STDIN_MISSING")?;
    serde_json::to_writer(&mut *stdin, scope)?;
    stdin.write_all(b"\n")?;
    stdin.flush()?;
    let stdout = child
        .child
        .stdout
        .take()
        .ok_or("CHANNEL_STREAM_STDOUT_MISSING")?;
    thread::Builder::new()
        .name("himind-channel-stream-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                let Ok(buffer) = reader.fill_buf() else {
                    break;
                };
                if buffer.is_empty() {
                    break;
                }
                let newline = buffer.iter().position(|byte| *byte == b'\n');
                let end = newline.unwrap_or(buffer.len());
                if line.len() + end > MAX_RECORD_BYTES {
                    break;
                }
                line.extend_from_slice(&buffer[..end]);
                reader.consume(end + usize::from(newline.is_some()));
                if newline.is_some()
                    && sender
                        .send((index, Some(std::mem::take(&mut line))))
                        .is_err()
                {
                    return;
                }
            }
            let _ = sender.send((index, None));
        })?;
    Ok(child)
}

#[cfg(test)]
#[test]
fn stream_diagnostics_strip_line_endings_and_drop_unstructured_stderr() {
    assert_eq!(
        stream_diagnostic_code("DINGTALK_STREAM_IDENTITY_MISMATCH\r\n"),
        Some("DINGTALK_STREAM_IDENTITY_MISMATCH")
    );
    assert_eq!(
        stream_diagnostic_code("DINGTALK_ACCOUNT_DIRECT_REQUIRES_DWS_1_0_71"),
        Some("DINGTALK_ACCOUNT_DIRECT_REQUIRES_DWS_1_0_71")
    );
    assert_eq!(
        stream_diagnostic_code("DINGTALK_STREAM_IDENTITY_MISMATCH: account data\n"),
        None
    );
    assert_eq!(
        stream_diagnostic_code("DINGTALK_STREAM_IDENTITY_MISMATCH\nsecret"),
        None
    );
    assert_eq!(
        stream_diagnostic_code(&format!("CHANNEL_STREAM_{}", "A".repeat(100))),
        None
    );
}
