//! Personal managed-session execution profiles and the host-only create receipt.
use super::{
    channel_workspace_grants::{WorkspaceGrantRef, WorkspaceOperationClass},
    unix_now_string, LocalRunLedger, SessionRequestRecord,
};
use crate::channels::contracts::require_identifier;
use crate::session_service::runtime::{control::SessionRuntimeReference, deepseek_harness};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{error::Error, path::PathBuf};

type StoreResult<T> = Result<T, Box<dyn Error>>;
pub(crate) const PERSONAL_CHAT_CREATE_OPERATION: &str = "personal_chat_create";
const CHAT_ONLY_MODE: &str = "chat_only";

pub(super) fn migrate(connection: &Connection) -> StoreResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS managed_personal_chat_profiles (
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            create_request_id TEXT NOT NULL UNIQUE REFERENCES managed_session_requests(request_id),
            runtime_provider TEXT NOT NULL,
            provider_session_id TEXT NOT NULL,
            mode TEXT NOT NULL CHECK(mode='chat_only'),
            installation_id TEXT NOT NULL,
            local_principal_id TEXT NOT NULL,
            runtime_cwd TEXT NOT NULL UNIQUE,
            policy_version INTEGER NOT NULL CHECK(policy_version BETWEEN 1 AND 65535),
            policy_sha256 TEXT NOT NULL CHECK(length(policy_sha256)=64),
            provider_pin_state TEXT NOT NULL CHECK(provider_pin_state IN ('pinned','legacy-unpinned')),
            provider_installation_fingerprint TEXT NOT NULL DEFAULT '',
            provider_version TEXT NOT NULL DEFAULT '',
            channel_instance_id TEXT,
            channel_route_generation INTEGER,
            execution_scope_json TEXT NOT NULL DEFAULT '{\"kind\":\"chat_only_no_workspace\"}',
            UNIQUE(runtime_provider,provider_session_id),
            CHECK((provider_pin_state='pinned'
                    AND length(provider_installation_fingerprint)=64
                    AND length(provider_version)=71)
                OR (provider_pin_state='legacy-unpinned'
                    AND provider_installation_fingerprint='' AND provider_version=''))
         );",
    )?;
    migrate_legacy_profile_columns(connection)?;
    connection.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_managed_personal_chat_owner
            ON managed_personal_chat_profiles(installation_id,local_principal_id,session_id);
         CREATE TRIGGER IF NOT EXISTS personal_chat_profile_immutable
         BEFORE UPDATE ON managed_personal_chat_profiles
         BEGIN SELECT RAISE(ABORT,'PERSONAL_CHAT_PROFILE_IMMUTABLE'); END;
         CREATE TRIGGER IF NOT EXISTS personal_chat_profile_parent_required
         BEFORE DELETE ON managed_personal_chat_profiles
         WHEN EXISTS(SELECT 1 FROM managed_sessions WHERE session_id=OLD.session_id)
         BEGIN SELECT RAISE(ABORT,'PERSONAL_CHAT_PROFILE_IMMUTABLE'); END;
         CREATE TRIGGER IF NOT EXISTS personal_chat_binding_immutable
         BEFORE UPDATE OF session_id,runtime_provider,provider_session_id,history_session_id,workspace_ref,project_id
         ON managed_sessions
         WHEN EXISTS(SELECT 1 FROM managed_personal_chat_profiles WHERE session_id=OLD.session_id)
           AND (NEW.session_id IS NOT OLD.session_id
             OR NEW.runtime_provider IS NOT OLD.runtime_provider
             OR NEW.provider_session_id IS NOT OLD.provider_session_id
             OR NEW.history_session_id IS NOT OLD.history_session_id
             OR NEW.workspace_ref IS NOT OLD.workspace_ref
             OR NEW.project_id IS NOT OLD.project_id)
         BEGIN SELECT RAISE(ABORT,'PERSONAL_CHAT_BINDING_IMMUTABLE'); END;
         CREATE TRIGGER IF NOT EXISTS personal_chat_access_insert_denied
         BEFORE INSERT ON managed_session_execution_access
         WHEN EXISTS(SELECT 1 FROM managed_personal_chat_profiles WHERE session_id=NEW.session_id)
         BEGIN SELECT RAISE(ABORT,'PERSONAL_CHAT_ACCESS_DENIED'); END;
         CREATE TRIGGER IF NOT EXISTS personal_chat_access_update_denied
         BEFORE UPDATE ON managed_session_execution_access
         WHEN EXISTS(SELECT 1 FROM managed_personal_chat_profiles WHERE session_id=NEW.session_id)
         BEGIN SELECT RAISE(ABORT,'PERSONAL_CHAT_ACCESS_DENIED'); END;",
    )?;
    Ok(())
}

fn migrate_legacy_profile_columns(connection: &Connection) -> StoreResult<()> {
    let columns = connection
        .prepare("PRAGMA table_info(managed_personal_chat_profiles)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<std::collections::HashSet<_>, _>>()?;
    if columns.contains("provider_pin_state") {
        return Ok(());
    }

    // Rebuild the v17 table to remove its DeepSeek-only CHECK constraint. Old
    // rows deliberately receive no provider version or installation identity.
    connection.execute_batch(
        "DROP TRIGGER IF EXISTS personal_chat_profile_immutable;
         DROP TRIGGER IF EXISTS personal_chat_profile_parent_required;
         DROP TRIGGER IF EXISTS personal_chat_binding_immutable;
         DROP TRIGGER IF EXISTS personal_chat_access_insert_denied;
         DROP TRIGGER IF EXISTS personal_chat_access_update_denied;
         DROP INDEX IF EXISTS idx_managed_personal_chat_owner;
         ALTER TABLE managed_personal_chat_profiles RENAME TO managed_personal_chat_profiles_v17;
         CREATE TABLE managed_personal_chat_profiles (
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            create_request_id TEXT NOT NULL UNIQUE REFERENCES managed_session_requests(request_id),
            runtime_provider TEXT NOT NULL,
            provider_session_id TEXT NOT NULL,
            mode TEXT NOT NULL CHECK(mode='chat_only'),
            installation_id TEXT NOT NULL,
            local_principal_id TEXT NOT NULL,
            runtime_cwd TEXT NOT NULL UNIQUE,
            policy_version INTEGER NOT NULL CHECK(policy_version BETWEEN 1 AND 65535),
            policy_sha256 TEXT NOT NULL CHECK(length(policy_sha256)=64),
            provider_pin_state TEXT NOT NULL CHECK(provider_pin_state IN ('pinned','legacy-unpinned')),
            provider_installation_fingerprint TEXT NOT NULL DEFAULT '',
            provider_version TEXT NOT NULL DEFAULT '',
            channel_instance_id TEXT,
            channel_route_generation INTEGER,
            execution_scope_json TEXT NOT NULL DEFAULT '{\"kind\":\"chat_only_no_workspace\"}',
            UNIQUE(runtime_provider,provider_session_id),
            CHECK((provider_pin_state='pinned'
                    AND length(provider_installation_fingerprint)=64
                    AND length(provider_version)=71)
                OR (provider_pin_state='legacy-unpinned'
                    AND provider_installation_fingerprint='' AND provider_version=''))
         );
         INSERT INTO managed_personal_chat_profiles(
            session_id,create_request_id,runtime_provider,provider_session_id,mode,
            installation_id,local_principal_id,runtime_cwd,policy_version,policy_sha256,
            provider_pin_state,provider_installation_fingerprint,provider_version,channel_instance_id,
            channel_route_generation,execution_scope_json
         ) SELECT session_id,create_request_id,runtime_provider,provider_session_id,mode,
                  installation_id,local_principal_id,runtime_cwd,policy_version,policy_sha256,
                  'legacy-unpinned', '', '', NULL, NULL, '{\"kind\":\"chat_only_no_workspace\"}'
           FROM managed_personal_chat_profiles_v17;
         DROP TABLE managed_personal_chat_profiles_v17;",
    )?;
    Ok(())
}

/// Filled by the authenticated local host before native create. This is an
/// internal receipt type, not an operation input schema.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalChatCreateIntent {
    pub managed_session_id: String,
    pub installation_id: String,
    pub local_principal_id: String,
    pub policy_version: u16,
    pub policy_sha256: String,
    #[serde(
        default,
        skip_serializing_if = "PersonalChatCreateBinding::is_legacy_default"
    )]
    pub create_binding: PersonalChatCreateBinding,
}

/// Immutable host-resolved identity for a ChatOnly create request.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalChatCreateBinding {
    #[serde(default)]
    pub execution_provider: Option<PersonalChatExecutionProviderPin>,
    #[serde(default)]
    pub channel_route: Option<PersonalChatChannelRoutePin>,
    #[serde(default)]
    pub scope: PersonalChatExecutionScope,
}

impl Default for PersonalChatCreateBinding {
    fn default() -> Self {
        Self {
            execution_provider: None,
            channel_route: None,
            scope: PersonalChatExecutionScope::ChatOnlyNoWorkspace,
        }
    }
}

impl PersonalChatCreateBinding {
    fn is_legacy_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalChatExecutionProviderPin {
    pub provider_id: String,
    pub installation_fingerprint: String,
    pub version: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalChatChannelRoutePin {
    pub instance_id: String,
    pub generation: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PersonalChatExecutionScope {
    #[default]
    ChatOnlyNoWorkspace,
    /// A host-authorized target for explicit Mission commands. The ChatOnly
    /// runtime still uses its own scratch directory and cannot use workspace tools.
    Workspace {
        grant: WorkspaceGrantRef,
        canonical_root: String,
        access: WorkspaceOperationClass,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeCreated {
    intent: PersonalChatCreateIntent,
    provider_session_id: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PersonalChatExecutionMode {
    ChatOnly,
}

/// Internal execution state. It is deliberately not serializable or projected as
/// a workspace; API receipts carry only the binding and the execution mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PersonalChatExecutionProfile {
    pub binding: SessionRuntimeReference,
    pub create_request_id: String,
    pub mode: PersonalChatExecutionMode,
    pub installation_id: String,
    pub local_principal_id: String,
    pub runtime_cwd: PathBuf,
    pub policy_version: u16,
    pub policy_sha256: String,
    pub create_binding: PersonalChatCreateBinding,
}

impl LocalRunLedger {
    /// Derive the only allowed runtime cwd. The executor still has to create and
    /// verify the physical directory below a canonical, reparse-free scratch root.
    pub(crate) fn personal_chat_runtime_cwd(&self, session_id: &str) -> StoreResult<PathBuf> {
        let id = managed_uuid(session_id)?;
        let root = self
            .path()
            .parent()
            .filter(|path| path.is_absolute())
            .ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        Ok(root.join("conversation-scratch").join(id))
    }

    pub(crate) fn reserve_personal_chat_session_create(
        &self,
        request_id: &str,
        intent: &PersonalChatCreateIntent,
    ) -> StoreResult<(bool, SessionRequestRecord)> {
        validate_intent(intent)?;
        if intent.create_binding.execution_provider.is_none() {
            return Err("PERSONAL_CHAT_PROVIDER_PIN_REQUIRED".into());
        }
        self.personal_chat_runtime_cwd(&intent.managed_session_id)?;
        let (created, receipt) = self.reserve_session_request(
            request_id,
            PERSONAL_CHAT_CREATE_OPERATION,
            &fingerprint(intent)?,
            &serde_json::to_value(intent)?,
        )?;
        if !created {
            match receipt.state.as_str() {
                "prepared" | "rejected" | "indeterminate" => {
                    let saved: PersonalChatCreateIntent =
                        serde_json::from_value(receipt.payload.clone())?;
                    if saved != *intent {
                        return Err("PERSONAL_CHAT_CREATE_BINDING_CONFLICT".into());
                    }
                }
                "external_created" => {
                    let saved: NativeCreated = serde_json::from_value(receipt.payload.clone())?;
                    if saved.intent != *intent {
                        return Err("PERSONAL_CHAT_CREATE_BINDING_CONFLICT".into());
                    }
                }
                "accepted" => {
                    let session_id = receipt
                        .payload
                        .pointer("/session/session_id")
                        .and_then(Value::as_str)
                        .ok_or("PERSONAL_CHAT_CREATE_RECEIPT_INVALID")?;
                    let profile = self
                        .personal_chat_session_profile(
                            session_id,
                            &intent.installation_id,
                            &intent.local_principal_id,
                        )?
                        .ok_or("PERSONAL_CHAT_PROFILE_NOT_FOUND")?;
                    if profile.create_binding != intent.create_binding {
                        return Err("PERSONAL_CHAT_CREATE_BINDING_CONFLICT".into());
                    }
                    self.finish_personal_chat_session_create(
                        request_id,
                        &intent.installation_id,
                        &intent.local_principal_id,
                    )?;
                }
                _ => return Err("PERSONAL_CHAT_CREATE_STATE_INVALID".into()),
            }
        }
        Ok((created, receipt))
    }

    /// Attach the observed native identity to the saved intent. Recheck owner
    /// and original fingerprint before changing any receipt.
    pub(crate) fn mark_personal_chat_native_created(
        &self,
        request_id: &str,
        installation_id: &str,
        local_principal_id: &str,
        provider_session_id: &str,
    ) -> StoreResult<()> {
        require_identifier("NATIVE_SESSION_ID", provider_session_id)
            .map_err(std::io::Error::other)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (state, hash, payload) = read_create_request(&transaction, request_id)?;
        match state.as_str() {
            "prepared" => {
                let intent: PersonalChatCreateIntent = serde_json::from_value(payload)?;
                verify_intent(&intent, &hash, installation_id, local_principal_id)?;
                update_receipt(
                    &transaction,
                    request_id,
                    "prepared",
                    "external_created",
                    &serde_json::to_value(NativeCreated {
                        intent,
                        provider_session_id: provider_session_id.into(),
                    })?,
                )?;
            }
            "external_created" => {
                let existing: NativeCreated = serde_json::from_value(payload)?;
                verify_intent(&existing.intent, &hash, installation_id, local_principal_id)?;
                if existing.provider_session_id != provider_session_id {
                    return Err("PERSONAL_CHAT_NATIVE_RECEIPT_CONFLICT".into());
                }
            }
            "accepted" => {
                let profile = read_accepted_profile(
                    self,
                    &transaction,
                    request_id,
                    &hash,
                    &payload,
                    installation_id,
                    local_principal_id,
                )?;
                if profile.binding.provider_session_id != provider_session_id {
                    return Err("PERSONAL_CHAT_NATIVE_RECEIPT_CONFLICT".into());
                }
            }
            _ => return Err("PERSONAL_CHAT_CREATE_STATE_INVALID".into()),
        }
        transaction.commit()?;
        Ok(())
    }

    /// Commit the new managed binding, immutable profile and accepted receipt
    /// together. An existing native or managed ID can never be repurposed.
    pub(crate) fn finish_personal_chat_session_create(
        &self,
        request_id: &str,
        installation_id: &str,
        local_principal_id: &str,
    ) -> StoreResult<Value> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (state, hash, payload) = read_create_request(&transaction, request_id)?;
        if state == "accepted" {
            read_accepted_profile(
                self,
                &transaction,
                request_id,
                &hash,
                &payload,
                installation_id,
                local_principal_id,
            )?;
            transaction.commit()?;
            return Ok(payload);
        }
        if state != "external_created" {
            return Err("PERSONAL_CHAT_CREATE_STATE_INVALID".into());
        }
        let created: NativeCreated = serde_json::from_value(payload)?;
        let intent = created.intent;
        verify_intent(&intent, &hash, installation_id, local_principal_id)?;
        require_identifier("NATIVE_SESSION_ID", &created.provider_session_id)
            .map_err(std::io::Error::other)?;
        let execution_provider_id = intent
            .create_binding
            .execution_provider
            .as_ref()
            .map(|provider| provider.provider_id.clone())
            .ok_or("PERSONAL_CHAT_PROVIDER_PIN_REQUIRED")?;
        let binding = SessionRuntimeReference {
            session_id: intent.managed_session_id,
            runtime_provider: execution_provider_id.clone(),
            provider_session_id: created.provider_session_id,
            history_session_id: None,
            workspace_ref: None,
            project_id: None,
        };
        binding.validate().map_err(std::io::Error::other)?;
        let runtime_cwd = self.personal_chat_runtime_cwd(&binding.session_id)?;
        let stored_cwd = runtime_cwd
            .to_str()
            .ok_or("PERSONAL_CHAT_SCRATCH_ROOT_INVALID")?;
        let occupied: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_sessions
                WHERE session_id=?1 OR (runtime_provider=?2 AND provider_session_id=?3))",
            params![
                binding.session_id,
                binding.runtime_provider,
                binding.provider_session_id
            ],
            |row| row.get(0),
        )?;
        if occupied {
            return Err("PERSONAL_CHAT_BINDING_ID_CONFLICT".into());
        }
        let channel_route_generation = intent
            .create_binding
            .channel_route
            .as_ref()
            .map(|route| i64::try_from(route.generation))
            .transpose()?;
        transaction.execute(
            "INSERT INTO managed_sessions(
                session_id,runtime_provider,provider_session_id,history_session_id,
                workspace_ref,project_id,created_at,updated_at
             ) VALUES(?1,?2,?3,NULL,'','',?4,?4)",
            params![
                binding.session_id,
                execution_provider_id,
                binding.provider_session_id,
                unix_now_string()
            ],
        )?;
        transaction.execute(
            "INSERT INTO managed_personal_chat_profiles(
                session_id,create_request_id,runtime_provider,provider_session_id,mode,
                installation_id,local_principal_id,runtime_cwd,policy_version,policy_sha256,provider_pin_state,
                provider_installation_fingerprint,provider_version,channel_instance_id,
                channel_route_generation,execution_scope_json
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                binding.session_id,
                request_id,
                execution_provider_id,
                binding.provider_session_id,
                CHAT_ONLY_MODE,
                intent.installation_id,
                intent.local_principal_id,
                stored_cwd,
                intent.policy_version,
                intent.policy_sha256,
                "pinned",
                intent
                    .create_binding
                    .execution_provider
                    .as_ref()
                    .map(|provider| provider.installation_fingerprint.as_str())
                    .unwrap_or_default(),
                intent
                    .create_binding
                    .execution_provider
                    .as_ref()
                    .map(|provider| provider.version.as_str())
                    .unwrap_or_default(),
                intent
                    .create_binding
                    .channel_route
                    .as_ref()
                    .map(|route| route.instance_id.as_str()),
                channel_route_generation,
                serde_json::to_string(&intent.create_binding.scope)?
            ],
        )?;
        let response = accepted_receipt(&binding, request_id);
        update_receipt(
            &transaction,
            request_id,
            "external_created",
            "accepted",
            &response,
        )?;
        transaction.commit()?;
        Ok(response)
    }

    /// An existing profile is usable only under the same local owner and
    /// installation. This read does not attest to native runtime policy.
    pub(crate) fn personal_chat_session_profile(
        &self,
        session_id: &str,
        installation_id: &str,
        local_principal_id: &str,
    ) -> StoreResult<Option<PersonalChatExecutionProfile>> {
        managed_uuid(session_id)?;
        read_owned_profile(
            self,
            &self.connection()?,
            session_id,
            installation_id,
            local_principal_id,
        )
    }
}

fn managed_uuid(session_id: &str) -> StoreResult<&str> {
    session_id
        .strip_prefix("managed:")
        .filter(|id| {
            id.len() == 36
                && id.bytes().enumerate().all(|(index, byte)| match index {
                    8 | 13 | 18 | 23 => byte == b'-',
                    _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
                })
        })
        .ok_or_else(|| "PERSONAL_CHAT_SESSION_ID_INVALID".into())
}

fn validate_intent(intent: &PersonalChatCreateIntent) -> StoreResult<()> {
    managed_uuid(&intent.managed_session_id)?;
    require_identifier("INSTALLATION_ID", &intent.installation_id)
        .map_err(std::io::Error::other)?;
    require_identifier("LOCAL_PRINCIPAL_ID", &intent.local_principal_id)
        .map_err(std::io::Error::other)?;
    if intent.policy_version == 0
        || intent.policy_sha256.len() != 64
        || !intent
            .policy_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("PERSONAL_CHAT_POLICY_INVALID".into());
    }
    if let Some(provider) = &intent.create_binding.execution_provider {
        require_identifier("EXECUTION_PROVIDER_ID", &provider.provider_id)
            .map_err(std::io::Error::other)?;
        if !is_lower_sha256(&provider.installation_fingerprint)
            || !provider.version.starts_with("sha256:")
            || !is_lower_sha256(provider.version.strip_prefix("sha256:").unwrap_or_default())
        {
            return Err("PERSONAL_CHAT_PROVIDER_PIN_INVALID".into());
        }
    }
    if let Some(route) = &intent.create_binding.channel_route {
        require_identifier("CHANNEL_INSTANCE_ID", &route.instance_id)
            .map_err(std::io::Error::other)?;
        if route.generation == 0 {
            return Err("PERSONAL_CHAT_CHANNEL_ROUTE_INVALID".into());
        }
    }
    if let PersonalChatExecutionScope::Workspace {
        grant,
        canonical_root,
        ..
    } = &intent.create_binding.scope
    {
        if intent.create_binding.channel_route.is_none()
            || intent.create_binding.execution_provider.is_none()
            || grant.revision == 0
            || !crate::channels::personal_text_dispatch::valid_grant(&grant.grant_id)
            || !std::path::Path::new(canonical_root).is_absolute()
        {
            return Err("PERSONAL_CHAT_WORKSPACE_SCOPE_INVALID".into());
        }
    }
    Ok(())
}

fn is_lower_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn fingerprint(intent: &PersonalChatCreateIntent) -> StoreResult<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(
            PERSONAL_CHAT_CREATE_OPERATION,
            CHAT_ONLY_MODE,
            intent
        ))?)
    ))
}

fn verify_intent(
    intent: &PersonalChatCreateIntent,
    hash: &str,
    installation_id: &str,
    local_principal_id: &str,
) -> StoreResult<()> {
    validate_intent(intent)?;
    if intent.installation_id != installation_id || intent.local_principal_id != local_principal_id
    {
        return Err("PERSONAL_CHAT_OWNER_DENIED".into());
    }
    if fingerprint(intent)? != hash {
        return Err("PERSONAL_CHAT_CREATE_RECEIPT_INVALID".into());
    }
    Ok(())
}

fn read_create_request(
    connection: &Connection,
    request_id: &str,
) -> StoreResult<(String, String, Value)> {
    let (state, fingerprint, payload): (String, String, String) = connection
        .query_row(
            "SELECT state,fingerprint,payload_json FROM managed_session_requests WHERE request_id=?1 AND operation=?2",
            params![request_id, PERSONAL_CHAT_CREATE_OPERATION],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?.ok_or("PERSONAL_CHAT_CREATE_NOT_FOUND")?;
    Ok((state, fingerprint, serde_json::from_str(&payload)?))
}

fn update_receipt(
    connection: &Connection,
    request_id: &str,
    previous: &str,
    state: &str,
    payload: &Value,
) -> StoreResult<()> {
    let changed = connection.execute(
        "UPDATE managed_session_requests SET state=?3,payload_json=?4,updated_at=?5
         WHERE request_id=?1 AND state=?2 AND operation=?6",
        params![
            request_id,
            previous,
            state,
            serde_json::to_string(payload)?,
            unix_now_string().parse::<i64>()?,
            PERSONAL_CHAT_CREATE_OPERATION
        ],
    )?;
    if changed != 1 {
        return Err("PERSONAL_CHAT_CREATE_STATE_INVALID".into());
    }
    Ok(())
}

fn accepted_receipt(binding: &SessionRuntimeReference, request_id: &str) -> Value {
    json!({"session":binding,"request_id":request_id,"execution_mode":CHAT_ONLY_MODE})
}

fn read_accepted_profile(
    ledger: &LocalRunLedger,
    connection: &Connection,
    request_id: &str,
    hash: &str,
    payload: &Value,
    installation_id: &str,
    local_principal_id: &str,
) -> StoreResult<PersonalChatExecutionProfile> {
    let session_id = payload
        .pointer("/session/session_id")
        .and_then(Value::as_str)
        .ok_or("PERSONAL_CHAT_CREATE_RECEIPT_INVALID")?;
    let profile = read_owned_profile(
        ledger,
        connection,
        session_id,
        installation_id,
        local_principal_id,
    )?
    .ok_or("PERSONAL_CHAT_PROFILE_NOT_FOUND")?;
    if profile.create_request_id != request_id
        || accepted_receipt(&profile.binding, request_id) != *payload
    {
        return Err("PERSONAL_CHAT_CREATE_RECEIPT_INVALID".into());
    }
    verify_intent(
        &PersonalChatCreateIntent {
            managed_session_id: profile.binding.session_id.clone(),
            installation_id: profile.installation_id.clone(),
            local_principal_id: profile.local_principal_id.clone(),
            policy_version: profile.policy_version,
            policy_sha256: profile.policy_sha256.clone(),
            create_binding: profile.create_binding.clone(),
        },
        hash,
        installation_id,
        local_principal_id,
    )?;
    Ok(profile)
}

pub(crate) const PERSONAL_CHAT_PROFILE_RELOCATED: &str = "PERSONAL_CHAT_PROFILE_RELOCATED";

pub(super) fn read_owned_profile(
    ledger: &LocalRunLedger,
    connection: &Connection,
    session_id: &str,
    installation_id: &str,
    local_principal_id: &str,
) -> StoreResult<Option<PersonalChatExecutionProfile>> {
    let row = connection.query_row(
        "SELECT p.create_request_id,p.runtime_provider,p.provider_session_id,p.mode,
                p.installation_id,p.local_principal_id,p.runtime_cwd,p.policy_version,p.policy_sha256,
                s.runtime_provider,s.provider_session_id,s.history_session_id,s.workspace_ref,s.project_id,
                EXISTS(SELECT 1 FROM managed_session_execution_access a WHERE a.session_id=p.session_id),
                p.provider_pin_state,p.provider_installation_fingerprint,p.provider_version,
                p.channel_instance_id,p.channel_route_generation,p.execution_scope_json
         FROM managed_personal_chat_profiles p JOIN managed_sessions s ON s.session_id=p.session_id
         WHERE p.session_id=?1",
        params![session_id],
        |row| {
            let provider_pin_state: String = row.get(15)?;
            let provider_installation_fingerprint: String = row.get(16)?;
            let provider_version: String = row.get(17)?;
            let provider_id: String = row.get(1)?;
            let channel_instance_id: Option<String> = row.get(18)?;
            let channel_route_generation: Option<i64> = row.get(19)?;
            let execution_scope_json: String = row.get(20)?;
            let execution_provider = match (
                provider_installation_fingerprint.is_empty(),
                provider_version.is_empty(),
            ) {
                (true, true) if provider_pin_state == "legacy-unpinned" => None,
                (false, false) if provider_pin_state == "pinned" => Some(PersonalChatExecutionProviderPin {
                    provider_id: provider_id.clone(),
                    installation_fingerprint: provider_installation_fingerprint,
                    version: provider_version,
                }),
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            let channel_route = match (channel_instance_id, channel_route_generation) {
                (None, None) => None,
                (Some(instance_id), Some(generation)) if generation > 0 => {
                    Some(PersonalChatChannelRoutePin {
                        instance_id,
                        generation: generation as u64,
                    })
                }
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            let create_binding = PersonalChatCreateBinding {
                execution_provider,
                channel_route,
                scope: serde_json::from_str(&execution_scope_json)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
            };
            let intent = PersonalChatCreateIntent {
                managed_session_id: session_id.into(),
                installation_id: row.get(4)?,
                local_principal_id: row.get(5)?,
                policy_version: row.get(7)?,
                policy_sha256: row.get(8)?,
                create_binding: create_binding.clone(),
            };
            let profile = PersonalChatExecutionProfile {
                binding: SessionRuntimeReference {
                    session_id: session_id.into(),
                    runtime_provider: row.get(1)?,
                    provider_session_id: row.get(2)?,
                    history_session_id: row.get(11)?,
                    workspace_ref: row.get::<_, String>(12).map(nonempty)?,
                    project_id: row.get::<_, String>(13).map(nonempty)?,
                },
                create_request_id: row.get(0)?,
                mode: PersonalChatExecutionMode::ChatOnly,
                installation_id: intent.installation_id.clone(),
                local_principal_id: intent.local_principal_id.clone(),
                runtime_cwd: PathBuf::from(row.get::<_, String>(6)?),
                policy_version: intent.policy_version,
                policy_sha256: intent.policy_sha256.clone(),
                create_binding,
            };
            Ok((profile, intent, row.get::<_, String>(3)?, row.get::<_, String>(9)?,
                row.get::<_, String>(10)?, row.get::<_, bool>(14)?))
        },
    ).optional()?;
    let Some((profile, intent, mode, actual_provider, actual_native, has_access)) = row else {
        return Ok(None);
    };
    if profile.installation_id != installation_id
        || profile.local_principal_id != local_principal_id
    {
        return Err("PERSONAL_CHAT_OWNER_DENIED".into());
    }
    validate_intent(&intent)?;
    let binding = &profile.binding;
    binding.validate().map_err(std::io::Error::other)?;
    if mode != CHAT_ONLY_MODE
        || (profile.create_binding.execution_provider.is_some()
            && profile
                .create_binding
                .execution_provider
                .as_ref()
                .unwrap()
                .provider_id
                != binding.runtime_provider)
        || binding.runtime_provider != actual_provider
        || binding.provider_session_id != actual_native
        || binding.history_session_id.is_some()
        || binding.workspace_ref.is_some()
        || binding.project_id.is_some()
        || has_access
    {
        return Err("PERSONAL_CHAT_PROFILE_INVALID".into());
    }
    if profile.runtime_cwd != ledger.personal_chat_runtime_cwd(session_id)? {
        return Err(PERSONAL_CHAT_PROFILE_RELOCATED.into());
    }
    Ok(Some(profile))
}

fn nonempty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
pub(crate) fn test_personal_chat_binding() -> PersonalChatCreateBinding {
    PersonalChatCreateBinding {
        execution_provider: Some(PersonalChatExecutionProviderPin {
            provider_id: deepseek_harness::PROVIDER.into(),
            installation_fingerprint: "d".repeat(64),
            version: format!("sha256:{}", "e".repeat(64)),
        }),
        channel_route: None,
        scope: PersonalChatExecutionScope::ChatOnlyNoWorkspace,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "managed:10000000-0000-4000-8000-000000000001";
    const SECOND_ID: &str = "managed:10000000-0000-4000-8000-000000000002";
    const REQ: &str = "personal-chat-fixture-create";
    const INSTALL: &str = "installation-a";
    const OWNER: &str = "local-owner-a";
    const NATIVE: &str = "official-native-a";

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "himind-personal-chat-profile-{:016x}",
                rand::random::<u64>(),
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn ledger(&self) -> LocalRunLedger {
            LocalRunLedger::new(self.0.join("local-runs.sqlite3"))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn intent() -> PersonalChatCreateIntent {
        PersonalChatCreateIntent {
            managed_session_id: ID.into(),
            installation_id: INSTALL.into(),
            local_principal_id: OWNER.into(),
            policy_version: 7,
            policy_sha256: "c".repeat(64),
            create_binding: test_personal_chat_binding(),
        }
    }

    fn reserve(ledger: &LocalRunLedger, request_id: &str) {
        assert!(
            ledger
                .reserve_personal_chat_session_create(request_id, &intent())
                .unwrap()
                .0
        );
    }

    #[test]
    fn personal_chat_create_commits_owner_mode_and_scratch_across_reopen() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        reserve(&ledger, REQ);
        assert_eq!(
            ledger
                .mark_personal_chat_native_created(REQ, INSTALL, "different-owner", NATIVE)
                .unwrap_err()
                .to_string(),
            "PERSONAL_CHAT_OWNER_DENIED",
        );
        assert_eq!(
            ledger.session_request(REQ).unwrap().unwrap().state,
            "prepared"
        );
        ledger
            .mark_personal_chat_native_created(REQ, INSTALL, OWNER, NATIVE)
            .unwrap();
        drop(ledger);

        let reopened = fixture.ledger();
        assert_eq!(
            reopened
                .finish_personal_chat_session_create(REQ, "different-install", OWNER)
                .unwrap_err()
                .to_string(),
            "PERSONAL_CHAT_OWNER_DENIED",
        );
        assert!(reopened.get_session_binding(ID).unwrap().is_none());
        let receipt = reopened
            .finish_personal_chat_session_create(REQ, INSTALL, OWNER)
            .unwrap();
        assert_eq!(receipt["execution_mode"], "chat_only");
        assert!(receipt["session"]["workspace_ref"].is_null());
        assert!(receipt["session"]["project_id"].is_null());
        assert!(!receipt.to_string().contains("conversation-scratch"));
        assert_eq!(
            reopened.session_request(REQ).unwrap().unwrap().state,
            "accepted"
        );
        assert_eq!(
            receipt,
            reopened
                .finish_personal_chat_session_create(REQ, INSTALL, OWNER)
                .unwrap()
        );
        assert!(
            !reopened
                .reserve_personal_chat_session_create(REQ, &intent())
                .unwrap()
                .0
        );
        assert_eq!(
            reopened
                .finish_personal_chat_session_create(REQ, INSTALL, "different-owner")
                .unwrap_err()
                .to_string(),
            "PERSONAL_CHAT_OWNER_DENIED",
        );
        assert_eq!(
            reopened
                .personal_chat_session_profile(ID, "different-install", OWNER)
                .unwrap_err()
                .to_string(),
            "PERSONAL_CHAT_OWNER_DENIED",
        );
        assert_eq!(
            reopened
                .mark_personal_chat_native_created(REQ, INSTALL, OWNER, "different-native")
                .unwrap_err()
                .to_string(),
            "PERSONAL_CHAT_NATIVE_RECEIPT_CONFLICT",
        );
        let profile = reopened
            .personal_chat_session_profile(ID, INSTALL, OWNER)
            .unwrap()
            .unwrap();
        assert_eq!(profile.mode, PersonalChatExecutionMode::ChatOnly);
        assert_eq!(
            profile.runtime_cwd,
            fixture.0.join("conversation-scratch").join(&ID[8..])
        );
        assert_eq!(profile.policy_version, 7);
        assert_eq!(profile.policy_sha256, "c".repeat(64));
        assert_eq!(
            profile.binding,
            reopened.get_session_binding(ID).unwrap().unwrap()
        );
        assert!(reopened.get_public_session_binding(ID).unwrap().is_none());
        assert_eq!(reopened.session_work_catalog(&[ID.to_string()],256).unwrap()["total"],0,
            "the global work projection must not expose channel-owned personal sessions, even by explicit ID");
        assert_eq!(
            reopened
                .session_catalog(10, 0, None, None, None, None, false)
                .unwrap()["total"],
            0
        );
        assert_eq!(
            reopened
                .session_catalog(10, 0, None, None, None, None, true)
                .unwrap()["total"],
            0
        );
        assert!(reopened
            .update_session_organization(ID, Some("public rename"), None, None, None)
            .is_err());
        assert!(reopened
            .update_session_organization(ID, None, None, None, Some(true))
            .is_err());
        assert!(reopened
            .managed_history_page(deepseek_harness::PROVIDER, NATIVE, None, None, 10)
            .is_err());
    }

    #[test]
    fn personal_chat_profile_preserves_the_selected_execution_provider() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let mut selected = intent();
        selected
            .create_binding
            .execution_provider
            .as_mut()
            .unwrap()
            .provider_id = crate::session_service::runtime::claude::PROVIDER.into();
        assert!(
            ledger
                .reserve_personal_chat_session_create(REQ, &selected)
                .unwrap()
                .0
        );
        ledger
            .mark_personal_chat_native_created(REQ, INSTALL, OWNER, NATIVE)
            .unwrap();

        let receipt = ledger
            .finish_personal_chat_session_create(REQ, INSTALL, OWNER)
            .unwrap();
        assert_eq!(
            receipt["session"]["runtime_provider"],
            crate::session_service::runtime::claude::PROVIDER
        );
        assert!(receipt["session"]["workspace_ref"].is_null());
        assert!(receipt["session"]["project_id"].is_null());
        let profile = ledger
            .personal_chat_session_profile(ID, INSTALL, OWNER)
            .unwrap()
            .unwrap();
        assert_eq!(
            profile.binding.runtime_provider,
            crate::session_service::runtime::claude::PROVIDER
        );
        assert_eq!(profile.create_binding, selected.create_binding);
        assert_eq!(
            profile
                .create_binding
                .execution_provider
                .unwrap()
                .provider_id,
            profile.binding.runtime_provider
        );
    }

    #[test]
    fn same_request_pins_provider_route_and_scope_and_rejects_changed_selection() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let selected = PersonalChatCreateBinding {
            execution_provider: Some(PersonalChatExecutionProviderPin {
                provider_id: deepseek_harness::PROVIDER.into(),
                installation_fingerprint: "a".repeat(64),
                version: format!("sha256:{}", "b".repeat(64)),
            }),
            channel_route: Some(PersonalChatChannelRoutePin {
                instance_id: "weixin-account-a".into(),
                generation: 7,
            }),
            scope: PersonalChatExecutionScope::ChatOnlyNoWorkspace,
        };
        let mut first = intent();
        first.create_binding = selected.clone();
        assert!(
            ledger
                .reserve_personal_chat_session_create(REQ, &first)
                .unwrap()
                .0
        );
        assert!(
            !ledger
                .reserve_personal_chat_session_create(REQ, &first)
                .unwrap()
                .0
        );

        let mut changed = first.clone();
        changed
            .create_binding
            .execution_provider
            .as_mut()
            .unwrap()
            .version = format!("sha256:{}", "c".repeat(64));
        assert_eq!(
            ledger
                .reserve_personal_chat_session_create(REQ, &changed)
                .unwrap_err()
                .to_string(),
            "SESSION_REQUEST_ID_CONFLICT"
        );
        assert_eq!(
            ledger.session_request(REQ).unwrap().unwrap().payload,
            serde_json::to_value(first).unwrap()
        );
    }

    #[test]
    fn v17_profiles_upgrade_without_fabricating_provider_or_route_pins() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE managed_sessions(
                    session_id TEXT PRIMARY KEY,runtime_provider TEXT NOT NULL,
                    provider_session_id TEXT NOT NULL,history_session_id TEXT,
                    workspace_ref TEXT NOT NULL DEFAULT '',project_id TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL DEFAULT '',updated_at TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE managed_session_requests(request_id TEXT PRIMARY KEY);
                 CREATE TABLE managed_session_execution_access(session_id TEXT);
                 CREATE TABLE managed_personal_chat_profiles (
                    session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
                    create_request_id TEXT NOT NULL UNIQUE REFERENCES managed_session_requests(request_id),
                    runtime_provider TEXT NOT NULL CHECK(runtime_provider='acp.deepseek-harness'),
                    provider_session_id TEXT NOT NULL,
                    mode TEXT NOT NULL CHECK(mode='chat_only'),
                    installation_id TEXT NOT NULL,
                    local_principal_id TEXT NOT NULL,
                    runtime_cwd TEXT NOT NULL UNIQUE,
                    policy_version INTEGER NOT NULL,
                    policy_sha256 TEXT NOT NULL,
                    UNIQUE(runtime_provider,provider_session_id)
                 );
                 INSERT INTO managed_sessions VALUES(
                    'managed:10000000-0000-4000-8000-000000000001','acp.deepseek-harness',
                    'native-legacy',NULL,'','', '', ''
                 );
                 INSERT INTO managed_session_requests VALUES('legacy-create');
                 INSERT INTO managed_personal_chat_profiles VALUES(
                    'managed:10000000-0000-4000-8000-000000000001','legacy-create',
                    'acp.deepseek-harness','native-legacy','chat_only','install-a','owner-a',
                    'C:/scratch/legacy',1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
                 );",
            )
            .unwrap();
        migrate(&connection).unwrap();
        let row: (String, String, String, Option<String>, Option<i64>, String) = connection
            .query_row(
                "SELECT provider_pin_state,provider_installation_fingerprint,provider_version,channel_instance_id,
                        channel_route_generation,execution_scope_json
                 FROM managed_personal_chat_profiles WHERE create_request_id='legacy-create'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(row.0, "legacy-unpinned");
        assert_eq!(row.1, "");
        assert_eq!(row.2, "");
        assert_eq!(row.3, None);
        assert_eq!(row.4, None);
        assert_eq!(
            serde_json::from_str::<PersonalChatExecutionScope>(&row.5).unwrap(),
            PersonalChatExecutionScope::ChatOnlyNoWorkspace
        );
    }

    #[test]
    fn personal_chat_cannot_rebind_or_gain_workspace_execution_access() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        reserve(&ledger, REQ);
        ledger
            .mark_personal_chat_native_created(REQ, INSTALL, OWNER, NATIVE)
            .unwrap();
        ledger
            .finish_personal_chat_session_create(REQ, INSTALL, OWNER)
            .unwrap();
        let binding = ledger.get_session_binding(ID).unwrap().unwrap();
        assert_eq!(ledger.register_session_binding(&binding).unwrap(), binding);

        let mut widened = binding.clone();
        widened.session_id = SECOND_ID.into();
        widened.workspace_ref = Some("C:/personal-files".into());
        widened.project_id = Some("workbench-project".into());
        assert_eq!(
            ledger
                .register_session_binding(&widened)
                .unwrap_err()
                .to_string(),
            "PERSONAL_CHAT_BINDING_IMMUTABLE"
        );
        let connection = ledger.connection().unwrap();
        let upgrade = connection.execute(
            "INSERT INTO managed_session_execution_access(session_id,execution_access) VALUES(?1,'workspace_tools')",
            params![ID],
        ).unwrap_err();
        assert_eq!(upgrade.to_string(), "PERSONAL_CHAT_ACCESS_DENIED");
        let owner_change = connection.execute(
            "UPDATE managed_personal_chat_profiles SET local_principal_id='second-owner' WHERE session_id=?1",
            params![ID],
        ).unwrap_err();
        assert_eq!(owner_change.to_string(), "PERSONAL_CHAT_PROFILE_IMMUTABLE");
        let missing_profile = connection
            .execute(
                "DELETE FROM managed_personal_chat_profiles WHERE session_id=?1",
                params![ID],
            )
            .unwrap_err();
        assert_eq!(
            missing_profile.to_string(),
            "PERSONAL_CHAT_PROFILE_IMMUTABLE"
        );
        assert_eq!(ledger.get_session_binding(ID).unwrap(), Some(binding));
    }

    #[test]
    fn personal_chat_finalize_cannot_take_an_existing_native_binding() {
        let fixture = Fixture::new();
        let ledger = fixture.ledger();
        let existing = SessionRuntimeReference {
            session_id: SECOND_ID.into(),
            runtime_provider: deepseek_harness::PROVIDER.into(),
            provider_session_id: NATIVE.into(),
            history_session_id: None,
            workspace_ref: Some("C:/picture-workspace".into()),
            project_id: Some("project-a".into()),
        };
        ledger.register_session_binding(&existing).unwrap();
        reserve(&ledger, REQ);
        ledger
            .mark_personal_chat_native_created(REQ, INSTALL, OWNER, NATIVE)
            .unwrap();
        assert_eq!(
            ledger
                .finish_personal_chat_session_create(REQ, INSTALL, OWNER)
                .unwrap_err()
                .to_string(),
            "PERSONAL_CHAT_BINDING_ID_CONFLICT",
        );
        assert!(ledger.get_session_binding(ID).unwrap().is_none());
        assert!(ledger
            .personal_chat_session_profile(ID, INSTALL, OWNER)
            .unwrap()
            .is_none());
        assert_eq!(
            ledger.get_session_binding(SECOND_ID).unwrap(),
            Some(existing)
        );
        assert_eq!(
            ledger.session_request(REQ).unwrap().unwrap().state,
            "external_created"
        );
    }
}
