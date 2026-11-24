//! One-time sender proof for a personal Weixin account staged after QR confirmation.

use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};

use super::contracts::{require_identifier, ChannelInstance, ChannelRealm};
use super::providers::weixin::{UpdateBatch, WeixinItem, WeixinMessage};

const LIFETIME: Duration = Duration::from_secs(180);
const MAX_FUTURE_SKEW_MS: u64 = 5_000;
const USER_MESSAGE: u32 = 1;
const TEXT_ITEM: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WeixinSelfProofError {
    InvalidCandidate,
    EntropyUnavailable,
    ClockUnavailable,
}

impl fmt::Display for WeixinSelfProofError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidCandidate => "WEIXIN_SELF_PROOF_CANDIDATE_INVALID",
            Self::EntropyUnavailable => "WEIXIN_SELF_PROOF_ENTROPY_UNAVAILABLE",
            Self::ClockUnavailable => "WEIXIN_SELF_PROOF_CLOCK_UNAVAILABLE",
        })
    }
}

impl std::error::Error for WeixinSelfProofError {}

/// Trusted host state for a single attempt. The challenge and candidate identifiers
/// have no Debug or serialization representation.
pub(crate) struct WeixinSelfProof {
    account: CandidateAccount,
    challenge: Option<String>,
    issued_at: Instant,
    issued_unix_ms: u64,
}

struct CandidateAccount {
    instance_id: String,
    installation_id: String,
    generation: u64,
    bot_id: String,
    sender_id: String,
}

/// The identity observation belongs to one staged instance and generation.
/// The host still owns the local authorization and any persistent binding.
pub(crate) struct VerifiedWeixinSender {
    account: CandidateAccount,
    external_event_id: String,
}

impl VerifiedWeixinSender {
    /// Recheck against the current staged instance before using the observation.
    pub(crate) fn matches_instance(&self, instance: &ChannelInstance) -> bool {
        is_staged_personal_weixin(instance)
            && self.account.instance_id == instance.instance_id
            && self.account.installation_id == instance.installation_id
            && self.account.generation == instance.generation
            && self.account.bot_id == instance.external_account_id
    }

    pub(crate) fn external_sender_id(&self) -> &str {
        &self.account.sender_id
    }

    pub(crate) fn external_event_id(&self) -> &str {
        &self.external_event_id
    }
}

impl WeixinSelfProof {
    pub(crate) fn begin(
        instance: &ChannelInstance,
        candidate_user_id: &str,
    ) -> Result<Self, WeixinSelfProofError> {
        if !is_staged_personal_weixin(instance)
            || candidate_user_id == instance.external_account_id
            || [
                instance.instance_id.as_str(),
                instance.installation_id.as_str(),
                instance.external_account_id.as_str(),
                candidate_user_id,
            ]
            .iter()
            .any(|id| require_identifier("WEIXIN_CANDIDATE_ID", id).is_err())
        {
            return Err(WeixinSelfProofError::InvalidCandidate);
        }

        let mut nonce = [0; 16];
        OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| WeixinSelfProofError::EntropyUnavailable)?;
        let challenge = format!("HiMind-{}", URL_SAFE_NO_PAD.encode(nonce));
        let issued_at = Instant::now();
        let issued_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|time| u64::try_from(time.as_millis()).ok())
            .ok_or(WeixinSelfProofError::ClockUnavailable)?;
        Ok(Self {
            account: CandidateAccount {
                instance_id: instance.instance_id.clone(),
                installation_id: instance.installation_id.clone(),
                generation: instance.generation,
                bot_id: instance.external_account_id.clone(),
                sender_id: candidate_user_id.to_owned(),
            },
            challenge: Some(challenge),
            issued_at,
            issued_unix_ms,
        })
    }

    /// The trusted local UI shows this as the exact text for the user to send.
    pub(crate) fn display_text(&mut self) -> Option<&str> {
        self.expire(self.issued_at.elapsed());
        self.challenge.as_deref()
    }

    /// Pass only a batch returned by authenticated polling for this staged bot.
    /// The wire DTO carries neither authenticated account provenance nor a chat-type flag.
    pub(crate) fn verify_authenticated_batch(
        &mut self,
        batch: &UpdateBatch,
    ) -> Option<VerifiedWeixinSender> {
        let elapsed = self.issued_at.elapsed();
        self.expire(elapsed);
        let challenge = self.challenge.as_deref()?;
        let latest_ms = self
            .issued_unix_ms
            .saturating_add(elapsed.as_millis() as u64)
            .saturating_add(MAX_FUTURE_SKEW_MS);
        let message = batch.messages.iter().find(|message| {
            is_exact_reply(message, &self.account, challenge)
                && message
                    .create_time_ms
                    .is_none_or(|ms| (self.issued_unix_ms..=latest_ms).contains(&ms))
        })?;
        // Check the deadline again before consuming the challenge.
        self.expire(self.issued_at.elapsed());
        self.challenge.take()?;
        Some(VerifiedWeixinSender {
            account: CandidateAccount {
                instance_id: self.account.instance_id.clone(),
                installation_id: self.account.installation_id.clone(),
                generation: self.account.generation,
                bot_id: self.account.bot_id.clone(),
                sender_id: self.account.sender_id.clone(),
            },
            external_event_id: message.message_id.clone(),
        })
    }

    fn expire(&mut self, elapsed: Duration) {
        if elapsed >= LIFETIME {
            self.challenge = None;
        }
    }
}

fn is_staged_personal_weixin(instance: &ChannelInstance) -> bool {
    instance.provider_id == "weixin"
        && instance.realm == ChannelRealm::Personal
        && !instance.enabled
        && instance.generation > 0
        && instance.generation <= i64::MAX as u64
}

fn is_exact_reply(message: &WeixinMessage, account: &CandidateAccount, challenge: &str) -> bool {
    // The Octop iLink model has an optional session_id and no group discriminator.
    // A missing or sender-equal session is the limited shape we accept. An opaque
    // different session requires reliable provider evidence before it can be accepted.
    if message.message_type != USER_MESSAGE
        || message.from_user_id != account.sender_id
        || message
            .to_user_id
            .as_deref()
            .is_some_and(|recipient| recipient != account.bot_id)
        || message
            .session_id
            .as_deref()
            .is_some_and(|session| session != account.sender_id)
        || require_identifier("EVENT_ID", &message.message_id).is_err()
    {
        return false;
    }
    matches!(message.items.as_slice(), [WeixinItem { item_type: TEXT_ITEM, text: Some(text) }] if text == challenge)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staged() -> ChannelInstance {
        ChannelInstance {
            instance_id: "proof-instance".into(),
            installation_id: "proof-installation".into(),
            provider_id: "weixin".into(),
            external_account_id: "bot@fixture".into(),
            realm: ChannelRealm::Personal,
            generation: 1,
            enabled: false,
            credential_handle: None,
        }
    }

    fn proof(instance: &ChannelInstance) -> WeixinSelfProof {
        WeixinSelfProof::begin(instance, "qr-user@fixture").unwrap()
    }

    fn reply(challenge: &str) -> WeixinMessage {
        WeixinMessage {
            message_id: "stable-native-event".into(),
            sequence: None,
            from_user_id: "qr-user@fixture".into(),
            to_user_id: Some("bot@fixture".into()),
            session_id: Some("qr-user@fixture".into()),
            create_time_ms: None,
            message_type: USER_MESSAGE,
            items: vec![WeixinItem {
                item_type: TEXT_ITEM,
                text: Some(challenge.into()),
            }],
            context_token: None,
        }
    }

    fn batch(messages: Vec<WeixinMessage>) -> UpdateBatch {
        UpdateBatch {
            next_cursor: None,
            long_poll_timeout_ms: 35_000,
            messages,
        }
    }

    #[test]
    fn accepts_exact_reply_once_and_binds_the_result_to_its_instance() {
        let mut instance = staged();
        let mut proof = proof(&instance);
        let challenge = proof.display_text().unwrap().to_owned();
        let mut wrong = reply(&challenge);
        wrong.from_user_id = "unrelated-user@fixture".into();
        let mut correct = reply(&challenge);
        correct.create_time_ms = Some(proof.issued_unix_ms);
        let incoming = batch(vec![wrong, correct]);

        let verified = proof.verify_authenticated_batch(&incoming).unwrap();
        assert_eq!(verified.external_sender_id(), "qr-user@fixture");
        assert_eq!(verified.external_event_id(), "stable-native-event");
        assert!(verified.matches_instance(&instance));
        instance.generation += 1;
        assert!(!verified.matches_instance(&instance));
        assert!(proof.verify_authenticated_batch(&incoming).is_none());
        assert!(proof.display_text().is_none());
    }

    #[test]
    fn rejects_other_recipients_group_like_sessions_and_nonexact_text() {
        let mut proof = proof(&staged());
        let challenge = proof.display_text().unwrap().to_owned();
        let mut recipient = reply(&challenge);
        recipient.to_user_id = Some("bot-fixture".into());
        let mut group = reply(&challenge);
        group.session_id = Some("some-group@chatroom".into());
        let mut opaque = reply(&challenge);
        opaque.session_id = Some("opaque-session-id".into());
        let mut echo = reply(&challenge);
        echo.message_type = 2;
        let mut media = reply(&challenge);
        media.items[0].item_type = 2;
        let mut mixed = reply(&challenge);
        mixed.items.push(WeixinItem {
            item_type: 2,
            text: None,
        });
        let whitespace = reply(&format!("{challenge} "));
        let mut missing_id = reply(&challenge);
        missing_id.message_id.clear();
        let incoming = batch(vec![
            recipient, group, opaque, echo, media, mixed, whitespace, missing_id,
        ]);
        assert!(proof.verify_authenticated_batch(&incoming).is_none());
        assert!(proof.display_text().is_some());
    }

    #[test]
    fn checks_timestamp_when_supplied_and_supports_absent_optional_wire_fields() {
        let mut proof = proof(&staged());
        let challenge = proof.display_text().unwrap().to_owned();
        let mut stale = reply(&challenge);
        stale.create_time_ms = Some(proof.issued_unix_ms - 1);
        let mut future = reply(&challenge);
        future.create_time_ms = Some(proof.issued_unix_ms + 600_000);
        assert!(proof
            .verify_authenticated_batch(&batch(vec![stale, future]))
            .is_none());

        let mut minimal = reply(&challenge);
        minimal.session_id = None;
        minimal.to_user_id = None;
        assert!(proof
            .verify_authenticated_batch(&batch(vec![minimal]))
            .is_some());
    }

    #[test]
    fn replaces_neither_expired_nor_distinct_attempts_with_a_replayed_challenge() {
        let mut earlier = proof(&staged());
        let mut later = proof(&staged());
        let earlier_text = earlier.display_text().unwrap().to_owned();
        let later_text = later.display_text().unwrap().to_owned();
        assert_ne!(earlier_text, later_text);
        assert_eq!(
            URL_SAFE_NO_PAD
                .decode(earlier_text.strip_prefix("HiMind-").unwrap())
                .unwrap()
                .len(),
            16
        );
        earlier.issued_at -= LIFETIME;
        let replay = batch(vec![reply(&earlier_text)]);
        assert!(earlier.verify_authenticated_batch(&replay).is_none());
        assert!(earlier.display_text().is_none());
        assert!(later.verify_authenticated_batch(&replay).is_none());
        assert_eq!(later.display_text(), Some(later_text.as_str()));
    }

    #[test]
    fn only_a_disabled_personal_weixin_instance_can_start_self_proof() {
        let mut instance = staged();
        assert!(matches!(
            WeixinSelfProof::begin(&instance, ""),
            Err(WeixinSelfProofError::InvalidCandidate)
        ));
        assert!(matches!(
            WeixinSelfProof::begin(&instance, &instance.external_account_id),
            Err(WeixinSelfProofError::InvalidCandidate)
        ));
        instance.enabled = true;
        assert!(matches!(
            WeixinSelfProof::begin(&instance, "qr-user@fixture"),
            Err(WeixinSelfProofError::InvalidCandidate)
        ));
        instance.enabled = false;
        instance.realm = ChannelRealm::Organization {
            connection_id: "org".into(),
        };
        assert!(matches!(
            WeixinSelfProof::begin(&instance, "qr-user@fixture"),
            Err(WeixinSelfProofError::InvalidCandidate)
        ));
    }
}
