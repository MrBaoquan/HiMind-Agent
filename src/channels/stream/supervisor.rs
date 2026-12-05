use super::{Receiver, Scope, CONNECTOR_PERMISSION, MAX_RECORD_BYTES};
use crate::approval::{manager::ApprovalManager, types::ApprovalSubject};
use crate::capability::plugin::{self, PluginRegistryItem};
use crate::channels::contracts::{ChannelInstance, ChannelRealm};
use crate::store::{atomic_file, local_runs::LocalRunLedger};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const ENTRY: &str = "host.channel.stream.v1";
const SUBJECT: &str = "channel.receiver.scope";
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
    },
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    List,
    Inbox {
        id: String,
    },
}

fn subscriptions_path() -> PathBuf {
    crate::store::paths::agent_home().join("data/channel-streams.json")
}

fn subscriptions(path: &Path) -> Result<BTreeMap<String, Subscription>> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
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
    let identity = serde_json::to_vec(&(owner, connector_id, scope.account_key()?))?;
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
        "approval": approval.map(|fact| fact.status),
        "status": stream_status(&record.id),
    }))
}

pub(crate) fn invoke(plugin_id: &str, view_id: &str, input: Value) -> Result<Value> {
    let owner = format!("{plugin_id}/{view_id}");
    let request: Request = serde_json::from_value(input)?;
    let path = subscriptions_path();
    let _lock = atomic_file::lock(&path)?;
    let mut records = subscriptions(&path)?;
    match request {
        Request::Configure {
            connector_id,
            scopes,
        } => {
            validate_scopes(&scopes)?;
            let (connector, _, sha256) = self::connector(&connector_id)?;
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
                },
            };
            let subject = record.subject()?;
            let description = format!(
                "允许 {} 接收以下明确选择的会话和发送者。\n此授权只允许接收。\n{}",
                connector.name,
                serde_json::to_string_pretty(&record.contract.scopes)?
            );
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
        Request::List => Ok(json!({"subscriptions": records.values()
            .filter(|record| record.owner == owner).map(view).collect::<Result<Vec<_>>>()?})),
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
                groups.push(json!({"kind":scope.kind,"messages":messages}));
            }
            Ok(json!({"id":id,"inbox":groups}))
        }
    }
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
        installation_id: "local-plugin-stream".into(),
        provider_id: connector.id.clone(),
        external_account_id: account,
        realm: ChannelRealm::Personal,
        generation: 1,
        enabled: true,
        credential_handle: None,
    };
    ledger.register_channel_instance(&instance)?;
    let mut lease = ledger.acquire_channel_receiver(
        &instance.instance_id,
        instance.generation,
        &format!("stream-{:032x}", rand::random::<u128>()),
        now(),
        LEASE_TTL,
    )?;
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
                if lease.expires_at - stamp < LEASE_TTL / 2 {
                    lease = ledger.renew_channel_receiver(&lease, stamp, LEASE_TTL)?;
                }
                next_check = Instant::now() + TICK;
            }
            match receive.recv_timeout(TICK) {
                Ok((index, Some(line))) => {
                    let _policy = atomic_file::lock(path)?;
                    ensure_current(path, record)?;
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
        }
    })();
    let _ = ledger.release_channel_receiver(&lease, now());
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
