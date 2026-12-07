use super::{reply_drafts, reply_replay, Receiver, Scope, CONNECTOR_PERMISSION, MAX_RECORD_BYTES};
use crate::approval::{manager::ApprovalManager, types::ApprovalSubject};
use crate::capability::{
    plugin::{self, PluginRegistryItem},
    service::CapabilityGateway,
};
use crate::channels::contracts::{ChannelInstance, ChannelRealm, LOCAL_PLUGIN_STREAM_INSTALLATION};
use crate::channels::workflow_trigger::{self, host as workflows};
use crate::store::local_runs::channel_work_queue::ChannelInboxOutcome;
use crate::store::{
    atomic_file,
    local_runs::{channel_records::ChannelReceiverLease, LocalRunLedger},
};
use fs4::fs_std::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "desktop_inbox.rs"]
pub(crate) mod desktop_inbox;

pub(crate) const ENTRY: &str = "host.channel.stream.v1";
const SUBJECT: &str = "channel.receiver.scope";
const ORGANIZE_PERMISSION: &str = "channel.message.organize";
const ACCOUNT_MENTIONS_PERMISSION: &str = "channel.message.stream.account-mentions";
const ACCOUNT_DIRECT_PERMISSION: &str = "channel.message.stream.account-direct";
const TICK: Duration = Duration::from_secs(1);
const LEASE_TTL: i64 = 60;
const RETRY: Duration = Duration::from_secs(15);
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
}

pub(in crate::channels) fn subscriptions_path() -> PathBuf {
    crate::store::paths::agent_home().join("data/channel-streams.json")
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
        Request::Configure { .. } | Request::Enable { .. } | Request::Disable { .. } => {
            Some(atomic_file::lock(&path)?)
        }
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

fn organize_pending(
    path: &Path,
    record: &Subscription,
    ledger: &LocalRunLedger,
    lease: &Mutex<ChannelReceiverLease>,
    after: &mut Option<i64>,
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
            plugin::invoke_plugin_capability_checked(
                &plugin,
                capability,
                json!({"operation":"response", "material":{
                    "subscription_id":record.id, "kind":scope.kind, "organization_id":scope.organization_id,
                    "account_id":scope.account_id, "message": {
                        "conversation_id":message.conversation_id, "text":message.text.chars().take(1501).collect::<String>()
                    }
                }}),
                None,
                &[("HIMIND_CHANNEL_ORGANIZER".into(), capability.into())],
                false,
                Some(&check),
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
    ensure_current(path, record)?;
    finish(ChannelInboxOutcome::Completed)
}

pub(crate) fn start() {
    let _ = thread::Builder::new()
        .name("himind-channel-streams".into())
        .spawn(|| {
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
                        if let Ok(worker) = thread::Builder::new()
                            .name("himind-channel-receiver".into())
                            .spawn(move || {
                                let id = worker_record.id.clone();
                                status(&id, "connecting");
                                let result = run(&worker_path, &worker_record);
                                let current = subscriptions(&worker_path).ok();
                                status(
                                    &id,
                                    if result.is_ok()
                                        || current.as_ref().and_then(|rows| rows.get(&id))
                                            != Some(&worker_record)
                                    {
                                        "stopped"
                                    } else {
                                        "unavailable"
                                    },
                                );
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

fn run(path: &Path, record: &Subscription) -> Result<()> {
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
    let (stop_organizer, organizer_stop) = mpsc::channel::<()>();
    let organizer = if record.contract.organizer.is_some() {
        let path = path.to_owned();
        let record = record.clone();
        let ledger = ledger.clone();
        let lease = Arc::clone(&lease);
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
                        if organize_pending(&path, &record, &ledger, &lease, &mut after).is_err() {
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
                Ok((_, None)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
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

struct Consumer(Child);

impl Drop for Consumer {
    fn drop(&mut self) {
        self.0.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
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
        .stderr(Stdio::null());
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
    let mut child = Consumer(command.spawn()?);
    let stdin = child
        .0
        .stdin
        .as_mut()
        .ok_or("CHANNEL_STREAM_STDIN_MISSING")?;
    serde_json::to_writer(&mut *stdin, scope)?;
    stdin.write_all(b"\n")?;
    stdin.flush()?;
    let stdout = child
        .0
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
