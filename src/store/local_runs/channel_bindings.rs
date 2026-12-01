//! Host-owned identity/endpoint bindings and immutable inbound admission snapshots.
//!
//! These APIs are internal storage primitives, not provider-callable capabilities.
//! A recovered admission is a fact, not permission to execute: the dispatcher must
//! revalidate current instance/principal policy and invoke the CapabilityGateway.
use super::LocalRunLedger;
use crate::channels::{
    admission,
    contracts::{
        inbound_request_id, require_identifier, validate_realm, AdmittedRequest, ChannelAction,
        ChannelInstance, ChannelRealm, EndpointBinding, InboundEvent, PrincipalBinding,
    },
    registry::ProviderRegistry,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::error::Error;

type StoreResult<T> = Result<T, Box<dyn Error>>;

/// Called by the parent ledger's formal migration, in the same schema transaction.
pub(super) fn migrate(connection: &Connection) -> StoreResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_principal_bindings(
            instance_id TEXT NOT NULL REFERENCES channel_instances(instance_id),
            binding_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK(revision>0),
            record_json TEXT NOT NULL,
            PRIMARY KEY(instance_id,binding_id)
         );
         CREATE TABLE IF NOT EXISTS channel_endpoint_bindings(
            instance_id TEXT NOT NULL,
            external_conversation_id TEXT NOT NULL,
            external_thread_id TEXT NOT NULL DEFAULT '',
            external_sender_id TEXT NOT NULL,
            principal_binding_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK(revision>0),
            managed_session_id TEXT NOT NULL REFERENCES managed_sessions(session_id),
            ownership_audit_ref TEXT NOT NULL,
            record_json TEXT NOT NULL,
            PRIMARY KEY(instance_id,external_conversation_id,external_thread_id,external_sender_id),
            FOREIGN KEY(instance_id,principal_binding_id)
                REFERENCES channel_principal_bindings(instance_id,binding_id)
         );
         CREATE INDEX IF NOT EXISTS idx_channel_endpoint_session
            ON channel_endpoint_bindings(managed_session_id);
         CREATE TABLE IF NOT EXISTS channel_admissions(
            request_id TEXT PRIMARY KEY,
            instance_id TEXT NOT NULL,
            external_event_id TEXT NOT NULL,
            principal_binding_id TEXT NOT NULL,
            managed_session_id TEXT NOT NULL REFERENCES managed_sessions(session_id),
            admitted_at INTEGER NOT NULL CHECK(admitted_at>=0),
            record_json TEXT NOT NULL,
            UNIQUE(instance_id,external_event_id),
            FOREIGN KEY(instance_id,principal_binding_id)
                REFERENCES channel_principal_bindings(instance_id,binding_id),
            FOREIGN KEY(instance_id,external_event_id)
                REFERENCES channel_inbox(instance_id,external_event_id)
         );
         CREATE INDEX IF NOT EXISTS idx_channel_admission_session
            ON channel_admissions(managed_session_id);",
    )?;
    Ok(())
}

/// Carrier for an ownership decision already verified by a trusted host operation.
/// It deliberately has private fields and no Serialize/Deserialize implementation.
///
/// `managed_sessions` has no principal-owner column. Checking that a session and
/// its workspace exist cannot establish ownership. Before constructing this value,
/// an authenticated local desktop/Gateway operation must verify that this exact
/// principal created the session or explicitly authorized resuming it, and retain
/// the operation's audit record. This constructor only captures that precondition;
/// it does not perform the authorization. Adapters and remote inputs must never
/// construct it from asserted sender/principal strings. No public API is enabled
/// by this storage module; the future host binding flow must close this boundary.
#[derive(Debug)]
pub(crate) struct TrustedChannelSessionOwnership {
    instance_id: String,
    instance_generation: u64,
    principal_binding_id: String,
    principal_binding_revision: u64,
    local_principal_id: String,
    delegated_user_id: Option<String>,
    realm: ChannelRealm,
    managed_session_id: String,
    workspace_ref: Option<String>,
    operation_audit_ref: String,
}

impl TrustedChannelSessionOwnership {
    /// PRECONDITION: the trusted host has completed the ownership operation
    /// described on this type; this function only validates/captures its inputs.
    pub(crate) fn from_verified_host_operation(
        instance: &ChannelInstance,
        principal: &PrincipalBinding,
        endpoint: &EndpointBinding,
        operation_audit_ref: &str,
    ) -> StoreResult<Self> {
        validate_principal_shape(principal)?;
        validate_endpoint_shape(endpoint)?;
        validate_audit_ref(operation_audit_ref)?;
        if instance.instance_id != principal.instance_id
            || instance.instance_id != endpoint.instance_id
            || instance.generation == 0
            || instance.realm != principal.realm
            || instance.realm != endpoint.realm
            || endpoint.principal_binding_id != principal.binding_id
            || endpoint.principal_binding_revision != principal.revision
            || endpoint.external_sender_id != principal.external_sender_id
        {
            return Err(invalid("CHANNEL_SESSION_OWNERSHIP_MISMATCH"));
        }
        Ok(Self {
            instance_id: instance.instance_id.clone(),
            instance_generation: instance.generation,
            principal_binding_id: principal.binding_id.clone(),
            principal_binding_revision: principal.revision,
            local_principal_id: principal.local_principal_id.clone(),
            delegated_user_id: principal.delegated_user_id.clone(),
            realm: principal.realm.clone(),
            managed_session_id: endpoint.managed_session_id.clone(),
            workspace_ref: endpoint.workspace_ref.clone(),
            operation_audit_ref: operation_audit_ref.into(),
        })
    }
}

impl LocalRunLedger {
    /// Recheck the current instance and sender grants plus the frozen managed
    /// session scope immediately before dispatch. Endpoint edits never redirect
    /// the old request, and moved workspaces invalidate its old snapshot.
    pub(crate) fn revalidate_channel_admission(
        &self,
        request_id: &str,
        now: i64,
    ) -> StoreResult<AdmittedRequest> {
        revalidate_channel_admission_on(&self.connection()?, request_id, now)
    }

    /// Initial writes require None/revision 1. Updates require the exact prior
    /// revision and advance once; sender/principal/realm identity is immutable.
    pub(crate) fn put_channel_principal_binding(
        &self,
        binding: &PrincipalBinding,
        expected_revision: Option<u64>,
    ) -> StoreResult<()> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        write_principal_binding(&transaction, binding, expected_revision)?;
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn channel_principal_binding(
        &self,
        instance_id: &str,
        binding_id: &str,
    ) -> StoreResult<Option<PrincipalBinding>> {
        identifier("INSTANCE_ID", instance_id)?;
        identifier("BINDING_ID", binding_id)?;
        read_principal(&self.connection()?, instance_id, binding_id)
    }

    /// Internal host operation only. A first binding requires trusted ownership
    /// proof even when the session's workspace matches. Workspace/session switches
    /// require a new CAS revision and exact proof for the newly selected target.
    pub(crate) fn put_channel_endpoint_binding(
        &self,
        binding: &EndpointBinding,
        expected_revision: Option<u64>,
        ownership: &TrustedChannelSessionOwnership,
    ) -> StoreResult<()> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let instance = required_instance(&transaction, &binding.instance_id)?;
        write_endpoint_binding(
            &transaction,
            &instance,
            binding,
            expected_revision,
            ownership,
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn channel_endpoint_binding(
        &self,
        instance_id: &str,
        conversation_id: &str,
        thread_id: Option<&str>,
        sender_id: &str,
    ) -> StoreResult<Option<EndpointBinding>> {
        validate_endpoint_key(instance_id, conversation_id, thread_id, sender_id)?;
        read_endpoint(
            &self.connection()?,
            instance_id,
            conversation_id,
            thread_id,
            sender_id,
        )
    }

    /// Atomically snapshots the raw inbox event and current host bindings.
    /// `true` means a new snapshot, `false` means immutable recovery of the old
    /// snapshot. A repeat may already be revoked/stale: neither return authorizes
    /// execution or delivery, which must revalidate and pass through the Gateway.
    pub(crate) fn admit_channel_event(
        &self,
        registry: &ProviderRegistry,
        instance_id: &str,
        event_id: &str,
        action: ChannelAction,
        now: i64,
    ) -> StoreResult<(bool, AdmittedRequest)> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result =
            admit_channel_event_on(&transaction, registry, instance_id, event_id, action, now)?;
        transaction.commit()?;
        Ok(result)
    }

    /// Recovery only. The returned historical fact is not current authorization.
    pub(crate) fn channel_admission(
        &self,
        request_id: &str,
    ) -> StoreResult<Option<AdmittedRequest>> {
        identifier("REQUEST_ID", request_id)?;
        read_admission(&self.connection()?, request_id)
    }
}

pub(super) fn revalidate_channel_admission_on(
    connection: &Connection,
    request_id: &str,
    now: i64,
) -> StoreResult<AdmittedRequest> {
    revalidate_on(connection, request_id, now, None)
}

pub(super) fn revalidate_weixin_mission_answer_on(
    connection: &Connection,
    request_id: &str,
    now: i64,
) -> StoreResult<AdmittedRequest> {
    revalidate_on(connection, request_id, now, Some(ChannelAction::Respond))
}

pub(super) fn revalidate_weixin_turn_stop_on(
    connection: &Connection,
    request_id: &str,
    now: i64,
) -> StoreResult<AdmittedRequest> {
    revalidate_on(connection, request_id, now, Some(ChannelAction::Interrupt))
}

fn revalidate_on(
    connection: &Connection,
    request_id: &str,
    now: i64,
    weixin_control_action: Option<ChannelAction>,
) -> StoreResult<AdmittedRequest> {
    identifier("REQUEST_ID", request_id)?;
    if now < 0 {
        return Err(invalid("CHANNEL_ADMISSION_TIME_INVALID"));
    }
    let request = read_admission(connection, request_id)?
        .ok_or_else(|| invalid("CHANNEL_ADMISSION_NOT_FOUND"))?;
    let instance = required_instance(connection, &request.instance_id)?;
    let mut principal = read_principal(
        connection,
        &request.instance_id,
        &request.principal_binding_id,
    )?
    .ok_or_else(|| invalid("CHANNEL_PRINCIPAL_BINDING_NOT_FOUND"))?;
    if instance.provider_id == "weixin"
        && matches!(
            request.action,
            ChannelAction::Respond | ChannelAction::Interrupt
        )
    {
        if weixin_control_action != Some(request.action) {
            return Err(invalid("CHANNEL_ACTION_DENIED"));
        }
        let target = &request.reply_target;
        let endpoint = read_endpoint(
            connection,
            &instance.instance_id,
            &target.external_conversation_id,
            target.external_thread_id.as_deref(),
            &target.external_recipient_id,
        )?
        .ok_or_else(|| invalid("CHANNEL_ENDPOINT_BINDING_NOT_FOUND"))?;
        validate_endpoint_records(&endpoint, &instance, &principal)?;
        if endpoint.revision != request.endpoint_revision
            || endpoint.managed_session_id != request.managed_session_id
            || endpoint.workspace_ref != request.workspace_ref
        {
            return Err(invalid("CHANNEL_ADMISSION_STALE"));
        }
        authorize_weixin_control(
            connection,
            request.action,
            &instance,
            &mut principal,
            &endpoint,
            request_id,
        )?;
    }
    admission::revalidate(&request, &instance, &principal, now).map_err(std::io::Error::other)?;
    validate_session_workspace(
        connection,
        &request.managed_session_id,
        request.workspace_ref.as_deref(),
    )?;
    Ok(request)
}

pub(super) fn admit_channel_event_on(
    transaction: &Connection,
    registry: &ProviderRegistry,
    instance_id: &str,
    event_id: &str,
    action: ChannelAction,
    now: i64,
) -> StoreResult<(bool, AdmittedRequest)> {
    admit_event_on(
        transaction,
        registry,
        instance_id,
        event_id,
        action,
        now,
        None,
    )
}

pub(super) fn admit_weixin_mission_answer_on(
    transaction: &rusqlite::Transaction<'_>,
    registry: &ProviderRegistry,
    instance_id: &str,
    event_id: &str,
    now: i64,
) -> StoreResult<(bool, AdmittedRequest)> {
    admit_event_on(
        transaction,
        registry,
        instance_id,
        event_id,
        ChannelAction::Respond,
        now,
        Some(ChannelAction::Respond),
    )
}

pub(super) fn admit_weixin_turn_stop_on(
    transaction: &rusqlite::Transaction<'_>,
    registry: &ProviderRegistry,
    instance_id: &str,
    event_id: &str,
    now: i64,
) -> StoreResult<(bool, AdmittedRequest)> {
    admit_event_on(
        transaction,
        registry,
        instance_id,
        event_id,
        ChannelAction::Interrupt,
        now,
        Some(ChannelAction::Interrupt),
    )
}

fn admit_event_on(
    transaction: &Connection,
    registry: &ProviderRegistry,
    instance_id: &str,
    event_id: &str,
    action: ChannelAction,
    now: i64,
    weixin_control_action: Option<ChannelAction>,
) -> StoreResult<(bool, AdmittedRequest)> {
    identifier("INSTANCE_ID", instance_id)?;
    identifier("EVENT_ID", event_id)?;
    if now < 0 {
        return Err(invalid("CHANNEL_ADMISSION_TIME_INVALID"));
    }
    let (request_id,event_json): (String,String) = transaction.query_row(
        "SELECT request_id,event_json FROM channel_inbox WHERE instance_id=?1 AND external_event_id=?2",
        params![instance_id,event_id], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?.ok_or_else(|| invalid("CHANNEL_INBOX_EVENT_NOT_FOUND"))?;
    if request_id != inbound_request_id(instance_id, event_id).map_err(std::io::Error::other)? {
        return Err(invalid("CHANNEL_INBOX_REQUEST_ID_MISMATCH"));
    }
    if let Some(prior) = read_admission(transaction, &request_id)? {
        if prior.provider_id == "weixin"
            && matches!(action, ChannelAction::Respond | ChannelAction::Interrupt)
            && weixin_control_action != Some(action)
        {
            return Err(invalid("CHANNEL_ACTION_DENIED"));
        }
        if prior.instance_id != instance_id
            || prior.external_event_id != event_id
            || prior.action != action
        {
            return Err(invalid("CHANNEL_ADMISSION_CONFLICT"));
        }
        return Ok((false, prior));
    }
    let event: InboundEvent = serde_json::from_str(&event_json)?;
    if event.instance_id != instance_id || event.external_event_id != event_id {
        return Err(invalid("CHANNEL_INBOX_EVENT_ID_MISMATCH"));
    }
    let instance = required_instance(transaction, instance_id)?;
    let provider = registry
        .get(&instance.provider_id)
        .ok_or_else(|| invalid("CHANNEL_PROVIDER_NOT_REGISTERED"))?;
    let endpoint = read_endpoint(
        transaction,
        instance_id,
        &event.external_conversation_id,
        event.external_thread_id.as_deref(),
        &event.external_sender_id,
    )?
    .ok_or_else(|| invalid("CHANNEL_ENDPOINT_BINDING_NOT_FOUND"))?;
    let mut principal = read_principal(transaction, instance_id, &endpoint.principal_binding_id)?
        .ok_or_else(|| invalid("CHANNEL_PRINCIPAL_BINDING_NOT_FOUND"))?;
    validate_endpoint_records(&endpoint, &instance, &principal)?;
    validate_session_workspace(
        transaction,
        &endpoint.managed_session_id,
        endpoint.workspace_ref.as_deref(),
    )?;
    if instance.provider_id == "weixin"
        && matches!(action, ChannelAction::Respond | ChannelAction::Interrupt)
    {
        if weixin_control_action != Some(action) {
            return Err(invalid("CHANNEL_ACTION_DENIED"));
        }
        authorize_weixin_control(
            transaction,
            action,
            &instance,
            &mut principal,
            &endpoint,
            &request_id,
        )?;
    }
    // Never rewrite an old raw event with the new instance generation.
    let request = admission::admit(
        &request_id,
        &event,
        provider,
        &instance,
        &principal,
        &endpoint,
        action,
        now,
    )
    .map_err(std::io::Error::other)?;
    transaction.execute(
        "INSERT INTO channel_admissions(request_id,instance_id,external_event_id,
            principal_binding_id,managed_session_id,admitted_at,record_json)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            request_id,
            instance_id,
            event_id,
            request.principal_binding_id,
            request.managed_session_id,
            now,
            serde_json::to_string(&request)?
        ],
    )?;
    Ok((true, request))
}

fn authorize_weixin_control(
    cx: &Connection,
    action: ChannelAction,
    instance: &ChannelInstance,
    principal: &mut PrincipalBinding,
    endpoint: &EndpointBinding,
    request_id: &str,
) -> StoreResult<()> {
    match action {
        ChannelAction::Interrupt => super::weixin_interrupt_grants::authorize_event(
            cx, instance, principal, endpoint, request_id,
        ),
        ChannelAction::Respond => super::weixin_respond_grants::authorize_event(
            cx, instance, principal, endpoint, request_id,
        ),
        _ => Err(invalid("CHANNEL_ACTION_DENIED")),
    }
}

pub(super) fn write_principal_binding(
    connection: &Connection,
    binding: &PrincipalBinding,
    expected_revision: Option<u64>,
) -> StoreResult<()> {
    validate_principal_shape(binding)?;
    let instance = required_instance(connection, &binding.instance_id)?;
    if instance.realm != binding.realm {
        return Err(invalid("CHANNEL_BINDING_REALM_MISMATCH"));
    }
    let prior = read_principal(connection, &binding.instance_id, &binding.binding_id)?;
    check_revision(
        prior.as_ref().map(|value| value.revision),
        expected_revision,
        binding.revision,
    )?;
    if let Some(prior) = &prior {
        if prior.instance_id != binding.instance_id
            || prior.binding_id != binding.binding_id
            || prior.external_sender_id != binding.external_sender_id
            || prior.local_principal_id != binding.local_principal_id
            || prior.delegated_user_id != binding.delegated_user_id
            || prior.realm != binding.realm
        {
            return Err(invalid("CHANNEL_BINDING_IDENTITY_IMMUTABLE"));
        }
    }
    connection.execute(
        "INSERT INTO channel_principal_bindings(instance_id,binding_id,revision,record_json)
         VALUES(?1,?2,?3,?4)
         ON CONFLICT(instance_id,binding_id) DO UPDATE SET
            revision=excluded.revision,record_json=excluded.record_json",
        params![
            binding.instance_id,
            binding.binding_id,
            binding.revision,
            serde_json::to_string(binding)?
        ],
    )?;
    Ok(())
}

pub(super) fn write_endpoint_binding(
    connection: &Connection,
    instance: &ChannelInstance,
    binding: &EndpointBinding,
    expected_revision: Option<u64>,
    ownership: &TrustedChannelSessionOwnership,
) -> StoreResult<()> {
    validate_endpoint_shape(binding)?;
    let principal = read_principal(
        connection,
        &binding.instance_id,
        &binding.principal_binding_id,
    )?
    .ok_or_else(|| invalid("CHANNEL_PRINCIPAL_BINDING_NOT_FOUND"))?;
    validate_endpoint_records(binding, instance, &principal)?;
    validate_ownership(ownership, binding, instance, &principal)?;
    validate_session_workspace(
        connection,
        &binding.managed_session_id,
        binding.workspace_ref.as_deref(),
    )?;
    let prior = read_endpoint(
        connection,
        &binding.instance_id,
        &binding.external_conversation_id,
        binding.external_thread_id.as_deref(),
        &binding.external_sender_id,
    )?;
    check_revision(
        prior.as_ref().map(|value| value.revision),
        expected_revision,
        binding.revision,
    )?;
    if let Some(prior) = &prior {
        if prior.principal_binding_id != binding.principal_binding_id
            || prior.realm != binding.realm
        {
            return Err(invalid("CHANNEL_ENDPOINT_IDENTITY_IMMUTABLE"));
        }
    }
    // Existing associations provide an additional deny rule, never the proof
    // for first ownership. Do not guess a session is reusable by a new sender.
    let conflicting_owner: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM channel_endpoint_bindings
         WHERE managed_session_id=?1 AND (instance_id<>?2 OR principal_binding_id<>?3)
         UNION ALL SELECT 1 FROM channel_admissions
         WHERE managed_session_id=?1 AND (instance_id<>?2 OR principal_binding_id<>?3))",
        params![
            binding.managed_session_id,
            binding.instance_id,
            binding.principal_binding_id
        ],
        |row| row.get(0),
    )?;
    if conflicting_owner {
        return Err(invalid("CHANNEL_SESSION_ALREADY_BOUND_TO_OTHER_PRINCIPAL"));
    }
    connection.execute(
        "INSERT INTO channel_endpoint_bindings(
            instance_id,external_conversation_id,external_thread_id,external_sender_id,
            principal_binding_id,revision,managed_session_id,ownership_audit_ref,record_json)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
         ON CONFLICT(instance_id,external_conversation_id,external_thread_id,external_sender_id)
         DO UPDATE SET principal_binding_id=excluded.principal_binding_id,
            revision=excluded.revision,managed_session_id=excluded.managed_session_id,
            ownership_audit_ref=excluded.ownership_audit_ref,record_json=excluded.record_json",
        params![
            binding.instance_id,
            binding.external_conversation_id,
            binding.external_thread_id.as_deref().unwrap_or_default(),
            binding.external_sender_id,
            binding.principal_binding_id,
            binding.revision,
            binding.managed_session_id,
            ownership.operation_audit_ref,
            serde_json::to_string(binding)?
        ],
    )?;
    Ok(())
}

pub(super) fn read_principal(
    connection: &Connection,
    instance_id: &str,
    binding_id: &str,
) -> StoreResult<Option<PrincipalBinding>> {
    let row: Option<(u64,String)> = connection.query_row(
        "SELECT revision,record_json FROM channel_principal_bindings WHERE instance_id=?1 AND binding_id=?2",
        params![instance_id,binding_id], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    row.map(|(revision, json)| {
        let binding: PrincipalBinding = serde_json::from_str(&json)?;
        if binding.instance_id != instance_id
            || binding.binding_id != binding_id
            || binding.revision != revision
        {
            return Err(invalid("CHANNEL_PRINCIPAL_RECORD_INVALID"));
        }
        Ok(binding)
    })
    .transpose()
}

pub(super) fn read_endpoint(
    connection: &Connection,
    instance_id: &str,
    conversation_id: &str,
    thread_id: Option<&str>,
    sender_id: &str,
) -> StoreResult<Option<EndpointBinding>> {
    let row: Option<(u64,String,String,String)> = connection.query_row(
        "SELECT revision,principal_binding_id,managed_session_id,record_json FROM channel_endpoint_bindings
         WHERE instance_id=?1 AND external_conversation_id=?2 AND external_thread_id=?3 AND external_sender_id=?4",
        params![instance_id,conversation_id,thread_id.unwrap_or_default(),sender_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
    ).optional()?;
    row.map(|(revision, principal, session, json)| {
        let binding: EndpointBinding = serde_json::from_str(&json)?;
        if binding.instance_id != instance_id
            || binding.external_conversation_id != conversation_id
            || binding.external_thread_id.as_deref() != thread_id
            || binding.external_sender_id != sender_id
            || binding.revision != revision
            || binding.principal_binding_id != principal
            || binding.managed_session_id != session
        {
            return Err(invalid("CHANNEL_ENDPOINT_RECORD_INVALID"));
        }
        Ok(binding)
    })
    .transpose()
}

pub(super) fn read_admission(
    connection: &Connection,
    request_id: &str,
) -> StoreResult<Option<AdmittedRequest>> {
    let row: Option<(String,String,String,String,String)> = connection.query_row(
        "SELECT instance_id,external_event_id,principal_binding_id,managed_session_id,record_json
         FROM channel_admissions WHERE request_id=?1",
        params![request_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
    ).optional()?;
    row.map(|(instance_id, event_id, principal_id, session_id, json)| {
        let request: AdmittedRequest = serde_json::from_str(&json)?;
        if request.request_id != request_id
            || request.instance_id != instance_id
            || request.external_event_id != event_id
            || request.principal_binding_id != principal_id
            || request.managed_session_id != session_id
        {
            return Err(invalid("CHANNEL_ADMISSION_RECORD_INVALID"));
        }
        Ok(request)
    })
    .transpose()
}

pub(super) fn required_instance(
    connection: &Connection,
    instance_id: &str,
) -> StoreResult<ChannelInstance> {
    let (provider_id,account_id,generation,json): (String,String,u64,String)=connection.query_row(
        "SELECT provider_id,external_account_id,generation,record_json FROM channel_instances WHERE instance_id=?1",
        params![instance_id],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
    ).optional()?.ok_or_else(|| invalid("CHANNEL_INSTANCE_NOT_FOUND"))?;
    let instance: ChannelInstance = serde_json::from_str(&json)?;
    if instance.instance_id != instance_id
        || instance.provider_id != provider_id
        || instance.external_account_id != account_id
        || instance.generation != generation
    {
        return Err(invalid("CHANNEL_INSTANCE_RECORD_INVALID"));
    }
    Ok(instance)
}

fn validate_principal_shape(binding: &PrincipalBinding) -> StoreResult<()> {
    for (field, value) in [
        ("BINDING_ID", &binding.binding_id),
        ("INSTANCE_ID", &binding.instance_id),
        ("SENDER_ID", &binding.external_sender_id),
        ("LOCAL_PRINCIPAL_ID", &binding.local_principal_id),
    ] {
        identifier(field, value)?;
    }
    validate_realm(&binding.realm).map_err(std::io::Error::other)?;
    positive_revision(binding.revision)?;
    match &binding.realm {
        ChannelRealm::Personal if binding.delegated_user_id.is_some() => {
            return Err(invalid("CHANNEL_PERSONAL_DELEGATION_DENIED"))
        }
        ChannelRealm::Organization { .. } => identifier(
            "DELEGATED_USER_ID",
            binding.delegated_user_id.as_deref().unwrap_or_default(),
        )?,
        _ => {}
    }
    if binding.expires_at.is_some_and(|value| value < 0)
        || binding.permitted_workspaces.len() > 256
        || binding.allowed_actions.len() > 7
    {
        return Err(invalid("CHANNEL_PRINCIPAL_POLICY_INVALID"));
    }
    for (index, workspace) in binding.permitted_workspaces.iter().enumerate() {
        identifier("WORKSPACE_REF", workspace)?;
        if binding.permitted_workspaces[..index].contains(workspace) {
            return Err(invalid("CHANNEL_WORKSPACE_DUPLICATE"));
        }
    }
    for (index, action) in binding.allowed_actions.iter().enumerate() {
        if binding.allowed_actions[..index].contains(action) {
            return Err(invalid("CHANNEL_ACTION_DUPLICATE"));
        }
    }
    Ok(())
}

fn validate_endpoint_key(
    instance: &str,
    conversation: &str,
    thread: Option<&str>,
    sender: &str,
) -> StoreResult<()> {
    for (field, value) in [
        ("INSTANCE_ID", instance),
        ("CONVERSATION_ID", conversation),
        ("SENDER_ID", sender),
    ] {
        identifier(field, value)?;
    }
    if let Some(thread) = thread {
        identifier("THREAD_ID", thread)?;
    }
    Ok(())
}

fn validate_endpoint_shape(binding: &EndpointBinding) -> StoreResult<()> {
    validate_endpoint_key(
        &binding.instance_id,
        &binding.external_conversation_id,
        binding.external_thread_id.as_deref(),
        &binding.external_sender_id,
    )?;
    identifier("BINDING_ID", &binding.principal_binding_id)?;
    identifier("SESSION_ID", &binding.managed_session_id)?;
    if !binding.managed_session_id.starts_with("managed:") {
        return Err(invalid("CHANNEL_MANAGED_SESSION_REQUIRED"));
    }
    if let Some(workspace) = &binding.workspace_ref {
        identifier("WORKSPACE_REF", workspace)?;
    }
    validate_realm(&binding.realm).map_err(std::io::Error::other)?;
    positive_revision(binding.revision)?;
    positive_revision(binding.principal_binding_revision)
}

fn validate_endpoint_records(
    binding: &EndpointBinding,
    instance: &ChannelInstance,
    principal: &PrincipalBinding,
) -> StoreResult<()> {
    if !instance.enabled
        || principal.revoked
        || binding.instance_id != instance.instance_id
        || principal.instance_id != instance.instance_id
        || binding.realm != instance.realm
        || principal.realm != instance.realm
        || binding.principal_binding_id != principal.binding_id
        || binding.principal_binding_revision != principal.revision
        || binding.external_sender_id != principal.external_sender_id
    {
        return Err(invalid("CHANNEL_ENDPOINT_BINDING_MISMATCH"));
    }
    if let Some(workspace) = &binding.workspace_ref {
        if !principal.permitted_workspaces.contains(workspace) {
            return Err(invalid("CHANNEL_WORKSPACE_DENIED"));
        }
    }
    Ok(())
}

fn validate_ownership(
    proof: &TrustedChannelSessionOwnership,
    endpoint: &EndpointBinding,
    instance: &ChannelInstance,
    principal: &PrincipalBinding,
) -> StoreResult<()> {
    if proof.instance_id != instance.instance_id
        || proof.instance_generation != instance.generation
        || proof.principal_binding_id != principal.binding_id
        || proof.principal_binding_revision != principal.revision
        || proof.local_principal_id != principal.local_principal_id
        || proof.delegated_user_id != principal.delegated_user_id
        || proof.realm != instance.realm
        || proof.managed_session_id != endpoint.managed_session_id
        || proof.workspace_ref != endpoint.workspace_ref
    {
        return Err(invalid("CHANNEL_SESSION_OWNERSHIP_MISMATCH"));
    }
    validate_audit_ref(&proof.operation_audit_ref)
}

fn validate_session_workspace(
    connection: &Connection,
    session_id: &str,
    workspace: Option<&str>,
) -> StoreResult<()> {
    let actual: String = connection
        .query_row(
            "SELECT workspace_ref FROM managed_sessions WHERE session_id=?1",
            params![session_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| invalid("CHANNEL_MANAGED_SESSION_NOT_FOUND"))?;
    // Exact host-resolved canonical references. No prefixes/path normalization.
    if actual != workspace.unwrap_or_default() {
        return Err(invalid("CHANNEL_SESSION_WORKSPACE_MISMATCH"));
    }
    Ok(())
}

fn check_revision(prior: Option<u64>, expected: Option<u64>, next: u64) -> StoreResult<()> {
    if let Some(expected) = expected {
        positive_revision(expected)?;
    }
    let allowed = match (prior, expected) {
        (None, None) => next == 1,
        (Some(prior), Some(expected)) => prior == expected && prior.checked_add(1) == Some(next),
        _ => false,
    };
    if !allowed {
        return Err(invalid("CHANNEL_BINDING_REVISION_CONFLICT"));
    }
    Ok(())
}

fn positive_revision(revision: u64) -> StoreResult<()> {
    if revision == 0 || revision > i64::MAX as u64 {
        return Err(invalid("CHANNEL_BINDING_REVISION_INVALID"));
    }
    Ok(())
}
fn validate_audit_ref(value: &str) -> StoreResult<()> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_:.".contains(&byte))
    {
        return Err(invalid("CHANNEL_OWNERSHIP_AUDIT_REF_INVALID"));
    }
    Ok(())
}
fn identifier(field: &str, value: &str) -> StoreResult<()> {
    require_identifier(field, value).map_err(|error| std::io::Error::other(error).into())
}
fn invalid(code: &str) -> Box<dyn Error> {
    std::io::Error::other(code.to_owned()).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{
        ChannelCapabilities, ContentKind, ConversationKind, ProactiveSend, ProviderDefinition,
        ReceiptCapability, CHANNEL_PROTOCOL_VERSION,
    };
    use std::path::PathBuf;

    struct TestRoot(PathBuf);
    impl Drop for TestRoot {
        fn drop(&mut self) {
            if self.0.starts_with(std::env::temp_dir()) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    struct Fixture {
        _root: TestRoot,
        ledger: LocalRunLedger,
        registry: ProviderRegistry,
        instance: ChannelInstance,
        principal: PrincipalBinding,
        endpoint: EndpointBinding,
    }

    fn insert_session(ledger: &LocalRunLedger, session: &str, workspace: &str) {
        ledger
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO managed_sessions(session_id,runtime_provider,provider_session_id,
                workspace_ref,project_id,created_at,updated_at)
             VALUES(?1,'test',?1,?2,'','2026-11-21','2026-11-21')",
                params![session, workspace],
            )
            .unwrap();
    }

    // Fixtures simulate a trusted host ownership operation. They do not test or
    // claim to implement the future authenticated desktop/Gateway authorization.
    fn proof(f: &Fixture, endpoint: &EndpointBinding) -> TrustedChannelSessionOwnership {
        TrustedChannelSessionOwnership::from_verified_host_operation(
            &f.instance,
            &f.principal,
            endpoint,
            "host-operation:test-1",
        )
        .unwrap()
    }

    fn fixture() -> Fixture {
        let path = std::env::temp_dir().join(format!(
            "himind-channel-bindings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let ledger = LocalRunLedger::new(path.join("local-runs.sqlite3"));
        migrate(&ledger.connection().unwrap()).unwrap();
        migrate(&ledger.connection().unwrap()).unwrap();
        let instance = ChannelInstance {
            instance_id: "personal-a".into(),
            installation_id: "install-a".into(),
            provider_id: "test.transport".into(),
            external_account_id: "account-a".into(),
            realm: ChannelRealm::Personal,
            generation: 1,
            enabled: true,
            credential_handle: None,
        };
        let principal = PrincipalBinding {
            binding_id: "binding-a".into(),
            instance_id: instance.instance_id.clone(),
            external_sender_id: "sender-a".into(),
            local_principal_id: "verified-local-owner-a".into(),
            delegated_user_id: None,
            realm: ChannelRealm::Personal,
            permitted_workspaces: vec!["workspace-a".into(), "workspace-b".into()],
            allowed_actions: vec![ChannelAction::Chat, ChannelAction::UseTools],
            revision: 1,
            expires_at: Some(1000),
            revoked: false,
        };
        let endpoint = EndpointBinding {
            instance_id: instance.instance_id.clone(),
            external_conversation_id: "chat-a".into(),
            external_thread_id: None,
            external_sender_id: principal.external_sender_id.clone(),
            principal_binding_id: principal.binding_id.clone(),
            principal_binding_revision: 1,
            revision: 1,
            realm: ChannelRealm::Personal,
            managed_session_id: "managed:a".into(),
            workspace_ref: Some("workspace-a".into()),
        };
        let mut registry = ProviderRegistry::new();
        registry
            .register(ProviderDefinition {
                provider_id: instance.provider_id.clone(),
                adapter_version: "1.0.0".into(),
                protocol_version: CHANNEL_PROTOCOL_VERSION,
                capabilities: ChannelCapabilities {
                    direct_messages: true,
                    groups: false,
                    topics: true,
                    content_kinds: vec![ContentKind::Text],
                    native_actions: false,
                    editing: false,
                    streaming: false,
                    proactive_send: ProactiveSend::RequiresContext,
                    receipts: ReceiptCapability::Accepted,
                    max_text_chars: 2048,
                    max_attachment_bytes: 0,
                },
            })
            .unwrap();
        ledger.register_channel_instance(&instance).unwrap();
        ledger
            .put_channel_principal_binding(&principal, None)
            .unwrap();
        insert_session(&ledger, "managed:a", "workspace-a");
        insert_session(&ledger, "managed:b", "workspace-b");
        let f = Fixture {
            _root: TestRoot(path),
            ledger,
            registry,
            instance,
            principal,
            endpoint,
        };
        f.ledger
            .put_channel_endpoint_binding(&f.endpoint, None, &proof(&f, &f.endpoint))
            .unwrap();
        f
    }

    fn event(f: &Fixture, event_id: &str) -> InboundEvent {
        InboundEvent {
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            instance_id: f.instance.instance_id.clone(),
            generation: f.instance.generation,
            external_event_id: event_id.into(),
            external_conversation_id: f.endpoint.external_conversation_id.clone(),
            external_thread_id: f.endpoint.external_thread_id.clone(),
            external_sender_id: f.principal.external_sender_id.clone(),
            conversation_kind: ConversationKind::Direct,
            text: "hello".into(),
            attachment_handles: vec![],
        }
    }

    fn receive(f: &Fixture, event: &InboundEvent) {
        let cursor = f.ledger.channel_cursor(&f.instance.instance_id).unwrap();
        let now = 10 + cursor.as_ref().map_or(0, |value| value.revision as i64 * 2);
        let lease = f
            .ledger
            .acquire_channel_receiver(
                &f.instance.instance_id,
                f.instance.generation,
                "receiver-a",
                now,
                100,
            )
            .unwrap();
        f.ledger
            .commit_channel_batch(
                &lease,
                cursor.as_ref(),
                "sealed-test-cursor",
                std::slice::from_ref(event),
                now + 1,
            )
            .unwrap();
        assert!(f.ledger.release_channel_receiver(&lease, now + 1).unwrap());
    }

    fn admit(f: &Fixture, event: &str) -> StoreResult<(bool, AdmittedRequest)> {
        f.ledger.admit_channel_event(
            &f.registry,
            &f.instance.instance_id,
            event,
            ChannelAction::Chat,
            20,
        )
    }

    #[test]
    fn principal_cas_and_identity_are_immutable() {
        let f = fixture();
        assert_eq!(
            f.ledger
                .channel_principal_binding("personal-a", "binding-a")
                .unwrap(),
            Some(f.principal.clone())
        );
        assert!(f
            .ledger
            .put_channel_principal_binding(&f.principal, None)
            .is_err());
        let mut next = f.principal.clone();
        next.revision = 2;
        next.allowed_actions = vec![ChannelAction::Chat];
        assert!(f
            .ledger
            .put_channel_principal_binding(&next, Some(2))
            .is_err());
        f.ledger
            .put_channel_principal_binding(&next, Some(1))
            .unwrap();
        let mut changed = next.clone();
        changed.revision = 3;
        changed.local_principal_id = "someone-else".into();
        assert!(f
            .ledger
            .put_channel_principal_binding(&changed, Some(2))
            .is_err());
        changed = next.clone();
        changed.revision = 3;
        changed.external_sender_id = "another-sender".into();
        assert!(f
            .ledger
            .put_channel_principal_binding(&changed, Some(2))
            .is_err());
        assert_eq!(
            f.ledger
                .channel_principal_binding("personal-a", "binding-a")
                .unwrap(),
            Some(next)
        );
    }

    #[test]
    fn personal_and_organization_realms_cannot_be_borrowed() {
        let f = fixture();
        let mut principal = f.principal.clone();
        principal.binding_id = "organization-binding".into();
        principal.realm = ChannelRealm::Organization {
            connection_id: "organization-a".into(),
        };
        principal.delegated_user_id = Some("organization-user".into());
        assert!(f
            .ledger
            .put_channel_principal_binding(&principal, None)
            .is_err());
        let mut endpoint = f.endpoint.clone();
        endpoint.revision = 2;
        endpoint.realm = principal.realm;
        assert!(
            TrustedChannelSessionOwnership::from_verified_host_operation(
                &f.instance,
                &f.principal,
                &endpoint,
                "operation:a"
            )
            .is_err()
        );
        principal = f.principal.clone();
        principal.binding_id = "forged-delegation".into();
        principal.delegated_user_id = Some("org-user".into());
        assert!(f
            .ledger
            .put_channel_principal_binding(&principal, None)
            .is_err());
    }

    #[test]
    fn session_workspace_and_workspace_grant_must_both_match() {
        let f = fixture();
        let mut endpoint = f.endpoint.clone();
        endpoint.revision = 2;
        endpoint.workspace_ref = Some("workspace-b".into());
        assert_eq!(
            f.ledger
                .put_channel_endpoint_binding(&endpoint, Some(1), &proof(&f, &endpoint))
                .unwrap_err()
                .to_string(),
            "CHANNEL_SESSION_WORKSPACE_MISMATCH"
        );
        endpoint.managed_session_id = "managed:missing".into();
        assert!(f
            .ledger
            .put_channel_endpoint_binding(&endpoint, Some(1), &proof(&f, &endpoint))
            .is_err());
        insert_session(&f.ledger, "managed:private", "workspace-a/../private");
        endpoint.managed_session_id = "managed:private".into();
        endpoint.workspace_ref = Some("workspace-a/../private".into());
        assert_eq!(
            f.ledger
                .put_channel_endpoint_binding(&endpoint, Some(1), &proof(&f, &endpoint))
                .unwrap_err()
                .to_string(),
            "CHANNEL_WORKSPACE_DENIED"
        );
        assert_eq!(
            f.ledger
                .channel_endpoint_binding("personal-a", "chat-a", None, "sender-a")
                .unwrap(),
            Some(f.endpoint)
        );
    }

    #[test]
    fn proof_is_exact_and_records_host_operation_audit_reference() {
        let f = fixture();
        let mut endpoint = f.endpoint.clone();
        endpoint.revision = 2;
        endpoint.managed_session_id = "managed:b".into();
        endpoint.workspace_ref = Some("workspace-b".into());
        assert!(f
            .ledger
            .put_channel_endpoint_binding(&endpoint, Some(1), &proof(&f, &f.endpoint))
            .is_err());
        f.ledger
            .put_channel_endpoint_binding(&endpoint, Some(1), &proof(&f, &endpoint))
            .unwrap();
        let audit: String=f.ledger.connection().unwrap().query_row(
            "SELECT ownership_audit_ref FROM channel_endpoint_bindings WHERE instance_id='personal-a'",[],|row| row.get(0),
        ).unwrap();
        assert_eq!(audit, "host-operation:test-1");
        assert!(
            TrustedChannelSessionOwnership::from_verified_host_operation(
                &f.instance,
                &f.principal,
                &endpoint,
                "token with whitespace"
            )
            .is_err()
        );
    }

    #[test]
    fn switching_endpoint_preserves_inflight_snapshot_and_replay_identity() {
        let f = fixture();
        receive(&f, &event(&f, "event-a"));
        let (inserted, original) = admit(&f, "event-a").unwrap();
        assert!(inserted);
        assert_eq!(
            original.request_id,
            inbound_request_id("personal-a", "event-a").unwrap()
        );
        let mut endpoint = f.endpoint.clone();
        endpoint.revision = 2;
        endpoint.managed_session_id = "managed:b".into();
        endpoint.workspace_ref = Some("workspace-b".into());
        assert!(f
            .ledger
            .put_channel_endpoint_binding(&endpoint, Some(2), &proof(&f, &endpoint))
            .is_err());
        f.ledger
            .put_channel_endpoint_binding(&endpoint, Some(1), &proof(&f, &endpoint))
            .unwrap();
        let replay = admit(&f, "event-a").unwrap();
        assert_eq!(replay, (false, original.clone()));
        let reopened = LocalRunLedger::new(f.ledger.path.clone());
        assert_eq!(
            reopened.channel_admission(&original.request_id).unwrap(),
            Some(original.clone())
        );
        receive(&f, &event(&f, "event-b"));
        let (_, next) = admit(&f, "event-b").unwrap();
        assert_eq!(next.endpoint_revision, 2);
        assert_eq!(next.managed_session_id, "managed:b");
        assert_eq!(original.endpoint_revision, 1);
        assert_eq!(original.managed_session_id, "managed:a");
    }

    #[test]
    fn same_request_cannot_be_reinterpreted_as_another_action() {
        let f = fixture();
        receive(&f, &event(&f, "event-a"));
        let (_, original) = admit(&f, "event-a").unwrap();
        assert_eq!(
            f.ledger
                .admit_channel_event(
                    &f.registry,
                    "personal-a",
                    "event-a",
                    ChannelAction::UseTools,
                    21
                )
                .unwrap_err()
                .to_string(),
            "CHANNEL_ADMISSION_CONFLICT"
        );
        assert_eq!(
            f.ledger.channel_admission(&original.request_id).unwrap(),
            Some(original)
        );
    }

    #[test]
    fn old_generation_raw_event_is_never_admitted_under_new_generation() {
        let mut f = fixture();
        receive(&f, &event(&f, "event-old"));
        let mut replacement = f.instance.clone();
        replacement.generation = 2;
        f.ledger.update_channel_instance(1, &replacement).unwrap();
        f.instance = replacement;
        assert_eq!(
            admit(&f, "event-old").unwrap_err().to_string(),
            "CHANNEL_INSTANCE_STALE"
        );
        assert!(f
            .ledger
            .channel_admission(&inbound_request_id("personal-a", "event-old").unwrap())
            .unwrap()
            .is_none());
        assert_eq!(
            f.ledger
                .channel_inbox_record("personal-a", "event-old")
                .unwrap()
                .unwrap()
                .event
                .generation,
            1
        );
        receive(&f, &event(&f, "event-current"));
        assert_eq!(admit(&f, "event-current").unwrap().1.instance_generation, 2);
    }

    #[test]
    fn revocation_rejects_new_work_and_recovery_does_not_restore_permission() {
        let f = fixture();
        receive(&f, &event(&f, "event-a"));
        let (_, original) = admit(&f, "event-a").unwrap();
        let mut revoked = f.principal.clone();
        revoked.revision = 2;
        revoked.revoked = true;
        f.ledger
            .put_channel_principal_binding(&revoked, Some(1))
            .unwrap();
        assert_eq!(admit(&f, "event-a").unwrap(), (false, original.clone()));
        assert!(admission::revalidate(&original, &f.instance, &revoked, 21).is_err());
        receive(&f, &event(&f, "event-b"));
        assert!(admit(&f, "event-b").is_err());
        assert!(f
            .ledger
            .channel_admission(&inbound_request_id("personal-a", "event-b").unwrap())
            .unwrap()
            .is_none());
    }

    #[test]
    fn instance_keys_isolate_identical_external_sender_and_event_ids() {
        let f = fixture();
        receive(&f, &event(&f, "same-event"));
        let (_, first) = admit(&f, "same-event").unwrap();
        let mut second_instance = f.instance.clone();
        second_instance.instance_id = "personal-b".into();
        second_instance.external_account_id = "account-b".into();
        f.ledger
            .register_channel_instance(&second_instance)
            .unwrap();
        let mut principal = f.principal.clone();
        principal.instance_id = second_instance.instance_id.clone();
        f.ledger
            .put_channel_principal_binding(&principal, None)
            .unwrap();
        let mut endpoint = f.endpoint.clone();
        endpoint.instance_id = second_instance.instance_id.clone();
        let ownership = TrustedChannelSessionOwnership::from_verified_host_operation(
            &second_instance,
            &principal,
            &endpoint,
            "operation:b",
        )
        .unwrap();
        assert_eq!(
            f.ledger
                .put_channel_endpoint_binding(&endpoint, None, &ownership)
                .unwrap_err()
                .to_string(),
            "CHANNEL_SESSION_ALREADY_BOUND_TO_OTHER_PRINCIPAL"
        );
        insert_session(&f.ledger, "managed:isolated", "workspace-a");
        endpoint.managed_session_id = "managed:isolated".into();
        let ownership = TrustedChannelSessionOwnership::from_verified_host_operation(
            &second_instance,
            &principal,
            &endpoint,
            "operation:c",
        )
        .unwrap();
        f.ledger
            .put_channel_endpoint_binding(&endpoint, None, &ownership)
            .unwrap();
        let mut second_event = event(&f, "same-event");
        second_event.instance_id = second_instance.instance_id.clone();
        let lease = f
            .ledger
            .acquire_channel_receiver("personal-b", 1, "receiver-b", 10, 100)
            .unwrap();
        f.ledger
            .commit_channel_batch(&lease, None, "sealed-b", &[second_event], 11)
            .unwrap();
        let (_, second) = f
            .ledger
            .admit_channel_event(
                &f.registry,
                "personal-b",
                "same-event",
                ChannelAction::Chat,
                20,
            )
            .unwrap();
        assert_ne!(first.request_id, second.request_id);
        assert_eq!(first.managed_session_id, "managed:a");
        assert_eq!(second.managed_session_id, "managed:isolated");
    }

    #[test]
    fn historical_admission_prevents_session_reassignment_to_other_binding() {
        let f = fixture();
        receive(&f, &event(&f, "event-a"));
        admit(&f, "event-a").unwrap();
        let mut switched = f.endpoint.clone();
        switched.revision = 2;
        switched.managed_session_id = "managed:b".into();
        switched.workspace_ref = Some("workspace-b".into());
        f.ledger
            .put_channel_endpoint_binding(&switched, Some(1), &proof(&f, &switched))
            .unwrap();
        let mut other = f.principal.clone();
        other.binding_id = "binding-other".into();
        other.external_sender_id = "sender-other".into();
        other.local_principal_id = "verified-local-owner-other".into();
        f.ledger
            .put_channel_principal_binding(&other, None)
            .unwrap();
        let mut endpoint = f.endpoint.clone();
        endpoint.external_sender_id = other.external_sender_id.clone();
        endpoint.principal_binding_id = other.binding_id.clone();
        let ownership = TrustedChannelSessionOwnership::from_verified_host_operation(
            &f.instance,
            &other,
            &endpoint,
            "operation:other",
        )
        .unwrap();
        assert_eq!(
            f.ledger
                .put_channel_endpoint_binding(&endpoint, None, &ownership)
                .unwrap_err()
                .to_string(),
            "CHANNEL_SESSION_ALREADY_BOUND_TO_OTHER_PRINCIPAL"
        );
    }

    #[test]
    fn normalized_empty_thread_cannot_shadow_none_and_topics_are_separate() {
        let f = fixture();
        assert!(f
            .ledger
            .channel_endpoint_binding("personal-a", "chat-a", Some(""), "sender-a")
            .is_err());
        let mut endpoint = f.endpoint.clone();
        endpoint.external_thread_id = Some("topic-a".into());
        f.ledger
            .put_channel_endpoint_binding(&endpoint, None, &proof(&f, &endpoint))
            .unwrap();
        let mut inbound = event(&f, "topic-event");
        inbound.external_thread_id = Some("topic-a".into());
        receive(&f, &inbound);
        assert_eq!(
            admit(&f, "topic-event")
                .unwrap()
                .1
                .reply_target
                .external_thread_id
                .as_deref(),
            Some("topic-a")
        );
        assert!(f
            .ledger
            .channel_endpoint_binding("personal-a", "chat-a", Some("topic-b"), "sender-a")
            .unwrap()
            .is_none());
        assert!(f
            .ledger
            .channel_endpoint_binding("personal-a", "chat-a", None, "sender-a")
            .unwrap()
            .is_some());
    }

    #[test]
    fn current_binding_revision_expiry_and_actual_session_workspace_are_rechecked() {
        let mut f = fixture();
        f.principal.revision = 2;
        f.principal.expires_at = Some(25);
        f.ledger
            .put_channel_principal_binding(&f.principal, Some(1))
            .unwrap();
        receive(&f, &event(&f, "stale-binding"));
        assert!(admit(&f, "stale-binding").is_err());
        f.endpoint.revision = 2;
        f.endpoint.principal_binding_revision = 2;
        f.ledger
            .put_channel_endpoint_binding(&f.endpoint, Some(1), &proof(&f, &f.endpoint))
            .unwrap();
        assert!(admit(&f, "stale-binding").is_ok());
        receive(&f, &event(&f, "expired"));
        assert!(f
            .ledger
            .admit_channel_event(
                &f.registry,
                "personal-a",
                "expired",
                ChannelAction::Chat,
                25
            )
            .is_err());
        f.ledger.connection().unwrap().execute("UPDATE managed_sessions SET workspace_ref='workspace-b' WHERE session_id='managed:a'",[]).unwrap();
        receive(&f, &event(&f, "workspace-mutated"));
        assert_eq!(
            admit(&f, "workspace-mutated").unwrap_err().to_string(),
            "CHANNEL_SESSION_WORKSPACE_MISMATCH"
        );
        assert!(f
            .ledger
            .channel_admission(&inbound_request_id("personal-a", "workspace-mutated").unwrap())
            .unwrap()
            .is_none());
    }
}
