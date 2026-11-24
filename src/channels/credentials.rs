//! Channel-scoped credential handles over the existing user-secret protection.
//! The host still owns authorization, lifecycle and referenced-handle retention.

use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;
use serde::{Deserialize, Serialize};

use super::contracts::{require_identifier, validate_realm, ChannelInstance, ChannelRealm};
use crate::store::atomic_file;
use crate::store::credentials::{
    protect_secret_for_current_user, protected_secret_is_current, unprotect_secret_for_current_user,
};

const STORE_SCHEMA: &str = "himind.channel-secrets.v1";
const PAYLOAD_SCHEMA: &str = "himind.channel-secret-value.v1";
const HANDLE_PREFIX: &str = "imsec-";
pub(crate) const MAX_SECRET_BYTES: usize = 16 * 1024;
pub(crate) const MAX_STORE_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const MAX_RECORDS: usize = 4096;
const MAX_PROTECTED_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SecretPurpose {
    AccountToken,
    ReceiveCursor,
    SendContext { external_sender_id: String },
}

/// The summary is safe to serialize; it never includes plaintext or ciphertext.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct SecretSummary {
    pub handle: String,
    pub revision: u64,
    pub purpose: SecretPurpose,
    pub created_at: u64,
    pub expires_at: Option<u64>,
    pub revoked: bool,
}

/// Explicitly resolved plaintext. Intentionally neither Debug nor Serialize/Clone.
pub(crate) struct SecretValue {
    bytes: Vec<u8>,
}

impl SecretValue {
    /// For the host broker/transport only, never a public capability result.
    pub(crate) fn expose_secret(&self) -> &str {
        std::str::from_utf8(&self.bytes).expect("secret values originate from UTF-8 strings")
    }
}

impl Drop for SecretValue {
    fn drop(&mut self) {
        self.bytes.fill(0);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SecretError {
    InvalidOwner,
    OwnerRetired,
    InvalidPurpose,
    InvalidSecret,
    InvalidExpiry,
    InvalidHandle,
    RevisionConflict,
    Capacity,
    FileTooLarge,
    StoreCorrupt,
    StorageUnavailable,
    ProtectionUnavailable,
    HandleUnavailable,
    HandleRevoked,
    HandleExpired,
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = match self {
            Self::InvalidOwner => "CHANNEL_SECRET_INVALID_OWNER",
            Self::OwnerRetired => "CHANNEL_SECRET_OWNER_RETIRED",
            Self::InvalidPurpose => "CHANNEL_SECRET_INVALID_PURPOSE",
            Self::InvalidSecret => "CHANNEL_SECRET_INVALID_VALUE",
            Self::InvalidExpiry => "CHANNEL_SECRET_INVALID_EXPIRY",
            Self::InvalidHandle => "CHANNEL_SECRET_INVALID_HANDLE",
            Self::RevisionConflict => "CHANNEL_SECRET_REVISION_CONFLICT",
            Self::Capacity => "CHANNEL_SECRET_CAPACITY",
            Self::FileTooLarge => "CHANNEL_SECRET_FILE_TOO_LARGE",
            Self::StoreCorrupt => "CHANNEL_SECRET_STORE_CORRUPT",
            Self::StorageUnavailable => "CHANNEL_SECRET_STORAGE_UNAVAILABLE",
            Self::ProtectionUnavailable => "CHANNEL_SECRET_PROTECTION_UNAVAILABLE",
            Self::HandleUnavailable => "CHANNEL_SECRET_HANDLE_UNAVAILABLE",
            Self::HandleRevoked => "CHANNEL_SECRET_HANDLE_REVOKED",
            Self::HandleExpired => "CHANNEL_SECRET_HANDLE_EXPIRED",
        };
        f.write_str(code)
    }
}

impl std::error::Error for SecretError {}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SecretOwner {
    installation_id: String,
    instance_id: String,
    provider_id: String,
    external_account_id: String,
    realm: ChannelRealm,
}

// Internal encrypted/persisted types deliberately do not implement Debug.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretRecord {
    owner: SecretOwner,
    purpose: SecretPurpose,
    handle: String,
    revision: u64,
    created_at: u64,
    expires_at: Option<u64>,
    revoked_at: Option<u64>,
    protected_value: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotHead {
    owner: SecretOwner,
    purpose: SecretPurpose,
    handle: String,
    revision: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretFile {
    schema: String,
    records: Vec<SecretRecord>,
    heads: Vec<SlotHead>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    retired_owners: Vec<SecretOwner>,
}

impl Default for SecretFile {
    fn default() -> Self {
        Self {
            schema: STORE_SCHEMA.to_owned(),
            records: Vec::new(),
            heads: Vec::new(),
            retired_owners: Vec::new(),
        }
    }
}

/// Owner/purpose/handle/revision are also sealed, preventing accidental relabeling.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedPayload {
    schema: String,
    owner: SecretOwner,
    purpose: SecretPurpose,
    handle: String,
    revision: u64,
    secret: String,
}

pub(crate) struct ChannelSecretStore {
    path: PathBuf,
}

impl Default for ChannelSecretStore {
    fn default() -> Self {
        Self {
            path: crate::store::paths::agent_home().join("channel-secrets.json"),
        }
    }
}

impl ChannelSecretStore {
    /// Internal explicit-path constructor for isolated tests and host-owned data.
    /// Never expose this path selector to adapters or remote capability inputs.
    pub(crate) fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// None is create-only. Some(revision) must match the persisted slot head.
    /// Every successful call creates a new immutable opaque handle.
    pub(crate) fn put(
        &self,
        instance: &ChannelInstance,
        purpose: &SecretPurpose,
        expected_revision: Option<u64>,
        secret: &str,
    ) -> Result<SecretSummary, SecretError> {
        self.put_at(
            instance,
            purpose,
            expected_revision,
            secret,
            None,
            unix_now()?,
        )
    }

    pub(crate) fn put_with_expiry(
        &self,
        instance: &ChannelInstance,
        purpose: &SecretPurpose,
        expected_revision: Option<u64>,
        secret: &str,
        expires_at: u64,
    ) -> Result<SecretSummary, SecretError> {
        self.put_at(
            instance,
            purpose,
            expected_revision,
            secret,
            Some(expires_at),
            unix_now()?,
        )
    }

    fn put_at(
        &self,
        instance: &ChannelInstance,
        purpose: &SecretPurpose,
        expected_revision: Option<u64>,
        secret: &str,
        expires_at: Option<u64>,
        now: u64,
    ) -> Result<SecretSummary, SecretError> {
        let owner = owner_from_instance(instance)?;
        validate_purpose(purpose)?;
        validate_secret(secret)?;
        if expires_at.is_some_and(|expiry| expiry <= now) {
            return Err(SecretError::InvalidExpiry);
        }
        let _guard = atomic_file::lock(&self.path).map_err(|_| SecretError::StorageUnavailable)?;
        let mut file = read_file(&self.path)?;
        if file.retired_owners.contains(&owner) {
            return Err(SecretError::OwnerRetired);
        }
        let head_index = file
            .heads
            .iter()
            .position(|h| h.owner == owner && h.purpose == *purpose);
        let actual_revision = head_index.map(|index| file.heads[index].revision);
        if actual_revision != expected_revision {
            return Err(SecretError::RevisionConflict);
        }
        let revision = actual_revision
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(SecretError::Capacity)?;
        if file.records.len() >= MAX_RECORDS {
            return Err(SecretError::Capacity);
        }
        let handle = fresh_handle(&file)?;
        let payload = SealedPayload {
            schema: PAYLOAD_SCHEMA.to_owned(),
            owner: owner.clone(),
            purpose: purpose.clone(),
            handle: handle.clone(),
            revision,
            secret: secret.to_owned(),
        };
        let plaintext = serde_json::to_string(&payload).map_err(|_| SecretError::StoreCorrupt)?;
        let protected_value = protect_secret_for_current_user(&plaintext)
            .map_err(|_| SecretError::ProtectionUnavailable)?;
        if protected_value.len() > MAX_PROTECTED_BYTES
            || !protected_secret_is_current(&protected_value)
        {
            return Err(SecretError::ProtectionUnavailable);
        }
        let record = SecretRecord {
            owner: owner.clone(),
            purpose: purpose.clone(),
            handle: handle.clone(),
            revision,
            created_at: now,
            expires_at,
            revoked_at: None,
            protected_value,
        };
        let summary = summary(&record);
        file.records.push(record);
        let head = SlotHead {
            owner,
            purpose: purpose.clone(),
            handle,
            revision,
        };
        match head_index {
            Some(index) => file.heads[index] = head,
            None => file.heads.push(head),
        }
        write_file(&self.path, &file)?;
        Ok(summary)
    }

    pub(crate) fn head(
        &self,
        instance: &ChannelInstance,
        purpose: &SecretPurpose,
    ) -> Result<Option<SecretSummary>, SecretError> {
        let owner = owner_from_instance(instance)?;
        validate_purpose(purpose)?;
        let _guard = atomic_file::lock(&self.path).map_err(|_| SecretError::StorageUnavailable)?;
        let file = read_file(&self.path)?;
        Ok(file
            .heads
            .iter()
            .find(|head| head.owner == owner && head.purpose == *purpose)
            .and_then(|head| {
                file.records
                    .iter()
                    .find(|record| record.handle == head.handle)
            })
            .map(summary))
    }

    /// Includes historical and revoked handles, but never their protected values.
    pub(crate) fn list(
        &self,
        instance: &ChannelInstance,
    ) -> Result<Vec<SecretSummary>, SecretError> {
        let owner = owner_from_instance(instance)?;
        let _guard = atomic_file::lock(&self.path).map_err(|_| SecretError::StorageUnavailable)?;
        let file = read_file(&self.path)?;
        Ok(file
            .records
            .iter()
            .filter(|record| record.owner == owner)
            .map(summary)
            .collect())
    }

    pub(crate) fn resolve(
        &self,
        instance: &ChannelInstance,
        purpose: &SecretPurpose,
        handle: &str,
    ) -> Result<SecretValue, SecretError> {
        self.resolve_at(instance, purpose, handle, unix_now()?)
    }

    fn resolve_at(
        &self,
        instance: &ChannelInstance,
        purpose: &SecretPurpose,
        handle: &str,
        now: u64,
    ) -> Result<SecretValue, SecretError> {
        let owner = owner_from_instance(instance)?;
        validate_purpose(purpose)?;
        validate_handle(handle)?;
        let _guard = atomic_file::lock(&self.path).map_err(|_| SecretError::StorageUnavailable)?;
        let file = read_file(&self.path)?;
        if file.retired_owners.contains(&owner) {
            return Err(SecretError::HandleRevoked);
        }
        let record = file
            .records
            .iter()
            .find(|record| {
                record.handle == handle && record.owner == owner && record.purpose == *purpose
            })
            .ok_or(SecretError::HandleUnavailable)?;
        if record.revoked_at.is_some() {
            return Err(SecretError::HandleRevoked);
        }
        if record.expires_at.is_some_and(|expiry| expiry <= now) {
            return Err(SecretError::HandleExpired);
        }
        let plaintext = unprotect_secret_for_current_user(&record.protected_value)
            .map_err(|_| SecretError::ProtectionUnavailable)?;
        let payload: SealedPayload =
            serde_json::from_str(&plaintext).map_err(|_| SecretError::StoreCorrupt)?;
        if payload.schema != PAYLOAD_SCHEMA
            || payload.owner != record.owner
            || payload.purpose != record.purpose
            || payload.handle != record.handle
            || payload.revision != record.revision
        {
            return Err(SecretError::StoreCorrupt);
        }
        validate_secret(&payload.secret).map_err(|_| SecretError::StoreCorrupt)?;
        Ok(SecretValue {
            bytes: payload.secret.into_bytes(),
        })
    }

    /// Invalidate the exact token used by a rejected authenticated poll.
    /// A token installed before a late response is never modified.
    pub(crate) fn revoke_account_token(
        &self,
        instance: &ChannelInstance,
    ) -> Result<bool, SecretError> {
        let owner = owner_from_instance(instance)?;
        let handle = instance
            .credential_handle
            .as_deref()
            .ok_or(SecretError::InvalidHandle)?;
        validate_handle(handle)?;
        let now = unix_now()?;
        let _guard = atomic_file::lock(&self.path).map_err(|_| SecretError::StorageUnavailable)?;
        let mut file = read_file(&self.path)?;
        if file.retired_owners.contains(&owner) {
            return Ok(false);
        }
        let record = file
            .records
            .iter_mut()
            .find(|record| {
                record.owner == owner
                    && record.purpose == SecretPurpose::AccountToken
                    && record.handle == handle
            })
            .ok_or(SecretError::HandleUnavailable)?;
        if record.revoked_at.is_some() {
            return Ok(false);
        }
        record.revoked_at = Some(now);
        write_file(&self.path, &file)?;
        Ok(true)
    }

    /// Permanently retire a disabled owner after its ledger retirement commits.
    /// A delayed write from an old receiver cannot re-create a secret for it.
    /// Ledger history retains opaque handles. No retired value can be resolved.
    pub(crate) fn retire_instance(&self, instance: &ChannelInstance) -> Result<(), SecretError> {
        if instance.enabled || instance.credential_handle.is_some() {
            return Err(SecretError::InvalidOwner);
        }
        let owner = owner_from_instance(instance)?;
        let _guard = atomic_file::lock(&self.path).map_err(|_| SecretError::StorageUnavailable)?;
        let mut file = read_file(&self.path)?;
        if file.retired_owners.contains(&owner) {
            return Ok(());
        }
        if file.retired_owners.len() >= MAX_RECORDS {
            return Err(SecretError::Capacity);
        }
        file.records.retain(|record| record.owner != owner);
        file.heads.retain(|head| head.owner != owner);
        file.retired_owners.push(owner);
        write_file(&self.path, &file)
    }

    /// Exact owner only. Preserve heads as CAS tombstones and never delete records.
    /// Physical GC requires a later ledger-reference audit and is not performed here.
    pub(crate) fn revoke_instance(&self, instance: &ChannelInstance) -> Result<usize, SecretError> {
        let owner = owner_from_instance(instance)?;
        let now = unix_now()?;
        let _guard = atomic_file::lock(&self.path).map_err(|_| SecretError::StorageUnavailable)?;
        let mut file = read_file(&self.path)?;
        let mut revoked = 0;
        for record in &mut file.records {
            if record.owner == owner && record.revoked_at.is_none() {
                record.revoked_at = Some(now);
                revoked += 1;
            }
        }
        if revoked > 0 {
            write_file(&self.path, &file)?;
        }
        Ok(revoked)
    }
}

fn owner_from_instance(instance: &ChannelInstance) -> Result<SecretOwner, SecretError> {
    let owner = SecretOwner {
        installation_id: instance.installation_id.clone(),
        instance_id: instance.instance_id.clone(),
        provider_id: instance.provider_id.clone(),
        external_account_id: instance.external_account_id.clone(),
        realm: instance.realm.clone(),
    };
    validate_owner(&owner)?;
    Ok(owner)
}

fn validate_owner(owner: &SecretOwner) -> Result<(), SecretError> {
    for value in [
        &owner.installation_id,
        &owner.instance_id,
        &owner.provider_id,
        &owner.external_account_id,
    ] {
        require_identifier("SECRET_OWNER", value).map_err(|_| SecretError::InvalidOwner)?;
    }
    validate_realm(&owner.realm).map_err(|_| SecretError::InvalidOwner)
}

fn validate_purpose(purpose: &SecretPurpose) -> Result<(), SecretError> {
    if let SecretPurpose::SendContext { external_sender_id } = purpose {
        require_identifier("SECRET_SENDER", external_sender_id)
            .map_err(|_| SecretError::InvalidPurpose)?;
    }
    Ok(())
}

fn validate_secret(value: &str) -> Result<(), SecretError> {
    // Opaque platform values are not trimmed, normalized or interpreted as paths.
    if value.is_empty() || value.len() > MAX_SECRET_BYTES {
        return Err(SecretError::InvalidSecret);
    }
    Ok(())
}

fn validate_handle(value: &str) -> Result<(), SecretError> {
    let Some(suffix) = value.strip_prefix(HANDLE_PREFIX) else {
        return Err(SecretError::InvalidHandle);
    };
    if suffix.len() != 64
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(SecretError::InvalidHandle);
    }
    Ok(())
}

fn fresh_handle(file: &SecretFile) -> Result<String, SecretError> {
    for _ in 0..16 {
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| SecretError::ProtectionUnavailable)?;
        let suffix = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let handle = format!("{HANDLE_PREFIX}{suffix}");
        if !file.records.iter().any(|record| record.handle == handle) {
            return Ok(handle);
        }
    }
    Err(SecretError::ProtectionUnavailable)
}

fn read_file(path: &Path) -> Result<SecretFile, SecretError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SecretFile::default())
        }
        Err(_) => return Err(SecretError::StorageUnavailable),
    };
    let mut content = Vec::new();
    file.take(MAX_STORE_BYTES + 1)
        .read_to_end(&mut content)
        .map_err(|_| SecretError::StorageUnavailable)?;
    if content.len() as u64 > MAX_STORE_BYTES {
        return Err(SecretError::FileTooLarge);
    }
    let file: SecretFile =
        serde_json::from_slice(&content).map_err(|_| SecretError::StoreCorrupt)?;
    validate_file(&file)?;
    Ok(file)
}

fn write_file(path: &Path, file: &SecretFile) -> Result<(), SecretError> {
    validate_file(file)?;
    let content = serde_json::to_vec(file).map_err(|_| SecretError::StoreCorrupt)?;
    if content.len() as u64 > MAX_STORE_BYTES {
        return Err(SecretError::FileTooLarge);
    }
    atomic_file::atomic_write(path, &content).map_err(|_| SecretError::StorageUnavailable)
}

fn validate_file(file: &SecretFile) -> Result<(), SecretError> {
    if file.schema != STORE_SCHEMA {
        return Err(SecretError::StoreCorrupt);
    }
    if file.records.len() > MAX_RECORDS
        || file.heads.len() > MAX_RECORDS
        || file.retired_owners.len() > MAX_RECORDS
    {
        return Err(SecretError::Capacity);
    }
    let mut retired_owners = HashSet::new();
    for owner in &file.retired_owners {
        validate_owner(owner).map_err(|_| SecretError::StoreCorrupt)?;
        let key = serde_json::to_vec(owner).map_err(|_| SecretError::StoreCorrupt)?;
        if !retired_owners.insert(key) {
            return Err(SecretError::StoreCorrupt);
        }
    }
    let mut handles = HashSet::new();
    for record in &file.records {
        validate_owner(&record.owner).map_err(|_| SecretError::StoreCorrupt)?;
        validate_purpose(&record.purpose).map_err(|_| SecretError::StoreCorrupt)?;
        validate_handle(&record.handle).map_err(|_| SecretError::StoreCorrupt)?;
        if file.retired_owners.contains(&record.owner)
            || !handles.insert(&record.handle)
            || record.revision == 0
            || record
                .expires_at
                .is_some_and(|expiry| expiry <= record.created_at)
            || record.protected_value.len() > MAX_PROTECTED_BYTES
            || !protected_secret_is_current(&record.protected_value)
        {
            return Err(SecretError::StoreCorrupt);
        }
    }
    let mut slots = HashSet::new();
    for head in &file.heads {
        let key = serde_json::to_vec(&(&head.owner, &head.purpose))
            .map_err(|_| SecretError::StoreCorrupt)?;
        if !slots.insert(key)
            || !file.records.iter().any(|record| {
                record.handle == head.handle
                    && record.owner == head.owner
                    && record.purpose == head.purpose
                    && record.revision == head.revision
            })
        {
            return Err(SecretError::StoreCorrupt);
        }
        if file.records.iter().any(|record| {
            record.owner == head.owner
                && record.purpose == head.purpose
                && record.revision > head.revision
        }) {
            return Err(SecretError::StoreCorrupt);
        }
    }
    // Every retained immutable record belongs to a retained head/tombstone.
    if file.records.iter().any(|record| {
        !file
            .heads
            .iter()
            .any(|head| head.owner == record.owner && head.purpose == record.purpose)
    }) {
        return Err(SecretError::StoreCorrupt);
    }
    Ok(())
}

fn summary(record: &SecretRecord) -> SecretSummary {
    SecretSummary {
        handle: record.handle.clone(),
        revision: record.revision,
        purpose: record.purpose.clone(),
        created_at: record.created_at,
        expires_at: record.expires_at,
        revoked: record.revoked_at.is_some(),
    }
}

fn unix_now() -> Result<u64, SecretError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| SecretError::StorageUnavailable)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs;

    struct IsolatedStore {
        root: PathBuf,
        store: ChannelSecretStore,
    }

    impl IsolatedStore {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "himind-channel-secrets-{}-{:032x}",
                std::process::id(),
                rand::random::<u128>()
            ));
            fs::create_dir_all(&root).unwrap();
            Self {
                store: ChannelSecretStore::at(root.join("channel-secrets.json")),
                root,
            }
        }
    }

    impl Drop for IsolatedStore {
        fn drop(&mut self) {
            let temp_root = std::env::temp_dir();
            if self.root.starts_with(&temp_root)
                && self
                    .root
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("himind-channel-secrets-")
            {
                let _ = fs::remove_dir_all(&self.root);
            }
        }
    }

    fn instance() -> ChannelInstance {
        ChannelInstance {
            instance_id: "personal-one".into(),
            installation_id: "install-one".into(),
            provider_id: "weixin".into(),
            external_account_id: "bot@native".into(),
            realm: ChannelRealm::Personal,
            generation: 1,
            enabled: true,
            credential_handle: None,
        }
    }

    #[test]
    fn stored_values_and_backups_are_protected_and_summary_has_no_secret() {
        let fixture = IsolatedStore::new();
        let instance = instance();
        let first = fixture
            .store
            .put(
                &instance,
                &SecretPurpose::AccountToken,
                None,
                "private-first-token-资料",
            )
            .unwrap();
        let second = fixture
            .store
            .put(
                &instance,
                &SecretPurpose::AccountToken,
                Some(first.revision),
                "private-next-token-资料",
            )
            .unwrap();
        assert!(second.handle.starts_with("imsec-"));
        assert!(second
            .handle
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'));
        for path in [
            &fixture.store.path,
            &atomic_file::backup_path(&fixture.store.path),
        ] {
            let text = fs::read_to_string(path).unwrap();
            assert!(!text.contains("private-first-token-资料"));
            assert!(!text.contains("private-next-token-资料"));
            assert!(text.contains("dpapi:v1:"));
        }
        let summary = serde_json::to_string(&second).unwrap();
        assert!(!summary.contains("protected_value"));
        assert!(!summary.contains("private-next-token"));
    }

    #[test]
    fn expiry_revokes_only_the_token_supplied_to_the_failed_poll() {
        let fixture = IsolatedStore::new();
        let mut instance = instance();
        let first = fixture
            .store
            .put(&instance, &SecretPurpose::AccountToken, None, "old-token")
            .unwrap();
        instance.credential_handle = Some(first.handle.clone());
        let fresh = fixture
            .store
            .put(
                &instance,
                &SecretPurpose::AccountToken,
                Some(first.revision),
                "fresh-token",
            )
            .unwrap();
        let cursor = fixture
            .store
            .put(&instance, &SecretPurpose::ReceiveCursor, None, "old-cursor")
            .unwrap();
        assert!(fixture.store.revoke_account_token(&instance).unwrap());
        assert!(!fixture.store.revoke_account_token(&instance).unwrap());
        assert!(matches!(
            fixture
                .store
                .resolve(&instance, &SecretPurpose::AccountToken, &first.handle),
            Err(SecretError::HandleRevoked)
        ));
        assert!(fixture
            .store
            .resolve(&instance, &SecretPurpose::AccountToken, &fresh.handle)
            .is_ok());
        assert!(fixture
            .store
            .resolve(&instance, &SecretPurpose::ReceiveCursor, &cursor.handle)
            .is_ok());
    }
    #[test]
    fn retired_owner_cannot_be_reopened_by_an_old_writer() {
        let fixture = IsolatedStore::new();
        let old = instance();
        let first = fixture
            .store
            .put(&old, &SecretPurpose::ReceiveCursor, None, "old-cursor")
            .unwrap();
        let replacement = ChannelInstance {
            instance_id: "personal-replacement".into(),
            ..old.clone()
        };
        let retained = fixture
            .store
            .put(
                &replacement,
                &SecretPurpose::AccountToken,
                None,
                "new-token",
            )
            .unwrap();
        assert_eq!(
            fixture.store.retire_instance(&old),
            Err(SecretError::InvalidOwner)
        );
        let retired = ChannelInstance {
            generation: old.generation + 1,
            enabled: false,
            ..old.clone()
        };
        fixture.store.retire_instance(&retired).unwrap();
        let reopened = ChannelSecretStore::at(&fixture.store.path);
        assert_eq!(
            reopened.put(
                &old,
                &SecretPurpose::ReceiveCursor,
                Some(first.revision),
                "late-cursor"
            ),
            Err(SecretError::OwnerRetired)
        );
        assert_eq!(
            reopened.put(&old, &SecretPurpose::AccountToken, None, "late-token"),
            Err(SecretError::OwnerRetired)
        );
        assert!(matches!(
            reopened.resolve(&old, &SecretPurpose::ReceiveCursor, &first.handle),
            Err(SecretError::HandleRevoked)
        ));
        assert!(reopened.list(&old).unwrap().is_empty());
        reopened.retire_instance(&retired).unwrap();
        assert_eq!(
            reopened
                .resolve(&replacement, &SecretPurpose::AccountToken, &retained.handle)
                .ok()
                .unwrap()
                .expose_secret(),
            "new-token"
        );
    }

    #[test]
    fn a_reopened_store_resolves_the_exact_opaque_value() {
        let fixture = IsolatedStore::new();
        let instance = instance();
        let value = "  opaque cursor\n+/=资料  ";
        let summary = fixture
            .store
            .put(&instance, &SecretPurpose::ReceiveCursor, None, value)
            .unwrap();
        let reopened = ChannelSecretStore::at(fixture.store.path.clone());
        assert_eq!(
            reopened
                .resolve(&instance, &SecretPurpose::ReceiveCursor, &summary.handle)
                .ok()
                .unwrap()
                .expose_secret(),
            value
        );
        assert_eq!(
            reopened
                .head(&instance, &SecretPurpose::ReceiveCursor)
                .unwrap()
                .unwrap(),
            summary
        );
    }

    #[test]
    fn complete_owner_and_sender_scope_gate_resolve_list_and_revoke() {
        let fixture = IsolatedStore::new();
        let original = instance();
        let purpose = SecretPurpose::SendContext {
            external_sender_id: "sender-a".into(),
        };
        let summary = fixture
            .store
            .put(&original, &purpose, None, "send-context-exact-owner")
            .unwrap();
        let mut variations = Vec::new();
        let mut altered = original.clone();
        altered.instance_id = "personal-two".into();
        variations.push(altered);
        let mut altered = original.clone();
        altered.installation_id = "install-two".into();
        variations.push(altered);
        let mut altered = original.clone();
        altered.provider_id = "other-provider".into();
        variations.push(altered);
        let mut altered = original.clone();
        altered.external_account_id = "other-account".into();
        variations.push(altered);
        let mut altered = original.clone();
        altered.realm = ChannelRealm::Organization {
            connection_id: "company-a".into(),
        };
        variations.push(altered);
        for altered in variations {
            assert!(matches!(
                fixture.store.resolve(&altered, &purpose, &summary.handle),
                Err(SecretError::HandleUnavailable)
            ));
            assert!(fixture.store.list(&altered).unwrap().is_empty());
            assert_eq!(fixture.store.revoke_instance(&altered).unwrap(), 0);
        }
        let other_sender = SecretPurpose::SendContext {
            external_sender_id: "sender-b".into(),
        };
        assert!(matches!(
            fixture
                .store
                .resolve(&original, &other_sender, &summary.handle),
            Err(SecretError::HandleUnavailable)
        ));
        assert!(matches!(
            fixture
                .store
                .resolve(&original, &SecretPurpose::AccountToken, &summary.handle),
            Err(SecretError::HandleUnavailable)
        ));
        assert_eq!(
            fixture
                .store
                .resolve(&original, &purpose, &summary.handle)
                .ok()
                .unwrap()
                .expose_secret(),
            "send-context-exact-owner"
        );
    }

    #[test]
    fn head_revision_cas_rejects_late_and_create_only_updates() {
        let fixture = IsolatedStore::new();
        let instance = instance();
        let first = fixture
            .store
            .put(&instance, &SecretPurpose::AccountToken, None, "first-value")
            .unwrap();
        let second = fixture
            .store
            .put(
                &instance,
                &SecretPurpose::AccountToken,
                Some(first.revision),
                "newer-value",
            )
            .unwrap();
        assert_eq!(
            fixture.store.put(
                &instance,
                &SecretPurpose::AccountToken,
                Some(first.revision),
                "late-value"
            ),
            Err(SecretError::RevisionConflict)
        );
        assert_eq!(
            fixture.store.put(
                &instance,
                &SecretPurpose::AccountToken,
                None,
                "overwrite-value"
            ),
            Err(SecretError::RevisionConflict)
        );
        assert_eq!(
            fixture
                .store
                .head(&instance, &SecretPurpose::AccountToken)
                .unwrap()
                .unwrap(),
            second
        );
        assert_eq!(fixture.store.list(&instance).unwrap().len(), 2);
    }

    #[test]
    fn new_head_does_not_mutate_old_handles_used_by_frozen_deliveries() {
        let fixture = IsolatedStore::new();
        let instance = instance();
        let purpose = SecretPurpose::SendContext {
            external_sender_id: "sender".into(),
        };
        let old = fixture
            .store
            .put(&instance, &purpose, None, "context-old")
            .unwrap();
        let new = fixture
            .store
            .put(&instance, &purpose, Some(old.revision), "context-new")
            .unwrap();
        assert_ne!(old.handle, new.handle);
        assert_eq!(
            fixture
                .store
                .resolve(&instance, &purpose, &old.handle)
                .ok()
                .unwrap()
                .expose_secret(),
            "context-old"
        );
        assert_eq!(
            fixture
                .store
                .resolve(&instance, &purpose, &new.handle)
                .ok()
                .unwrap()
                .expose_secret(),
            "context-new"
        );
    }

    #[test]
    fn revoke_is_exact_and_keeps_head_tombstone_for_explicit_reauthorization() {
        let fixture = IsolatedStore::new();
        let instance = instance();
        let old = fixture
            .store
            .put(
                &instance,
                &SecretPurpose::AccountToken,
                None,
                "revoked-account",
            )
            .unwrap();
        let mut other = instance.clone();
        other.instance_id = "other".into();
        let other_handle = fixture
            .store
            .put(&other, &SecretPurpose::AccountToken, None, "other-account")
            .unwrap();
        assert_eq!(fixture.store.revoke_instance(&instance).unwrap(), 1);
        assert!(matches!(
            fixture
                .store
                .resolve(&instance, &SecretPurpose::AccountToken, &old.handle),
            Err(SecretError::HandleRevoked)
        ));
        assert_eq!(fixture.store.revoke_instance(&instance).unwrap(), 0);
        assert_eq!(
            fixture.store.put(
                &instance,
                &SecretPurpose::AccountToken,
                None,
                "accidental-revival"
            ),
            Err(SecretError::RevisionConflict)
        );
        let fresh = fixture
            .store
            .put(
                &instance,
                &SecretPurpose::AccountToken,
                Some(old.revision),
                "reauthorized",
            )
            .unwrap();
        assert_eq!(fresh.revision, old.revision + 1);
        assert_eq!(
            fixture
                .store
                .resolve(&other, &SecretPurpose::AccountToken, &other_handle.handle)
                .ok()
                .unwrap()
                .expose_secret(),
            "other-account"
        );
        assert!(matches!(
            fixture
                .store
                .resolve(&instance, &SecretPurpose::AccountToken, &old.handle),
            Err(SecretError::HandleRevoked)
        ));
    }

    #[test]
    fn expired_handles_are_denied_without_deleting_the_slot_or_value() {
        let fixture = IsolatedStore::new();
        let instance = instance();
        let handle = fixture
            .store
            .put_at(
                &instance,
                &SecretPurpose::AccountToken,
                None,
                "expires-at-100",
                Some(100),
                50,
            )
            .unwrap();
        assert_eq!(
            fixture
                .store
                .resolve_at(&instance, &SecretPurpose::AccountToken, &handle.handle, 99)
                .ok()
                .unwrap()
                .expose_secret(),
            "expires-at-100"
        );
        assert!(matches!(
            fixture
                .store
                .resolve_at(&instance, &SecretPurpose::AccountToken, &handle.handle, 100),
            Err(SecretError::HandleExpired)
        ));
        assert_eq!(
            fixture
                .store
                .head(&instance, &SecretPurpose::AccountToken)
                .unwrap()
                .unwrap()
                .revision,
            handle.revision
        );
        assert_eq!(
            fixture.store.put_at(
                &instance,
                &SecretPurpose::AccountToken,
                Some(handle.revision),
                "invalid-expiry",
                Some(100),
                100
            ),
            Err(SecretError::InvalidExpiry)
        );
    }

    #[test]
    fn relabeled_metadata_cannot_rebind_a_protected_value() {
        let fixture = IsolatedStore::new();
        let original = instance();
        let summary = fixture
            .store
            .put(
                &original,
                &SecretPurpose::AccountToken,
                None,
                "original-owner-only",
            )
            .unwrap();
        let mut file = read_file(&fixture.store.path).unwrap();
        file.records[0].owner.instance_id = "renamed-instance".into();
        file.heads[0].owner.instance_id = "renamed-instance".into();
        write_file(&fixture.store.path, &file).unwrap();
        let mut renamed = original.clone();
        renamed.instance_id = "renamed-instance".into();
        assert!(matches!(
            fixture
                .store
                .resolve(&renamed, &SecretPurpose::AccountToken, &summary.handle),
            Err(SecretError::StoreCorrupt)
        ));
    }

    #[test]
    fn limits_and_corrupt_files_return_safe_codes_without_overwriting() {
        let fixture = IsolatedStore::new();
        let instance = instance();
        assert_eq!(
            fixture
                .store
                .put(&instance, &SecretPurpose::AccountToken, None, ""),
            Err(SecretError::InvalidSecret)
        );
        assert_eq!(
            fixture.store.put(
                &instance,
                &SecretPurpose::AccountToken,
                None,
                &"x".repeat(MAX_SECRET_BYTES + 1)
            ),
            Err(SecretError::InvalidSecret)
        );
        fs::write(&fixture.store.path, b"not-json-private-marker").unwrap();
        let error = fixture
            .store
            .put(
                &instance,
                &SecretPurpose::AccountToken,
                None,
                "do-not-echo-me",
            )
            .err()
            .unwrap();
        assert_eq!(error, SecretError::StoreCorrupt);
        assert!(!format!("{error:?} {error}").contains("private-marker"));
        assert!(!format!("{error:?} {error}").contains("do-not-echo-me"));
        assert_eq!(
            fs::read(&fixture.store.path).unwrap(),
            b"not-json-private-marker"
        );
        fs::write(
            &fixture.store.path,
            vec![b'x'; MAX_STORE_BYTES as usize + 1],
        )
        .unwrap();
        assert_eq!(
            fixture.store.list(&instance),
            Err(SecretError::FileTooLarge)
        );
    }
}
