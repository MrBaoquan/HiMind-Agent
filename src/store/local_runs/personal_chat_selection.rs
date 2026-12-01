//! Select a ChatOnly session within a verified WeChat route.

use super::channel_session_profiles::{
    read_owned_profile, PersonalChatExecutionProfile, PersonalChatExecutionScope,
};
use super::channel_workspace_grants::{resolve_channel_workspace_scope_on, WorkspaceGrantRef};
use super::personal_mission_request_store::personal_endpoint_for_admission;
use super::personal_turn_control::CONTROL_UNAVAILABLE;
use super::weixin_provisioning::WeixinActiveRoute;
use super::LocalRunLedger;
use crate::channels::contracts::{AdmittedRequest, ChannelRealm, ReplyTarget};
use crate::channels::local_identity::LocalChannelIdentity;
use crate::workspace_registry::Registry;
use rusqlite::{params, Connection, OptionalExtension, Params, Transaction};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS channel_personal_chat_selections (
        request_id TEXT PRIMARY KEY REFERENCES channel_admissions(request_id),
        session_id TEXT NOT NULL REFERENCES managed_sessions(session_id)
     );";

pub(super) fn resolve_workspace_scope(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    request: &AdmittedRequest,
    grant: WorkspaceGrantRef,
    now: i64,
) -> Result<PersonalChatExecutionScope> {
    let owner = LocalChannelIdentity {
        installation_id: request.installation_id.clone(),
        local_principal_id: request.local_principal_id.clone(),
    };
    let (canonical_root, access) = resolve_channel_workspace_scope_on(
        ledger,
        tx,
        &owner,
        &grant,
        &personal_endpoint_for_admission(request),
        request.instance_generation,
        &Registry::load()?,
        None,
        now,
    )?;
    Ok(PersonalChatExecutionScope::Workspace {
        grant,
        canonical_root,
        access,
    })
}

pub(super) fn workspace_scope_is_current(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    request: &AdmittedRequest,
    scope: &PersonalChatExecutionScope,
    now: i64,
) -> Result<bool> {
    let PersonalChatExecutionScope::Workspace { grant, .. } = scope else {
        return Ok(true);
    };
    match resolve_workspace_scope(ledger, tx, request, grant.clone(), now) {
        Ok(current) => Ok(&current == scope),
        Err(error)
            if crate::channels::weixin_work::denied_workspace_request(&error.to_string()) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

pub(super) fn selected_profile_before(
    ledger: &LocalRunLedger,
    tx: &Connection,
    request: &AdmittedRequest,
) -> Result<Option<PersonalChatExecutionProfile>> {
    if request.provider_id != "weixin" || request.realm != ChannelRealm::Personal {
        return Ok(None);
    }
    // The inbox is ordered by receipt. A switch applies to later messages even
    // when an earlier message has yet to be admitted by the chat worker.
    let selected = selected_session_id(
        tx,
        params![
            request.request_id,
            request.instance_id,
            request.instance_generation,
            request.principal_binding_id,
            request.principal_binding_revision,
            request.endpoint_revision,
            serde_json::to_string(&request.reply_target)?
        ],
    )?;
    selected
        .map(|id| require_selectable_profile(ledger, tx, request, &id))
        .transpose()
}

fn selected_session_id(connection: &Connection, params: impl Params) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT selection.session_id
             FROM channel_personal_chat_selections selection
             JOIN channel_admissions admission ON admission.request_id=selection.request_id
             JOIN channel_inbox source ON source.request_id=selection.request_id
             WHERE source.instance_id=?2
               AND (?1 IS NULL OR source.rowid<(SELECT rowid FROM channel_inbox WHERE request_id=?1))
               AND json_extract(admission.record_json,'$.instance_generation')=?3
               AND admission.principal_binding_id=?4
               AND json_extract(admission.record_json,'$.principal_binding_revision')=?5
               AND json_extract(admission.record_json,'$.endpoint_revision')=?6
               AND json_extract(admission.record_json,'$.reply_target')=json(?7)
             ORDER BY source.rowid DESC LIMIT 1",
            params,
            |row| row.get(0),
        )
        .optional()?)
}

impl LocalRunLedger {
    /// Resolve the current selection for an already verified desktop route.
    pub(crate) fn selected_weixin_chat(
        &self,
        route: &WeixinActiveRoute,
        installation_id: &str,
        local_principal_id: &str,
    ) -> Result<String> {
        let mut connection = self.connection()?;
        let tx = connection.transaction()?;
        let endpoint = &route.endpoint;
        let target = ReplyTarget {
            instance_id: endpoint.instance_id.clone(),
            external_conversation_id: endpoint.external_conversation_id.clone(),
            external_thread_id: endpoint.external_thread_id.clone(),
            external_recipient_id: endpoint.external_sender_id.clone(),
        };
        let selected = selected_session_id(
            &tx,
            params![
                Option::<&str>::None,
                endpoint.instance_id,
                route.activation.generation,
                endpoint.principal_binding_id,
                endpoint.principal_binding_revision,
                endpoint.revision,
                serde_json::to_string(&target)?
            ],
        )?;
        let Some(id) = selected else {
            return Ok(endpoint.managed_session_id.clone());
        };
        let profile = read_owned_profile(self, &tx, &id, installation_id, local_principal_id)?
            .ok_or(CONTROL_UNAVAILABLE)?;
        if id != endpoint.managed_session_id
            && !matches_route(&profile, &endpoint.instance_id, route.activation.generation)
        {
            return Err(CONTROL_UNAVAILABLE.into());
        }
        Ok(id)
    }
}

pub(super) fn select_by_short_id(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    request: &AdmittedRequest,
    suffix: &str,
    now: i64,
) -> Result<Option<PersonalChatExecutionProfile>> {
    if request.provider_id != "weixin" || request.realm != ChannelRealm::Personal {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    let mut statement = tx.prepare(
        "SELECT session_id FROM managed_personal_chat_profiles
         WHERE installation_id=?1 AND local_principal_id=?2 AND substr(session_id,-12)=?3
           AND (session_id=?4 OR (channel_instance_id=?5 AND channel_route_generation=?6))
         ORDER BY session_id LIMIT 2",
    )?;
    let ids = statement
        .query_map(
            params![
                request.installation_id,
                request.local_principal_id,
                suffix,
                request.managed_session_id,
                request.instance_id,
                request.instance_generation
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let [id] = ids.as_slice() else {
        return Ok(None);
    };
    let target = require_selectable_profile(ledger, tx, request, id)?;
    if !workspace_scope_is_current(ledger, tx, request, &target.create_binding.scope, now)? {
        return Ok(None);
    }
    save_selection(tx, request, &target.binding.session_id)?;
    Ok(Some(target))
}

pub(super) fn save_selection(
    tx: &Connection,
    request: &AdmittedRequest,
    session_id: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO channel_personal_chat_selections(request_id,session_id)
         VALUES(?1,?2)",
        params![request.request_id, session_id],
    )?;
    Ok(())
}

pub(super) fn require_selectable_profile(
    ledger: &LocalRunLedger,
    tx: &Connection,
    request: &AdmittedRequest,
    session_id: &str,
) -> Result<PersonalChatExecutionProfile> {
    let profile = read_owned_profile(
        ledger,
        tx,
        session_id,
        &request.installation_id,
        &request.local_principal_id,
    )?
    .ok_or(CONTROL_UNAVAILABLE)?;
    if session_id != request.managed_session_id
        && !matches_route(&profile, &request.instance_id, request.instance_generation)
    {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    Ok(profile)
}

fn matches_route(profile: &PersonalChatExecutionProfile, instance: &str, generation: u64) -> bool {
    profile
        .create_binding
        .channel_route
        .as_ref()
        .is_some_and(|pin| pin.instance_id == instance && pin.generation == generation)
}
