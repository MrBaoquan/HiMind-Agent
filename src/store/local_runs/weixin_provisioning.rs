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
            require_chat_only_session(
                self,
                &transaction,
                &managed_session_id,
                installation_id,
                local_principal_id,
            )?;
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

fn read_live_activation(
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
    require_chat_only_session(
        ledger,
        connection,
        &managed_session_id,
        installation_id,
        local_principal_id,
    )?;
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
    use crate::store::local_runs::channel_session_profiles::PersonalChatCreateIntent;
    use std::{fs, path::PathBuf};

    const PRINCIPAL: &str = "local-owner";
    const SESSION: &str = "managed:10000000-0000-4000-8000-000000000001";
    const OTHER_SESSION: &str = "managed:10000000-0000-4000-8000-000000000002";
    const USER: &str = "qr-user@fixture";
    const TOKEN: &str = "fixture-account-token-never-stored-in-sqlite";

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
            let intent = PersonalChatCreateIntent {
                managed_session_id: session_id.into(),
                installation_id: instance.installation_id.clone(),
                local_principal_id: owner.into(),
                policy_version: 1,
                policy_sha256: "c".repeat(64),
                create_binding:
                    crate::store::local_runs::channel_session_profiles::test_personal_chat_binding(),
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
            )
            .is_err());
        let settled = fixture
            .ledger
            .finish_channel_delivery(&frozen_reply.delivery_id, claimed.attempts, &acknowledged)
            .unwrap();
        assert_eq!(
            settled.platform_receipt_id.as_deref(),
            Some("fixture-platform-receipt")
        );
        assert_eq!(settled.intent, frozen_reply);
        assert!(fixture
            .ledger
            .finish_channel_delivery(&frozen_reply.delivery_id, claimed.attempts, &acknowledged,)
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
