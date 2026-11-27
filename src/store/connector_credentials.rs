use serde::{Deserialize, Serialize};
use std::error::Error;
use std::path::{Path, PathBuf};

use crate::store::atomic_file;
use crate::store::credentials::{
    protect_secret_for_current_user, unprotect_secret_for_current_user,
};

const STORE_FILE: &str = "credentials.json";
const NOTIFICATION_STORE_FILE: &str = "notification-credentials.json";
const NOTIFICATION_OWNER: &str = "notification";
const NOTIFICATION_HANDLE_PREFIX: &str = "cred://notification/";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ConnectorCredentialRecord {
    handle: String,
    connector_id: String,
    kind: String,
    protected_value: String,
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ConnectorCredentialSummary {
    pub handle: String,
    pub connector_id: String,
    pub kind: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedConnectorCredential {
    pub handle: String,
    pub connector_id: String,
    pub kind: String,
    pub value: String,
}

pub(crate) fn set_file_path(
    handle: &str,
    connector_id: &str,
    path: &Path,
) -> Result<ConnectorCredentialSummary, Box<dyn Error>> {
    let path = path.canonicalize()?;
    if !path.is_file() {
        return Err("connector credential file does not exist".into());
    }
    set_value(handle, connector_id, "file_path", &path.to_string_lossy())
}

pub(crate) fn set_secret(
    handle: &str,
    connector_id: &str,
    secret: &str,
) -> Result<ConnectorCredentialSummary, Box<dyn Error>> {
    if secret.is_empty() {
        return Err("connector credential secret is empty".into());
    }
    set_value(handle, connector_id, "secret", secret)
}

fn set_value(
    handle: &str,
    connector_id: &str,
    kind: &str,
    value: &str,
) -> Result<ConnectorCredentialSummary, Box<dyn Error>> {
    validate_identifier("credential handle", handle)?;
    validate_identifier("connector id", connector_id)?;
    set_value_at(&store_path(), handle, connector_id, kind, value)
}

fn set_value_at(
    path: &Path,
    handle: &str,
    connector_id: &str,
    kind: &str,
    value: &str,
) -> Result<ConnectorCredentialSummary, Box<dyn Error>> {
    if !matches!(kind, "file_path" | "secret") {
        return Err("connector credential kind is invalid".into());
    }
    let _lock = atomic_file::lock(path)?;
    let mut records = read_records(path)?;
    records.retain(|record| record.handle != handle);
    let record = ConnectorCredentialRecord {
        handle: handle.to_string(),
        connector_id: connector_id.to_string(),
        kind: kind.to_string(),
        protected_value: protect_secret_for_current_user(value)?,
        updated_at: unix_timestamp_string(),
    };
    records.push(record.clone());
    records.sort_by(|left, right| left.handle.cmp(&right.handle));
    atomic_file::atomic_write(path, &serde_json::to_vec_pretty(&records)?)?;
    Ok(summary(record))
}

pub(crate) fn resolve(handle: &str) -> Result<Option<ResolvedConnectorCredential>, Box<dyn Error>> {
    resolve_at(&store_path(), handle, false)
}

fn resolve_at(
    path: &Path,
    handle: &str,
    notification_only: bool,
) -> Result<Option<ResolvedConnectorCredential>, Box<dyn Error>> {
    let records = read_records(path)?;
    records
        .into_iter()
        .find(|record| matches_handle(record, handle, notification_only))
        .map(|record| {
            Ok(ResolvedConnectorCredential {
                handle: record.handle,
                connector_id: record.connector_id,
                kind: record.kind,
                value: unprotect_secret_for_current_user(&record.protected_value)?,
            })
        })
        .transpose()
}

pub(crate) fn list() -> Result<Vec<ConnectorCredentialSummary>, Box<dyn Error>> {
    let path = store_path();
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let mut summaries = read_records(&path)?
        .into_iter()
        .filter(|record| !record.handle.starts_with(NOTIFICATION_HANDLE_PREFIX))
        .map(summary)
        .collect::<Vec<_>>();
    summaries.sort_by(|left, right| left.handle.cmp(&right.handle));
    Ok(summaries)
}

pub(crate) fn remove(handle: &str) -> Result<bool, Box<dyn Error>> {
    remove_at(&store_path(), handle, false)
}

fn remove_at(path: &Path, handle: &str, notification_only: bool) -> Result<bool, Box<dyn Error>> {
    let _lock = atomic_file::lock(path)?;
    let mut records = read_records(path)?;
    let before = records.len();
    records.retain(|record| !matches_handle(record, handle, notification_only));
    if records.len() == before {
        return Ok(false);
    }
    atomic_file::atomic_write(path, &serde_json::to_vec_pretty(&records)?)?;
    Ok(true)
}

fn matches_handle(
    record: &ConnectorCredentialRecord,
    handle: &str,
    notification_only: bool,
) -> bool {
    record.handle == handle
        && if notification_only {
            record.connector_id == NOTIFICATION_OWNER && record.kind == "secret"
        } else {
            // Connector manifests and runtime handle overrides may not open the
            // reserved notification namespace, including older shared records.
            !handle.starts_with(NOTIFICATION_HANDLE_PREFIX)
        }
}

fn notification_store_path() -> PathBuf {
    store_path().with_file_name(NOTIFICATION_STORE_FILE)
}

pub(crate) fn set_notification_webhook(handle: &str, url: &str) -> Result<(), Box<dyn Error>> {
    let channel_id = handle
        .strip_prefix(NOTIFICATION_HANDLE_PREFIX)
        .ok_or("invalid notification credential namespace")?;
    validate_identifier("notification channel id", channel_id)?;
    set_value_at(
        &notification_store_path(),
        handle,
        NOTIFICATION_OWNER,
        "secret",
        url,
    )?;
    Ok(())
}

pub(crate) fn resolve_notification_webhook(handle: &str) -> Result<Option<String>, Box<dyn Error>> {
    if !handle.starts_with(NOTIFICATION_HANDLE_PREFIX) {
        return Ok(None);
    }
    if let Some(record) = resolve_at(&notification_store_path(), handle, true)? {
        return Ok(Some(record.value));
    }
    // Keep reading the exact protected value referenced by a legacy channel.
    Ok(resolve_at(&store_path(), handle, true)?.map(|record| record.value))
}

pub(crate) fn remove_notification_webhook(handle: &str) -> Result<(), Box<dyn Error>> {
    if handle.starts_with(NOTIFICATION_HANDLE_PREFIX) {
        // Remove the old copy first so a failed update cannot restore it via
        // the fallback after removing the current copy.
        remove_at(&store_path(), handle, true)?;
        remove_at(&notification_store_path(), handle, true)?;
    }
    Ok(())
}

pub(crate) fn remove_by_connector(connector_id: &str) -> Result<usize, Box<dyn Error>> {
    remove_by_connector_at(&store_path(), connector_id)
}

pub(crate) fn remove_by_connector_at(
    path: &Path,
    connector_id: &str,
) -> Result<usize, Box<dyn Error>> {
    validate_identifier("connector id", connector_id)?;
    let _lock = atomic_file::lock(path)?;
    let mut records = read_records(path)?;
    let before = records.len();
    records.retain(|record| {
        record.connector_id != connector_id || record.handle.starts_with(NOTIFICATION_HANDLE_PREFIX)
    });
    let removed = before.saturating_sub(records.len());
    if removed > 0 {
        atomic_file::atomic_write(path, &serde_json::to_vec_pretty(&records)?)?;
    }
    Ok(removed)
}

fn read_records(path: &Path) -> Result<Vec<ConnectorCredentialRecord>, Box<dyn Error>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

fn store_path() -> PathBuf {
    credential_store_path()
}

pub(crate) fn credential_store_path() -> PathBuf {
    crate::store::paths::agent_home()
        .join("connectors")
        .join(STORE_FILE)
}

fn summary(record: ConnectorCredentialRecord) -> ConnectorCredentialSummary {
    ConnectorCredentialSummary {
        handle: record.handle,
        connector_id: record.connector_id,
        kind: record.kind,
        updated_at: record.updated_at,
    }
}

fn validate_identifier(name: &str, value: &str) -> Result<(), Box<dyn Error>> {
    if value.trim().is_empty()
        || value.len() > 200
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(format!("invalid {name}: {value}").into());
    }
    Ok(())
}

fn unix_timestamp_string() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs().to_string())
        .unwrap_or_default()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn notification_webhooks_are_private_and_keep_reading_legacy_references() {
        let _lock = crate::store::paths::test_env_lock();
        let root = std::env::temp_dir().join(format!(
            "himind-notification-credentials-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                    None => std::env::remove_var("HIMIND_AGENT_HOME"),
                }
            }
        }
        let _restore = RestoreHome(std::env::var_os("HIMIND_AGENT_HOME"));
        std::env::set_var("HIMIND_AGENT_HOME", &root);

        let handle = "cred://notification/channel-test";
        let legacy_url = "http://127.0.0.1:9/legacy";
        let updated_url = "http://127.0.0.1:9/updated";
        set_secret("test.connector", NOTIFICATION_OWNER, "connector-only").unwrap();
        assert!(set_secret(handle, NOTIFICATION_OWNER, updated_url).is_err());
        assert!(set_notification_webhook("cred://notification/../test", updated_url).is_err());
        assert!(resolve_notification_webhook("test.connector")
            .unwrap()
            .is_none());
        set_value_at(
            &store_path(),
            handle,
            NOTIFICATION_OWNER,
            "secret",
            legacy_url,
        )
        .unwrap();
        assert_eq!(
            resolve_notification_webhook(handle).unwrap().as_deref(),
            Some(legacy_url)
        );
        assert!(resolve(handle).unwrap().is_none());
        assert!(!remove(handle).unwrap());
        assert_eq!(list().unwrap().len(), 1);
        assert_eq!(remove_by_connector(NOTIFICATION_OWNER).unwrap(), 1);
        assert_eq!(
            resolve_notification_webhook(handle).unwrap().as_deref(),
            Some(legacy_url)
        );

        set_notification_webhook(handle, updated_url).unwrap();
        assert_eq!(
            resolve_notification_webhook(handle).unwrap().as_deref(),
            Some(updated_url)
        );
        assert!(!std::fs::read_to_string(notification_store_path())
            .unwrap()
            .contains(updated_url));
        remove_notification_webhook(handle).unwrap();
        assert!(resolve_notification_webhook(handle).unwrap().is_none());
    }
}
