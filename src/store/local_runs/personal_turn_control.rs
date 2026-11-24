//! Durable, endpoint-bound references for canceling a personal chat turn.
use super::channel_bindings::{
    admit_channel_event_on, read_endpoint, revalidate_channel_admission_on,
};
use super::channel_records::{require_live_lease, ChannelReceiverLease};
use super::channel_session_profiles::{read_owned_profile, PersonalChatExecutionProfile};
use super::LocalRunLedger;
use crate::channels::contracts::{
    AdmittedRequest, ChannelAction, ChannelRealm, ConversationKind, InboundEvent,
};
use crate::channels::registry::ProviderRegistry;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::error::Error;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub(crate) const CONTROL_UNAVAILABLE: &str = "CHANNEL_PERSONAL_TURN_CONTROL_UNAVAILABLE";
const REF_TTL_SECONDS: i64 = 300;

pub(super) fn migrate(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_personal_turn_refs (
            turn_ref TEXT PRIMARY KEY,
            query_request_id TEXT NOT NULL UNIQUE REFERENCES channel_admissions(request_id),
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id),
            turn_id TEXT NOT NULL,
            start_sequence INTEGER NOT NULL CHECK(start_sequence > 0),
            expires_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS channel_personal_turn_stop_attempts (
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id),
            turn_id TEXT NOT NULL,
            request_id TEXT NOT NULL UNIQUE REFERENCES channel_admissions(request_id),
            turn_ref TEXT NOT NULL REFERENCES channel_personal_turn_refs(turn_ref),
            claimed_at INTEGER NOT NULL,
            PRIMARY KEY(session_id,turn_id)
         );",
    )?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PersonalStopStatus {
    Stopped,
    Ended,
    Unconfirmed,
}

#[derive(Debug)]
pub(crate) enum PersonalStopClaim {
    /// The receiver may pass only this admitted ChatOnly target to the native adapter.
    Invoke {
        profile: Box<PersonalChatExecutionProfile>,
        turn_id: String,
    },
    Status(PersonalStopStatus),
}

pub(super) struct TurnRef {
    pub(super) turn_ref: String,
    pub(super) query_request_id: String,
    pub(super) session_id: String,
    turn_id: String,
    start_sequence: u64,
    pub(super) expires_at: i64,
}

pub(crate) fn is_turn_control_word(text: &str) -> bool {
    matches!(
        text.split_ascii_whitespace().next(),
        Some("/turn" | "/stop")
    )
}

pub(super) fn control_action(text: &str) -> Option<ChannelAction> {
    if is_turn_command(text) {
        Some(ChannelAction::Query)
    } else {
        parse_stop_command(text).map(|_| ChannelAction::Interrupt)
    }
}

pub(crate) fn denied_control(code: &str) -> bool {
    matches!(
        code,
        CONTROL_UNAVAILABLE
            | "CHANNEL_ACTION_DENIED"
            | "CHANNEL_ADMISSION_CONFLICT"
            | "CHANNEL_ADMISSION_STALE"
            | "CHANNEL_PRINCIPAL_BINDING_DENIED"
            | "CHANNEL_PRINCIPAL_BINDING_NOT_FOUND"
            | "CHANNEL_ENDPOINT_BINDING_NOT_FOUND"
            | "CHANNEL_ENDPOINT_BINDING_MISMATCH"
            | "CHANNEL_INSTANCE_STALE"
    )
}

pub(crate) fn is_turn_command(text: &str) -> bool {
    let mut parts = text.split_ascii_whitespace();
    parts.next() == Some("/turn") && parts.next().is_none()
}

pub(crate) fn parse_stop_command(text: &str) -> Option<&str> {
    let mut parts = text.split_ascii_whitespace();
    let (Some("/stop"), Some(reference), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let hex = reference.strip_prefix("turn-")?;
    (hex.len() == 32
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(reference)
}

impl LocalRunLedger {
    /// Resolves the persisted command and current ChatOnly session under the receiver lease.
    pub(crate) fn issue_personal_turn_ref(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<Option<String>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (query, profile) = admit_control(
            self,
            &tx,
            providers,
            lease,
            event_id,
            ChannelAction::Query,
            now,
        )?;
        if let Some(prior) = read_ref(&tx, "query_request_id", &query.request_id)? {
            tx.commit()?;
            return Ok((now < prior.expires_at).then_some(prior.turn_ref));
        }
        let Some((start_sequence, turn_id)) = latest_turn(&tx, &profile)? else {
            tx.commit()?;
            return Ok(None);
        };
        let reference = TurnRef {
            turn_ref: format!("turn-{:032x}", rand::random::<u128>()),
            query_request_id: query.request_id,
            session_id: query.managed_session_id,
            turn_id,
            start_sequence,
            expires_at: now
                .checked_add(REF_TTL_SECONDS)
                .ok_or(CONTROL_UNAVAILABLE)?,
        };
        if exact_terminal(&tx, &reference, &profile)?.is_some() {
            tx.commit()?;
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO channel_personal_turn_refs
                (turn_ref,query_request_id,session_id,turn_id,start_sequence,expires_at)
              VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                reference.turn_ref,
                reference.query_request_id,
                reference.session_id,
                reference.turn_id,
                reference.start_sequence,
                reference.expires_at
            ],
        )?;
        tx.commit()?;
        Ok(Some(reference.turn_ref))
    }

    /// The stop command and short-lived reference both come from durable host state.
    /// After a claim, retries reconcile the same turn and never reissue cancellation.
    pub(crate) fn claim_personal_turn_stop(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<PersonalStopClaim> {
        self.resolve_personal_turn_stop(providers, lease, event_id, now, true)
    }

    /// Read back an exact result in tests without authorizing another attempt.
    #[cfg(test)]
    pub(crate) fn observe_personal_turn_stop(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<PersonalStopStatus> {
        match self.resolve_personal_turn_stop(providers, lease, event_id, now, false)? {
            PersonalStopClaim::Status(status) => Ok(status),
            PersonalStopClaim::Invoke { .. } => Err(CONTROL_UNAVAILABLE.into()),
        }
    }

    fn resolve_personal_turn_stop(
        &self,
        providers: &ProviderRegistry,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
        allow_claim: bool,
    ) -> Result<PersonalStopClaim> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (stop, profile) = admit_control(
            self,
            &tx,
            providers,
            lease,
            event_id,
            ChannelAction::Interrupt,
            now,
        )?;
        let event = persisted_event(&tx, &stop.instance_id, event_id)?;
        let key = parse_stop_command(&event.text).ok_or(CONTROL_UNAVAILABLE)?;
        let reference = read_ref(&tx, "turn_ref", key)?.ok_or(CONTROL_UNAVAILABLE)?;
        let source = live_control(&tx, &reference.query_request_id, ChannelAction::Query, now)?;
        if reference.session_id != stop.managed_session_id || !same_scope(&source, &stop) {
            return Err(CONTROL_UNAVAILABLE.into());
        }
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_personal_turn_stop_attempts
                WHERE session_id=?1 AND turn_id=?2)",
            params![reference.session_id, reference.turn_id],
            |row| row.get(0),
        )?;
        if now >= reference.expires_at && !existing {
            return Err(CONTROL_UNAVAILABLE.into());
        }
        if let Some(status) = exact_terminal(&tx, &reference, &profile)? {
            tx.commit()?;
            return Ok(PersonalStopClaim::Status(status));
        }
        if latest_turn(&tx, &profile)?.as_ref()
            != Some(&(reference.start_sequence, reference.turn_id.clone()))
        {
            tx.commit()?;
            return Ok(PersonalStopClaim::Status(PersonalStopStatus::Unconfirmed));
        }
        if existing || !allow_claim {
            tx.commit()?;
            return Ok(PersonalStopClaim::Status(PersonalStopStatus::Unconfirmed));
        }
        tx.execute(
            "INSERT INTO channel_personal_turn_stop_attempts
                (session_id,turn_id,request_id,turn_ref,claimed_at) VALUES(?1,?2,?3,?4,?5)",
            params![
                reference.session_id,
                reference.turn_id,
                stop.request_id,
                reference.turn_ref,
                now
            ],
        )?;
        tx.commit()?;
        Ok(PersonalStopClaim::Invoke {
            profile: Box::new(profile),
            turn_id: reference.turn_id,
        })
    }
}

pub(super) fn read_ref(
    connection: &Connection,
    field: &'static str,
    key: &str,
) -> Result<Option<TurnRef>> {
    debug_assert!(matches!(field, "turn_ref" | "query_request_id"));
    Ok(connection
        .query_row(
            &format!(
                "SELECT turn_ref,query_request_id,session_id,turn_id,start_sequence,expires_at
                  FROM channel_personal_turn_refs WHERE {field}=?1"
            ),
            [key],
            |row| {
                Ok(TurnRef {
                    turn_ref: row.get(0)?,
                    query_request_id: row.get(1)?,
                    session_id: row.get(2)?,
                    turn_id: row.get(3)?,
                    start_sequence: row.get(4)?,
                    expires_at: row.get(5)?,
                })
            },
        )
        .optional()?)
}

fn latest_turn(
    connection: &Connection,
    profile: &PersonalChatExecutionProfile,
) -> Result<Option<(u64, String)>> {
    Ok(connection
        .query_row(
            "SELECT sequence,json_extract(payload_json,'$.turn_id') FROM managed_session_events
            WHERE session_id=?1 AND json_extract(payload_json,'$.event_type')='turn.started'
            AND json_extract(payload_json,'$.runtime_provider')=?2
            AND json_extract(payload_json,'$.provider_session_id')=?3
            ORDER BY sequence DESC LIMIT 1",
            params![
                profile.binding.session_id,
                profile.binding.runtime_provider,
                profile.binding.provider_session_id
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

pub(super) fn exact_terminal(
    connection: &Connection,
    reference: &TurnRef,
    profile: &PersonalChatExecutionProfile,
) -> Result<Option<PersonalStopStatus>> {
    let terminal: Option<(String, Option<String>, Option<String>)> = connection.query_row(
        "SELECT json_extract(payload_json,'$.event_type'),json_extract(payload_json,'$.payload.outcome'),
                json_extract(payload_json,'$.payload.origin')
            FROM managed_session_events
            WHERE session_id=?1 AND sequence>?2 AND json_extract(payload_json,'$.turn_id')=?3
            AND json_extract(payload_json,'$.event_type') IN ('turn.completed','turn.canceled','turn.failed')
            AND json_extract(payload_json,'$.runtime_provider')=?4
            AND json_extract(payload_json,'$.provider_session_id')=?5
            ORDER BY sequence DESC LIMIT 1",
        params![reference.session_id,reference.start_sequence,reference.turn_id,
                profile.binding.runtime_provider,profile.binding.provider_session_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).optional()?;
    Ok(terminal.map(|(kind, outcome, origin)| {
        match (kind.as_str(), outcome.as_deref(), origin.as_deref()) {
            ("turn.canceled", Some("canceled"), Some("native_prompt_response")) => {
                PersonalStopStatus::Stopped
            }
            ("turn.failed", Some("unknown"), _) => PersonalStopStatus::Unconfirmed,
            ("turn.canceled", _, _) => PersonalStopStatus::Unconfirmed,
            _ => PersonalStopStatus::Ended,
        }
    }))
}

pub(super) fn persisted_event(
    connection: &Connection,
    instance_id: &str,
    event_id: &str,
) -> Result<InboundEvent> {
    let json: String = connection
        .query_row(
            "SELECT event_json FROM channel_inbox WHERE instance_id=?1 AND external_event_id=?2",
            params![instance_id, event_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(CONTROL_UNAVAILABLE)?;
    Ok(serde_json::from_str(&json)?)
}

fn admit_control(
    ledger: &LocalRunLedger,
    tx: &Transaction<'_>,
    providers: &ProviderRegistry,
    lease: &ChannelReceiverLease,
    event_id: &str,
    action: ChannelAction,
    now: i64,
) -> Result<(AdmittedRequest, PersonalChatExecutionProfile)> {
    require_live_lease(tx, lease, now)?;
    let event = persisted_event(tx, &lease.instance_id, event_id)?;
    if event.conversation_kind != ConversationKind::Direct {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    if !match action {
        ChannelAction::Query => is_turn_command(&event.text),
        ChannelAction::Interrupt => parse_stop_command(&event.text).is_some(),
        _ => false,
    } {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    let (_, saved) =
        admit_channel_event_on(tx, providers, &lease.instance_id, event_id, action, now)?;
    let admission = live_control(tx, &saved.request_id, action, now)?;
    let profile = read_owned_profile(
        ledger,
        tx,
        &admission.managed_session_id,
        &admission.installation_id,
        &admission.local_principal_id,
    )?
    .ok_or(CONTROL_UNAVAILABLE)?;
    Ok((admission, profile))
}

pub(super) fn live_control(
    tx: &Transaction<'_>,
    request_id: &str,
    action: ChannelAction,
    now: i64,
) -> Result<AdmittedRequest> {
    let admission = revalidate_channel_admission_on(tx, request_id, now)?;
    let target = &admission.reply_target;
    if admission.action != action
        || admission.realm != ChannelRealm::Personal
        || admission.delegated_user_id.is_some()
        || admission.workspace_ref.is_some()
        || target.external_thread_id.is_some()
    {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    let endpoint = read_endpoint(
        tx,
        &admission.instance_id,
        &target.external_conversation_id,
        target.external_thread_id.as_deref(),
        &target.external_recipient_id,
    )?
    .ok_or(CONTROL_UNAVAILABLE)?;
    if endpoint.revision != admission.endpoint_revision
        || endpoint.managed_session_id != admission.managed_session_id
        || endpoint.principal_binding_id != admission.principal_binding_id
        || endpoint.principal_binding_revision != admission.principal_binding_revision
        || endpoint.workspace_ref != admission.workspace_ref
        || endpoint.realm != admission.realm
    {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    Ok(admission)
}

pub(super) fn same_scope(query: &AdmittedRequest, stop: &AdmittedRequest) -> bool {
    query.installation_id == stop.installation_id
        && query.provider_id == stop.provider_id
        && query.instance_id == stop.instance_id
        && query.instance_generation == stop.instance_generation
        && query.local_principal_id == stop.local_principal_id
        && query.principal_binding_id == stop.principal_binding_id
        && query.principal_binding_revision == stop.principal_binding_revision
        && query.endpoint_revision == stop.endpoint_revision
        && query.managed_session_id == stop.managed_session_id
        && query.reply_target == stop.reply_target
}
