//! Bounded, derived provider-capability observations. Forwarding never calls
//! these file APIs: the gateway's single finite persistence worker owns them.
//! Corrupt/oversized/future-schema files are errors, never empty writable state.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

pub(crate) const STORE_FILE: &str = "ai-capability-observations.json";
const SCHEMA_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 128;
const MAX_PROVIDER_BYTES: usize = 256;
const MAX_TIMESTAMP_BYTES: usize = 40;
const MAX_STORE_BYTES: usize = 256 * 1024;
pub(crate) const PRE_DEGRADE_THRESHOLD: u64 = 2;
const OBSERVATION_TTL_DAYS: i64 = 7;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Feature {
    ReasoningHistory,
    ToolResultMedia,
    ToolHistory,
    UnsupportedTools,
    NamespaceTools,
    UserImageAccepted,
    UserImageUnsupported,
}

impl Feature {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "reasoning_history" => Self::ReasoningHistory,
            "tool_result_media" => Self::ToolResultMedia,
            "tool_history" => Self::ToolHistory,
            "unsupported_tools" => Self::UnsupportedTools,
            "namespace_tools" => Self::NamespaceTools,
            "user_image_accepted" => Self::UserImageAccepted,
            "user_image_unsupported" => Self::UserImageUnsupported,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::ReasoningHistory => "reasoning_history",
            Self::ToolResultMedia => "tool_result_media",
            Self::ToolHistory => "tool_history",
            Self::UnsupportedTools => "unsupported_tools",
            Self::NamespaceTools => "namespace_tools",
            Self::UserImageAccepted => "user_image_accepted",
            Self::UserImageUnsupported => "user_image_unsupported",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CapabilityObservation {
    pub provider: String,
    pub protocol: String,
    pub feature: String,
    pub successes: u64,
    pub last_seen: String,
}

/// Validated before publication; at most 128 entries of bounded metadata.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    observations: BTreeMap<String, CapabilityObservation>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "capability_observation_invalid")
}

/// Reject URL/query separators and unbounded allocations before enqueue.
/// Unknown providers are represented by a host, never a raw base URL.
pub(crate) fn valid_identity(provider: &str, protocol: &str) -> bool {
    !provider.is_empty()
        && provider.len() <= MAX_PROVIDER_BYTES
        && provider.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@' | b':' | b'[' | b']')
        })
        && matches!(protocol, "openai-chat" | "openai-responses" | "anthropic")
}

fn observation_key(provider: &str, protocol: &str, feature: &str) -> String {
    format!("{provider}|{protocol}|{feature}")
}

fn read_bounded(reader: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_STORE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err(invalid());
    }
    Ok(bytes)
}

/// Caller holds the full read/modify/write file lease, including missing files.
fn read_locked(path: &Path) -> io::Result<Snapshot> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::default()),
        Err(error) => return Err(error),
    };
    if file.metadata()?.len() > MAX_STORE_BYTES as u64 {
        return Err(invalid());
    }
    let bytes = read_bounded(file)?; // Also bounds a file that grows after metadata.
    let mut snapshot: Snapshot = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if snapshot.schema_version > SCHEMA_VERSION || snapshot.observations.len() > MAX_ENTRIES {
        return Err(invalid());
    }
    for (key, item) in &snapshot.observations {
        if !valid_identity(&item.provider, &item.protocol)
            || Feature::parse(&item.feature).is_none()
            || item.last_seen.len() > MAX_TIMESTAMP_BYTES
            || chrono::DateTime::parse_from_rfc3339(&item.last_seen).is_err()
            || *key != observation_key(&item.provider, &item.protocol, &item.feature)
        {
            return Err(invalid());
        }
    }
    snapshot.schema_version = SCHEMA_VERSION;
    Ok(snapshot)
}

/// Path is captured by the gateway before forwarding. Caller supplies a bounded
/// LockWaitScope; OS file I/O itself is not forcibly interruptible.
pub(crate) fn load_at(path: &Path) -> io::Result<Snapshot> {
    let _lease = super::atomic_file::lock(path)?;
    read_locked(path)
}

pub(crate) fn record_success_at(
    path: &Path,
    provider: &str,
    protocol: &str,
    feature: Feature,
) -> io::Result<Snapshot> {
    if !valid_identity(provider, protocol) {
        return Err(invalid());
    }
    let _lease = super::atomic_file::lock(path)?;
    let mut store = read_locked(path)?;
    store.schema_version = SCHEMA_VERSION;
    let opposite = match feature {
        Feature::UserImageAccepted => Some(Feature::UserImageUnsupported),
        Feature::UserImageUnsupported => Some(Feature::UserImageAccepted),
        _ => None,
    };
    if let Some(opposite) = opposite {
        store
            .observations
            .remove(&observation_key(provider, protocol, opposite.as_str()));
    }
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let item = store
        .observations
        .entry(observation_key(provider, protocol, feature.as_str()))
        .or_insert_with(|| CapabilityObservation {
            provider: provider.to_string(),
            protocol: protocol.to_string(),
            feature: feature.as_str().to_string(),
            successes: 0,
            last_seen: now.clone(),
        });
    item.successes = item.successes.saturating_add(1);
    item.last_seen = now;
    prune(&mut store.observations);
    let bytes = serde_json::to_vec_pretty(&store).map_err(|_| invalid())?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err(invalid());
    }
    // Rebuildable derived state: do not reread/copy the original for a backup.
    // In particular, never overwrite invalid input by silently treating it as empty.
    super::atomic_file::write_without_backup(path, &bytes)?;
    Ok(store)
}

impl Snapshot {
    pub(crate) fn user_image_support(&self, provider: &str, protocol: &str) -> Option<bool> {
        [Feature::UserImageUnsupported, Feature::UserImageAccepted]
            .into_iter()
            .find(|feature| {
                self.observations
                    .get(&observation_key(provider, protocol, feature.as_str()))
                    .is_some_and(|observation| {
                        observation.successes > 0 && observation_is_recent(&observation.last_seen)
                    })
            })
            .map(|feature| matches!(feature, Feature::UserImageAccepted))
    }

    pub(crate) fn observed_features(&self, provider: &str, protocol: &str) -> Vec<String> {
        self.observations
            .values()
            .filter(|item| {
                item.provider == provider
                    && item.protocol == protocol
                    && item.successes >= PRE_DEGRADE_THRESHOLD
                    && observation_is_recent(&item.last_seen)
            })
            .map(|item| item.feature.clone())
            .collect()
    }
}

fn observation_is_recent(last_seen: &str) -> bool {
    let Ok(timestamp) = chrono::DateTime::parse_from_rfc3339(last_seen) else {
        return false;
    };
    let age = chrono::Utc::now().signed_duration_since(timestamp.with_timezone(&chrono::Utc));
    age >= chrono::Duration::zero() && age <= chrono::Duration::days(OBSERVATION_TTL_DAYS)
}

/// Control-plane diagnostics read current captured file facts on each call;
/// there is no process-global cache that can hide a home change or later write.
pub(crate) fn list() -> Result<Vec<CapabilityObservation>, String> {
    let path = crate::store::paths::agent_home().join(STORE_FILE);
    let _limit = super::atomic_file::LockWaitScope::enter(
        std::time::Instant::now() + std::time::Duration::from_millis(250),
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    let snapshot = load_at(&path).map_err(|_| "能力观测暂不可用".to_string())?;
    let mut items = snapshot.observations.into_values().collect::<Vec<_>>();
    items.sort_by(|left, right| {
        right
            .successes
            .cmp(&left.successes)
            .then_with(|| right.last_seen.cmp(&left.last_seen))
    });
    items.truncate(50);
    Ok(items)
}

fn prune(observations: &mut BTreeMap<String, CapabilityObservation>) {
    if observations.len() <= MAX_ENTRIES {
        return;
    }
    let mut keys = observations
        .iter()
        .map(|(key, item)| (key.clone(), item.successes, item.last_seen.clone()))
        .collect::<Vec<_>>();
    keys.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.2.cmp(&right.2)));
    let remove = observations.len() - MAX_ENTRIES;
    for (key, _, _) in keys.into_iter().take(remove) {
        observations.remove(&key);
    }
}

#[cfg(test)]
#[path = "ai_capability_observations_tests.rs"]
mod tests;
