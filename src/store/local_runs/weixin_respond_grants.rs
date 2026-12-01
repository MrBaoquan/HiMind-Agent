//! Owner-controlled permission for a verified Weixin endpoint to answer a pending question.
use super::weixin_provisioning::read_live_activation;
use super::LocalRunLedger;
use std::error::Error;

type StoreResult<T> = Result<T, Box<dyn Error>>;
use super::channel_bindings::{read_endpoint, read_principal, required_instance};
use crate::channels::contracts::{
    AdmittedRequest, ChannelAction, ChannelInstance, ChannelRealm, EndpointBinding,
    PrincipalBinding,
};
use crate::channels::credentials::ChannelSecretStore;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;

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

pub(crate) const STALE_RESPOND_GRANT: &str = "WEIXIN_RESPOND_GRANT_STALE";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct WeixinRespondGrant {
    pub(crate) enabled: bool,
    pub(crate) revision: u32,
}

pub(super) fn migrate(cx: &Connection) -> StoreResult<()> {
    cx.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_weixin_respond_grants(
            instance_id TEXT NOT NULL REFERENCES channel_weixin_activations(instance_id),
            generation INTEGER NOT NULL CHECK(generation>0),
            revision INTEGER NOT NULL CHECK(revision>0),
            enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
            installation_id TEXT NOT NULL,
            local_principal_id TEXT NOT NULL,
            endpoint_json TEXT NOT NULL,
            PRIMARY KEY(instance_id,generation)
        );
        CREATE TABLE IF NOT EXISTS channel_weixin_respond_inbox(
            request_id TEXT PRIMARY KEY REFERENCES channel_inbox(request_id) ON DELETE CASCADE,
            revision INTEGER NOT NULL
        );
        CREATE TRIGGER IF NOT EXISTS channel_weixin_respond_capture
        AFTER INSERT ON channel_inbox BEGIN
            INSERT INTO channel_weixin_respond_inbox(request_id,revision)
            SELECT NEW.request_id,g.revision
            FROM channel_weixin_respond_grants g
            JOIN channel_instances i ON i.instance_id=g.instance_id AND i.generation=g.generation
            WHERE g.instance_id=NEW.instance_id AND g.enabled=1
                AND json_extract(NEW.event_json,'$.generation')=g.generation;
        END;",
    )?;
    Ok(())
}

impl LocalRunLedger {
    pub(crate) fn weixin_respond_grant(
        &self,
        installation: &str,
        owner: &str,
        instance_id: &str,
        generation: u64,
        secrets: &ChannelSecretStore,
    ) -> StoreResult<Option<WeixinRespondGrant>> {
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

    pub(crate) fn set_weixin_respond_grant(
        &self,
        installation: &str,
        owner: &str,
        instance_id: &str,
        generation: u64,
        expected_revision: u32,
        enabled: bool,
        secrets: &ChannelSecretStore,
    ) -> StoreResult<WeixinRespondGrant> {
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
        .ok_or(STALE_RESPOND_GRANT)?;
        let mut grant = settings_grant(&tx, installation, owner, generation, &endpoint)?;
        if grant.revision != expected_revision {
            return Err(STALE_RESPOND_GRANT.into());
        }
        if grant.enabled != enabled {
            grant.revision = grant.revision.checked_add(1).ok_or(STALE_RESPOND_GRANT)?;
            tx.execute(
                "INSERT INTO channel_weixin_respond_grants(instance_id,generation,revision,enabled,
                    installation_id,local_principal_id,endpoint_json)
                VALUES(?1,?2,?3,?4,?5,?6,?7)
                ON CONFLICT(instance_id,generation) DO UPDATE SET
                    revision=excluded.revision, enabled=excluded.enabled",
                params![
                    instance_id,
                    generation,
                    grant.revision,
                    enabled,
                    installation,
                    owner,
                    serde_json::to_string(&endpoint)?
                ],
            )?;
            grant.enabled = enabled;
        }
        tx.commit()?;
        Ok(grant)
    }
}

fn settings_grant(
    cx: &Connection,
    installation: &str,
    owner: &str,
    generation: u64,
    endpoint: &EndpointBinding,
) -> StoreResult<WeixinRespondGrant> {
    let row = cx
        .query_row(
            "SELECT enabled,revision,installation_id,local_principal_id,endpoint_json
            FROM channel_weixin_respond_grants WHERE instance_id=?1 AND generation=?2",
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
        None => Ok(WeixinRespondGrant {
            enabled: false,
            revision: 0,
        }),
        Some((enabled, revision, saved_installation, saved_owner, saved_endpoint))
            if saved_installation == installation
                && saved_owner == owner
                && saved_endpoint == serde_json::to_string(endpoint)? =>
        {
            Ok(WeixinRespondGrant { enabled, revision })
        }
        Some(_) => Err(STALE_RESPOND_GRANT.into()),
    }
}

pub(super) fn authorize_event(
    cx: &Connection,
    instance: &ChannelInstance,
    principal: &mut PrincipalBinding,
    endpoint: &EndpointBinding,
    request_id: &str,
) -> StoreResult<()> {
    let denied = "CHANNEL_PERSONAL_MISSION_RESPONSE_UNAVAILABLE";
    let Some(expected) = enabled_revision(cx, instance, principal, endpoint)? else {
        return Err(denied.into());
    };
    let captured: Option<u32> = cx
        .query_row(
            "SELECT revision FROM channel_weixin_respond_inbox WHERE request_id=?1",
            [request_id],
            |row| row.get(0),
        )
        .optional()?;
    if captured != Some(expected) {
        return Err(denied.into());
    }
    principal.allowed_actions.push(ChannelAction::Respond);
    Ok(())
}

/// Read the current permission for the exact frozen endpoint of the conversation.
pub(super) fn current_grant_revision(
    cx: &Connection,
    origin: &AdmittedRequest,
) -> StoreResult<Option<u32>> {
    let instance = required_instance(cx, &origin.instance_id)?;
    if instance.generation != origin.instance_generation
        || instance.installation_id != origin.installation_id
        || instance.provider_id != origin.provider_id
        || origin.realm != ChannelRealm::Personal
        || origin.reply_target.instance_id != origin.instance_id
        || origin.delegated_user_id.is_some()
    {
        return Ok(None);
    }
    let Some(principal) = read_principal(cx, &origin.instance_id, &origin.principal_binding_id)?
    else {
        return Ok(None);
    };
    let reply = &origin.reply_target;
    let Some(endpoint) = read_endpoint(
        cx,
        &origin.instance_id,
        &reply.external_conversation_id,
        reply.external_thread_id.as_deref(),
        &reply.external_recipient_id,
    )?
    else {
        return Ok(None);
    };
    if principal.revision != origin.principal_binding_revision
        || principal.local_principal_id != origin.local_principal_id
        || endpoint.revision != origin.endpoint_revision
        || endpoint.managed_session_id != origin.managed_session_id
        || endpoint.workspace_ref != origin.workspace_ref
    {
        return Ok(None);
    }
    enabled_revision(cx, &instance, &principal, &endpoint)
}

fn enabled_revision(
    cx: &Connection,
    instance: &ChannelInstance,
    principal: &PrincipalBinding,
    endpoint: &EndpointBinding,
) -> StoreResult<Option<u32>> {
    if instance.provider_id != "weixin"
        || instance.realm != ChannelRealm::Personal
        || !instance.enabled
        || principal.realm != instance.realm
        || principal.delegated_user_id.is_some()
        || principal.instance_id != instance.instance_id
        || !principal.allowed_actions.contains(&ChannelAction::Query)
        || endpoint.instance_id != instance.instance_id
        || endpoint.principal_binding_id != principal.binding_id
        || endpoint.principal_binding_revision != principal.revision
        || endpoint.realm != instance.realm
        || endpoint.external_thread_id.is_some()
        || endpoint.workspace_ref.is_some()
        || endpoint.external_conversation_id != endpoint.external_sender_id
        || endpoint.external_sender_id != principal.external_sender_id
    {
        return Ok(None);
    }
    match settings_grant(
        cx,
        &instance.installation_id,
        &principal.local_principal_id,
        instance.generation,
        endpoint,
    ) {
        Ok(grant) => Ok(grant.enabled.then_some(grant.revision)),
        Err(error) if error.to_string() == STALE_RESPOND_GRANT => Ok(None),
        Err(error) => Err(error),
    }
}
