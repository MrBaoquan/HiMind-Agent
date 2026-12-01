//! A local owner may grant only the verified Weixin endpoint permission to stop a turn.
use super::channel_bindings::read_principal;
use super::weixin_provisioning::read_live_activation;
use super::LocalRunLedger;
use std::error::Error;

type StoreResult<T> = Result<T, Box<dyn Error>>;
use crate::channels::contracts::{
    ChannelAction, ChannelInstance, ChannelRealm, EndpointBinding, PrincipalBinding,
};
use crate::channels::credentials::ChannelSecretStore;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;

pub(crate) const STALE_INTERRUPT_GRANT: &str = "WEIXIN_INTERRUPT_GRANT_STALE";
const CONTROL_DENIED: &str = super::personal_turn_control::CONTROL_UNAVAILABLE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct WeixinInterruptGrant {
    pub(crate) enabled: bool,
    pub(crate) revision: u32,
}

pub(super) fn migrate(cx: &Connection) -> StoreResult<()> {
    cx.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_weixin_interrupt_grants(
            instance_id TEXT NOT NULL REFERENCES channel_weixin_activations(instance_id),
            generation INTEGER NOT NULL CHECK(generation>0),
            revision INTEGER NOT NULL CHECK(revision>0),
            enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
            installation_id TEXT NOT NULL,
            local_principal_id TEXT NOT NULL,
            endpoint_json TEXT NOT NULL,
            PRIMARY KEY(instance_id,generation)
        );
        CREATE TABLE IF NOT EXISTS channel_weixin_interrupt_inbox(
            request_id TEXT PRIMARY KEY REFERENCES channel_inbox(request_id) ON DELETE CASCADE,
            revision INTEGER NOT NULL
        );
        CREATE TRIGGER IF NOT EXISTS channel_weixin_interrupt_capture
        AFTER INSERT ON channel_inbox BEGIN
            INSERT INTO channel_weixin_interrupt_inbox(request_id,revision)
            SELECT NEW.request_id,g.revision
            FROM channel_weixin_interrupt_grants g
            JOIN channel_instances i ON i.instance_id=g.instance_id AND i.generation=g.generation
            WHERE g.instance_id=NEW.instance_id AND g.enabled=1
                AND json_extract(NEW.event_json,'$.generation')=g.generation;
        END;",
    )?;
    Ok(())
}

impl LocalRunLedger {
    pub(crate) fn weixin_interrupt_grant(
        &self,
        installation: &str,
        owner: &str,
        instance_id: &str,
        generation: u64,
        secrets: &ChannelSecretStore,
    ) -> StoreResult<Option<WeixinInterruptGrant>> {
        let mut cx = self.connection()?;
        let tx = cx.transaction()?;
        let endpoint = grant_endpoint(
            self,
            &tx,
            installation,
            owner,
            instance_id,
            generation,
            secrets,
        )?;
        let grant = endpoint
            .map(|endpoint| settings_grant(&tx, installation, owner, generation, &endpoint))
            .transpose()?;
        tx.commit()?;
        Ok(grant)
    }

    pub(crate) fn set_weixin_interrupt_grant(
        &self,
        installation: &str,
        owner: &str,
        instance_id: &str,
        generation: u64,
        expected_revision: u32,
        enabled: bool,
        secrets: &ChannelSecretStore,
    ) -> StoreResult<WeixinInterruptGrant> {
        let mut cx = self.connection()?;
        let tx = cx.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let endpoint = grant_endpoint(
            self,
            &tx,
            installation,
            owner,
            instance_id,
            generation,
            secrets,
        )?
        .ok_or(STALE_INTERRUPT_GRANT)?;
        let mut grant = settings_grant(&tx, installation, owner, generation, &endpoint)?;
        if grant.revision != expected_revision {
            return Err(STALE_INTERRUPT_GRANT.into());
        }
        if grant.enabled != enabled {
            grant.revision = grant.revision.checked_add(1).ok_or(STALE_INTERRUPT_GRANT)?;
            tx.execute(
                "INSERT INTO channel_weixin_interrupt_grants(instance_id,generation,revision,enabled,
                    installation_id,local_principal_id,endpoint_json)
                VALUES(?1,?2,?3,?4,?5,?6,?7)
                ON CONFLICT(instance_id,generation) DO UPDATE SET
                    revision=excluded.revision, enabled=excluded.enabled",
                params![instance_id,generation,grant.revision,enabled,installation,owner,
                    serde_json::to_string(&endpoint)?],
            )?;
            grant.enabled = enabled;
        }
        tx.commit()?;
        Ok(grant)
    }
}

fn grant_endpoint(
    ledger: &LocalRunLedger,
    cx: &Connection,
    installation: &str,
    owner: &str,
    instance_id: &str,
    generation: u64,
    secrets: &ChannelSecretStore,
) -> StoreResult<Option<EndpointBinding>> {
    let Some(route) =
        read_live_activation(ledger, cx, instance_id, installation, owner, None, secrets)?
    else {
        return Ok(None);
    };
    if route.activation.generation != generation {
        return Ok(None);
    }
    let principal = read_principal(cx, instance_id, &route.endpoint.principal_binding_id)?;
    Ok(principal
        .filter(|principal| principal.allowed_actions.contains(&ChannelAction::Query))
        .map(|_| route.endpoint))
}

fn settings_grant(
    cx: &Connection,
    installation: &str,
    owner: &str,
    generation: u64,
    endpoint: &EndpointBinding,
) -> StoreResult<WeixinInterruptGrant> {
    let row = cx
        .query_row(
            "SELECT enabled,revision,installation_id,local_principal_id,endpoint_json
            FROM channel_weixin_interrupt_grants WHERE instance_id=?1 AND generation=?2",
            params![endpoint.instance_id, generation],
            |row| {
                Ok((
                    row.get::<_, bool>(0)?,
                    row.get::<_, u32>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    match row {
        None => Ok(WeixinInterruptGrant {
            enabled: false,
            revision: 0,
        }),
        Some((enabled, revision, saved_installation, saved_owner, saved_endpoint))
            if saved_installation == installation
                && saved_owner == owner
                && saved_endpoint == serde_json::to_string(endpoint)? =>
        {
            Ok(WeixinInterruptGrant { enabled, revision })
        }
        Some(_) => Err(STALE_INTERRUPT_GRANT.into()),
    }
}

/// Adds permission only to the ephemeral principal used by the dedicated control path.
pub(super) fn authorize_event(
    cx: &Connection,
    instance: &ChannelInstance,
    principal: &mut PrincipalBinding,
    endpoint: &EndpointBinding,
    request_id: &str,
) -> StoreResult<()> {
    if instance.provider_id != "weixin"
        || instance.realm != ChannelRealm::Personal
        || !instance.enabled
        || principal.delegated_user_id.is_some()
        || !principal.allowed_actions.contains(&ChannelAction::Query)
        || endpoint.external_thread_id.is_some()
        || endpoint.workspace_ref.is_some()
        || endpoint.external_conversation_id != endpoint.external_sender_id
    {
        return Err(CONTROL_DENIED.into());
    }
    let grant = settings_grant(
        cx,
        &instance.installation_id,
        &principal.local_principal_id,
        instance.generation,
        endpoint,
    )
    .map_err(|error| {
        if error.to_string() == STALE_INTERRUPT_GRANT {
            CONTROL_DENIED.into()
        } else {
            error
        }
    })?;
    if !grant.enabled || inbox_revision(cx, request_id)? != Some(grant.revision) {
        return Err(CONTROL_DENIED.into());
    }
    if !principal
        .allowed_actions
        .contains(&ChannelAction::Interrupt)
    {
        principal.allowed_actions.push(ChannelAction::Interrupt);
    }
    Ok(())
}

pub(super) fn can_stop_from_query(
    cx: &Connection,
    query: &crate::channels::contracts::AdmittedRequest,
) -> StoreResult<bool> {
    use super::channel_bindings::{read_endpoint, required_instance};
    let target = &query.reply_target;
    let endpoint = read_endpoint(
        cx,
        &query.instance_id,
        &target.external_conversation_id,
        target.external_thread_id.as_deref(),
        &target.external_recipient_id,
    )?
    .ok_or(CONTROL_DENIED)?;
    let mut principal = read_principal(cx, &query.instance_id, &query.principal_binding_id)?
        .ok_or(CONTROL_DENIED)?;
    let instance = required_instance(cx, &query.instance_id)?;
    match authorize_event(cx, &instance, &mut principal, &endpoint, &query.request_id) {
        Ok(()) => Ok(true),
        Err(error) if error.to_string() == CONTROL_DENIED => Ok(false),
        Err(error) => Err(error),
    }
}

/// Both commands must have arrived under the same active grant.
pub(super) fn require_matching_inbox_grant(
    cx: &Connection,
    query_request_id: &str,
    stop_request_id: &str,
) -> StoreResult<()> {
    let query = inbox_revision(cx, query_request_id)?;
    if query.is_none() || query != inbox_revision(cx, stop_request_id)? {
        return Err(CONTROL_DENIED.into());
    }
    Ok(())
}

fn inbox_revision(cx: &Connection, request_id: &str) -> StoreResult<Option<u32>> {
    Ok(cx
        .query_row(
            "SELECT revision FROM channel_weixin_interrupt_inbox WHERE request_id=?1",
            [request_id],
            |row| row.get(0),
        )
        .optional()?)
}
