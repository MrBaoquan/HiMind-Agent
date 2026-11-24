//! Freeze control acknowledgements and reauthorize their exact outbound intent.

use super::channel_records::{
    require_live_lease, ChannelDeliveryAuthorization, ChannelDeliveryIntent, ChannelDeliveryRecord,
    ChannelReceiverLease,
};
use super::channel_session_profiles::read_owned_profile;
use super::personal_turn_control::{
    control_action, denied_control, exact_terminal, live_control, parse_stop_command,
    persisted_event, read_ref, same_scope, PersonalStopStatus, TurnRef, CONTROL_UNAVAILABLE,
};
use super::LocalRunLedger;
use crate::channels::contracts::{inbound_request_id, ChannelAction};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::error::Error;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub(crate) const DELIVERY_PREFIX: &str = "imturn-";
pub(crate) const DELIVERY_STILL_AUTHORIZED: &str = "CHANNEL_TURN_DELIVERY_STILL_AUTHORIZED";

pub(super) fn migrate(cx: &Connection) -> Result<()> {
    cx.execute_batch(
        "CREATE TABLE IF NOT EXISTS channel_personal_turn_replies (
            request_id TEXT PRIMARY KEY REFERENCES channel_admissions(request_id),
            text TEXT NOT NULL CHECK(length(text) BETWEEN 1 AND 256)
         );",
    )?;
    Ok(())
}

pub(crate) enum PersonalTurnReply {
    Active(String),
    NoActive,
    Stop,
}

impl PersonalTurnReply {
    fn text(&self, status: PersonalStopStatus) -> String {
        match self {
            Self::Active(reference) => {
                format!("停止当前这一轮可发送 /stop {reference}，5 分钟内有效。")
            }
            Self::NoActive => "当前没有运行中的对话轮次。".into(),
            Self::Stop => match status {
                PersonalStopStatus::Stopped => "这一轮已停止。".into(),
                PersonalStopStatus::Ended => "这一轮已经结束。".into(),
                PersonalStopStatus::Unconfirmed => "停止结果待确认。".into(),
            },
        }
    }
}

impl LocalRunLedger {
    pub(crate) fn has_personal_turn_reply(&self, request_id: &str) -> Result<bool> {
        Ok(self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_personal_turn_replies WHERE request_id=?1)",
            [request_id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn freeze_personal_turn_reply(
        &self,
        lease: &ChannelReceiverLease,
        event_id: &str,
        reply: PersonalTurnReply,
        now: i64,
    ) -> Result<()> {
        let mut cx = self.connection()?;
        let tx = cx.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_lease(&tx, lease, now)?;
        let (request, event) = source_on(&tx, lease, event_id, now)?;
        let mut status = PersonalStopStatus::Unconfirmed;
        match (&reply, request.action) {
            (PersonalTurnReply::Active(key), ChannelAction::Query) => {
                let reference = read_ref(&tx, "query_request_id", &request.request_id)?
                    .ok_or(CONTROL_UNAVAILABLE)?;
                if reference.turn_ref != *key || now >= reference.expires_at {
                    return Err(CONTROL_UNAVAILABLE.into());
                }
            }
            (PersonalTurnReply::NoActive, ChannelAction::Query) => {
                if read_ref(&tx, "query_request_id", &request.request_id)?.is_some() {
                    return Err(CONTROL_UNAVAILABLE.into());
                }
            }
            (PersonalTurnReply::Stop, ChannelAction::Interrupt) => {
                let reference = check_stop_reference(&tx, &request, &event.text, now)?;
                let profile = read_owned_profile(
                    self,
                    &tx,
                    &request.managed_session_id,
                    &request.installation_id,
                    &request.local_principal_id,
                )?
                .ok_or(CONTROL_UNAVAILABLE)?;
                status = exact_terminal(&tx, &reference, &profile)?
                    .unwrap_or(PersonalStopStatus::Unconfirmed);
            }
            _ => return Err(CONTROL_UNAVAILABLE.into()),
        }
        tx.execute(
            "INSERT OR IGNORE INTO channel_personal_turn_replies(request_id,text) VALUES(?1,?2)",
            params![request.request_id, reply.text(status)],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn reserve_personal_turn_reply(
        &self,
        lease: &ChannelReceiverLease,
        event_id: &str,
        now: i64,
    ) -> Result<()> {
        let mut cx = self.connection()?;
        let tx = cx.transaction()?;
        require_live_lease(&tx, lease, now)?;
        let intent = reply_intent_on(&tx, lease, event_id, now)?;
        tx.commit()?;
        self.reserve_channel_delivery(&intent)?;
        Ok(())
    }

    pub(crate) fn begin_personal_turn_delivery(
        &self,
        lease: &ChannelReceiverLease,
        pending: &ChannelDeliveryRecord,
        stamp: i64,
        only_reject: bool,
    ) -> Result<ChannelDeliveryRecord> {
        self.begin_channel_delivery_checked(
            lease,
            stamp,
            &pending.intent.delivery_id,
            pending.attempts,
            |tx, record| {
                let expected = reply_intent_on(tx, lease, &record.intent.source_event_id, stamp);
                match expected {
                    Ok(intent) if intent == record.intent && only_reject => {
                        Err(DELIVERY_STILL_AUTHORIZED.into())
                    }
                    Ok(intent) if intent == record.intent => {
                        Ok(ChannelDeliveryAuthorization::Submit)
                    }
                    Ok(_) => Ok(ChannelDeliveryAuthorization::NoLongerAuthorized),
                    Err(error) if denied_control(error.to_string().as_str()) => {
                        Ok(ChannelDeliveryAuthorization::NoLongerAuthorized)
                    }
                    Err(error) => Err(error),
                }
            },
        )
    }
}

fn source_on(
    tx: &Transaction<'_>,
    lease: &ChannelReceiverLease,
    event_id: &str,
    now: i64,
) -> Result<(
    crate::channels::contracts::AdmittedRequest,
    crate::channels::contracts::InboundEvent,
)> {
    let event = persisted_event(tx, &lease.instance_id, event_id)?;
    let action = control_action(&event.text).ok_or(CONTROL_UNAVAILABLE)?;
    let request_id = inbound_request_id(&lease.instance_id, event_id)?;
    let source = live_control(tx, &request_id, action, now)?;
    if source.instance_id != lease.instance_id
        || source.instance_generation != lease.generation
        || source.external_event_id != event_id
        || event.instance_id != lease.instance_id
        || event.generation != lease.generation
        || event.external_event_id != event_id
    {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    Ok((source, event))
}

fn check_stop_reference(
    tx: &Transaction<'_>,
    stop: &crate::channels::contracts::AdmittedRequest,
    command: &str,
    now: i64,
) -> Result<TurnRef> {
    let key = parse_stop_command(command).ok_or(CONTROL_UNAVAILABLE)?;
    let reference = read_ref(tx, "turn_ref", key)?.ok_or(CONTROL_UNAVAILABLE)?;
    let query = live_control(tx, &reference.query_request_id, ChannelAction::Query, now)?;
    if !same_scope(&query, stop) || reference.session_id != stop.managed_session_id {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    Ok(reference)
}

fn reply_intent_on(
    tx: &Transaction<'_>,
    lease: &ChannelReceiverLease,
    event_id: &str,
    now: i64,
) -> Result<ChannelDeliveryIntent> {
    let (request, event) = source_on(tx, lease, event_id, now)?;
    if request.action == ChannelAction::Interrupt {
        check_stop_reference(tx, &request, &event.text, now)?;
    } else if read_ref(tx, "query_request_id", &request.request_id)?
        .is_some_and(|reference| now >= reference.expires_at)
    {
        return Err(CONTROL_UNAVAILABLE.into());
    }
    let (text, context): (String, Option<String>) = tx
        .query_row(
            "SELECT r.text,c.context_handle FROM channel_personal_turn_replies r
         JOIN channel_inbox i ON i.request_id=r.request_id
         LEFT JOIN channel_inbox_reply_contexts c USING(instance_id,external_event_id)
         WHERE r.request_id=?1",
            [&request.request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(CONTROL_UNAVAILABLE)?;
    let context = context.ok_or(CONTROL_UNAVAILABLE)?;
    let id = format!(
        "{DELIVERY_PREFIX}{:x}",
        Sha256::digest(request.request_id.as_bytes())
    );
    Ok(ChannelDeliveryIntent {
        delivery_id: id.clone(),
        client_message_id: id,
        source_event_id: request.external_event_id,
        part_index: 0,
        instance_generation: request.instance_generation,
        target: request.reply_target,
        text,
        attachment_handles: Vec::new(),
        sealed_context_handle: Some(context),
    })
}
