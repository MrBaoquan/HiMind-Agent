//! Host-only submission of a frozen, authorized personal Weixin direct reply.

use std::fmt;

use super::contracts::{
    require_identifier, AdmittedRequest, ChannelAction, ChannelInstance, ChannelRealm,
};
use super::local_identity::LocalChannelIdentity;
use super::presentation::{ReplyTextLimit, TextUnits};
use super::registry::ProviderRegistry;
use crate::workspace_registry::Registry;

pub(super) const WEIXIN_QUERY_TEXT_LIMIT: ReplyTextLimit = ReplyTextLimit {
    max_units: WEIXIN_TEXT_LIMIT,
    units: TextUnits::Utf16,
};
use super::credentials::{ChannelSecretStore, SecretPurpose};
use super::providers::weixin::{
    SendReceipt, TextSendRequest, WeixinClient, WeixinContextToken, WeixinError, WeixinErrorKind,
    WeixinToken, WEIXIN_TEXT_LIMIT,
};
use crate::store::local_runs::channel_records::{
    weixin_question_notice, weixin_result_notice, ChannelDeliveryIntent, ChannelDeliveryOutcome,
    ChannelDeliveryRecord, ChannelDeliveryState, ChannelReceiverLease, WeixinPreflightDenial,
};
use crate::store::local_runs::personal_index_files_reply::{
    PersonalIndexReplyBody, FILES_UNAVAILABLE,
};
use crate::store::local_runs::personal_mission_request_store::PersonalInboxPurpose;
use crate::store::local_runs::LocalRunLedger;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WeixinDeliveryError {
    ScopeDenied,
    AdmissionDenied,
    DeliveryMissing,
    DeliveryNotPending,
    GrantMismatch,
    LeaseUnavailable,
    UnsupportedPayload,
    ContextUnavailable,
    AccountUnavailable,
    TransportUnavailable,
    LedgerReadFailed,
    LedgerBeginFailed,
    LedgerFinishFailed,
    LedgerRecoveryFailed,
    ClockRegression,
}

impl fmt::Display for WeixinDeliveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ScopeDenied => "WEIXIN_DELIVERY_SCOPE_DENIED",
            Self::AdmissionDenied => "WEIXIN_DELIVERY_ADMISSION_DENIED",
            Self::DeliveryMissing => "WEIXIN_DELIVERY_MISSING",
            Self::DeliveryNotPending => "WEIXIN_DELIVERY_NOT_PENDING",
            Self::GrantMismatch => "WEIXIN_DELIVERY_GRANT_MISMATCH",
            Self::LeaseUnavailable => "WEIXIN_DELIVERY_LEASE_UNAVAILABLE",
            Self::UnsupportedPayload => "WEIXIN_DELIVERY_PAYLOAD_UNSUPPORTED",
            Self::ContextUnavailable => "WEIXIN_DELIVERY_CONTEXT_UNAVAILABLE",
            Self::AccountUnavailable => "WEIXIN_DELIVERY_ACCOUNT_UNAVAILABLE",
            Self::TransportUnavailable => "WEIXIN_DELIVERY_TRANSPORT_UNAVAILABLE",
            Self::LedgerReadFailed => "WEIXIN_DELIVERY_LEDGER_READ_FAILED",
            Self::LedgerBeginFailed => "WEIXIN_DELIVERY_LEDGER_BEGIN_FAILED",
            Self::LedgerFinishFailed => "WEIXIN_DELIVERY_LEDGER_FINISH_FAILED",
            Self::LedgerRecoveryFailed => "WEIXIN_DELIVERY_LEDGER_RECOVERY_FAILED",
            Self::ClockRegression => "WEIXIN_DELIVERY_CLOCK_REGRESSION",
        })
    }
}

impl std::error::Error for WeixinDeliveryError {}

/// In-process proof tied to exactly one persisted reply and pending attempt.
/// Its admission and outbox facts are read again immediately before submission.
pub(crate) struct WeixinDirectReplyGrant {
    admission: AdmittedRequest,
    intent: ChannelDeliveryIntent,
    expected_attempt: u64,
}

pub(crate) struct WeixinDelivery<'a> {
    ledger: &'a LocalRunLedger,
    secrets: &'a ChannelSecretStore,
}

impl<'a> WeixinDelivery<'a> {
    pub(crate) fn new(ledger: &'a LocalRunLedger, secrets: &'a ChannelSecretStore) -> Self {
        Self { ledger, secrets }
    }

    /// Only the trusted host result writer may request a grant for its authorized
    /// payload. No adapter or public input may select the admission or delivery ID.
    /// Direct replies reserve source_event_id as the exact original native event ID.
    pub(crate) fn authorize_direct_reply(
        &self,
        lease: &ChannelReceiverLease,
        delivery_id: &str,
        admission_request_id: &str,
        now: i64,
    ) -> Result<WeixinDirectReplyGrant, WeixinDeliveryError> {
        let instance = self.require_instance(lease, now)?;
        self.require_lease(lease, now)?;
        let record = self
            .ledger
            .channel_delivery(delivery_id)
            .map_err(|_| WeixinDeliveryError::LedgerReadFailed)?
            .ok_or(WeixinDeliveryError::DeliveryMissing)?;
        if record.state != ChannelDeliveryState::Pending {
            return Err(WeixinDeliveryError::DeliveryNotPending);
        }
        let admission =
            self.revalidate_reply_admission(&record.intent, admission_request_id, now)?;
        validate_direct_reply(&instance, &admission, &record.intent)?;
        Ok(WeixinDirectReplyGrant {
            admission,
            intent: record.intent,
            expected_attempt: record.attempts,
        })
    }

    pub(super) fn send_weixin_question_notice(
        &self,
        lease: &ChannelReceiverLease,
        pending: &ChannelDeliveryRecord,
        owner: &LocalChannelIdentity,
        now: impl FnMut() -> i64,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        self.send_host_notice_with(
            lease,
            pending,
            now,
            |stamp, allowed| {
                self.ledger
                    .begin_weixin_question_delivery(lease, stamp, pending, allowed)
            },
            |delivery_id, stamp| {
                weixin_question_notice::authorize(self.ledger, lease, owner, delivery_id, stamp)
                    .map_err(|_| WeixinDeliveryError::LedgerReadFailed)
            },
            |token| {
                WeixinClient::official(token, None)
                    .map_err(|_| WeixinDeliveryError::TransportUnavailable)
            },
            |transport, request| transport.send_text(request),
        )
    }

    pub(super) fn send_weixin_result_notice(
        &self,
        lease: &ChannelReceiverLease,
        pending: &ChannelDeliveryRecord,
        owner: &LocalChannelIdentity,
        now: impl FnMut() -> i64,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        self.send_host_notice_with(
            lease,
            pending,
            now,
            |stamp, allowed| {
                self.ledger
                    .begin_weixin_result_delivery(lease, stamp, pending, allowed)
            },
            |_, stamp| {
                weixin_result_notice::authorize(self.ledger, lease, owner, pending, stamp)
                    .map_err(|_| WeixinDeliveryError::LedgerReadFailed)
            },
            |token| {
                WeixinClient::official(token, None)
                    .map_err(|_| WeixinDeliveryError::TransportUnavailable)
            },
            |transport, request| transport.send_text(request),
        )
    }

    fn send_host_notice_with<Transport>(
        &self,
        lease: &ChannelReceiverLease,
        pending: &ChannelDeliveryRecord,
        mut now: impl FnMut() -> i64,
        begin: impl Fn(i64, bool) -> Result<ChannelDeliveryRecord, Box<dyn std::error::Error>>,
        expected: impl Fn(&str, i64) -> Result<Option<ChannelDeliveryIntent>, WeixinDeliveryError>,
        prepare: impl FnOnce(WeixinToken) -> Result<Transport, WeixinDeliveryError>,
        send: impl FnOnce(Transport, &TextSendRequest<'_>) -> Result<SendReceipt, WeixinError>,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        let started_at = now();
        let instance = self.require_instance(lease, started_at)?;
        self.require_lease(lease, started_at)?;
        let id = &pending.intent.delivery_id;
        let authorized =
            |stamp| expected(id, stamp).map(|intent| intent.as_ref() == Some(&pending.intent));
        let claim = |stamp, allowed| {
            begin(stamp, allowed).map_err(|_| WeixinDeliveryError::LedgerBeginFailed)
        };
        if !authorized(started_at)? {
            return claim(started_at, false);
        }
        let sender = &pending.intent.target.external_recipient_id;
        let prepared = (|| {
            let context = self.resolve_context(&instance, &pending.intent, sender)?;
            let transport = prepare(self.resolve_account(&instance)?)?;
            Ok((context, transport))
        })();

        let begin_at = now();
        if begin_at < started_at {
            return Err(WeixinDeliveryError::ClockRegression);
        }
        if !authorized(begin_at)? {
            return claim(begin_at, false);
        }
        let (context, transport) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                return self.reject_preflight(
                    lease,
                    begin_at,
                    &pending.intent,
                    pending.attempts,
                    error,
                );
            }
        };
        let claimed = claim(begin_at, true)?;
        if claimed == *pending
            || (claimed.state == ChannelDeliveryState::Rejected
                && claimed.attempts == pending.attempts)
        {
            return Ok(claimed);
        }
        if claimed.state != ChannelDeliveryState::Sending || claimed.intent != pending.intent {
            return Err(WeixinDeliveryError::LedgerBeginFailed);
        }
        let stamp = now();
        let outcome = if stamp >= begin_at
            && self.require_lease(lease, stamp).is_ok()
            && authorized(stamp).unwrap_or(false)
        {
            to_ledger_outcome(send(
                transport,
                &TextSendRequest {
                    to_user_id: sender,
                    client_id: &claimed.intent.client_message_id,
                    text: &claimed.intent.text,
                    context_token: Some(&context),
                },
            ))
        } else {
            not_submitted("WEIXIN_MISSION_NOTICE_AUTHORIZATION_CHANGED")
        };
        self.ledger
            .finish_channel_delivery(id, claimed.attempts, &outcome, now())
            .map_err(|_| WeixinDeliveryError::LedgerFinishFailed)
    }

    /// The supervisor owns the live account lease. This sends at most one frozen
    /// part per attempt. No profile setting or production route invokes it yet.
    pub(crate) fn send_authorized(
        &self,
        lease: &ChannelReceiverLease,
        grant: &WeixinDirectReplyGrant,
        now: impl FnMut() -> i64,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        if grant.admission.action != ChannelAction::Chat
            || self
                .ledger
                .personal_inbox_purpose(&grant.admission.request_id)
                .map_err(|_| WeixinDeliveryError::LedgerReadFailed)?
                != Some(PersonalInboxPurpose::Chat)
        {
            return Err(WeixinDeliveryError::ScopeDenied);
        }
        self.send_frozen(lease, grant, now, |stamp, record| {
            self.ledger
                .begin_channel_delivery(lease, stamp, &record.intent.delivery_id, record.attempts)
                .map_err(|_| WeixinDeliveryError::LedgerBeginFailed)
        })
    }

    /// The outbox claim reconstructs the original stop or query reply and checks
    /// current binding immediately before any transport call. Revoked receipts
    /// settle as known rejections without blocking later unrelated deliveries.
    pub(super) fn send_personal_turn_control(
        &self,
        lease: &ChannelReceiverLease,
        pending: &ChannelDeliveryRecord,
        request_id: &str,
        mut now: impl FnMut() -> i64,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        let deny_if_stale = |stamp| {
            self.ledger
                .begin_personal_turn_delivery(lease, pending, stamp, true)
                .map_err(|_| WeixinDeliveryError::LedgerBeginFailed)
        };
        let grant = match self.authorize_direct_reply(
            lease,
            &pending.intent.delivery_id,
            request_id,
            now(),
        ) {
            Ok(grant) => grant,
            Err(WeixinDeliveryError::AdmissionDenied) => return deny_if_stale(now()),
            Err(error) => return Err(error),
        };
        if !matches!(
            grant.admission.action,
            ChannelAction::Chat | ChannelAction::Query | ChannelAction::Interrupt
        ) {
            return deny_if_stale(now());
        }
        let result = self.send_frozen(lease, &grant, &mut now, |stamp, record| {
            self.ledger
                .begin_personal_turn_delivery(lease, record, stamp, false)
                .map_err(|_| WeixinDeliveryError::LedgerBeginFailed)
        });
        match result {
            Err(WeixinDeliveryError::AdmissionDenied) => deny_if_stale(now()),
            other => other,
        }
    }

    /// Scope is revalidated inside the same write transaction as the outbox claim.
    pub(super) fn send_mission_authorized(
        &self,
        lease: &ChannelReceiverLease,
        grant: &WeixinDirectReplyGrant,
        owner: &LocalChannelIdentity,
        providers: &ProviderRegistry,
        now: impl FnMut() -> i64,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        let purpose = self
            .ledger
            .personal_inbox_purpose(&grant.admission.request_id)
            .map_err(|_| WeixinDeliveryError::LedgerReadFailed)?;
        if !matches!(
            (grant.admission.action, purpose),
            (
                ChannelAction::Query,
                Some(PersonalInboxPurpose::MissionQuery)
            ) | (
                ChannelAction::Chat,
                Some(PersonalInboxPurpose::PersonalMission)
            )
        ) {
            return Err(WeixinDeliveryError::ScopeDenied);
        }
        self.send_frozen(lease, grant, now, |stamp, record| {
            let workspaces = Registry::load().map_err(|_| WeixinDeliveryError::LedgerReadFailed)?;
            self.ledger
                .begin_personal_mission_delivery(
                    lease,
                    &record.intent.delivery_id,
                    record.attempts,
                    owner,
                    &workspaces,
                    providers,
                    WEIXIN_QUERY_TEXT_LIMIT,
                    stamp,
                )
                .map_err(|_| WeixinDeliveryError::LedgerBeginFailed)
        })
    }

    pub(super) fn send_index_files_part(
        &self,
        lease: &ChannelReceiverLease,
        pending: &ChannelDeliveryRecord,
        owner: &LocalChannelIdentity,
        providers: &ProviderRegistry,
        mut now: impl FnMut() -> i64,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        let started = now();
        let instance = self.require_instance(lease, started)?;
        let intent = &pending.intent;
        let read = |stamp| {
            let registry = Registry::load().map_err(|_| WeixinDeliveryError::LedgerReadFailed)?;
            let body = self.ledger.recheck_personal_index_file_part(
                lease,
                intent,
                owner,
                &registry,
                providers,
                WEIXIN_QUERY_TEXT_LIMIT,
                stamp,
            );
            match body {
                Ok(body) => Ok(Some(body)),
                Err(error) if error.to_string() == FILES_UNAVAILABLE => Ok(None),
                Err(_) => Err(WeixinDeliveryError::LedgerReadFailed),
            }
        };
        let body = read(started)?;
        let claim_time = now();
        if claim_time < started {
            return Err(WeixinDeliveryError::ClockRegression);
        }
        let claimed = self
            .ledger
            .claim_personal_index_file_part(
                lease,
                pending,
                owner,
                &Registry::load().map_err(|_| WeixinDeliveryError::LedgerReadFailed)?,
                body.is_some(),
                claim_time,
            )
            .map_err(|_| WeixinDeliveryError::LedgerBeginFailed)?;
        if claimed == *pending || claimed.state == ChannelDeliveryState::Rejected {
            return Ok(claimed);
        }
        let mut valid_now = || {
            let stamp = now();
            if stamp < claim_time || self.require_lease(lease, stamp).is_err() {
                return false;
            }
            read(stamp).is_ok_and(|latest| latest.is_some())
        };
        let mut send = || -> Result<ChannelDeliveryOutcome, WeixinDeliveryError> {
            let recipient = &intent.target.external_recipient_id;
            let context = self.resolve_context(&instance, intent, recipient)?;
            let token = self.resolve_account(&instance)?;
            let client = WeixinClient::official(token, None)
                .map_err(|_| WeixinDeliveryError::TransportUnavailable)?;
            if !valid_now() {
                return Ok(not_submitted("WEIXIN_INDEX_FILES_AUTHORIZATION_CHANGED"));
            }
            match body.ok_or(WeixinDeliveryError::ScopeDenied)? {
                PersonalIndexReplyBody::Text => {
                    Ok(to_ledger_outcome(client.send_text(&TextSendRequest {
                        to_user_id: recipient,
                        client_id: &intent.client_message_id,
                        text: &intent.text,
                        context_token: Some(&context),
                    })))
                }
                PersonalIndexReplyBody::File { filename, bytes } => {
                    let prepared =
                        match client.prepare_file(recipient, filename, &bytes, &mut valid_now) {
                            Ok(prepared) => prepared,
                            Err(_) => {
                                return Ok(not_submitted("WEIXIN_INDEX_FILE_UPLOAD_UNCONFIRMED"))
                            }
                        };
                    if !valid_now() {
                        return Ok(not_submitted("WEIXIN_INDEX_FILES_AUTHORIZATION_CHANGED"));
                    }
                    Ok(to_ledger_outcome(client.send_prepared_file(
                        &prepared,
                        recipient,
                        &intent.client_message_id,
                        &context,
                    )))
                }
            }
        };
        let outcome =
            send().unwrap_or_else(|_| not_submitted("WEIXIN_INDEX_FILES_CONTEXT_UNAVAILABLE"));
        self.ledger
            .finish_channel_delivery(&intent.delivery_id, claimed.attempts, &outcome, now())
            .map_err(|_| WeixinDeliveryError::LedgerFinishFailed)
    }

    fn send_frozen(
        &self,
        lease: &ChannelReceiverLease,
        grant: &WeixinDirectReplyGrant,
        now: impl FnMut() -> i64,
        claim: impl FnOnce(
            i64,
            &ChannelDeliveryRecord,
        ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError>,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        let inbox = self
            .ledger
            .channel_inbox_record(
                &grant.admission.instance_id,
                &grant.admission.external_event_id,
            )
            .map_err(|_| WeixinDeliveryError::LedgerReadFailed)?
            .ok_or(WeixinDeliveryError::ContextUnavailable)?;
        if inbox.request_id != grant.admission.request_id
            || inbox.event.generation != grant.admission.instance_generation
            || inbox.reply_context_handle.is_none()
            || inbox.reply_context_handle != grant.intent.sealed_context_handle
        {
            return Err(WeixinDeliveryError::ContextUnavailable);
        }
        self.send_once_checked(
            lease,
            grant,
            now,
            claim,
            |token| {
                WeixinClient::official(token, None)
                    .map_err(|_| WeixinDeliveryError::TransportUnavailable)
            },
            |client, request| client.send_text(request),
        )
    }

    /// Call once on supervisor startup, before this owner launches any sends.
    /// A previous owner's interrupted Sending row moves only to Unknown.
    pub(crate) fn recover_startup(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> Result<usize, WeixinDeliveryError> {
        self.require_instance(lease, now)?;
        self.ledger
            .recover_channel_sending(lease, now)
            .map_err(|_| WeixinDeliveryError::LedgerRecoveryFailed)
    }

    #[cfg(test)]
    fn send_once<Transport>(
        &self,
        lease: &ChannelReceiverLease,
        grant: &WeixinDirectReplyGrant,
        now: impl FnMut() -> i64,
        prepare: impl FnOnce(WeixinToken) -> Result<Transport, WeixinDeliveryError>,
        send: impl FnOnce(Transport, &TextSendRequest<'_>) -> Result<SendReceipt, WeixinError>,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        self.send_once_checked(
            lease,
            grant,
            now,
            |stamp, record| {
                self.ledger
                    .begin_channel_delivery(
                        lease,
                        stamp,
                        &record.intent.delivery_id,
                        record.attempts,
                    )
                    .map_err(|_| WeixinDeliveryError::LedgerBeginFailed)
            },
            prepare,
            send,
        )
    }

    pub(crate) fn send_once_checked<Transport>(
        &self,
        lease: &ChannelReceiverLease,
        grant: &WeixinDirectReplyGrant,
        mut now: impl FnMut() -> i64,
        claim: impl FnOnce(
            i64,
            &ChannelDeliveryRecord,
        ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError>,
        prepare: impl FnOnce(WeixinToken) -> Result<Transport, WeixinDeliveryError>,
        send: impl FnOnce(Transport, &TextSendRequest<'_>) -> Result<SendReceipt, WeixinError>,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        let started_at = now();
        let instance = self.require_instance(lease, started_at)?;
        self.require_lease(lease, started_at)?;
        let admission = self.revalidate_reply_admission(
            &grant.intent,
            &grant.admission.request_id,
            started_at,
        )?;
        if admission != grant.admission {
            return Err(WeixinDeliveryError::GrantMismatch);
        }
        validate_direct_reply(&instance, &admission, &grant.intent)?;
        let record = self
            .ledger
            .channel_delivery(&grant.intent.delivery_id)
            .map_err(|_| WeixinDeliveryError::LedgerReadFailed)?
            .ok_or(WeixinDeliveryError::DeliveryMissing)?;
        if record.state != ChannelDeliveryState::Pending {
            return Err(WeixinDeliveryError::DeliveryNotPending);
        }
        if record.attempts != grant.expected_attempt || record.intent != grant.intent {
            return Err(WeixinDeliveryError::GrantMismatch);
        }

        let sender = &admission.reply_target.external_recipient_id;
        let context = self.resolve_context(&instance, &record.intent, sender)?;
        let account = self.resolve_account(&instance)?;
        let transport = prepare(account)?;

        let begin_at = now();
        if begin_at < started_at {
            return Err(WeixinDeliveryError::ClockRegression);
        }
        let admission =
            self.revalidate_reply_admission(&grant.intent, &grant.admission.request_id, begin_at)?;
        if admission != grant.admission {
            return Err(WeixinDeliveryError::GrantMismatch);
        }
        let claimed = claim(begin_at, &record)?;
        if claimed == record
            || (claimed.state == ChannelDeliveryState::Rejected
                && claimed.attempts == record.attempts
                && claimed.failure_code.as_deref()
                    == Some(crate::store::local_runs::channel_records::DELIVERY_POLICY_DENIAL))
        {
            return Ok(claimed);
        }
        if claimed.state != ChannelDeliveryState::Sending {
            return Err(WeixinDeliveryError::LedgerBeginFailed);
        }

        // SQLite claims the attempt and validates current ownership before transport.
        // Check the principal again after that claim. A skipped submission is a
        // known rejection, while an external attempt cannot be undone by revocation.
        let submission_at = now();
        let outcome = if claimed.intent != record.intent {
            not_submitted("WEIXIN_FROZEN_INTENT_MISMATCH")
        } else if submission_at < begin_at || submission_at >= lease.expires_at {
            not_submitted("WEIXIN_FENCE_TIME_INVALID")
        } else if self
            .revalidate_reply_admission(&grant.intent, &grant.admission.request_id, submission_at)
            .ok()
            .as_ref()
            != Some(&grant.admission)
        {
            not_submitted("WEIXIN_ADMISSION_CHANGED")
        } else if self.require_lease(lease, submission_at).is_err() {
            not_submitted("WEIXIN_RECEIVER_LEASE_CHANGED")
        } else {
            to_ledger_outcome(send(
                transport,
                &TextSendRequest {
                    to_user_id: sender,
                    client_id: &claimed.intent.client_message_id,
                    text: &claimed.intent.text,
                    context_token: Some(&context),
                },
            ))
        };
        // A write failure after submission deliberately leaves Sending for recovery.
        self.ledger
            .finish_channel_delivery(
                &claimed.intent.delivery_id,
                claimed.attempts,
                &outcome,
                now(),
            )
            .map_err(|_| WeixinDeliveryError::LedgerFinishFailed)
    }

    fn reject_preflight(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
        intent: &ChannelDeliveryIntent,
        attempts: u64,
        error: WeixinDeliveryError,
    ) -> Result<ChannelDeliveryRecord, WeixinDeliveryError> {
        let denial = match error {
            WeixinDeliveryError::ContextUnavailable => WeixinPreflightDenial::Context,
            WeixinDeliveryError::AccountUnavailable => WeixinPreflightDenial::Account,
            WeixinDeliveryError::TransportUnavailable => WeixinPreflightDenial::ClientSetup,
            _ => return Err(error),
        };
        self.ledger
            .reject_weixin_delivery_preflight(lease, now, intent, attempts, denial)
            .map_err(|_| WeixinDeliveryError::LedgerFinishFailed)
    }

    fn require_instance(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> Result<ChannelInstance, WeixinDeliveryError> {
        if lease.provider_id != "weixin" || now < 0 || lease.expires_at <= now {
            return Err(WeixinDeliveryError::ScopeDenied);
        }
        let instance = self
            .ledger
            .channel_instance(&lease.instance_id)
            .map_err(|_| WeixinDeliveryError::LedgerReadFailed)?
            .ok_or(WeixinDeliveryError::ScopeDenied)?;
        if !instance.enabled
            || instance.realm != ChannelRealm::Personal
            || instance.provider_id != lease.provider_id
            || instance.external_account_id != lease.external_account_id
            || instance.generation != lease.generation
        {
            return Err(WeixinDeliveryError::ScopeDenied);
        }
        Ok(instance)
    }

    fn revalidate_admission(
        &self,
        request_id: &str,
        now: i64,
    ) -> Result<AdmittedRequest, WeixinDeliveryError> {
        self.ledger
            .revalidate_channel_admission(request_id, now)
            .map_err(|_| WeixinDeliveryError::AdmissionDenied)
    }

    fn revalidate_reply_admission(
        &self,
        intent: &ChannelDeliveryIntent,
        request_id: &str,
        now: i64,
    ) -> Result<AdmittedRequest, WeixinDeliveryError> {
        if intent
            .delivery_id
            .starts_with(crate::store::local_runs::personal_turn_control_reply::DELIVERY_PREFIX)
        {
            self.ledger
                .revalidate_weixin_turn_reply(request_id, now)
                .map_err(|_| WeixinDeliveryError::AdmissionDenied)
        } else {
            self.revalidate_admission(request_id, now)
        }
    }

    fn resolve_context(
        &self,
        instance: &ChannelInstance,
        intent: &ChannelDeliveryIntent,
        sender: &str,
    ) -> Result<WeixinContextToken, WeixinDeliveryError> {
        let handle = intent
            .sealed_context_handle
            .as_deref()
            .ok_or(WeixinDeliveryError::ContextUnavailable)?;
        let purpose = SecretPurpose::SendContext {
            external_sender_id: sender.to_owned(),
        };
        let resolved = self
            .secrets
            .resolve(instance, &purpose, handle)
            .map_err(|_| WeixinDeliveryError::ContextUnavailable)?;
        WeixinContextToken::new(resolved.expose_secret().to_owned())
            .map_err(|_| WeixinDeliveryError::ContextUnavailable)
    }

    fn require_lease(
        &self,
        lease: &ChannelReceiverLease,
        now: i64,
    ) -> Result<(), WeixinDeliveryError> {
        self.ledger
            .validate_channel_receiver(lease, now)
            .map_err(|_| WeixinDeliveryError::LeaseUnavailable)
    }

    fn resolve_account(
        &self,
        instance: &ChannelInstance,
    ) -> Result<WeixinToken, WeixinDeliveryError> {
        let handle = instance
            .credential_handle
            .as_deref()
            .ok_or(WeixinDeliveryError::AccountUnavailable)?;
        let resolved = self
            .secrets
            .resolve(instance, &SecretPurpose::AccountToken, handle)
            .map_err(|_| WeixinDeliveryError::AccountUnavailable)?;
        let token = WeixinToken::new(resolved.expose_secret().to_owned())
            .map_err(|_| WeixinDeliveryError::AccountUnavailable)?;
        reqwest::header::HeaderValue::from_str(&format!("Bearer {}", token.expose_secret()))
            .map_err(|_| WeixinDeliveryError::AccountUnavailable)?;
        Ok(token)
    }
}

fn validate_direct_reply(
    instance: &ChannelInstance,
    admission: &AdmittedRequest,
    intent: &ChannelDeliveryIntent,
) -> Result<(), WeixinDeliveryError> {
    if admission.instance_id != instance.instance_id
        || admission.instance_generation != instance.generation
        || admission.installation_id != instance.installation_id
        || admission.realm != ChannelRealm::Personal
        || admission.provider_id != instance.provider_id
        || intent.instance_generation != instance.generation
        || intent.source_event_id != admission.external_event_id
        || intent.target != admission.reply_target
    {
        return Err(WeixinDeliveryError::GrantMismatch);
    }
    if intent.target.external_thread_id.is_some()
        || !intent.attachment_handles.is_empty()
        || intent.text.trim().is_empty()
        || intent.text.contains('\0')
        || intent.text.chars().count() > WEIXIN_TEXT_LIMIT
    {
        return Err(WeixinDeliveryError::UnsupportedPayload);
    }
    Ok(())
}

fn to_ledger_outcome(result: Result<SendReceipt, WeixinError>) -> ChannelDeliveryOutcome {
    match result {
        Ok(receipt) => {
            // An optional receipt outside the host's ID limits cannot be persisted.
            // Protocol acceptance still stands. The returned context stays inactive.
            ChannelDeliveryOutcome::Accepted {
                receipt_id: receipt
                    .platform_message_id
                    .filter(|id| require_identifier("RECEIPT_ID", id).is_ok()),
            }
        }
        Err(error) if error.kind == WeixinErrorKind::Rejected => ChannelDeliveryOutcome::Rejected {
            code: "WEIXIN_PLATFORM_REJECTED".into(),
        },
        Err(error) => ChannelDeliveryOutcome::Unknown {
            code: error.send_unconfirmed_code().into(),
        },
    }
}

fn not_submitted(code: &'static str) -> ChannelDeliveryOutcome {
    ChannelDeliveryOutcome::Rejected { code: code.into() }
}

#[cfg(all(test, windows))]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::channels::contracts::{
        ChannelAction, ChannelCapabilities, ContentKind, ConversationKind, EndpointBinding,
        InboundEvent, PrincipalBinding, ProactiveSend, ProviderDefinition, ReceiptCapability,
        CHANNEL_PROTOCOL_VERSION,
    };
    use crate::channels::registry::ProviderRegistry;
    use crate::session_service::runtime::control::SessionRuntimeReference;
    use crate::store::local_runs::channel_bindings::TrustedChannelSessionOwnership;

    struct Fixture {
        root: PathBuf,
        ledger: LocalRunLedger,
        secrets: ChannelSecretStore,
        instance: ChannelInstance,
        lease: ChannelReceiverLease,
        admission: AdmittedRequest,
        principal: PrincipalBinding,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "himind-weixin-delivery-{}-{:032x}",
                std::process::id(),
                rand::random::<u128>()
            ));
            fs::create_dir(&root).unwrap();
            let ledger = LocalRunLedger::new(root.join("local-runs.db"));
            let secrets = ChannelSecretStore::at(root.join("secrets.json"));
            let mut instance = ChannelInstance {
                instance_id: "private-weixin".into(),
                installation_id: "private-installation".into(),
                provider_id: "weixin".into(),
                external_account_id: "personal-bot".into(),
                realm: ChannelRealm::Personal,
                generation: 1,
                enabled: true,
                credential_handle: None,
            };
            instance.credential_handle = Some(
                secrets
                    .put(
                        &instance,
                        &SecretPurpose::AccountToken,
                        None,
                        "fixture-token",
                    )
                    .unwrap()
                    .handle,
            );
            assert!(ledger.register_channel_instance(&instance).unwrap());
            let lease = ledger
                .acquire_channel_receiver(&instance.instance_id, 1, "test-owner", 100, 20)
                .unwrap();
            let session =
                SessionRuntimeReference::new_managed("fixture", "native-session", None, None)
                    .unwrap();
            ledger.register_session_binding(&session).unwrap();
            let principal = PrincipalBinding {
                binding_id: "verified-binding".into(),
                instance_id: instance.instance_id.clone(),
                external_sender_id: "verified-sender".into(),
                local_principal_id: "local-owner".into(),
                delegated_user_id: None,
                realm: ChannelRealm::Personal,
                permitted_workspaces: vec![],
                allowed_actions: vec![ChannelAction::Chat],
                revision: 1,
                expires_at: None,
                revoked: false,
            };
            ledger
                .put_channel_principal_binding(&principal, None)
                .unwrap();
            let endpoint = EndpointBinding {
                instance_id: instance.instance_id.clone(),
                external_conversation_id: "direct-chat".into(),
                external_thread_id: None,
                external_sender_id: principal.external_sender_id.clone(),
                principal_binding_id: principal.binding_id.clone(),
                principal_binding_revision: principal.revision,
                revision: 1,
                realm: ChannelRealm::Personal,
                managed_session_id: session.session_id,
                workspace_ref: None,
            };
            let proof = TrustedChannelSessionOwnership::from_verified_host_operation(
                &instance,
                &principal,
                &endpoint,
                "fixture:ownership",
            )
            .unwrap();
            ledger
                .put_channel_endpoint_binding(&endpoint, None, &proof)
                .unwrap();
            let event = InboundEvent {
                protocol_version: CHANNEL_PROTOCOL_VERSION,
                instance_id: instance.instance_id.clone(),
                generation: 1,
                external_event_id: "native-inbound-1".into(),
                external_conversation_id: endpoint.external_conversation_id,
                external_thread_id: None,
                external_sender_id: principal.external_sender_id.clone(),
                conversation_kind: ConversationKind::Direct,
                text: "fixture question".into(),
                attachment_handles: vec![],
            };
            ledger
                .commit_channel_batch(&lease, None, "fixture-cursor", &[event], 101)
                .unwrap();
            let mut registry = ProviderRegistry::new();
            registry
                .register(ProviderDefinition {
                    provider_id: "weixin".into(),
                    adapter_version: "1.0.0".into(),
                    protocol_version: CHANNEL_PROTOCOL_VERSION,
                    capabilities: ChannelCapabilities {
                        direct_messages: true,
                        groups: false,
                        topics: false,
                        content_kinds: vec![ContentKind::Text],
                        native_actions: false,
                        editing: false,
                        streaming: false,
                        proactive_send: ProactiveSend::RequiresContext,
                        receipts: ReceiptCapability::Accepted,
                        max_text_chars: WEIXIN_TEXT_LIMIT as u32,
                        max_attachment_bytes: 0,
                    },
                })
                .unwrap();
            let (_, admission) = ledger
                .admit_channel_event(
                    &registry,
                    &instance.instance_id,
                    "native-inbound-1",
                    ChannelAction::Chat,
                    102,
                )
                .unwrap();
            Self {
                root,
                ledger,
                secrets,
                instance,
                lease,
                admission,
                principal,
            }
        }

        fn adapter(&self) -> WeixinDelivery<'_> {
            WeixinDelivery::new(&self.ledger, &self.secrets)
        }

        fn seal_for(&self, sender: &str, prior: Option<u64>, context: &str) -> (String, u64) {
            let secret = self
                .secrets
                .put(
                    &self.instance,
                    &SecretPurpose::SendContext {
                        external_sender_id: sender.into(),
                    },
                    prior,
                    context,
                )
                .unwrap();
            (secret.handle, secret.revision)
        }

        fn intent(&self, handle: Option<String>) -> ChannelDeliveryIntent {
            ChannelDeliveryIntent {
                delivery_id: "delivery-1".into(),
                client_message_id: "stable-client-1".into(),
                source_event_id: self.admission.external_event_id.clone(),
                part_index: 0,
                instance_generation: 1,
                target: self.admission.reply_target.clone(),
                text: "frozen response".into(),
                attachment_handles: vec![],
                sealed_context_handle: handle,
            }
        }

        fn reserve(&self, intent: &ChannelDeliveryIntent) {
            assert!(self.ledger.reserve_channel_delivery(intent).unwrap().0);
        }

        fn grant(&self, intent: &ChannelDeliveryIntent) -> WeixinDirectReplyGrant {
            self.adapter()
                .authorize_direct_reply(
                    &self.lease,
                    &intent.delivery_id,
                    &self.admission.request_id,
                    103,
                )
                .unwrap()
        }

        fn stored(&self, intent: &ChannelDeliveryIntent) -> ChannelDeliveryRecord {
            self.ledger
                .channel_delivery(&intent.delivery_id)
                .unwrap()
                .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let (Ok(root), Ok(temp)) = (
                self.root.canonicalize(),
                std::env::temp_dir().canonicalize(),
            ) {
                if root.parent() == Some(temp.as_path())
                    && root.file_name().is_some_and(|name| {
                        name.to_string_lossy()
                            .starts_with("himind-weixin-delivery-")
                    })
                {
                    let _ = fs::remove_dir_all(root);
                }
            }
        }
    }

    fn failure(kind: WeixinErrorKind) -> WeixinError {
        WeixinError {
            kind,
            http_status: None,
            api_code: None,
            reason: "fixture result",
        }
    }

    #[test]
    fn lost_response_records_unknown_and_every_future_send_requires_a_non_unknown_attempt() {
        let f = Fixture::new();
        let (handle, _) = f.seal_for("verified-sender", None, "fixture-context");
        let intent = f.intent(Some(handle));
        f.reserve(&intent);
        let grant = f.grant(&intent);
        let calls = Cell::new(0);
        let outcome = f
            .adapter()
            .send_once(
                &f.lease,
                &grant,
                || 104,
                |token| {
                    assert_eq!(token.expose_secret(), "fixture-token");
                    Ok(())
                },
                |(), request| {
                    calls.set(calls.get() + 1);
                    assert_eq!(request.client_id, "stable-client-1");
                    assert_eq!(request.text, "frozen response");
                    assert_eq!(request.to_user_id, "verified-sender");
                    assert_eq!(
                        request.context_token.unwrap().expose_secret(),
                        "fixture-context"
                    );
                    Err(failure(WeixinErrorKind::Unknown))
                },
            )
            .unwrap();
        assert_eq!(outcome.state, ChannelDeliveryState::Unknown);
        assert_eq!(outcome.attempts, 1);
        assert_eq!(f.stored(&intent), outcome);
        assert!(!f
            .ledger
            .retry_rejected_channel_delivery(&intent.delivery_id, 1)
            .unwrap());
        let repeated = f.adapter().send_once(
            &f.lease,
            &grant,
            || 106,
            |_| Ok(()),
            |(), _| {
                calls.set(calls.get() + 1);
                Err(failure(WeixinErrorKind::Unknown))
            },
        );
        assert_eq!(
            repeated.err(),
            Some(WeixinDeliveryError::DeliveryNotPending)
        );
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn context_bound_to_a_different_sender_fails_before_preparing_transport() {
        let f = Fixture::new();
        let intent = f.intent(Some(f.seal_for("other-sender", None, "other-secret").0));
        f.reserve(&intent);
        let grant = f.grant(&intent);
        let result = f.adapter().send_once::<()>(
            &f.lease,
            &grant,
            || 104,
            |_| panic!("wrong sender cannot prepare transport"),
            |(), _| panic!("wrong sender cannot submit"),
        );
        assert_eq!(result.err(), Some(WeixinDeliveryError::ContextUnavailable));
        assert_eq!(f.stored(&intent).state, ChannelDeliveryState::Pending);
        assert_eq!(f.stored(&intent).attempts, 0);
    }

    #[test]
    fn missing_context_leaves_the_pending_attempt_unclaimed() {
        let f = Fixture::new();
        let intent = f.intent(None);
        f.reserve(&intent);
        let result = f.adapter().send_once::<()>(
            &f.lease,
            &f.grant(&intent),
            || 104,
            |_| panic!("missing context cannot prepare transport"),
            |(), _| panic!("missing context cannot submit"),
        );
        assert_eq!(result.err(), Some(WeixinDeliveryError::ContextUnavailable));
        assert_eq!(f.stored(&intent).attempts, 0);
    }

    #[test]
    fn a_principal_revoked_during_client_preparation_denies_the_send() {
        let f = Fixture::new();
        let intent = f.intent(Some(
            f.seal_for("verified-sender", None, "fixture-context").0,
        ));
        f.reserve(&intent);
        let result = f.adapter().send_once(
            &f.lease,
            &f.grant(&intent),
            || 104,
            |_| {
                let mut revoked = f.principal.clone();
                revoked.revision += 1;
                revoked.revoked = true;
                f.ledger
                    .put_channel_principal_binding(&revoked, Some(1))
                    .unwrap();
                Ok(())
            },
            |(), _| panic!("revoked principal cannot submit"),
        );
        assert_eq!(result.err(), Some(WeixinDeliveryError::AdmissionDenied));
        assert_eq!(f.stored(&intent).attempts, 0);
    }

    #[test]
    fn an_old_lease_cannot_submit_after_ownership_changes() {
        let f = Fixture::new();
        let intent = f.intent(Some(
            f.seal_for("verified-sender", None, "fixture-context").0,
        ));
        f.reserve(&intent);
        let result = f.adapter().send_once(
            &f.lease,
            &f.grant(&intent),
            || 105,
            |_| {
                assert!(f.ledger.release_channel_receiver(&f.lease, 104).unwrap());
                f.ledger
                    .acquire_channel_receiver(&f.instance.instance_id, 1, "next-owner", 104, 20)
                    .unwrap();
                Ok(())
            },
            |(), _| panic!("old owner cannot submit"),
        );
        assert_eq!(result.err(), Some(WeixinDeliveryError::LedgerBeginFailed));
        assert_eq!(f.stored(&intent).attempts, 0);
    }

    #[test]
    fn an_attempt_whose_lease_expires_after_claim_is_rejected_without_submitting() {
        let f = Fixture::new();
        let intent = f.intent(Some(
            f.seal_for("verified-sender", None, "fixture-context").0,
        ));
        f.reserve(&intent);
        let mut times = [104, 105, 120, 120].into_iter();
        let result = f
            .adapter()
            .send_once(
                &f.lease,
                &f.grant(&intent),
                || times.next().unwrap(),
                |_| Ok(()),
                |(), _| panic!("expired attempt cannot submit"),
            )
            .unwrap();
        assert_eq!(result.attempts, 1);
        assert_eq!(result.state, ChannelDeliveryState::Rejected);
        assert_eq!(
            result.failure_code.as_deref(),
            Some("WEIXIN_FENCE_TIME_INVALID")
        );
    }

    #[test]
    fn released_lease_after_claim_cannot_submit() {
        let f = Fixture::new();
        let intent = f.intent(Some(
            f.seal_for("verified-sender", None, "fixture-context").0,
        ));
        f.reserve(&intent);
        let mut clock_calls = 0;
        let result = f
            .adapter()
            .send_once(
                &f.lease,
                &f.grant(&intent),
                || {
                    clock_calls += 1;
                    if clock_calls == 3 {
                        assert!(f.ledger.release_channel_receiver(&f.lease, 105).unwrap());
                        f.ledger
                            .acquire_channel_receiver(
                                &f.instance.instance_id,
                                1,
                                "next-owner",
                                105,
                                20,
                            )
                            .unwrap();
                    }
                    105
                },
                |_| Ok(()),
                |(), _| panic!("released owner cannot submit"),
            )
            .unwrap();
        assert_eq!(result.attempts, 1);
        assert_eq!(result.state, ChannelDeliveryState::Rejected);
        assert_eq!(
            result.failure_code.as_deref(),
            Some("WEIXIN_RECEIVER_LEASE_CHANGED")
        );
    }

    #[test]
    fn an_unrelated_outbox_source_or_changed_target_cannot_mint_a_grant() {
        let f = Fixture::new();
        let mut foreign_source = f.intent(None);
        foreign_source.source_event_id = "arbitrary-app-event".into();
        f.reserve(&foreign_source);
        let mut wrong_target = f.intent(None);
        wrong_target.delivery_id = "delivery-other-target".into();
        wrong_target.client_message_id = "client-other-target".into();
        wrong_target.target.external_recipient_id = "another-recipient".into();
        f.reserve(&wrong_target);
        for invalid in [&foreign_source, &wrong_target] {
            let result = f.adapter().authorize_direct_reply(
                &f.lease,
                &invalid.delivery_id,
                &f.admission.request_id,
                103,
            );
            assert_eq!(result.err(), Some(WeixinDeliveryError::GrantMismatch));
            assert_eq!(f.stored(invalid).attempts, 0);
        }
    }

    #[test]
    fn explicit_retry_of_known_rejection_reuses_frozen_id_and_context_after_rotation() {
        let f = Fixture::new();
        let (frozen, revision) = f.seal_for("verified-sender", None, "frozen-context");
        let intent = f.intent(Some(frozen));
        f.reserve(&intent);
        let first = f
            .adapter()
            .send_once(
                &f.lease,
                &f.grant(&intent),
                || 104,
                |_| Ok(()),
                |(), req| {
                    assert_eq!(req.client_id, "stable-client-1");
                    Err(failure(WeixinErrorKind::Rejected))
                },
            )
            .unwrap();
        assert_eq!(first.state, ChannelDeliveryState::Rejected);
        f.seal_for("verified-sender", Some(revision), "new-context");
        assert!(f
            .ledger
            .retry_rejected_channel_delivery(&intent.delivery_id, 1)
            .unwrap());
        let second = f
            .adapter()
            .send_once(
                &f.lease,
                &f.grant(&intent),
                || 106,
                |_| Ok(()),
                |(), req| {
                    assert_eq!(req.client_id, "stable-client-1");
                    assert_eq!(req.context_token.unwrap().expose_secret(), "frozen-context");
                    Ok(SendReceipt {
                        platform_message_id: Some("receipt-2".into()),
                        context_token: None,
                    })
                },
            )
            .unwrap();
        assert_eq!(second.state, ChannelDeliveryState::Accepted);
        assert_eq!(second.attempts, 2);
        assert_eq!(second.platform_receipt_id.as_deref(), Some("receipt-2"));
    }

    #[test]
    fn startup_recovers_a_pending_network_outcome_as_unknown_without_resubmission() {
        let f = Fixture::new();
        let intent = f.intent(None);
        f.reserve(&intent);
        f.ledger
            .begin_channel_delivery(&f.lease, 103, &intent.delivery_id, 0)
            .unwrap();
        assert!(f.ledger.release_channel_receiver(&f.lease, 104).unwrap());
        let new = f
            .ledger
            .acquire_channel_receiver(&f.instance.instance_id, 1, "new-owner", 104, 20)
            .unwrap();
        assert_eq!(
            f.adapter().recover_startup(&f.lease, 105).err(),
            Some(WeixinDeliveryError::LedgerRecoveryFailed)
        );
        assert_eq!(f.adapter().recover_startup(&new, 105).unwrap(), 1);
        assert_eq!(f.stored(&intent).state, ChannelDeliveryState::Unknown);
        assert_eq!(f.stored(&intent).attempts, 1);
    }
}
