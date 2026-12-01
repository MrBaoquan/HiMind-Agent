//! Local personal Weixin pairing, activation and recoverable routes.

use std::error::Error;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::channel_bindings::{self, TrustedChannelSessionOwnership};
use super::{channel_records, channel_session_profiles, LocalRunLedger};
use crate::channels::contracts::{
    require_identifier, ChannelAction, ChannelInstance, ChannelRealm, EndpointBinding,
    PrincipalBinding,
};
use crate::channels::credentials::{ChannelSecretStore, SecretError, SecretPurpose};
use crate::channels::weixin_intake::sender_proof_skip;
use crate::channels::weixin_self_proof::VerifiedWeixinSender;

type StoreResult<T> = Result<T, Box<dyn Error>>;

const PROVIDER_ID: &str = "weixin";
const AWAITING_SELF_PROOF: &str = "awaiting_self_proof";
const SENDER_VERIFIED: &str = "sender_verified";
const STAGED_REVISION: u64 = 1;
const VERIFIED_REVISION: u64 = 2;
const FIRST_BINDING_REVISION: u64 = 1;
const SENDER_BINDING_ID: &str = "weixin-verified-sender";
const ACTIVATION_AUDIT_REF: &str = "host:weixin-activation";
pub(crate) const MAX_WEIXIN_PROVISIONING_LIST: usize = 32;

pub(super) fn migrate(connection: &Connection) -> StoreResult<()> {
    // The former UNIQUE clause is an automatic SQLite index. Rebuild the
    // provisioning and dependent activation tables while keeping their rows.
    let needs_retirement_migration: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                       WHERE type='table' AND name='channel_weixin_provisioning')
             AND NOT EXISTS(SELECT 1 FROM pragma_table_info('channel_weixin_provisioning')
                            WHERE name='retired_at')",
        [],
        |row| row.get(0),
    )?;
    let has_old_activations = if needs_retirement_migration {
        connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                           WHERE type='table' AND name='channel_weixin_activations')",
            [],
            |row| row.get::<_, bool>(0),
        )?
    } else {
        false
    };
    if needs_retirement_migration {
        connection
            .execute_batch("DROP TRIGGER IF EXISTS channel_weixin_require_activation_receipt;")?;
        if has_old_activations {
            connection.execute_batch(
                "ALTER TABLE channel_weixin_activations
                 RENAME TO channel_weixin_activations_before_retirement;",
            )?;
        }
        connection.execute_batch(
            "ALTER TABLE channel_weixin_provisioning
             RENAME TO channel_weixin_provisioning_before_retirement;",
        )?;
    }
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_weixin_provisioning(
            instance_id TEXT NOT NULL PRIMARY KEY REFERENCES channel_instances(instance_id),
            installation_id TEXT NOT NULL,
            local_principal_id TEXT NOT NULL,
            external_account_id TEXT NOT NULL,
            candidate_user_id TEXT NOT NULL CHECK(candidate_user_id<>external_account_id),
            instance_generation INTEGER NOT NULL CHECK(instance_generation>0),
            revision INTEGER NOT NULL,
            state TEXT NOT NULL,
            verified_event_id TEXT,
            retired_from_generation INTEGER,
            retired_at INTEGER,
            credentials_revoked_at INTEGER CHECK(credentials_revoked_at IS NULL
                OR (retired_at IS NOT NULL AND credentials_revoked_at>=retired_at)),
            CHECK((retired_from_generation IS NULL AND retired_at IS NULL)
               OR (retired_from_generation IS NOT NULL AND retired_at IS NOT NULL
                   AND retired_from_generation>=instance_generation AND retired_at>=0)),
            CHECK((state='awaiting_self_proof' AND revision=1 AND verified_event_id IS NULL)
               OR (state='sender_verified' AND revision=2 AND verified_event_id IS NOT NULL))
         );
         CREATE UNIQUE INDEX IF NOT EXISTS idx_channel_weixin_live_account
            ON channel_weixin_provisioning(installation_id,external_account_id)
            WHERE retired_at IS NULL;
         CREATE INDEX IF NOT EXISTS idx_channel_weixin_credential_cleanup
            ON channel_weixin_provisioning(installation_id,local_principal_id,retired_at,instance_id)
            WHERE retired_at IS NOT NULL AND credentials_revoked_at IS NULL;
         CREATE TABLE IF NOT EXISTS channel_weixin_activations(
            instance_id TEXT NOT NULL PRIMARY KEY REFERENCES channel_weixin_provisioning(instance_id),
            generation INTEGER NOT NULL CHECK(generation>1),
            managed_session_id TEXT NOT NULL REFERENCES managed_sessions(session_id),
            activated_at INTEGER NOT NULL CHECK(activated_at>=0)
         );
         CREATE TRIGGER IF NOT EXISTS channel_weixin_require_activation_receipt
         BEFORE UPDATE ON channel_instances
         WHEN EXISTS(
            SELECT 1 FROM channel_weixin_provisioning p
             WHERE p.instance_id=OLD.instance_id AND p.retired_at IS NULL AND NOT EXISTS(
                SELECT 1 FROM channel_weixin_activations a WHERE a.instance_id=p.instance_id
             )
         )
         BEGIN
            SELECT RAISE(ABORT, 'WEIXIN_PROVISIONING_REQUIRES_ACTIVATION');
         END;
         CREATE TRIGGER IF NOT EXISTS channel_weixin_reject_retired_instance_changes
         BEFORE UPDATE ON channel_instances
         WHEN EXISTS(
            SELECT 1 FROM channel_weixin_provisioning p
             WHERE p.instance_id=OLD.instance_id AND p.retired_at IS NOT NULL
               AND (OLD.generation IS NOT p.retired_from_generation
                    OR NEW.generation IS NOT p.retired_from_generation+1
                    OR json_extract(NEW.record_json,'$.enabled') IS NOT 0
                    OR json_extract(NEW.record_json,'$.credential_handle') IS NOT NULL)
         )
         BEGIN
            SELECT RAISE(ABORT, 'WEIXIN_PROVISIONING_RETIRED');
         END;",
    )?;
    if needs_retirement_migration {
        connection.execute_batch(
            "INSERT INTO channel_weixin_provisioning(
                instance_id,installation_id,local_principal_id,external_account_id,candidate_user_id,
                instance_generation,revision,state,verified_event_id)
             SELECT instance_id,installation_id,local_principal_id,external_account_id,candidate_user_id,
                instance_generation,revision,state,verified_event_id
             FROM channel_weixin_provisioning_before_retirement;",
        )?;
        if has_old_activations {
            connection.execute_batch(
                "INSERT INTO channel_weixin_activations(instance_id,generation,managed_session_id,activated_at)
                 SELECT instance_id,generation,managed_session_id,activated_at
                 FROM channel_weixin_activations_before_retirement;
                 DROP TABLE channel_weixin_activations_before_retirement;",
            )?;
        }
        connection.execute_batch("DROP TABLE channel_weixin_provisioning_before_retirement;")?;
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum WeixinProvisioningState {
    AwaitingSelfProof,
    SenderVerified { external_event_id: String },
}

/// An internal identity snapshot for the local host. The instance is disabled in
/// both provisioning states. This payload has no Debug or Serialize implementation.
pub(crate) struct WeixinProvisioning {
    pub(crate) instance: ChannelInstance,
    pub(crate) local_principal_id: String,
    pub(crate) candidate_user_id: String,
    pub(crate) revision: u64,
    pub(crate) state: WeixinProvisioningState,
}

/// Recoverable acknowledgement of the committed local activation. External
/// sender/account identifiers and the credential handle remain internal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WeixinActivation {
    pub(crate) instance_id: String,
    pub(crate) generation: u64,
    pub(crate) managed_session_id: String,
}

/// Internal ready-route snapshot. Callers must continue to fence the receiver
/// with the stored generation and check the endpoint before admitting work.
pub(crate) struct WeixinActiveRoute {
    pub(crate) activation: WeixinActivation,
    pub(crate) endpoint: EndpointBinding,
}

impl LocalRunLedger {
    /// Stage a QR candidate using an AccountToken already sealed for this exact
    /// instance. The broker and SQLite are separate stores, so the host owns
    /// broker cleanup if provisioning never commits.
    pub(crate) fn stage_weixin_provisioning(
        &self,
        instance: &ChannelInstance,
        local_principal_id: &str,
        candidate_user_id: &str,
        secrets: &ChannelSecretStore,
    ) -> StoreResult<WeixinProvisioning> {
        validate_staged_instance(instance)?;
        validate_candidate(instance, local_principal_id, candidate_user_id)?;
        let credential_handle = instance
            .credential_handle
            .as_deref()
            .ok_or("WEIXIN_PROVISIONING_HANDLE_REQUIRED")?;
        // Resolve verifies the purpose, exact broker owner, expiry and sealed
        // envelope. The resolved plaintext never enters a SQLite transaction.
        drop(secrets.resolve(instance, &SecretPurpose::AccountToken, credential_handle)?);

        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(existing) = read_provisioning(&transaction, &instance.instance_id)? {
            if existing.instance != *instance
                || existing.local_principal_id != local_principal_id
                || existing.candidate_user_id != candidate_user_id
            {
                return Err("WEIXIN_PROVISIONING_CONFLICT".into());
            }
            transaction.commit()?;
            return Ok(existing);
        }
        if channel_records::read_instance(&transaction, &instance.instance_id)?.is_some() {
            return Err("WEIXIN_PROVISIONING_INSTANCE_ALREADY_EXISTS".into());
        }
        let account_is_staged: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_weixin_provisioning
                           WHERE installation_id=?1 AND external_account_id=?2 AND retired_at IS NULL)",
            params![instance.installation_id, instance.external_account_id],
            |row| row.get(0),
        )?;
        if account_is_staged {
            return Err("WEIXIN_PROVISIONING_ACCOUNT_ALREADY_STAGED".into());
        }
        transaction.execute(
            "INSERT INTO channel_instances(instance_id,provider_id,external_account_id,generation,record_json)
             VALUES(?1,?2,?3,?4,?5)",
            params![instance.instance_id, instance.provider_id, instance.external_account_id,
                instance.generation, serde_json::to_string(instance)?],
        )?;
        transaction.execute(
            "INSERT INTO channel_weixin_provisioning(instance_id,installation_id,local_principal_id,
              external_account_id,candidate_user_id,instance_generation,revision,state)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![instance.instance_id, instance.installation_id, local_principal_id,
                instance.external_account_id, candidate_user_id, instance.generation,
                STAGED_REVISION, AWAITING_SELF_PROOF],
        )?;
        transaction.commit()?;
        Ok(WeixinProvisioning {
            instance: instance.clone(),
            local_principal_id: local_principal_id.to_owned(),
            candidate_user_id: candidate_user_id.to_owned(),
            revision: STAGED_REVISION,
            state: WeixinProvisioningState::AwaitingSelfProof,
        })
    }

    pub(crate) fn weixin_provisioning(
        &self,
        instance_id: &str,
        installation_id: &str,
        local_principal_id: &str,
    ) -> StoreResult<Option<WeixinProvisioning>> {
        validate_lookup(instance_id, installation_id, local_principal_id)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let record = read_owned_provisioning(
            &transaction,
            instance_id,
            installation_id,
            local_principal_id,
        )?;
        transaction.commit()?;
        Ok(record)
    }

    /// Read one owner's disabled personal provisioning records from a single snapshot.
    pub(crate) fn list_weixin_provisioning(
        &self,
        installation_id: &str,
        local_principal_id: &str,
        max_count: usize,
    ) -> StoreResult<Vec<WeixinProvisioning>> {
        validate_id("INSTALLATION_ID", installation_id)?;
        validate_id("LOCAL_PRINCIPAL_ID", local_principal_id)?;
        if !(1..=MAX_WEIXIN_PROVISIONING_LIST).contains(&max_count) {
            return Err("WEIXIN_PROVISIONING_LIST_LIMIT_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let ids = {
            let mut query = transaction.prepare(
                "SELECT p.instance_id FROM channel_weixin_provisioning p
                 LEFT JOIN channel_weixin_activations a ON a.instance_id=p.instance_id
                 WHERE p.installation_id=?1 AND p.local_principal_id=?2 AND a.instance_id IS NULL AND p.retired_at IS NULL
                 ORDER BY p.instance_id LIMIT ?3",
            )?;
            let rows = query.query_map(
                params![installation_id, local_principal_id, max_count as i64 + 1],
                |row| row.get::<_, String>(0),
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if ids.len() > max_count {
            return Err("WEIXIN_PROVISIONING_LIST_LIMIT_EXCEEDED".into());
        }
        let mut records = Vec::with_capacity(ids.len());
        for id in ids {
            records.push(
                read_provisioning(&transaction, &id)?
                    .ok_or("WEIXIN_PROVISIONING_INSTANCE_NOT_FOUND")?,
            );
        }
        transaction.commit()?;
        Ok(records)
    }

    /// Persist one sender observation for the staged revision. An exact replay
    /// from the staging revision returns the same verified record.
    pub(crate) fn verify_weixin_provisioning(
        &self,
        instance_id: &str,
        installation_id: &str,
        local_principal_id: &str,
        expected_revision: u64,
        proof: &VerifiedWeixinSender,
    ) -> StoreResult<WeixinProvisioning> {
        validate_lookup(instance_id, installation_id, local_principal_id)?;
        if expected_revision != STAGED_REVISION {
            return Err("WEIXIN_PROVISIONING_STALE".into());
        }
        validate_id("WEIXIN_PROOF_EVENT_ID", proof.external_event_id())?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut record = read_owned_provisioning(
            &transaction,
            instance_id,
            installation_id,
            local_principal_id,
        )?
        .ok_or("WEIXIN_PROVISIONING_NOT_FOUND")?;
        if !proof.matches_instance(&record.instance)
            || proof.external_sender_id() != record.candidate_user_id
        {
            return Err("WEIXIN_PROVISIONING_PROOF_MISMATCH".into());
        }
        if let WeixinProvisioningState::SenderVerified { external_event_id } = &record.state {
            if external_event_id != proof.external_event_id() {
                return Err("WEIXIN_PROVISIONING_PROOF_CONFLICT".into());
            }
            transaction.commit()?;
            return Ok(record);
        }
        let changed = transaction.execute(
            "UPDATE channel_weixin_provisioning SET revision=?2,state=?3,verified_event_id=?4
             WHERE instance_id=?1 AND revision=?5 AND state=?6",
            params![
                instance_id,
                VERIFIED_REVISION,
                SENDER_VERIFIED,
                proof.external_event_id(),
                expected_revision,
                AWAITING_SELF_PROOF
            ],
        )?;
        if changed != 1 {
            return Err("WEIXIN_PROVISIONING_STALE".into());
        }
        transaction.commit()?;
        record.revision = VERIFIED_REVISION;
        record.state = WeixinProvisioningState::SenderVerified {
            external_event_id: proof.external_event_id().to_owned(),
        };
        Ok(record)
    }

    /// The host calls this after an explicit selection of a managed ChatOnly
    /// session. The durable sender and proof are read again inside the same
    /// transaction that grants access and enables the receiver.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn activate_weixin_provisioning(
        &self,
        instance_id: &str,
        installation_id: &str,
        local_principal_id: &str,
        expected_revision: u64,
        managed_session_id: &str,
        now: i64,
        secrets: &ChannelSecretStore,
    ) -> StoreResult<WeixinActivation> {
        validate_lookup(instance_id, installation_id, local_principal_id)?;
        validate_id("SESSION_ID", managed_session_id)?;
        if expected_revision != VERIFIED_REVISION {
            return Err("WEIXIN_PROVISIONING_STALE".into());
        }
        if now < 0 {
            return Err("WEIXIN_ACTIVATION_TIME_INVALID".into());
        }

        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(activation) = read_live_activation(
            self,
            &transaction,
            instance_id,
            installation_id,
            local_principal_id,
            Some(managed_session_id),
            secrets,
        )? {
            transaction.commit()?;
            return Ok(activation.activation);
        }
        let staged = read_owned_provisioning(
            &transaction,
            instance_id,
            installation_id,
            local_principal_id,
        )?
        .ok_or("WEIXIN_PROVISIONING_NOT_FOUND")?;
        let WeixinProvisioningState::SenderVerified { external_event_id } = &staged.state else {
            return Err("WEIXIN_PROVISIONING_SELF_PROOF_REQUIRED".into());
        };
        require_chat_only_session(
            self,
            &transaction,
            managed_session_id,
            installation_id,
            local_principal_id,
        )?;
        require_account_credential(&staged.instance, secrets)?;

        let instance = ChannelInstance {
            generation: staged
                .instance
                .generation
                .checked_add(1)
                .ok_or("WEIXIN_PROVISIONING_GENERATION_EXHAUSTED")?,
            enabled: true,
            ..staged.instance.clone()
        };
        channel_records::validate_instance(&instance)?;
        let (principal, endpoint) = personal_route(
            instance_id,
            local_principal_id,
            &staged.candidate_user_id,
            managed_session_id,
        );
        let existing_binding: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_principal_bindings WHERE instance_id=?1)",
            [instance_id],
            |row| row.get(0),
        )?;
        if existing_binding {
            return Err("WEIXIN_ACTIVATION_EXISTING_BINDING".into());
        }
        channel_bindings::write_principal_binding(&transaction, &principal, None)?;
        let ownership = TrustedChannelSessionOwnership::from_verified_host_operation(
            &instance,
            &principal,
            &endpoint,
            ACTIVATION_AUDIT_REF,
        )?;
        channel_bindings::write_endpoint_binding(
            &transaction,
            &instance,
            &endpoint,
            None,
            &ownership,
        )?;

        let proof_in_inbox: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_inbox WHERE instance_id=?1 AND external_event_id=?2)",
            params![instance_id, external_event_id],
            |row| row.get(0),
        )?;
        if proof_in_inbox {
            return Err("WEIXIN_PROVISIONING_PROOF_CONFLICT".into());
        }
        let skip = sender_proof_skip(&instance, external_event_id)?;
        transaction.execute(
            "INSERT INTO channel_skipped_events(instance_id,external_event_id,fingerprint,record_json,received_at)
             VALUES(?1,?2,?3,?4,?5)",
            params![
                instance_id,
                external_event_id,
                channel_records::skipped_event_fingerprint(&skip)?,
                serde_json::to_string(&skip)?,
                now
            ],
        )?;
        transaction.execute(
            "INSERT INTO channel_weixin_activations(instance_id,generation,managed_session_id,activated_at)
             VALUES(?1,?2,?3,?4)",
            params![instance_id, instance.generation, managed_session_id, now],
        )?;
        let changed = transaction.execute(
            "UPDATE channel_instances SET generation=?2,record_json=?3 WHERE instance_id=?1 AND generation=?4",
            params![
                instance_id,
                instance.generation,
                serde_json::to_string(&instance)?,
                staged.instance.generation
            ],
        )?;
        if changed != 1 {
            return Err("WEIXIN_PROVISIONING_STALE".into());
        }
        transaction.commit()?;
        Ok(WeixinActivation {
            instance_id: instance.instance_id,
            generation: instance.generation,
            managed_session_id: managed_session_id.to_owned(),
        })
    }

    /// Disable and retire the exact local binding before the host revokes the
    /// separately persisted broker records. Retrying with the original
    /// generation returns the same disabled instance for broker cleanup.
    pub(crate) fn disconnect_weixin_provisioning(
        &self,
        instance_id: &str,
        installation_id: &str,
        local_principal_id: &str,
        expected_generation: u64,
        now: i64,
    ) -> StoreResult<ChannelInstance> {
        validate_lookup(instance_id, installation_id, local_principal_id)?;
        if now < 0 || expected_generation == 0 || expected_generation >= i64::MAX as u64 {
            return Err("WEIXIN_DISCONNECT_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (account_id, candidate_user_id, initial_generation, retired_from):
            (String, String, u64, Option<u64>) = transaction.query_row(
            "SELECT external_account_id,candidate_user_id,instance_generation,retired_from_generation
             FROM channel_weixin_provisioning
             WHERE instance_id=?1 AND installation_id=?2 AND local_principal_id=?3",
            params![instance_id, installation_id, local_principal_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).optional()?.ok_or("WEIXIN_DISCONNECT_NOT_FOUND")?;
        let current = channel_bindings::required_instance(&transaction, instance_id)?;
        channel_records::validate_instance(&current)?;
        validate_candidate(&current, local_principal_id, &candidate_user_id)?;
        if current.provider_id != PROVIDER_ID
            || current.realm != ChannelRealm::Personal
            || current.installation_id != installation_id
            || current.external_account_id != account_id
            || current.generation < initial_generation
        {
            return Err("WEIXIN_DISCONNECT_INSTANCE_MISMATCH".into());
        }
        let next_generation = expected_generation + 1;
        if let Some(retired_from) = retired_from {
            if retired_from != expected_generation
                || current.generation != next_generation
                || current.enabled
                || current.credential_handle.is_some()
            {
                return Err("WEIXIN_DISCONNECT_STALE".into());
            }
            transaction.commit()?;
            return Ok(current);
        }
        if current.generation != expected_generation {
            return Err("WEIXIN_DISCONNECT_STALE".into());
        }

        // Existing admissions and their bindings remain available for auditing
        // but are invalid for dispatch as soon as this transaction commits.
        if let Some(mut grant) =
            channel_bindings::read_principal(&transaction, instance_id, SENDER_BINDING_ID)?
        {
            if grant.local_principal_id != local_principal_id
                || grant.external_sender_id != candidate_user_id
                || grant.realm != ChannelRealm::Personal
            {
                return Err("WEIXIN_DISCONNECT_BINDING_MISMATCH".into());
            }
            if !grant.revoked {
                let previous = grant.revision;
                grant.revision = previous.checked_add(1).ok_or("WEIXIN_DISCONNECT_STALE")?;
                grant.revoked = true;
                channel_bindings::write_principal_binding(&transaction, &grant, Some(previous))?;
            }
        }
        let retired = transaction.execute(
            "UPDATE channel_weixin_provisioning SET retired_from_generation=?2,retired_at=?3
             WHERE instance_id=?1 AND retired_at IS NULL",
            params![instance_id, expected_generation, now],
        )?;
        let tombstone = ChannelInstance {
            generation: next_generation,
            enabled: false,
            credential_handle: None,
            ..current
        };
        let disabled = transaction.execute(
            "UPDATE channel_instances SET generation=?2,record_json=?3 WHERE instance_id=?1 AND generation=?4",
            params![instance_id, next_generation, serde_json::to_string(&tombstone)?, expected_generation],
        )?;
        if retired != 1 || disabled != 1 {
            return Err("WEIXIN_DISCONNECT_STALE".into());
        }
        // Retain the original fence; an old worker cannot reclaim it by racing
        // the next instance's receiver. A different instance's lease isn't touched.
        transaction.execute(
            "UPDATE channel_receiver_leases SET expires_at=?5
             WHERE provider_id=?1 AND external_account_id=?2 AND instance_id=?3
               AND generation=?4 AND expires_at>?5",
            params![
                PROVIDER_ID,
                account_id,
                instance_id,
                expected_generation,
                now
            ],
        )?;
        transaction.commit()?;
        Ok(tombstone)
    }

    /// The encrypted broker is separate from SQLite. Let the host retry revocation
    /// after a process exit or a transient broker error, using the exact retired owner.
    pub(crate) fn list_weixin_pending_credential_cleanup(
        &self,
        installation_id: &str,
        local_principal_id: &str,
        max_count: usize,
    ) -> StoreResult<Vec<ChannelInstance>> {
        validate_id("INSTALLATION_ID", installation_id)?;
        validate_id("LOCAL_PRINCIPAL_ID", local_principal_id)?;
        if !(1..=MAX_WEIXIN_PROVISIONING_LIST).contains(&max_count) {
            return Err("WEIXIN_CREDENTIAL_CLEANUP_LIST_LIMIT_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let pending = {
            let mut query = transaction.prepare(
                "SELECT instance_id,external_account_id,retired_from_generation
                 FROM channel_weixin_provisioning
                 WHERE installation_id=?1 AND local_principal_id=?2
                   AND retired_at IS NOT NULL AND credentials_revoked_at IS NULL
                 ORDER BY retired_at,instance_id LIMIT ?3",
            )?;
            let rows = query.query_map(
                params![installation_id, local_principal_id, max_count as i64],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u64>(2)?,
                    ))
                },
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut owners = Vec::with_capacity(pending.len());
        for (instance_id, account_id, generation) in pending {
            let instance = channel_bindings::required_instance(&transaction, &instance_id)?;
            validate_tombstone(&instance, installation_id, &account_id, generation)?;
            owners.push(instance);
        }
        transaction.commit()?;
        Ok(owners)
    }

    /// Record completion after the host successfully revokes this exact broker
    /// owner. The original retirement time and outcome survive duplicate retries.
    pub(crate) fn complete_weixin_credential_cleanup(
        &self,
        tombstone: &ChannelInstance,
        installation_id: &str,
        local_principal_id: &str,
        now: i64,
    ) -> StoreResult<bool> {
        let instance_id = &tombstone.instance_id;
        validate_lookup(instance_id, installation_id, local_principal_id)?;
        if now < 0 {
            return Err("WEIXIN_CREDENTIAL_CLEANUP_TIME_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (account_id, generation): (String, u64) = transaction.query_row(
            "SELECT external_account_id,retired_from_generation FROM channel_weixin_provisioning
             WHERE instance_id=?1 AND installation_id=?2 AND local_principal_id=?3
               AND retired_at IS NOT NULL",
            params![instance_id, installation_id, local_principal_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?.ok_or("WEIXIN_CREDENTIAL_CLEANUP_NOT_FOUND")?;
        let current = channel_bindings::required_instance(&transaction, instance_id)?;
        validate_tombstone(&current, installation_id, &account_id, generation)?;
        if current != *tombstone {
            return Err("WEIXIN_CREDENTIAL_CLEANUP_CONFLICT".into());
        }
        let changed = transaction.execute(
            "UPDATE channel_weixin_provisioning SET credentials_revoked_at=MAX(retired_at,?2)
             WHERE instance_id=?1 AND credentials_revoked_at IS NULL",
            params![instance_id, now],
        )?;
        transaction.commit()?;
        Ok(changed == 1)
    }

    /// Configuration status stays available when the account token expires.
    /// This is a local view of the saved association, with no authority to start
    /// a receiver. UI callers disclose only the managed ID and safe status.
    pub(crate) fn list_weixin_configured(
        &self,
        installation_id: &str,
        local_principal_id: &str,
        max_count: usize,
    ) -> StoreResult<Vec<WeixinActivation>> {
        validate_id("INSTALLATION_ID", installation_id)?;
        validate_id("LOCAL_PRINCIPAL_ID", local_principal_id)?;
        if !(1..=MAX_WEIXIN_PROVISIONING_LIST).contains(&max_count) {
            return Err("WEIXIN_CONFIGURED_LIST_LIMIT_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let configured = {
            let mut query = transaction.prepare(
                "SELECT a.instance_id,a.managed_session_id,p.external_account_id,i.generation
                 FROM channel_weixin_activations a
                 JOIN channel_weixin_provisioning p ON p.instance_id=a.instance_id
                 JOIN channel_instances i ON i.instance_id=a.instance_id
                 WHERE p.installation_id=?1 AND p.local_principal_id=?2 AND p.retired_at IS NULL
                 ORDER BY a.instance_id LIMIT ?3",
            )?;
            let rows = query.query_map(
                params![installation_id, local_principal_id, max_count as i64 + 1],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, u64>(3)?,
                    ))
                },
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if configured.len() > max_count {
            return Err("WEIXIN_CONFIGURED_LIST_LIMIT_EXCEEDED".into());
        }
        let mut entries = Vec::with_capacity(configured.len());
        for (instance_id, managed_session_id, account_id, generation) in configured {
            let instance = channel_bindings::required_instance(&transaction, &instance_id)?;
            if instance.provider_id != PROVIDER_ID
                || instance.realm != ChannelRealm::Personal
                || instance.installation_id != installation_id
                || instance.external_account_id != account_id
                || instance.generation != generation
            {
                return Err("WEIXIN_CONFIGURED_INSTANCE_MISMATCH".into());
            }
            if let Err(error) = require_chat_only_session(
                self,
                &transaction,
                &managed_session_id,
                installation_id,
                local_principal_id,
            ) {
                if error.to_string() != channel_session_profiles::PERSONAL_CHAT_PROFILE_RELOCATED {
                    return Err(error);
                }
            }
            entries.push(WeixinActivation {
                instance_id,
                generation,
                managed_session_id,
            });
        }
        transaction.commit()?;
        Ok(entries)
    }

    /// Resolve one exact current route for a receiver that already owns the
    /// expected generation. An old generation or different local owner has
    /// no route to start or dispatch.
    pub(crate) fn weixin_active_route(
        &self,
        instance_id: &str,
        installation_id: &str,
        local_principal_id: &str,
        expected_generation: u64,
        secrets: &ChannelSecretStore,
    ) -> StoreResult<Option<WeixinActiveRoute>> {
        validate_lookup(instance_id, installation_id, local_principal_id)?;
        if expected_generation == 0 || expected_generation > i64::MAX as u64 {
            return Err("WEIXIN_ACTIVE_ROUTE_GENERATION_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let matches_generation: bool = transaction.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM channel_weixin_activations a
                 JOIN channel_weixin_provisioning p ON p.instance_id=a.instance_id
                 WHERE a.instance_id=?1 AND p.installation_id=?2
                   AND p.local_principal_id=?3 AND a.generation=?4 AND p.retired_at IS NULL
             )",
            params![
                instance_id,
                installation_id,
                local_principal_id,
                expected_generation
            ],
            |row| row.get(0),
        )?;
        let route = if matches_generation {
            read_live_activation(
                self,
                &transaction,
                instance_id,
                installation_id,
                local_principal_id,
                None,
                secrets,
            )?
        } else {
            None
        };
        transaction.commit()?;
        Ok(route)
    }

    /// Restore the bounded set of ready routes for this installation and
    /// Windows local owner from one SQLite snapshot.
    pub(crate) fn list_weixin_active_routes(
        &self,
        installation_id: &str,
        local_principal_id: &str,
        max_count: usize,
        secrets: &ChannelSecretStore,
    ) -> StoreResult<Vec<WeixinActiveRoute>> {
        validate_id("INSTALLATION_ID", installation_id)?;
        validate_id("LOCAL_PRINCIPAL_ID", local_principal_id)?;
        if !(1..=MAX_WEIXIN_PROVISIONING_LIST).contains(&max_count) {
            return Err("WEIXIN_ACTIVE_ROUTE_LIST_LIMIT_INVALID".into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let ids = {
            let mut query = transaction.prepare(
                "SELECT a.instance_id FROM channel_weixin_activations a
                 JOIN channel_weixin_provisioning p ON p.instance_id=a.instance_id
                 JOIN channel_instances i ON i.instance_id=a.instance_id
                 WHERE p.installation_id=?1 AND p.local_principal_id=?2 AND a.generation=i.generation AND p.retired_at IS NULL
                 ORDER BY a.instance_id LIMIT ?3",
            )?;
            let rows = query.query_map(
                params![installation_id, local_principal_id, max_count as i64 + 1],
                |row| row.get::<_, String>(0),
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if ids.len() > max_count {
            return Err("WEIXIN_ACTIVE_ROUTE_LIST_LIMIT_EXCEEDED".into());
        }
        let mut routes = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(route) = read_live_activation(
                self,
                &transaction,
                &id,
                installation_id,
                local_principal_id,
                None,
                secrets,
            )? {
                routes.push(route);
            }
        }
        transaction.commit()?;
        Ok(routes)
    }
}

fn validate_tombstone(
    instance: &ChannelInstance,
    installation_id: &str,
    account_id: &str,
    retired_from_generation: u64,
) -> StoreResult<()> {
    if instance.enabled
        || instance.credential_handle.is_some()
        || instance.provider_id != PROVIDER_ID
        || instance.realm != ChannelRealm::Personal
        || instance.installation_id != installation_id
        || instance.external_account_id != account_id
        || retired_from_generation.checked_add(1) != Some(instance.generation)
    {
        return Err("WEIXIN_DISCONNECT_TOMBSTONE_MISMATCH".into());
    }
    Ok(())
}

fn require_chat_only_session(
    ledger: &LocalRunLedger,
    connection: &Connection,
    session_id: &str,
    installation_id: &str,
    local_principal_id: &str,
) -> StoreResult<()> {
    channel_session_profiles::read_owned_profile(
        ledger,
        connection,
        session_id,
        installation_id,
        local_principal_id,
    )?
    .ok_or("WEIXIN_ACTIVATION_CHAT_ONLY_SESSION_REQUIRED")?;
    Ok(())
}

fn require_account_credential(
    instance: &ChannelInstance,
    secrets: &ChannelSecretStore,
) -> StoreResult<()> {
    let handle = instance
        .credential_handle
        .as_deref()
        .ok_or("WEIXIN_PROVISIONING_HANDLE_REQUIRED")?;
    // Only the sealed broker handle lives in the channel record. A later
    // revocation still wins when the receiver independently resolves it.
    drop(secrets.resolve(instance, &SecretPurpose::AccountToken, handle)?);
    Ok(())
}

fn personal_route(
    instance_id: &str,
    local_principal_id: &str,
    verified_sender: &str,
    managed_session_id: &str,
) -> (PrincipalBinding, EndpointBinding) {
    let principal = PrincipalBinding {
        binding_id: SENDER_BINDING_ID.to_owned(),
        instance_id: instance_id.to_owned(),
        external_sender_id: verified_sender.to_owned(),
        local_principal_id: local_principal_id.to_owned(),
        delegated_user_id: None,
        realm: ChannelRealm::Personal,
        permitted_workspaces: Vec::new(),
        allowed_actions: vec![ChannelAction::Chat, ChannelAction::Query],
        revision: FIRST_BINDING_REVISION,
        expires_at: None,
        revoked: false,
    };
    let endpoint = EndpointBinding {
        instance_id: instance_id.to_owned(),
        external_conversation_id: verified_sender.to_owned(),
        external_thread_id: None,
        external_sender_id: verified_sender.to_owned(),
        principal_binding_id: principal.binding_id.clone(),
        principal_binding_revision: principal.revision,
        revision: FIRST_BINDING_REVISION,
        realm: ChannelRealm::Personal,
        managed_session_id: managed_session_id.to_owned(),
        workspace_ref: None,
    };
    (principal, endpoint)
}

pub(super) fn read_live_activation(
    ledger: &LocalRunLedger,
    connection: &Connection,
    instance_id: &str,
    installation_id: &str,
    local_principal_id: &str,
    requested_session_id: Option<&str>,
    secrets: &ChannelSecretStore,
) -> StoreResult<Option<WeixinActiveRoute>> {
    let row = connection
        .query_row(
            "SELECT a.generation,a.managed_session_id,p.external_account_id,p.candidate_user_id,
                    p.verified_event_id,p.instance_generation
             FROM channel_weixin_activations a
             JOIN channel_weixin_provisioning p ON p.instance_id=a.instance_id
             WHERE a.instance_id=?1 AND p.installation_id=?2 AND p.local_principal_id=?3
                   AND p.state=?4 AND p.revision=?5 AND p.retired_at IS NULL",
            params![
                instance_id,
                installation_id,
                local_principal_id,
                SENDER_VERIFIED,
                VERIFIED_REVISION
            ],
            |row| {
                Ok((
                    row.get::<_, u64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, u64>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((generation, managed_session_id, account_id, sender_id, event_id, staged_generation)) =
        row
    else {
        return Ok(None);
    };
    if requested_session_id.is_some_and(|id| id != managed_session_id) {
        return Err("WEIXIN_ACTIVATION_SESSION_CONFLICT".into());
    }
    let instance = channel_bindings::required_instance(connection, instance_id)?;
    if !instance.enabled || instance.generation != generation {
        return if requested_session_id.is_some() {
            Err("WEIXIN_ACTIVATION_NO_LONGER_CURRENT".into())
        } else {
            Ok(None)
        };
    }
    if staged_generation.checked_add(1) != Some(generation)
        || instance.provider_id != PROVIDER_ID
        || instance.realm != ChannelRealm::Personal
        || instance.installation_id != installation_id
        || instance.external_account_id != account_id
    {
        return Err("WEIXIN_ACTIVATION_INSTANCE_MISMATCH".into());
    }
    if let Err(error) = require_chat_only_session(
        ledger,
        connection,
        &managed_session_id,
        installation_id,
        local_principal_id,
    ) {
        if requested_session_id.is_none()
            && error.to_string() == channel_session_profiles::PERSONAL_CHAT_PROFILE_RELOCATED
        {
            return Ok(None);
        }
        return Err(error);
    }
    let (expected_principal, expected_endpoint) = personal_route(
        instance_id,
        local_principal_id,
        &sender_id,
        &managed_session_id,
    );
    let principal = channel_bindings::read_principal(connection, instance_id, SENDER_BINDING_ID)?;
    let endpoint =
        channel_bindings::read_endpoint(connection, instance_id, &sender_id, None, &sender_id)?;
    let proof_marker = sender_proof_skip(&instance, &event_id)?;
    let proof_quarantined: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM channel_skipped_events
                        WHERE instance_id=?1 AND external_event_id=?2 AND fingerprint=?3 AND record_json=?4)",
        params![instance_id, event_id, channel_records::skipped_event_fingerprint(&proof_marker)?,
            serde_json::to_string(&proof_marker)?],
        |row| row.get(0),
    )?;
    let mut legacy_chat_only = expected_principal.clone();
    legacy_chat_only.allowed_actions = vec![ChannelAction::Chat];
    if !principal
        .as_ref()
        .is_some_and(|binding| binding == &expected_principal || binding == &legacy_chat_only)
        || endpoint.as_ref() != Some(&expected_endpoint)
        || !proof_quarantined
    {
        return if requested_session_id.is_some() {
            Err("WEIXIN_ACTIVATION_NO_LONGER_CURRENT".into())
        } else {
            Ok(None)
        };
    }
    if let Err(error) = require_account_credential(&instance, secrets) {
        if requested_session_id.is_none()
            && matches!(
                error.downcast_ref::<SecretError>(),
                Some(
                    SecretError::HandleUnavailable
                        | SecretError::HandleRevoked
                        | SecretError::HandleExpired
                )
            )
        {
            return Ok(None);
        }
        return Err(error);
    }
    Ok(Some(WeixinActiveRoute {
        activation: WeixinActivation {
            instance_id: instance_id.to_owned(),
            generation,
            managed_session_id,
        },
        endpoint: expected_endpoint,
    }))
}

fn read_owned_provisioning(
    connection: &Connection,
    instance_id: &str,
    installation_id: &str,
    local_principal_id: &str,
) -> StoreResult<Option<WeixinProvisioning>> {
    let in_scope: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM channel_weixin_provisioning
                       WHERE instance_id=?1 AND installation_id=?2 AND local_principal_id=?3)",
        params![instance_id, installation_id, local_principal_id],
        |row| row.get(0),
    )?;
    if !in_scope {
        return Ok(None);
    }
    read_provisioning(connection, instance_id)
}

fn read_provisioning(
    connection: &Connection,
    instance_id: &str,
) -> StoreResult<Option<WeixinProvisioning>> {
    let row = connection.query_row(
        "SELECT p.installation_id,p.local_principal_id,p.external_account_id,p.candidate_user_id,
          p.instance_generation,p.revision,p.state,p.verified_event_id,
          i.provider_id,i.external_account_id,i.generation
         FROM channel_weixin_provisioning p JOIN channel_instances i ON i.instance_id=p.instance_id
         LEFT JOIN channel_weixin_activations a ON a.instance_id=p.instance_id
         WHERE p.instance_id=?1 AND a.instance_id IS NULL AND p.retired_at IS NULL",
        params![instance_id],
        |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
            row.get::<_, String>(3)?, row.get::<_, u64>(4)?, row.get::<_, u64>(5)?,
            row.get::<_, String>(6)?, row.get::<_, Option<String>>(7)?,
            row.get::<_, String>(8)?, row.get::<_, String>(9)?, row.get::<_, u64>(10)?,
        )),
    ).optional()?;
    let Some((
        installation_id,
        local_principal_id,
        account_id,
        candidate_user_id,
        generation,
        revision,
        state,
        event_id,
        indexed_provider,
        indexed_account,
        indexed_generation,
    )) = row
    else {
        return Ok(None);
    };
    let instance = channel_records::read_instance(connection, instance_id)?
        .ok_or("WEIXIN_PROVISIONING_INSTANCE_NOT_FOUND")?;
    validate_staged_instance(&instance)?;
    validate_candidate(&instance, &local_principal_id, &candidate_user_id)?;
    if instance.instance_id != instance_id
        || instance.installation_id != installation_id
        || instance.external_account_id != account_id
        || instance.generation != generation
        || instance.provider_id != indexed_provider
        || account_id != indexed_account
        || generation != indexed_generation
    {
        return Err("WEIXIN_PROVISIONING_INSTANCE_MISMATCH".into());
    }
    let state = match (state.as_str(), revision, event_id) {
        (AWAITING_SELF_PROOF, STAGED_REVISION, None) => WeixinProvisioningState::AwaitingSelfProof,
        (SENDER_VERIFIED, VERIFIED_REVISION, Some(external_event_id)) => {
            validate_id("WEIXIN_PROOF_EVENT_ID", &external_event_id)?;
            WeixinProvisioningState::SenderVerified { external_event_id }
        }
        _ => return Err("WEIXIN_PROVISIONING_STATE_INVALID".into()),
    };
    Ok(Some(WeixinProvisioning {
        instance,
        local_principal_id,
        candidate_user_id,
        revision,
        state,
    }))
}

fn validate_staged_instance(instance: &ChannelInstance) -> StoreResult<()> {
    channel_records::validate_instance(instance)?;
    if instance.enabled
        || instance.provider_id != PROVIDER_ID
        || instance.realm != ChannelRealm::Personal
    {
        return Err("WEIXIN_PROVISIONING_REQUIRES_DISABLED_PERSONAL_INSTANCE".into());
    }
    let suffix = instance
        .credential_handle
        .as_deref()
        .and_then(|handle| handle.strip_prefix("imsec-"));
    if !suffix.is_some_and(|suffix| {
        suffix.len() == 64
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    }) {
        return Err("WEIXIN_PROVISIONING_HANDLE_REQUIRED".into());
    }
    Ok(())
}

fn validate_candidate(
    instance: &ChannelInstance,
    local_principal_id: &str,
    candidate_user_id: &str,
) -> StoreResult<()> {
    validate_id("LOCAL_PRINCIPAL_ID", local_principal_id)?;
    validate_id("WEIXIN_CANDIDATE_USER_ID", candidate_user_id)?;
    if candidate_user_id == instance.external_account_id {
        return Err("WEIXIN_PROVISIONING_CANDIDATE_INVALID".into());
    }
    Ok(())
}

fn validate_lookup(
    instance_id: &str,
    installation_id: &str,
    local_principal_id: &str,
) -> StoreResult<()> {
    validate_id("INSTANCE_ID", instance_id)?;
    validate_id("INSTALLATION_ID", installation_id)?;
    validate_id("LOCAL_PRINCIPAL_ID", local_principal_id)
}

fn validate_id(field: &str, value: &str) -> StoreResult<()> {
    require_identifier(field, value).map_err(|error| std::io::Error::other(error).into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::channels::providers::weixin::{UpdateBatch, WeixinItem, WeixinMessage};
    use crate::channels::weixin_self_proof::WeixinSelfProof;
    use crate::store::local_runs::channel_session_profiles::{
        PersonalChatChannelRoutePin, PersonalChatCreateIntent,
    };
    use std::{fs, path::PathBuf};

    const PRINCIPAL: &str = "local-owner";
    const SESSION: &str = "managed:10000000-0000-4000-8000-000000000001";
    const OTHER_SESSION: &str = "managed:10000000-0000-4000-8000-000000000002";
    const USER: &str = "qr-user@fixture";
    const TOKEN: &str = "fixture-account-token-never-stored-in-sqlite";

    #[test]
    fn relocated_weixin_ledger_lists_pairing_without_starting_old_session() -> StoreResult<()> {
        let fixture = Fixture::new();
        let staged = fixture.instance("relocated-ledger");
        fixture.stage(&staged)?;
        fixture.verify(&staged);
        fixture.create_chat(&staged, SESSION, PRINCIPAL, "relocated-native");
        let original = fixture.activate(&staged, SESSION)?;
        let clone_dir = fixture.root.join("restored-copy");
        fs::create_dir(&clone_dir)?;
        let clone_db = clone_dir.join("local-runs.sqlite3");
        fixture.ledger.connection()?.execute(
            "VACUUM INTO ?1",
            [clone_db.to_str().ok_or("fixture path is not UTF-8")?],
        )?;
        let copy = LocalRunLedger::new(&clone_db);
        let configured = copy.list_weixin_configured(&staged.installation_id, PRINCIPAL, 1)?;
        assert_eq!(configured, vec![original.clone()]);
        assert!(copy
            .list_weixin_active_routes(&staged.installation_id, PRINCIPAL, 1, &fixture.secrets)?
            .is_empty());
        assert_eq!(
            copy.activate_weixin_provisioning(
                &staged.instance_id,
                &staged.installation_id,
                PRINCIPAL,
                VERIFIED_REVISION,
                SESSION,
                23,
                &fixture.secrets,
            )
            .unwrap_err()
            .to_string(),
            channel_session_profiles::PERSONAL_CHAT_PROFILE_RELOCATED,
        );
        assert_eq!(
            copy.list_weixin_configured(&staged.installation_id, PRINCIPAL, 1)?,
            vec![original]
        );
        assert_eq!(fixture.ledger.list_weixin_active_routes(
            &staged.installation_id, PRINCIPAL, 1, &fixture.secrets,
        )?.len(), 1);
        Ok(())
    }

    #[test]
    fn native_develop_replays_one_mission_and_freezes_executor_across_reopen() -> StoreResult<()> {
        use crate::channels::contracts::{
            ConversationKind, InboundEvent, CHANNEL_PROTOCOL_VERSION,
        };
        use crate::channels::{local_identity, weixin_work::personal_provider_registry};
        use crate::mission::draft_workspace::require_native_candidate_origin;
        use crate::store::local_runs::channel_records::{
            weixin_result_notice, ChannelDeliveryState, ChannelIngressItem,
        };
        use crate::store::local_runs::channel_workspace_grants::WorkspaceOperationClass;
        use crate::workspace_registry::{Registry, RegistryProject, RegistryWorkspace};

        let _env_lock = crate::store::paths::test_env_lock();
        let mut fixture = Fixture::new();
        struct RestoreEnvironment([(&'static str, Option<std::ffi::OsString>); 2]);
        impl Drop for RestoreEnvironment {
            fn drop(&mut self) {
                for (name, value) in &self.0 {
                    match value {
                        Some(value) => std::env::set_var(name, value),
                        None => std::env::remove_var(name),
                    }
                }
            }
        }
        let _restore = RestoreEnvironment(
            ["HIMIND_AGENT_HOME", "HIMIND_WORKSPACE_REGISTRY_FILE"]
                .map(|name| (name, std::env::var_os(name))),
        );
        std::env::set_var("HIMIND_AGENT_HOME", &fixture.root);
        let owner = local_identity::get_or_create(&fixture.root)?;
        let now = chrono::Utc::now().timestamp();
        fixture.ledger = LocalRunLedger::open_default()?;
        let source = fixture.root.join("source");
        fs::create_dir(&source)?;
        fs::write(source.join("tracked.txt"), "original")?;
        for args in [
            &["init", "--quiet"][..],
            &["add", "tracked.txt"],
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "-m",
                "initial",
            ],
        ] {
            let git = crate::runtime::process::hidden_command("git")
                .current_dir(&source)
                .args(args)
                .output()?;
            assert!(
                git.status.success(),
                "{}",
                String::from_utf8_lossy(&git.stderr)
            );
        }
        let registry = Registry {
            projects: vec![RegistryProject {
                id: "develop-project".into(),
                ..Default::default()
            }],
            workspaces: vec![RegistryWorkspace {
                id: "develop-workspace".into(),
                project_id: "develop-project".into(),
                path: source.to_string_lossy().into_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let registry_path = fixture.root.join("registry.json");
        fs::write(&registry_path, serde_json::to_vec(&registry)?)?;
        std::env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", &registry_path);
        let staged =
            fixture.instance_for("develop-instance", &owner.installation_id, "bot@fixture");
        fixture.ledger.stage_weixin_provisioning(
            &staged,
            &owner.local_principal_id,
            USER,
            &fixture.secrets,
        )?;
        let (sender_proof, _) = proof(&staged, USER, "develop-proof");
        fixture.ledger.verify_weixin_provisioning(
            &staged.instance_id,
            &owner.installation_id,
            &owner.local_principal_id,
            STAGED_REVISION,
            &sender_proof,
        )?;
        fixture.create_chat(
            &staged,
            SESSION,
            &owner.local_principal_id,
            "develop-native",
        );
        let active = fixture.ledger.activate_weixin_provisioning(
            &staged.instance_id,
            &owner.installation_id,
            &owner.local_principal_id,
            VERIFIED_REVISION,
            SESSION,
            now,
            &fixture.secrets,
        )?;
        let lease = fixture.ledger.acquire_channel_receiver(
            &active.instance_id,
            active.generation,
            "develop-receiver",
            now,
            300,
        )?;
        fixture.create_chat_for_route(
            &staged,
            OTHER_SESSION,
            &owner.local_principal_id,
            "other-develop-native",
            Some(PersonalChatChannelRoutePin {
                instance_id: active.instance_id.clone(),
                generation: active.generation,
            }),
        );
        let (_, endpoint) = personal_route(
            &active.instance_id,
            &owner.local_principal_id,
            USER,
            SESSION,
        );
        let preview = fixture.ledger.prepare_channel_workspace_grant(
            &owner,
            &endpoint,
            active.generation,
            &registry,
            "develop-project",
            "develop-workspace",
            WorkspaceOperationClass::CandidateOnly,
            now,
            now + 600,
        )?;
        let grant = fixture
            .ledger
            .issue_confirmed_channel_workspace_grant(&owner, &registry, &preview, now)?;
        let event = InboundEvent {
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            instance_id: active.instance_id.clone(),
            generation: active.generation,
            external_event_id: "develop-event".into(),
            external_conversation_id: USER.into(),
            external_thread_id: None,
            external_sender_id: USER.into(),
            conversation_kind: ConversationKind::Direct,
            text: format!("/develop {} Add a functional test", grant.grant_id),
            attachment_handles: vec![],
        };
        fixture.ledger.commit_channel_ingress(
            &lease,
            None,
            "develop-cursor",
            &[
                ChannelIngressItem::EventWithReplyContext(
                    InboundEvent {
                        external_event_id: "delayed-switch".into(),
                        text: format!("/switch {}", &OTHER_SESSION[OTHER_SESSION.len() - 12..]),
                        ..event.clone()
                    },
                    "switch-context".into(),
                ),
                ChannelIngressItem::EventWithReplyContext(event, "develop-context".into()),
            ],
            now,
        )?;
        let providers = personal_provider_registry()?;
        let request = fixture.ledger.queue_personal_mission_event(
            &providers,
            &lease,
            "develop-event",
            &owner,
            &registry,
            &grant,
            WorkspaceOperationClass::CandidateOnly,
            now,
        )?;
        let pinned_target = |ledger: &LocalRunLedger| -> StoreResult<(String, String)> {
            Ok(ledger.connection()?.query_row(
                "SELECT executor,source_session_id FROM channel_personal_mission_executors
                 WHERE request_id=?1",
                [&request.request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        };
        let expected = ("acp.deepseek-harness".to_owned(), SESSION.to_owned());
        assert_eq!(pinned_target(&fixture.ledger)?, expected);
        fixture
            .ledger
            .freeze_personal_context_reply(&providers, &lease, "delayed-switch", now)?;
        let route = fixture
            .ledger
            .weixin_active_route(
                &active.instance_id,
                &owner.installation_id,
                &owner.local_principal_id,
                active.generation,
                &fixture.secrets,
            )?
            .unwrap();
        assert_eq!(
            fixture.ledger.selected_weixin_chat(
                &route,
                &owner.installation_id,
                &owner.local_principal_id,
            )?,
            OTHER_SESSION
        );
        let mission = fixture.ledger.create_native_weixin_mission(
            &owner,
            &registry,
            &request.request_id,
            now,
        )?;
        let reopened = LocalRunLedger::open_default()?;
        let replay =
            reopened.create_native_weixin_mission(&owner, &registry, &request.request_id, now)?;
        assert_eq!(replay.mission_id, mission.mission_id);
        assert_eq!(
            crate::mission::MissionStore::open_default()?
                .list(10)?
                .len(),
            1
        );
        assert_eq!(mission.workspace.permission_mode, "workspace_write");
        assert_eq!(mission.workspace.execution_mode, "native_tools");
        assert_eq!(pinned_target(&reopened)?, expected);
        let mission_store = crate::mission::MissionStore::open_default()?;
        // Seed the desktop assignment state so the fixture can isolate candidate preparation.
        rusqlite::Connection::open(fixture.root.join("mission-runs.sqlite3"))?.execute(
            "UPDATE mission_runs SET status='planned' WHERE mission_id=?1",
            [&mission.mission_id],
        )?;
        let prepared = crate::mission::draft_workspace::prepare(
            &mission.mission_id,
            0,
            "test:prepare:develop",
        )?;
        assert!(!crate::workspace_registry::paths_equal(
            &prepared.workspace.root,
            &mission.workspace.root
        ));
        let prepared_again = crate::mission::draft_workspace::prepare(
            &mission.mission_id,
            0,
            "test:prepare:develop",
        )?;
        assert_eq!(prepared_again.workspace.root, prepared.workspace.root);
        let proof =
            crate::mission::draft_workspace::require_prepared_workspace(&mission_store, &prepared)?;
        require_native_candidate_origin(&prepared, &proof)?;
        let mut foreign_proof = proof.clone();
        foreign_proof.target.occurrence_id = "different-request".into();
        assert!(require_native_candidate_origin(&prepared, &foreign_proof).is_err());
        let mut foreign_mission = prepared.clone();
        foreign_mission.handoff.as_mut().unwrap().source_client = "scheduler".into();
        assert!(require_native_candidate_origin(&foreign_mission, &proof).is_err());
        let mut expanded_mission = prepared.clone();
        expanded_mission.workspace.permission_mode = "full_access".into();
        assert!(require_native_candidate_origin(&expanded_mission, &proof).is_err());
        assert_eq!(
            proof.target.personal_executor.as_deref(),
            Some("acp.deepseek-harness")
        );
        assert_eq!(proof.target.workspace_id, "develop-workspace");
        // Seed only the completed fixture state. Exercise the actual publication
        // event and outbox consumer without running an executor or sending.
        rusqlite::Connection::open(fixture.root.join("mission-runs.sqlite3"))?.execute(
            "UPDATE mission_runs SET status='completed' WHERE mission_id=?1",
            [&mission.mission_id],
        )?;
        let completed = mission_store.get(&mission.mission_id)?;
        let mut cursor = 0;
        assert!(!reopened.enqueue_weixin_candidate_results(&lease, &owner, &mut cursor, now)?);
        assert!(reopened
            .pending_weixin_result_delivery(&lease, now)?
            .is_none());
        let result = serde_json::json!({
            "schema_version": "scheduled_mission_result.v1",
            "mission_status": "completed",
            "mission_id": mission.mission_id,
            "occurrence_id": request.request_id,
            "plan_sha256": completed.plan_sha256,
            "checks": [{"id":"fixture-check"}],
            "artifacts": [{"id":"fixture-artifact"}],
        });
        mission_store.record_personal_candidate_publication(&completed, &result)?;
        let publication = mission_store.personal_candidate_publication(&mission.mission_id)?;
        mission_store.record_personal_candidate_publication(&completed, &result)?;
        assert!(reopened.enqueue_weixin_candidate_results(&lease, &owner, &mut cursor, now)?);
        assert!(!reopened.enqueue_weixin_candidate_results(&lease, &owner, &mut cursor, now)?);
        let pending = reopened
            .pending_weixin_result_delivery(&lease, now)?
            .unwrap();
        assert_eq!(pending.attempts, 0);
        assert_eq!(pending.intent.target.external_recipient_id, USER);
        assert_eq!(pending.intent.client_message_id, pending.intent.delivery_id);
        assert_eq!(
            weixin_result_notice::authorize(&reopened, &lease, &owner, &pending, now)?,
            Some(pending.intent.clone()),
        );
        let mut wrong_generation = lease.clone();
        wrong_generation.generation += 1;
        assert!(weixin_result_notice::authorize(
            &reopened,
            &wrong_generation,
            &owner,
            &pending,
            now
        )
        .is_err());
        let claimed = reopened.begin_weixin_result_delivery(&lease, now, &pending, true)?;
        assert_eq!(claimed.state, ChannelDeliveryState::Sending);
        assert!(reopened.release_channel_receiver(&lease, now + 1)?);
        let restarted = LocalRunLedger::open_default()?;
        let lease = restarted.acquire_channel_receiver(
            &active.instance_id,
            active.generation,
            "develop-restarted-receiver",
            now + 1,
            300,
        )?;
        assert_eq!(restarted.recover_channel_sending(&lease, now + 1)?, 1);
        assert_eq!(restarted.recover_channel_sending(&lease, now + 1)?, 0);
        assert!(!restarted.enqueue_weixin_candidate_results(
            &lease,
            &owner,
            &mut cursor,
            now + 1
        )?);
        assert!(restarted
            .pending_weixin_result_delivery(&lease, now + 1)?
            .is_none());
        let recovered = restarted
            .channel_delivery(&claimed.intent.delivery_id)?
            .unwrap();
        assert_eq!(recovered.intent, claimed.intent);
        assert_eq!(recovered.attempts, 1);
        assert_eq!(recovered.state, ChannelDeliveryState::Unknown);
        assert_eq!(
            recovered.failure_code.as_deref(),
            Some("HOST_RECOVERY_OUTCOME_UNCERTAIN")
        );
        assert_eq!(
            mission_store.personal_candidate_publication(&mission.mission_id)?,
            publication
        );
        let scoped_session = "managed:10000000-0000-4000-8000-000000000003";
        let scoped_command = format!("/new deepseek {}", grant.grant_id);
        let scoped_event = |event_id: &str, text: String| {
            ChannelIngressItem::EventWithReplyContext(
                InboundEvent {
                    protocol_version: CHANNEL_PROTOCOL_VERSION,
                    instance_id: active.instance_id.clone(),
                    generation: active.generation,
                    external_event_id: event_id.into(),
                    external_conversation_id: USER.into(),
                    external_thread_id: None,
                    external_sender_id: USER.into(),
                    conversation_kind: ConversationKind::Direct,
                    text,
                    attachment_handles: vec![],
                },
                format!("context-{event_id}"),
            )
        };
        restarted.commit_channel_ingress(
            &lease,
            restarted.channel_cursor(&active.instance_id)?.as_ref(),
            "scope-cursor",
            &[
                scoped_event("scoped-new", scoped_command.clone()),
                scoped_event("scoped-context", "/context".into()),
                scoped_event("scoped-expired", scoped_command),
            ],
            now + 1,
        )?;
        let scope_request = restarted
            .prepare_weixin_chat_creation(&providers, &lease, "scoped-new", now + 1)?
            .unwrap();
        let scope = scope_request.scope.unwrap();
        assert!(matches!(
            &scope,
            crate::store::local_runs::channel_session_profiles::PersonalChatExecutionScope::Workspace {
                grant: pinned,
                access: WorkspaceOperationClass::CandidateOnly,
                ..
            } if pinned == &grant
        ));
        let mut create_binding =
            crate::store::local_runs::channel_session_profiles::test_personal_chat_binding();
        create_binding.scope = scope;
        create_binding.channel_route = Some(scope_request.route);
        let intent = PersonalChatCreateIntent {
            managed_session_id: scoped_session.into(),
            installation_id: owner.installation_id.clone(),
            local_principal_id: owner.local_principal_id.clone(),
            policy_version: 1,
            policy_sha256: "c".repeat(64),
            create_binding,
        };
        restarted.reserve_personal_chat_session_create(&scope_request.request_id, &intent)?;
        restarted.mark_personal_chat_native_created(
            &scope_request.request_id,
            &owner.installation_id,
            &owner.local_principal_id,
            "workspace-native",
        )?;
        restarted.finish_personal_chat_session_create(
            &scope_request.request_id,
            &owner.installation_id,
            &owner.local_principal_id,
        )?;
        restarted.finish_weixin_chat_creation(
            &lease,
            "scoped-new",
            super::super::personal_turn_control_reply::WeixinChatCreationOutcome::Created(
                scoped_session,
            ),
            now + 1,
        )?;
        restarted.freeze_personal_context_reply(&providers, &lease, "scoped-context", now + 1)?;
        let scope_reply: String = restarted.connection()?.query_row(
            "SELECT r.text FROM channel_personal_turn_replies r
             JOIN channel_inbox i USING(request_id) WHERE i.external_event_id='scoped-context'",
            [],
            |row| row.get(0),
        )?;
        assert!(scope_reply.contains("工作区：source"));
        assert!(scope_reply.contains("仅写入候选副本"));
        reopened.revoke_channel_workspace_grant(&owner, &grant, now)?;
        assert!(restarted
            .reserve_personal_turn_reply(&lease, "scoped-context", now + 1)
            .is_err());
        assert!(restarted
            .prepare_weixin_chat_creation(&providers, &lease, "scoped-expired", now + 1)?
            .unwrap()
            .scope
            .is_none());
        assert!(
            weixin_result_notice::authorize(&restarted, &lease, &owner, &pending, now + 1)?
                .is_none()
        );
        assert!(reopened
            .create_native_weixin_mission(&owner, &registry, &request.request_id, now)
            .is_err());
        assert!(
            crate::mission::draft_workspace::require_live_personal_candidate(&prepared).is_err()
        );
        assert!(require_native_candidate_origin(&prepared, &proof).is_err());
        assert_eq!(mission_store.list(10)?.len(), 1);
        assert_eq!(fs::read_to_string(source.join("tracked.txt"))?, "original");

        let legacy_path = fixture.root.join("legacy-mission-ledger.sqlite3");
        restarted
            .connection()?
            .execute("VACUUM INTO ?1", [legacy_path.to_str().unwrap()])?;
        let legacy = rusqlite::Connection::open(&legacy_path)?;
        legacy.execute_batch(
            "PRAGMA foreign_keys=ON;
             ALTER TABLE channel_personal_mission_executors DROP COLUMN source_session_id;",
        )?;
        drop(legacy);
        let legacy_connection = LocalRunLedger::new(&legacy_path).connection()?;
        let legacy_pin: (String, Option<String>) = legacy_connection.query_row(
            "SELECT executor,source_session_id FROM channel_personal_mission_executors
             WHERE request_id=?1",
            [&request.request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(legacy_pin, (expected.0, None));
        super::super::initialize_schema(&legacy_connection)?;
        Ok(())
    }

    struct Fixture {
        root: PathBuf,
        ledger: LocalRunLedger,
        secrets: ChannelSecretStore,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "himind-weixin-provisioning-{:x}",
                rand::random::<u128>()
            ));
            fs::create_dir(&root).unwrap();
            let ledger = LocalRunLedger::new(root.join("ledger.sqlite3"));
            let secrets = ChannelSecretStore::at(root.join("secrets.json"));
            Self {
                root,
                ledger,
                secrets,
            }
        }

        fn instance(&self, id: &str) -> ChannelInstance {
            self.instance_for(id, "local-installation", "bot@fixture")
        }

        fn instance_for(&self, id: &str, installation: &str, account: &str) -> ChannelInstance {
            let mut instance = ChannelInstance {
                instance_id: id.to_owned(),
                installation_id: installation.into(),
                provider_id: PROVIDER_ID.into(),
                external_account_id: account.into(),
                realm: ChannelRealm::Personal,
                generation: 1,
                enabled: false,
                credential_handle: None,
            };
            instance.credential_handle = Some(
                self.secrets
                    .put(&instance, &SecretPurpose::AccountToken, None, TOKEN)
                    .unwrap()
                    .handle,
            );
            instance
        }

        fn stage(&self, instance: &ChannelInstance) -> StoreResult<WeixinProvisioning> {
            self.ledger
                .stage_weixin_provisioning(instance, PRINCIPAL, USER, &self.secrets)
        }

        fn create_chat(
            &self,
            instance: &ChannelInstance,
            session_id: &str,
            owner: &str,
            request_id: &str,
        ) {
            self.create_chat_for_route(instance, session_id, owner, request_id, None);
        }

        fn create_chat_for_route(
            &self,
            instance: &ChannelInstance,
            session_id: &str,
            owner: &str,
            request_id: &str,
            channel_route: Option<PersonalChatChannelRoutePin>,
        ) {
            let mut create_binding =
                crate::store::local_runs::channel_session_profiles::test_personal_chat_binding();
            create_binding.channel_route = channel_route;
            let intent = PersonalChatCreateIntent {
                managed_session_id: session_id.into(),
                installation_id: instance.installation_id.clone(),
                local_principal_id: owner.into(),
                policy_version: 1,
                policy_sha256: "c".repeat(64),
                create_binding,
            };
            self.ledger
                .reserve_personal_chat_session_create(request_id, &intent)
                .unwrap();
            self.ledger
                .mark_personal_chat_native_created(
                    request_id,
                    &instance.installation_id,
                    owner,
                    request_id,
                )
                .unwrap();
            self.ledger
                .finish_personal_chat_session_create(request_id, &instance.installation_id, owner)
                .unwrap();
        }

        fn verify(&self, instance: &ChannelInstance) -> String {
            let (proof, challenge) = proof(instance, USER, "owner-event");
            self.ledger
                .verify_weixin_provisioning(
                    &instance.instance_id,
                    &instance.installation_id,
                    PRINCIPAL,
                    STAGED_REVISION,
                    &proof,
                )
                .unwrap();
            challenge
        }

        fn activate(
            &self,
            instance: &ChannelInstance,
            session: &str,
        ) -> StoreResult<WeixinActivation> {
            self.ledger.activate_weixin_provisioning(
                &instance.instance_id,
                &instance.installation_id,
                PRINCIPAL,
                VERIFIED_REVISION,
                session,
                22,
                &self.secrets,
            )
        }

        fn assert_disabled_without_route(&self, instance: &ChannelInstance) {
            assert_eq!(
                self.ledger
                    .channel_instance(&instance.instance_id)
                    .unwrap()
                    .as_ref(),
                Some(instance)
            );
            let connection = self.ledger.connection().unwrap();
            for table in [
                "channel_principal_bindings",
                "channel_endpoint_bindings",
                "channel_skipped_events",
                "channel_inbox",
                "channel_weixin_activations",
            ] {
                let count: u32 = connection
                    .query_row(
                        &format!("SELECT COUNT(*) FROM {table} WHERE instance_id=?1"),
                        [&instance.instance_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(count, 0, "{table}");
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn proof(
        instance: &ChannelInstance,
        sender: &str,
        event_id: &str,
    ) -> (VerifiedWeixinSender, String) {
        let mut verifier = WeixinSelfProof::begin(instance, sender).unwrap();
        let answer = verifier.display_text().unwrap().to_owned();
        let batch = UpdateBatch {
            next_cursor: None,
            long_poll_timeout_ms: 35_000,
            messages: vec![WeixinMessage {
                message_id: event_id.to_owned(),
                sequence: None,
                from_user_id: sender.to_owned(),
                to_user_id: Some(instance.external_account_id.clone()),
                session_id: None,
                create_time_ms: None,
                message_type: 1,
                items: vec![WeixinItem {
                    item_type: 1,
                    text: Some(answer.clone()),
                }],
                context_token: None,
            }],
        };
        (verifier.verify_authenticated_batch(&batch).unwrap(), answer)
    }

    #[test]
    fn disabled_candidate_and_verified_replay_survive_reopen() {
        let fixture = Fixture::new();
        let instance = fixture.instance("staged-instance");
        let staged = fixture.stage(&instance).unwrap();
        assert!(!staged.instance.enabled);
        assert_eq!(staged.revision, STAGED_REVISION);
        assert!(matches!(
            staged.state,
            WeixinProvisioningState::AwaitingSelfProof
        ));
        let reopened = LocalRunLedger::new(fixture.root.join("ledger.sqlite3"));
        assert_eq!(
            reopened.channel_instance(&instance.instance_id).unwrap(),
            Some(instance.clone())
        );
        let after_reopen = reopened
            .weixin_provisioning(&instance.instance_id, &instance.installation_id, PRINCIPAL)
            .unwrap()
            .unwrap();
        assert_eq!(after_reopen.candidate_user_id, USER);
        assert_eq!(after_reopen.revision, STAGED_REVISION);

        let (proof, challenge) = proof(&instance, USER, "owner-event");
        let verified = reopened
            .verify_weixin_provisioning(
                &instance.instance_id,
                &instance.installation_id,
                PRINCIPAL,
                STAGED_REVISION,
                &proof,
            )
            .unwrap();
        assert!(!verified.instance.enabled);
        let reopened = LocalRunLedger::new(fixture.root.join("ledger.sqlite3"));
        let replay = reopened
            .verify_weixin_provisioning(
                &instance.instance_id,
                &instance.installation_id,
                PRINCIPAL,
                STAGED_REVISION,
                &proof,
            )
            .unwrap();
        assert!(
            matches!(replay.state, WeixinProvisioningState::SenderVerified { external_event_id } if external_event_id == "owner-event")
        );
        assert_eq!(replay.revision, VERIFIED_REVISION);
        assert_eq!(
            fixture.stage(&instance).unwrap().revision,
            VERIFIED_REVISION
        );
        assert!(
            !reopened
                .channel_instance(&instance.instance_id)
                .unwrap()
                .unwrap()
                .enabled
        );

        let db = fs::read(reopened.path()).unwrap();
        for private in [TOKEN, challenge.as_str()] {
            assert!(!db
                .windows(private.len())
                .any(|window| window == private.as_bytes()));
        }
    }

    #[test]
    fn provisioning_list_reopens_and_filters_by_both_owner_fields_before_enforcing_bound() {
        let fixture = Fixture::new();
        let installation = "local-installation";
        let verified = fixture.instance("z-verified");
        fixture.stage(&verified).unwrap();
        let (proof, _) = proof(&verified, USER, "owner-event");
        fixture
            .ledger
            .verify_weixin_provisioning(
                &verified.instance_id,
                installation,
                PRINCIPAL,
                STAGED_REVISION,
                &proof,
            )
            .unwrap();
        let waiting = fixture.instance_for("a-waiting", installation, "wait-bot@fixture");
        fixture.stage(&waiting).unwrap();
        let other_owner = fixture.instance_for("a-other-owner", installation, "other-bot@fixture");
        fixture
            .ledger
            .stage_weixin_provisioning(&other_owner, "local-owner-other", USER, &fixture.secrets)
            .unwrap();
        let other_installation =
            fixture.instance_for("a-other-installation", "other-installation", "bot@fixture");
        fixture.stage(&other_installation).unwrap();

        let reopened = LocalRunLedger::new(fixture.root.join("ledger.sqlite3"));
        let rows = reopened
            .list_weixin_provisioning(installation, PRINCIPAL, 2)
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].instance, waiting);
        assert!(matches!(
            rows[0].state,
            WeixinProvisioningState::AwaitingSelfProof
        ));
        assert_eq!(rows[1].instance, verified);
        assert!(matches!(
            rows[1].state,
            WeixinProvisioningState::SenderVerified { .. }
        ));
        assert!(reopened
            .list_weixin_provisioning(installation, "LOCAL-OWNER", 1)
            .unwrap()
            .is_empty());
        let error = reopened
            .list_weixin_provisioning(installation, PRINCIPAL, 1)
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "WEIXIN_PROVISIONING_LIST_LIMIT_EXCEEDED");
    }

    #[test]
    fn mismatched_owner_sender_generation_and_conflicting_event_leave_state_intact() {
        let fixture = Fixture::new();
        let instance = fixture.instance("staged-instance");
        fixture.stage(&instance).unwrap();
        let verify = |owner, revision, proof: &VerifiedWeixinSender| {
            fixture.ledger.verify_weixin_provisioning(
                &instance.instance_id,
                &instance.installation_id,
                owner,
                revision,
                proof,
            )
        };

        let (correct, _) = proof(&instance, USER, "right-event");
        let (wrong_sender, _) = proof(&instance, "other-user@fixture", "other-event");
        let mut wrong_generation = instance.clone();
        wrong_generation.generation += 1;
        let (wrong_instance, _) = proof(&wrong_generation, USER, "other-event");
        assert!(verify("other-principal", STAGED_REVISION, &correct).is_err());
        assert!(verify(PRINCIPAL, VERIFIED_REVISION, &correct).is_err());
        assert!(verify(PRINCIPAL, STAGED_REVISION, &wrong_sender).is_err());
        assert!(verify(PRINCIPAL, STAGED_REVISION, &wrong_instance).is_err());
        assert!(fixture
            .ledger
            .weixin_provisioning(
                &instance.instance_id,
                &instance.installation_id,
                "other-principal"
            )
            .unwrap()
            .is_none());
        assert!(fixture
            .ledger
            .weixin_provisioning(&instance.instance_id, "other-installation", PRINCIPAL)
            .unwrap()
            .is_none());
        assert_eq!(fixture.stage(&instance).unwrap().revision, STAGED_REVISION);

        verify(PRINCIPAL, STAGED_REVISION, &correct).unwrap();
        let (conflicting, _) = proof(&instance, USER, "another-event");
        assert!(verify(PRINCIPAL, STAGED_REVISION, &conflicting).is_err());
        let state = fixture.stage(&instance).unwrap().state;
        assert!(
            matches!(state, WeixinProvisioningState::SenderVerified { external_event_id } if external_event_id == "right-event")
        );
    }

    #[test]
    fn invalid_staging_and_failed_metadata_insert_leave_no_partial_instance() {
        let fixture = Fixture::new();
        let mut instance = fixture.instance("candidate");
        instance.enabled = true;
        assert!(fixture.stage(&instance).is_err());
        instance.enabled = false;
        let mut foreign_handle = instance.clone();
        foreign_handle.instance_id = "foreign-handle".into();
        assert!(fixture.stage(&foreign_handle).is_err());
        assert!(fixture
            .ledger
            .channel_instance(&foreign_handle.instance_id)
            .unwrap()
            .is_none());

        fixture.ledger.connection().unwrap().execute_batch(
            "CREATE TRIGGER fixture_reject_metadata BEFORE INSERT ON channel_weixin_provisioning
             BEGIN SELECT RAISE(ABORT,'FIXTURE_METADATA_FAILURE'); END;",
        ).unwrap();
        assert!(fixture.stage(&instance).is_err());
        assert!(fixture
            .ledger
            .channel_instance(&instance.instance_id)
            .unwrap()
            .is_none());
        assert!(fixture
            .ledger
            .weixin_provisioning(&instance.instance_id, &instance.installation_id, PRINCIPAL)
            .unwrap()
            .is_none());
        fixture
            .ledger
            .connection()
            .unwrap()
            .execute_batch("DROP TRIGGER fixture_reject_metadata;")
            .unwrap();
        fixture.stage(&instance).unwrap();
        let duplicate = fixture.instance("duplicate-account");
        assert!(fixture.stage(&duplicate).is_err());
        assert!(fixture
            .ledger
            .channel_instance(&duplicate.instance_id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn weixin_context_replies_to_the_bound_session_and_rejects_revoked_delivery() -> StoreResult<()>
    {
        use crate::capability::service::CapabilityGateway;
        use crate::channels::contracts::{
            ConversationKind, InboundEvent, CHANNEL_PROTOCOL_VERSION,
        };
        use crate::channels::local_identity::LocalChannelIdentity;
        use crate::channels::weixin_work::{personal_provider_registry, WeixinWork};
        use crate::store::local_runs::personal_turn_control_reply::WeixinChatCreationOutcome;
        use crate::store::types::LocalWorkerStatus;
        use std::sync::{Arc, Mutex};

        let fixture = Fixture::new();
        let staged = fixture.instance("context-instance");
        fixture.stage(&staged)?;
        fixture.verify(&staged);
        fixture.create_chat(&staged, SESSION, PRINCIPAL, "context-native");
        fixture.create_chat(&staged, OTHER_SESSION, PRINCIPAL, "unbound-native");
        let active = fixture.activate(&staged, SESSION)?;
        for (session, native, instance_id, generation) in [
            (
                "managed:10000000-0000-4000-8000-000000000003",
                "same-route-native",
                active.instance_id.clone(),
                active.generation,
            ),
            (
                "managed:10000000-0000-4000-8000-000000000004",
                "other-route-native",
                "other-instance".into(),
                active.generation,
            ),
            (
                "managed:10000000-0000-4000-8000-000000000005",
                "old-route-native",
                active.instance_id.clone(),
                active.generation - 1,
            ),
        ] {
            fixture.create_chat_for_route(
                &staged,
                session,
                PRINCIPAL,
                native,
                Some(PersonalChatChannelRoutePin {
                    instance_id,
                    generation,
                }),
            );
        }
        let lease = fixture.ledger.acquire_channel_receiver(
            &active.instance_id,
            active.generation,
            "context-worker",
            100,
            30,
        )?;
        let owner = LocalChannelIdentity {
            installation_id: staged.installation_id.clone(),
            local_principal_id: PRINCIPAL.into(),
        };
        let gateway = CapabilityGateway::new(
            crate::Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let work = WeixinWork::new(&fixture.ledger, &fixture.secrets, &gateway, &owner)?;
        let providers = personal_provider_registry()?;
        let (mut principal, _) = personal_route(&active.instance_id, PRINCIPAL, USER, SESSION);
        let event = |id: &str, sender: &str, text: &str| {
            channel_records::ChannelIngressItem::EventWithReplyContext(
                InboundEvent {
                    protocol_version: CHANNEL_PROTOCOL_VERSION,
                    instance_id: active.instance_id.clone(),
                    generation: active.generation,
                    external_event_id: id.into(),
                    external_conversation_id: USER.into(),
                    external_thread_id: None,
                    external_sender_id: sender.into(),
                    conversation_kind: ConversationKind::Direct,
                    text: text.into(),
                    attachment_handles: vec![],
                },
                format!("fixture-context-{id}"),
            )
        };
        let batch = fixture.ledger.commit_channel_ingress(
            &lease,
            None,
            "fixture-cursor",
            &[
                event("context-good", USER, " \t/context "),
                event("context-malformed", USER, "/context extra"),
                event("context-wrong-sender", "another-sender", "/context"),
                event("session-list", USER, "/list"),
                event("list-malformed", USER, "/list extra"),
                event("list-wrong-sender", "another-sender", "/list"),
            ],
            101,
        )?;
        // Short lease headroom exercises the real worker without sending to the provider.
        for _ in 0..6 {
            assert!(work.step(&lease, || 102, || false)?);
        }
        assert!(!work.step(&lease, || 102, || false)?);
        let pending = fixture.ledger.pending_channel_outbox(&lease, 102, 4)?;
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].intent.source_event_id, "context-good");
        assert_eq!(pending[0].intent.target.external_recipient_id, USER);
        assert_eq!(
            pending[0].intent.text,
            "会话：个人微信对话（000000000001）\n执行器：DeepSeek Harness ACP\n工作区：未绑定\n会话权限：仅聊天"
        );
        assert!(!pending[0].intent.text.contains("context-native"));
        assert_eq!(pending[1].intent.source_event_id, "session-list");
        assert_eq!(
            pending[1].intent.text,
            "微信会话\n000000000001  DeepSeek Harness ACP（当前）\n000000000003  DeepSeek Harness ACP"
        );
        let requests: u64 = fixture.ledger.connection()?.query_row(
            "SELECT COUNT(*) FROM managed_session_requests",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(requests, 5, "only the fixture session creates");
        fixture
            .ledger
            .freeze_personal_context_reply(&providers, &lease, "context-good", 103)?;
        fixture
            .ledger
            .reserve_personal_turn_reply(&lease, "context-good", 103)?;
        assert_eq!(
            fixture.ledger.pending_channel_outbox(&lease, 103, 4)?.len(),
            2
        );

        let switched_batch = fixture.ledger.commit_channel_ingress(
            &lease,
            Some(&batch.cursor),
            "fixture-cursor-2",
            &[
                event("chat-before-switch", USER, "普通消息"),
                event("select-local", USER, "/switch 000000000003"),
                event("select-other-instance", USER, "/switch 000000000004"),
                event("context-after-switch", USER, "/context"),
                event("chat-after-switch", USER, "另一条普通消息"),
            ],
            104,
        )?;
        for id in ["chat-before-switch", "chat-after-switch"] {
            fixture.ledger.finish_channel_inbox(
                &lease,
                104,
                id,
                super::super::channel_work_queue::ChannelInboxOutcome::Ignored,
            )?;
        }
        for _ in 0..3 {
            assert!(work.step(&lease, || 105, || false)?);
        }
        let switched = fixture.ledger.pending_channel_outbox(&lease, 105, 8)?;
        assert_eq!(switched.len(), 5);
        assert!(switched[2]
            .intent
            .text
            .starts_with("已切换到会话 000000000003"));
        assert!(switched[3].intent.text.starts_with("无法确定该会话"));
        assert!(switched[4]
            .intent
            .text
            .contains("个人微信对话（000000000003）"));
        for (event_id, expected) in [
            ("chat-before-switch", SESSION),
            (
                "chat-after-switch",
                "managed:10000000-0000-4000-8000-000000000003",
            ),
        ] {
            let admission = fixture
                .ledger
                .admit_personal_chat_event(&providers, &lease, event_id, 106)?;
            assert_eq!(admission.managed_session_id, expected);
            assert_eq!(
                fixture
                    .ledger
                    .revalidate_channel_admission(&admission.request_id, 107)?,
                admission
            );
        }
        // A scheduled notice uses the verified sender's endpoint and latest
        // context even when the admission was frozen to a different chat.
        use crate::scheduler::scheduled_mission::WeixinNotice;
        use crate::store::local_runs::channel_records::weixin_result_notice::scheduled_intent;
        let mut notice = WeixinNotice {
            notice_id: "scheduled-switch-fixture".into(),
            mission_id: "fixture-mission".into(),
            occurrence_id: "fixture-occurrence".into(),
            instance_id: active.instance_id.clone(),
            generation: active.generation - 1,
            read_only: true,
        };
        assert!(scheduled_intent(&fixture.ledger, &lease, &owner, &notice, None, 107)?.is_none());
        notice.generation = active.generation;
        let scheduled = scheduled_intent(&fixture.ledger, &lease, &owner, &notice, None, 107)?
            .ok_or("scheduled notification lost the paired endpoint after switching chat")?;
        assert_eq!(scheduled.target.external_recipient_id, USER);
        assert!(scheduled.text.starts_with("定时只读检查已完成"));
        assert_eq!(
            scheduled.sealed_context_handle.as_deref(),
            Some("fixture-context-chat-after-switch")
        );
        assert_eq!(
            scheduled_intent(
                &fixture.ledger,
                &lease,
                &owner,
                &notice,
                scheduled.sealed_context_handle.as_deref(),
                107,
            )?,
            Some(scheduled.clone())
        );
        fixture
            .ledger
            .freeze_personal_context_reply(&providers, &lease, "select-local", 107)?;
        let selections: u64 = fixture.ledger.connection()?.query_row(
            "SELECT COUNT(*) FROM channel_personal_chat_selections",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(selections, 1);
        let reopened = LocalRunLedger::new(fixture.ledger.path());
        let route = reopened
            .weixin_active_route(
                &active.instance_id,
                &staged.installation_id,
                PRINCIPAL,
                active.generation,
                &fixture.secrets,
            )?
            .ok_or("fixture route missing after reopen")?;
        assert_eq!(
            reopened.selected_weixin_chat(&route, &staged.installation_id, PRINCIPAL)?,
            "managed:10000000-0000-4000-8000-000000000003",
        );

        fixture.ledger.commit_channel_ingress(
            &lease,
            Some(&switched_batch.cursor),
            "fixture-cursor-3",
            &[
                event("new-foreign", "another-sender", "/new"),
                event("new-bad-option", USER, "/new unknown"),
                event("new-chat", USER, "/new"),
                event("resume-paired", USER, "/resume 000000000001"),
                event("deepseek-not-configured", USER, "/new deepseek"),
            ],
            108,
        )?;
        for _ in 0..2 {
            assert!(work.step(&lease, || 109, || false)?);
        }
        assert!(work.step(&lease, || 109, || false).is_err()); // Native creation waits for lease renewal.
        let creation = reopened
            .prepare_weixin_chat_creation(&providers, &lease, "new-chat", 109)?
            .ok_or("fixture chat creation missing")?;
        assert_eq!(creation.provider_id, "acp.deepseek-harness");
        assert_eq!(
            creation.request_id,
            fixture
                .ledger
                .prepare_weixin_chat_creation(&providers, &lease, "new-chat", 110)?
                .ok_or("fixture chat creation failed to replay")?
                .request_id
        );
        assert!(fixture
            .ledger
            .finish_weixin_chat_creation(
                &lease,
                "new-chat",
                WeixinChatCreationOutcome::Created(SESSION),
                110,
            )
            .is_err());
        let new_session = "managed:10000000-0000-4000-8000-000000000006";
        fixture.create_chat_for_route(
            &staged,
            new_session,
            PRINCIPAL,
            &creation.request_id,
            Some(creation.route),
        );
        reopened.finish_weixin_chat_creation(
            &lease,
            "new-chat",
            WeixinChatCreationOutcome::Created(new_session),
            110,
        )?;
        assert_eq!(
            reopened.selected_weixin_chat(&route, &staged.installation_id, PRINCIPAL)?,
            new_session
        );
        assert!(work.step(&lease, || 110, || false)?);
        assert!(work.step(&lease, || 111, || false)?);
        assert_eq!(
            reopened.selected_weixin_chat(&route, &staged.installation_id, PRINCIPAL)?,
            SESSION
        );
        let pending_new = reopened.pending_channel_outbox(&lease, 111, 10)?;
        assert_eq!(pending_new.len(), 7);
        assert!(pending_new[5]
            .intent
            .text
            .starts_with("已新建并切换到会话 000000000006"));
        assert!(pending_new[6]
            .intent
            .text
            .starts_with("已切换到会话 000000000001"));

        let unconfigured = reopened
            .prepare_weixin_chat_creation(&providers, &lease, "deepseek-not-configured", 111)?
            .ok_or("fixture explicit DeepSeek creation missing")?;
        assert_eq!(unconfigured.provider_id, "acp.deepseek-harness");
        reopened.finish_weixin_chat_creation(
            &lease,
            "deepseek-not-configured",
            WeixinChatCreationOutcome::ModelSourceRequired,
            111,
        )?;
        assert!(work.step(&lease, || 111, || false)?);
        let pending = reopened.pending_channel_outbox(&lease, 111, 10)?;
        assert_eq!(pending.len(), 8);
        assert!(pending[7].intent.text.contains("模型来源未就绪"));
        assert!(reopened
            .session_request(&unconfigured.request_id)?
            .is_none());
        assert_eq!(
            reopened.selected_weixin_chat(&route, &staged.installation_id, PRINCIPAL)?,
            SESSION
        );

        principal.revoked = true;
        principal.revision += 1;
        fixture
            .ledger
            .put_channel_principal_binding(&principal, Some(principal.revision - 1))?;
        assert!(scheduled_intent(
            &fixture.ledger,
            &lease,
            &owner,
            &notice,
            scheduled.sealed_context_handle.as_deref(),
            112,
        )?
        .is_none());
        let rejected =
            fixture
                .ledger
                .begin_personal_turn_delivery(&lease, &pending[0], 112, false)?;
        assert_eq!(
            rejected.state,
            channel_records::ChannelDeliveryState::Rejected
        );
        assert_eq!(rejected.attempts, 0);
        Ok(())
    }

    #[test]
    fn activation_freezes_owned_chat_route_and_quarantines_proof_across_reopen() {
        let fixture = Fixture::new();
        let staged = fixture.instance("activation-instance");
        fixture.stage(&staged).unwrap();
        let challenge = fixture.verify(&staged);
        fixture.create_chat(&staged, SESSION, PRINCIPAL, "fixture-native-chat");
        fixture.create_chat(&staged, OTHER_SESSION, PRINCIPAL, "fixture-other-chat");

        let committed = fixture.activate(&staged, SESSION).unwrap();
        assert_eq!(committed.generation, staged.generation + 1);
        assert_eq!(committed.managed_session_id, SESSION);
        let ledger = LocalRunLedger::new(fixture.root.join("ledger.sqlite3"));
        let current = ledger
            .channel_instance(&staged.instance_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            current,
            ChannelInstance {
                enabled: true,
                generation: committed.generation,
                ..staged.clone()
            }
        );
        assert_eq!(
            ledger
                .activate_weixin_provisioning(
                    &staged.instance_id,
                    &staged.installation_id,
                    PRINCIPAL,
                    VERIFIED_REVISION,
                    SESSION,
                    23,
                    &fixture.secrets,
                )
                .unwrap(),
            committed
        );
        assert_eq!(
            fixture
                .activate(&staged, OTHER_SESSION)
                .unwrap_err()
                .to_string(),
            "WEIXIN_ACTIVATION_SESSION_CONFLICT"
        );
        assert!(ledger
            .activate_weixin_provisioning(
                &staged.instance_id,
                &staged.installation_id,
                "other-principal",
                VERIFIED_REVISION,
                SESSION,
                23,
                &fixture.secrets,
            )
            .is_err());

        let principal = ledger
            .channel_principal_binding(&staged.instance_id, SENDER_BINDING_ID)
            .unwrap()
            .unwrap();
        assert_eq!(
            principal.allowed_actions,
            vec![ChannelAction::Chat, ChannelAction::Query]
        );
        assert_eq!(principal.local_principal_id, PRINCIPAL);
        assert_eq!(principal.external_sender_id, USER);
        assert_eq!(principal.realm, ChannelRealm::Personal);
        assert!(principal.permitted_workspaces.is_empty());
        assert!(principal.delegated_user_id.is_none());
        let exact_endpoint = ledger
            .channel_endpoint_binding(&staged.instance_id, USER, None, USER)
            .unwrap()
            .unwrap();
        assert_eq!(exact_endpoint.managed_session_id, SESSION);
        assert!(exact_endpoint.workspace_ref.is_none());
        let replayed_route = ledger
            .weixin_active_route(
                &staged.instance_id,
                &staged.installation_id,
                PRINCIPAL,
                committed.generation,
                &fixture.secrets,
            )
            .unwrap()
            .unwrap();
        assert_eq!(replayed_route.activation, committed);
        assert_eq!(replayed_route.endpoint, exact_endpoint);
        for (installation, owner, generation) in [
            (
                staged.installation_id.as_str(),
                "foreign-local-owner",
                committed.generation,
            ),
            ("foreign-installation", PRINCIPAL, committed.generation),
            (
                staged.installation_id.as_str(),
                PRINCIPAL,
                staged.generation,
            ),
        ] {
            assert!(ledger
                .weixin_active_route(
                    &staged.instance_id,
                    installation,
                    owner,
                    generation,
                    &fixture.secrets,
                )
                .unwrap()
                .is_none());
        }
        let list = ledger
            .list_weixin_active_routes(&staged.installation_id, PRINCIPAL, 1, &fixture.secrets)
            .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].activation, committed);
        assert!(ledger
            .list_weixin_active_routes(
                &staged.installation_id,
                "foreign-local-owner",
                1,
                &fixture.secrets
            )
            .unwrap()
            .is_empty());
        assert!(ledger
            .channel_endpoint_binding(&staged.instance_id, USER, None, "other-sender@fixture")
            .unwrap()
            .is_none());
        assert!(ledger
            .channel_endpoint_binding(&staged.instance_id, USER, Some("other-thread"), USER)
            .unwrap()
            .is_none());

        let marker = ledger
            .channel_skipped_event(&staged.instance_id, "owner-event")
            .unwrap()
            .unwrap();
        assert_eq!(marker, sender_proof_skip(&current, "owner-event").unwrap());
        assert!(ledger
            .channel_inbox_record(&staged.instance_id, "owner-event")
            .unwrap()
            .is_none());
        assert!(ledger
            .list_weixin_provisioning(&staged.installation_id, PRINCIPAL, 1)
            .unwrap()
            .is_empty());
        assert!(ledger
            .weixin_provisioning(&staged.instance_id, &staged.installation_id, PRINCIPAL)
            .unwrap()
            .is_none());
        let db = fs::read(ledger.path()).unwrap();
        for private in [TOKEN, &challenge] {
            assert!(!db
                .windows(private.len())
                .any(|window| window == private.as_bytes()));
        }

        let disabled = ChannelInstance {
            enabled: false,
            generation: current.generation + 1,
            ..current
        };
        ledger
            .update_channel_instance(committed.generation, &disabled)
            .unwrap();
        assert_eq!(
            fixture.activate(&staged, SESSION).unwrap_err().to_string(),
            "WEIXIN_ACTIVATION_NO_LONGER_CURRENT"
        );
        assert_eq!(
            ledger.channel_instance(&staged.instance_id).unwrap(),
            Some(disabled)
        );
        assert!(ledger
            .weixin_active_route(
                &staged.instance_id,
                &staged.installation_id,
                PRINCIPAL,
                committed.generation,
                &fixture.secrets,
            )
            .unwrap()
            .is_none());
        assert!(ledger
            .list_weixin_active_routes(&staged.installation_id, PRINCIPAL, 1, &fixture.secrets)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn weixin_interrupt_permission_fences_ingress_claim_and_native_dispatch() {
        use crate::channels::contracts::{
            ChannelAction, ConversationKind, InboundEvent, CHANNEL_PROTOCOL_VERSION,
        };
        use crate::channels::{providers::weixin::SendReceipt, weixin_delivery::WeixinDelivery};
        use crate::store::local_runs::channel_records::{ChannelDeliveryState, ChannelIngressItem};
        use crate::store::local_runs::channel_work_queue::ChannelInboxOutcome;
        use crate::store::local_runs::personal_turn_control::{
            PersonalStopClaim, CONTROL_UNAVAILABLE,
        };
        use crate::store::local_runs::personal_turn_control_reply::PersonalTurnReply;
        use crate::store::local_runs::weixin_interrupt_grants::{
            WeixinInterruptGrant, STALE_INTERRUPT_GRANT,
        };

        let fixture = Fixture::new();
        let staged = fixture.instance("interrupt-fixture");
        fixture.stage(&staged).unwrap();
        fixture.verify(&staged);
        fixture.create_chat(&staged, SESSION, PRINCIPAL, "fixture-native-chat");
        let activation = fixture.activate(&staged, SESSION).unwrap();
        let ledger = &fixture.ledger;
        let id = &staged.instance_id;
        let installation = &staged.installation_id;
        let generation = activation.generation;
        let registry = crate::channels::weixin_work::personal_provider_registry().unwrap();
        let lease = ledger
            .acquire_channel_receiver(id, generation, "fixture-worker", 23, 500)
            .unwrap();
        let route = || {
            ledger
                .weixin_active_route(id, installation, PRINCIPAL, generation, &fixture.secrets)
                .unwrap()
                .unwrap()
        };
        let endpoint = route().endpoint;
        let reply_context = fixture
            .secrets
            .put(
                &ledger.channel_instance(id).unwrap().unwrap(),
                &SecretPurpose::SendContext {
                    external_sender_id: USER.into(),
                },
                None,
                "fixture-stop-context",
            )
            .unwrap()
            .handle;
        let prior_principal = ledger
            .channel_principal_binding(id, SENDER_BINDING_ID)
            .unwrap()
            .unwrap();
        let permit = |revision, enabled| {
            ledger.set_weixin_interrupt_grant(
                installation,
                PRINCIPAL,
                id,
                generation,
                revision,
                enabled,
                &fixture.secrets,
            )
        };
        let receive = |event_id: &str, text: &str, now: i64| {
            let cursor = ledger.channel_cursor(id).unwrap();
            let event = InboundEvent {
                protocol_version: CHANNEL_PROTOCOL_VERSION,
                instance_id: id.clone(),
                generation,
                external_event_id: event_id.into(),
                external_conversation_id: USER.into(),
                external_sender_id: USER.into(),
                external_thread_id: None,
                conversation_kind: ConversationKind::Direct,
                text: text.into(),
                attachment_handles: Vec::new(),
            };
            ledger
                .commit_channel_ingress(
                    &lease,
                    cursor.as_ref(),
                    "fixture-stop-cursor",
                    &[ChannelIngressItem::EventWithReplyContext(
                        event,
                        reply_context.clone(),
                    )],
                    now,
                )
                .unwrap();
        };
        let check_deny = |event_id, now| {
            assert_eq!(
                ledger
                    .claim_personal_turn_stop(&registry, &lease, event_id, now)
                    .unwrap_err()
                    .to_string(),
                CONTROL_UNAVAILABLE
            )
        };
        let profile = channel_session_profiles::read_owned_profile(
            ledger,
            &ledger.connection().unwrap(),
            SESSION,
            installation,
            PRINCIPAL,
        )
        .unwrap()
        .unwrap();
        ledger.connection().unwrap().execute(
            "INSERT INTO managed_session_events(session_id,sequence,provider_event_id,observed_at,payload_json)
             VALUES(?1,1,'fixture-start','2026-11-21T00:00:00Z',?2)",
            params![SESSION,serde_json::json!({"event_type":"turn.started","turn_id":"fixture-native-turn",
                "runtime_provider":profile.binding.runtime_provider,
                "provider_session_id":profile.binding.provider_session_id}).to_string()],
        ).unwrap();

        assert_eq!(
            ledger
                .weixin_interrupt_grant(installation, PRINCIPAL, id, generation, &fixture.secrets)
                .unwrap(),
            Some(WeixinInterruptGrant {
                enabled: false,
                revision: 0
            })
        );
        for (other_installation, other_owner, other_gen) in [
            ("foreign-installation", PRINCIPAL, generation),
            (installation.as_str(), "foreign-owner", generation),
            (installation.as_str(), PRINCIPAL, staged.generation),
        ] {
            assert_eq!(
                ledger
                    .set_weixin_interrupt_grant(
                        other_installation,
                        other_owner,
                        id,
                        other_gen,
                        0,
                        true,
                        &fixture.secrets
                    )
                    .unwrap_err()
                    .to_string(),
                STALE_INTERRUPT_GRANT
            );
        }
        receive("query-off", "/turn", 24);
        let initial = ledger
            .issue_personal_turn_ref(&registry, &lease, "query-off", 24)
            .unwrap()
            .unwrap();
        receive("stop-queued", &format!("/stop {initial}"), 25);
        check_deny("stop-queued", 25);
        assert_eq!(
            permit(0, true).unwrap(),
            WeixinInterruptGrant {
                enabled: true,
                revision: 1
            }
        );
        assert_eq!(
            permit(0, false).unwrap_err().to_string(),
            STALE_INTERRUPT_GRANT
        );
        assert_eq!(route().endpoint, endpoint);
        assert_eq!(
            ledger
                .channel_principal_binding(id, SENDER_BINDING_ID)
                .unwrap()
                .unwrap(),
            prior_principal
        );
        check_deny("stop-queued", 26);
        receive("stop-pregrant-ref", &format!("/stop {initial}"), 26);
        check_deny("stop-pregrant-ref", 26);
        receive("query-on", "/turn", 27);
        let reference = ledger
            .issue_personal_turn_ref(&registry, &lease, "query-on", 27)
            .unwrap()
            .unwrap();
        receive("stop-on", &format!("/stop {reference}"), 28);
        assert_eq!(
            ledger
                .admit_channel_event(&registry, id, "stop-on", ChannelAction::Interrupt, 28)
                .unwrap_err()
                .to_string(),
            "CHANNEL_ACTION_DENIED"
        );
        let PersonalStopClaim::Invoke { profile, turn_id } = ledger
            .claim_personal_turn_stop(&registry, &lease, "stop-on", 29)
            .unwrap()
        else {
            panic!("verified stop never claimed");
        };
        let request_id = crate::channels::contracts::inbound_request_id(id, "stop-on").unwrap();
        assert_eq!(
            ledger
                .admit_channel_event(&registry, id, "stop-on", ChannelAction::Interrupt, 29)
                .unwrap_err()
                .to_string(),
            "CHANNEL_ACTION_DENIED"
        );
        assert_eq!(
            ledger
                .revalidate_channel_admission(&request_id, 29)
                .unwrap_err()
                .to_string(),
            "CHANNEL_ACTION_DENIED"
        );
        assert_eq!(
            ledger
                .revalidate_weixin_turn_reply(&request_id, 29)
                .unwrap()
                .action,
            ChannelAction::Interrupt
        );
        ledger
            .freeze_personal_turn_reply(&lease, "stop-on", PersonalTurnReply::Stop, 29)
            .unwrap();
        ledger
            .reserve_personal_turn_reply(&lease, "stop-on", 29)
            .unwrap();
        ledger
            .finish_channel_inbox(&lease, 29, "stop-on", ChannelInboxOutcome::Completed)
            .unwrap();
        let pending = ledger
            .pending_channel_outbox(&lease, 29, 1)
            .unwrap()
            .pop()
            .unwrap();
        let delivery = WeixinDelivery::new(ledger, &fixture.secrets);
        let grant = delivery
            .authorize_direct_reply(&lease, &pending.intent.delivery_id, &request_id, 29)
            .unwrap();
        let sent = delivery
            .send_once_checked(
                &lease,
                &grant,
                || 29,
                |stamp, item| {
                    Ok(ledger
                        .begin_personal_turn_delivery(&lease, item, stamp, false)
                        .unwrap())
                },
                |_| Ok(()),
                |(), request| {
                    assert_eq!(request.text, "停止结果待确认。");
                    Ok(SendReceipt {
                        platform_message_id: Some("fixture-stop-receipt".into()),
                        context_token: None,
                    })
                },
            )
            .unwrap();
        assert_eq!(sent.state, ChannelDeliveryState::Accepted);
        assert_eq!(sent.attempts, 1);
        let guard = ledger
            .guard_personal_turn_stop_dispatch(&lease, "stop-on", &profile, &turn_id, || 29)
            .unwrap();
        let competitor = ledger.connection().unwrap();
        competitor.busy_timeout(std::time::Duration::ZERO).unwrap();
        let blocked = competitor.execute_batch("BEGIN IMMEDIATE").unwrap_err();
        assert!(crate::store::local_runs::is_sqlite_busy(&blocked));
        drop(guard);
        competitor
            .execute_batch("BEGIN IMMEDIATE; ROLLBACK")
            .unwrap();
        assert_eq!(
            permit(1, false).unwrap(),
            WeixinInterruptGrant {
                enabled: false,
                revision: 2
            }
        );
        let mut enqueues = 0;
        if let Ok(_before_enqueue) =
            ledger.guard_personal_turn_stop_dispatch(&lease, "stop-on", &profile, &turn_id, || 30)
        {
            enqueues += 1;
        }
        assert_eq!(enqueues, 0);
        receive("stop-during-revoke", &format!("/stop {reference}"), 30);
        assert_eq!(
            permit(2, true).unwrap(),
            WeixinInterruptGrant {
                enabled: true,
                revision: 3
            }
        );
        check_deny("stop-on", 31);
        check_deny("stop-during-revoke", 31);
        receive("stop-after-new-grant", &format!("/stop {reference}"), 32);
        check_deny("stop-after-new-grant", 32);

        receive("chat-unaffected", "hello", 33);
        ledger
            .admit_channel_event(&registry, id, "chat-unaffected", ChannelAction::Chat, 33)
            .unwrap();
        assert_eq!(route().endpoint, endpoint);
        assert_eq!(
            ledger
                .channel_principal_binding(id, SENDER_BINDING_ID)
                .unwrap()
                .unwrap(),
            prior_principal
        );
    }

    #[test]
    fn activation_requires_proof_owned_chat_and_live_credential() {
        let fixture = Fixture::new();
        let staged = fixture.instance("activation-instance");
        fixture.stage(&staged).unwrap();
        fixture.create_chat(&staged, SESSION, PRINCIPAL, "fixture-native-chat");
        fixture.create_chat(&staged, OTHER_SESSION, "other-owner", "fixture-other-chat");

        assert_eq!(
            fixture.activate(&staged, SESSION).unwrap_err().to_string(),
            "WEIXIN_PROVISIONING_SELF_PROOF_REQUIRED"
        );
        let early_enable = ChannelInstance {
            enabled: true,
            generation: 2,
            ..staged.clone()
        };
        assert!(fixture
            .ledger
            .update_channel_instance(1, &early_enable)
            .unwrap_err()
            .to_string()
            .contains("WEIXIN_PROVISIONING_REQUIRES_ACTIVATION"));
        fixture.verify(&staged);
        assert_eq!(
            fixture
                .activate(&staged, OTHER_SESSION)
                .unwrap_err()
                .to_string(),
            "PERSONAL_CHAT_OWNER_DENIED"
        );
        assert_eq!(
            fixture
                .activate(&staged, "managed:missing")
                .unwrap_err()
                .to_string(),
            "WEIXIN_ACTIVATION_CHAT_ONLY_SESSION_REQUIRED"
        );
        assert!(fixture
            .ledger
            .activate_weixin_provisioning(
                &staged.instance_id,
                "another-installation",
                PRINCIPAL,
                VERIFIED_REVISION,
                SESSION,
                23,
                &fixture.secrets,
            )
            .is_err());
        assert!(fixture
            .ledger
            .activate_weixin_provisioning(
                &staged.instance_id,
                &staged.installation_id,
                PRINCIPAL,
                STAGED_REVISION,
                SESSION,
                23,
                &fixture.secrets,
            )
            .is_err());
        assert_eq!(fixture.secrets.revoke_instance(&staged).unwrap(), 1);
        assert!(fixture.activate(&staged, SESSION).is_err());
        fixture.assert_disabled_without_route(&staged);
    }

    #[test]
    fn failed_final_update_rolls_back_bindings_proof_and_receipt() {
        let fixture = Fixture::new();
        let staged = fixture.instance("activation-instance");
        fixture.stage(&staged).unwrap();
        fixture.verify(&staged);
        fixture.create_chat(&staged, SESSION, PRINCIPAL, "fixture-native-chat");
        let connection = fixture.ledger.connection().unwrap();
        connection.execute_batch(
            "CREATE TRIGGER fixture_fail_final_activation_update BEFORE UPDATE ON channel_instances
             BEGIN SELECT RAISE(ABORT,'FIXTURE_ACTIVATION_UPDATE_FAILURE'); END;",
        ).unwrap();

        assert!(fixture
            .activate(&staged, SESSION)
            .unwrap_err()
            .to_string()
            .contains("FIXTURE_ACTIVATION_UPDATE_FAILURE"));
        fixture.assert_disabled_without_route(&staged);
        let pending = fixture
            .ledger
            .weixin_provisioning(&staged.instance_id, &staged.installation_id, PRINCIPAL)
            .unwrap()
            .unwrap();
        assert!(matches!(
            pending.state,
            WeixinProvisioningState::SenderVerified { .. }
        ));

        connection
            .execute_batch("DROP TRIGGER fixture_fail_final_activation_update;")
            .unwrap();
        assert_eq!(fixture.activate(&staged, SESSION).unwrap().generation, 2);
    }

    #[test]
    fn staged_disconnect_frees_account_and_retries_exact_broker_cleanup() {
        let fixture = Fixture::new();
        let original = fixture.instance("staged-original");
        fixture.stage(&original).unwrap();
        let next = fixture.instance("fresh-qr-attempt");
        assert!(fixture.stage(&next).is_err());

        assert!(fixture
            .ledger
            .disconnect_weixin_provisioning(
                &original.instance_id,
                &original.installation_id,
                "wrong-owner",
                1,
                100,
            )
            .is_err());
        assert!(fixture
            .ledger
            .disconnect_weixin_provisioning(
                &original.instance_id,
                &original.installation_id,
                PRINCIPAL,
                2,
                100,
            )
            .is_err());
        let tombstone = fixture
            .ledger
            .disconnect_weixin_provisioning(
                &original.instance_id,
                &original.installation_id,
                PRINCIPAL,
                1,
                100,
            )
            .unwrap();
        assert_eq!(tombstone.generation, 2);
        assert!(!tombstone.enabled);
        assert!(tombstone.credential_handle.is_none());
        assert!(fixture
            .ledger
            .weixin_provisioning(&original.instance_id, &original.installation_id, PRINCIPAL,)
            .unwrap()
            .is_none());
        assert_eq!(fixture.stage(&next).unwrap().instance, next);

        let reopened = LocalRunLedger::new(fixture.root.join("ledger.sqlite3"));
        assert_eq!(
            reopened
                .disconnect_weixin_provisioning(
                    &original.instance_id,
                    &original.installation_id,
                    PRINCIPAL,
                    1,
                    110,
                )
                .unwrap(),
            tombstone
        );
        assert!(reopened
            .list_weixin_pending_credential_cleanup(&original.installation_id, "wrong-owner", 1,)
            .unwrap()
            .is_empty());
        assert_eq!(
            reopened
                .list_weixin_pending_credential_cleanup(&original.installation_id, PRINCIPAL, 1,)
                .unwrap(),
            vec![tombstone.clone()]
        );
        assert!(reopened
            .complete_weixin_credential_cleanup(
                &tombstone,
                &original.installation_id,
                "wrong-owner",
                110,
            )
            .is_err());
        let mut forged = tombstone.clone();
        forged.external_account_id = "foreign-account".into();
        assert!(reopened
            .complete_weixin_credential_cleanup(&forged, &original.installation_id, PRINCIPAL, 110,)
            .is_err());
        assert_eq!(fixture.secrets.revoke_instance(&tombstone).unwrap(), 1);
        assert!(reopened
            .complete_weixin_credential_cleanup(
                &tombstone,
                &original.installation_id,
                PRINCIPAL,
                110,
            )
            .unwrap());
        assert!(!reopened
            .complete_weixin_credential_cleanup(
                &tombstone,
                &original.installation_id,
                PRINCIPAL,
                111,
            )
            .unwrap());
        assert!(reopened
            .list_weixin_pending_credential_cleanup(&original.installation_id, PRINCIPAL, 1,)
            .unwrap()
            .is_empty());
        assert!(fixture
            .secrets
            .resolve(
                &next,
                &SecretPurpose::AccountToken,
                next.credential_handle.as_deref().unwrap(),
            )
            .is_ok());
    }

    #[test]
    fn active_disconnect_fences_old_receiver_and_preserves_history_with_expired_credential() {
        let fixture = Fixture::new();
        let staged = fixture.instance("first-connection");
        fixture.stage(&staged).unwrap();
        fixture.verify(&staged);
        fixture.create_chat(&staged, SESSION, PRINCIPAL, "first-connection-native");
        let active = fixture.activate(&staged, SESSION).unwrap();
        let lease = fixture
            .ledger
            .acquire_channel_receiver(
                &staged.instance_id,
                active.generation,
                "old-worker",
                100,
                30,
            )
            .unwrap();
        let frozen_reply = channel_records::ChannelDeliveryIntent {
            delivery_id: "fixture-inflight-reply".into(),
            client_message_id: "fixture-inflight-client-id".into(),
            source_event_id: "fixture-inflight-source".into(),
            part_index: 0,
            instance_generation: active.generation,
            target: crate::channels::contracts::ReplyTarget {
                instance_id: active.instance_id.clone(),
                external_conversation_id: USER.into(),
                external_thread_id: None,
                external_recipient_id: USER.into(),
            },
            text: "fixture reply".into(),
            attachment_handles: vec![],
            sealed_context_handle: None,
        };
        fixture
            .ledger
            .reserve_channel_delivery(&frozen_reply)
            .unwrap();
        let claimed = fixture
            .ledger
            .begin_channel_delivery(&lease, 101, &frozen_reply.delivery_id, 0)
            .unwrap();
        assert_eq!(fixture.secrets.revoke_instance(&staged).unwrap(), 1);
        assert!(fixture
            .ledger
            .list_weixin_active_routes(&staged.installation_id, PRINCIPAL, 1, &fixture.secrets,)
            .unwrap()
            .is_empty());
        let explicit_activation_error = fixture.activate(&staged, SESSION).unwrap_err();
        assert!(matches!(
            explicit_activation_error.downcast_ref::<SecretError>(),
            Some(SecretError::HandleRevoked)
        ));
        assert_eq!(
            fixture
                .ledger
                .list_weixin_configured(&staged.installation_id, PRINCIPAL, 1,)
                .unwrap(),
            vec![active.clone()]
        );

        let disconnected = fixture
            .ledger
            .disconnect_weixin_provisioning(
                &active.instance_id,
                &staged.installation_id,
                PRINCIPAL,
                active.generation,
                110,
            )
            .unwrap();
        assert_eq!(disconnected.generation, active.generation + 1);
        assert!(fixture
            .ledger
            .renew_channel_receiver(&lease, 111, 30)
            .is_err());
        assert!(fixture
            .ledger
            .begin_channel_delivery(&lease, 111, &frozen_reply.delivery_id, claimed.attempts,)
            .is_err());
        let acknowledged = channel_records::ChannelDeliveryOutcome::Accepted {
            receipt_id: Some("fixture-platform-receipt".into()),
        };
        assert!(fixture
            .ledger
            .finish_channel_delivery(
                &frozen_reply.delivery_id,
                claimed.attempts + 1,
                &acknowledged,
                111,
            )
            .is_err());
        let settled = fixture
            .ledger
            .finish_channel_delivery(
                &frozen_reply.delivery_id,
                claimed.attempts,
                &acknowledged,
                111,
            )
            .unwrap();
        assert_eq!(
            settled.platform_receipt_id.as_deref(),
            Some("fixture-platform-receipt")
        );
        assert_eq!(settled.intent, frozen_reply);
        assert!(fixture
            .ledger
            .finish_channel_delivery(
                &frozen_reply.delivery_id,
                claimed.attempts,
                &acknowledged,
                111
            )
            .is_err());
        assert!(fixture
            .ledger
            .list_weixin_configured(&staged.installation_id, PRINCIPAL, 1,)
            .unwrap()
            .is_empty());
        let revoked_grant = fixture
            .ledger
            .channel_principal_binding(&active.instance_id, SENDER_BINDING_ID)
            .unwrap()
            .unwrap();
        assert!(revoked_grant.revoked);
        assert_eq!(revoked_grant.revision, FIRST_BINDING_REVISION + 1);
        assert_eq!(
            fixture
                .ledger
                .channel_endpoint_binding(&active.instance_id, USER, None, USER,)
                .unwrap()
                .unwrap()
                .managed_session_id,
            SESSION
        );
        assert!(fixture
            .ledger
            .personal_chat_session_profile(SESSION, &staged.installation_id, PRINCIPAL,)
            .unwrap()
            .is_some());

        let mut forbidden_reactivation = disconnected.clone();
        forbidden_reactivation.enabled = true;
        forbidden_reactivation.generation += 1;
        assert!(fixture
            .ledger
            .update_channel_instance(disconnected.generation, &forbidden_reactivation,)
            .is_err());
        let fresh = fixture.instance("next-connection");
        fixture.stage(&fresh).unwrap();
        fixture.verify(&fresh);
        fixture.create_chat(&fresh, OTHER_SESSION, PRINCIPAL, "next-connection-native");
        let second = fixture.activate(&fresh, OTHER_SESSION).unwrap();
        let next_lease = fixture
            .ledger
            .acquire_channel_receiver(&fresh.instance_id, second.generation, "new-worker", 111, 30)
            .unwrap();
        assert!(next_lease.fence > lease.fence);
        assert_eq!(
            fixture
                .ledger
                .list_weixin_configured(&staged.installation_id, PRINCIPAL, 1,)
                .unwrap(),
            vec![second]
        );
    }

    #[test]
    fn disconnect_rolls_back_grant_and_lease_if_update_fails() {
        let fixture = Fixture::new();
        let staged = fixture.instance("rollback-connection");
        fixture.stage(&staged).unwrap();
        fixture.verify(&staged);
        fixture.create_chat(&staged, SESSION, PRINCIPAL, "rollback-native");
        let active = fixture.activate(&staged, SESSION).unwrap();
        let lease = fixture
            .ledger
            .acquire_channel_receiver(
                &staged.instance_id,
                active.generation,
                "old-worker",
                100,
                30,
            )
            .unwrap();
        fixture
            .ledger
            .connection()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER force_weixin_disconnect_failure BEFORE UPDATE ON channel_instances
             BEGIN SELECT RAISE(ABORT,'FIXTURE_DISCONNECT_UPDATE_FAILURE'); END;",
            )
            .unwrap();

        assert!(fixture
            .ledger
            .disconnect_weixin_provisioning(
                &active.instance_id,
                &staged.installation_id,
                PRINCIPAL,
                active.generation,
                110,
            )
            .unwrap_err()
            .to_string()
            .contains("FIXTURE_DISCONNECT_UPDATE_FAILURE"));
        assert!(fixture
            .ledger
            .list_weixin_pending_credential_cleanup(&staged.installation_id, PRINCIPAL, 1,)
            .unwrap()
            .is_empty());
        assert_eq!(
            fixture
                .ledger
                .list_weixin_configured(&staged.installation_id, PRINCIPAL, 1,)
                .unwrap(),
            vec![active]
        );
        let grant = fixture
            .ledger
            .channel_principal_binding(&staged.instance_id, SENDER_BINDING_ID)
            .unwrap()
            .unwrap();
        assert!(!grant.revoked);
        assert_eq!(grant.revision, FIRST_BINDING_REVISION);
        assert!(fixture
            .ledger
            .renew_channel_receiver(&lease, 111, 30)
            .is_ok());
    }
}
