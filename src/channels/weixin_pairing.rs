//! In-memory QR pairing for a trusted host caller. Confirmation yields candidate credentials.

use std::fmt;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rand::{rngs::OsRng, RngCore};

use super::providers::weixin::{
    PairingCode, QrStart, QrStatus, WeixinClient, WeixinError, WeixinToken,
};

const MAX_PAIRING_TTL: Duration = Duration::from_secs(8 * 60);

pub(crate) trait WeixinTransport {
    fn fetch_qr(&self) -> Result<QrStart, WeixinError>;
    fn poll_qr(&self, code: &PairingCode) -> Result<QrStatus, WeixinError>;
}

impl WeixinTransport for WeixinClient {
    fn fetch_qr(&self) -> Result<QrStart, WeixinError> {
        WeixinClient::fetch_qr(self)
    }

    fn poll_qr(&self, code: &PairingCode) -> Result<QrStatus, WeixinError> {
        WeixinClient::poll_qr(self, code)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct WeixinPairingId([u8; 16]);

pub(crate) struct WeixinPairingStart {
    pub(crate) attempt_id: WeixinPairingId,
    pub(crate) expires_at: Instant,
    /// Encode as a local QR payload. Treat it as sensitive until the attempt ends.
    pub(crate) display_payload: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WeixinPairingStatus {
    Waiting,
    Scanned,
    Expired,
    Cancelled,
    Confirmed,
}

pub(crate) enum WeixinPairingPoll {
    Status(WeixinPairingStatus),
    Confirmed(WeixinPairingCredentials),
}

/// Only the poll that first consumes a valid confirmation receives these values.
/// `candidate_user_id` still requires independent sender verification.
pub(crate) struct WeixinPairingCredentials {
    pub(crate) token: WeixinToken,
    pub(crate) account_id: String,
    pub(crate) candidate_user_id: String,
    pub(crate) base_url: String,
}

#[derive(Debug)]
pub(crate) enum WeixinPairingError {
    InvalidTtl,
    EntropyUnavailable,
    StateUnavailable,
    AttemptInProgress,
    UnknownAttempt,
    PollInProgress,
    ExpiredDuringStart,
    Transport(WeixinError),
}

impl fmt::Display for WeixinPairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidTtl => "WEIXIN_PAIRING_TTL_INVALID",
            Self::EntropyUnavailable => "WEIXIN_PAIRING_ENTROPY_UNAVAILABLE",
            Self::StateUnavailable => "WEIXIN_PAIRING_STATE_UNAVAILABLE",
            Self::AttemptInProgress => "WEIXIN_PAIRING_ATTEMPT_IN_PROGRESS",
            Self::UnknownAttempt => "WEIXIN_PAIRING_ATTEMPT_UNKNOWN",
            Self::PollInProgress => "WEIXIN_PAIRING_POLL_IN_PROGRESS",
            Self::ExpiredDuringStart => "WEIXIN_PAIRING_EXPIRED_DURING_START",
            Self::Transport(error) => return fmt::Display::fmt(error, f),
        })
    }
}

impl std::error::Error for WeixinPairingError {}

enum Stage {
    Starting,
    Pending {
        // The in-flight poll owns the only copy of the code.
        code: Option<PairingCode>,
        scanned: bool,
    },
    Finished(WeixinPairingStatus),
}

struct Attempt {
    id: WeixinPairingId,
    expires_at: Instant,
    stage: Stage,
}

impl Attempt {
    fn expire(&mut self) {
        if !matches!(self.stage, Stage::Finished(_)) && Instant::now() >= self.expires_at {
            self.stage = Stage::Finished(WeixinPairingStatus::Expired);
        }
    }

    fn status(&self) -> WeixinPairingStatus {
        match &self.stage {
            Stage::Starting | Stage::Pending { scanned: false, .. } => WeixinPairingStatus::Waiting,
            Stage::Pending { scanned: true, .. } => WeixinPairingStatus::Scanned,
            Stage::Finished(status) => *status,
        }
    }
}

/// Give each authorized local owner a pairing slot. Call the transport methods on a
/// blocking worker. The host still owns UI authentication, persistence and provisioning.
pub(crate) struct WeixinPairing<T = WeixinClient> {
    transport: T,
    ttl: Duration,
    current: Mutex<Option<Attempt>>,
}

impl<T: WeixinTransport> WeixinPairing<T> {
    pub(crate) fn new(transport: T, ttl: Duration) -> Result<Self, WeixinPairingError> {
        if ttl.is_zero() || ttl > MAX_PAIRING_TTL {
            return Err(WeixinPairingError::InvalidTtl);
        }
        Ok(Self {
            transport,
            ttl,
            current: Mutex::new(None),
        })
    }

    pub(crate) fn begin(&self) -> Result<WeixinPairingStart, WeixinPairingError> {
        let attempt_id = {
            let mut current = self.lock()?;
            if let Some(attempt) = current.as_mut() {
                attempt.expire();
                if !matches!(attempt.stage, Stage::Finished(_)) {
                    return Err(WeixinPairingError::AttemptInProgress);
                }
            }
            let mut random = [0; 16];
            OsRng
                .try_fill_bytes(&mut random)
                .map_err(|_| WeixinPairingError::EntropyUnavailable)?;
            let id = WeixinPairingId(random);
            *current = Some(Attempt {
                id,
                expires_at: Instant::now() + self.ttl,
                stage: Stage::Starting,
            });
            id
        };

        let start = self.transport.fetch_qr();
        let mut current = self.lock()?;
        let attempt = find_attempt(&mut current, attempt_id)?;
        if !matches!(attempt.stage, Stage::Starting) {
            return Err(WeixinPairingError::ExpiredDuringStart);
        }
        let QrStart {
            qrcode,
            display_payload,
        } = match start {
            Ok(start) => start,
            Err(error) => {
                *current = None;
                return Err(WeixinPairingError::Transport(error));
            }
        };
        attempt.stage = Stage::Pending {
            code: Some(qrcode),
            scanned: false,
        };
        Ok(WeixinPairingStart {
            attempt_id,
            expires_at: attempt.expires_at,
            display_payload,
        })
    }

    pub(crate) fn status(
        &self,
        id: WeixinPairingId,
    ) -> Result<WeixinPairingStatus, WeixinPairingError> {
        let mut current = self.lock()?;
        Ok(find_attempt(&mut current, id)?.status())
    }

    pub(crate) fn cancel(
        &self,
        id: WeixinPairingId,
    ) -> Result<WeixinPairingStatus, WeixinPairingError> {
        let mut current = self.lock()?;
        let attempt = find_attempt(&mut current, id)?;
        if !matches!(attempt.stage, Stage::Finished(_)) {
            attempt.stage = Stage::Finished(WeixinPairingStatus::Cancelled);
        }
        Ok(attempt.status())
    }

    pub(crate) fn poll(
        &self,
        id: WeixinPairingId,
    ) -> Result<WeixinPairingPoll, WeixinPairingError> {
        let code = {
            let mut current = self.lock()?;
            let attempt = find_attempt(&mut current, id)?;
            match &mut attempt.stage {
                Stage::Starting => return Err(WeixinPairingError::AttemptInProgress),
                Stage::Pending { code, .. } => {
                    code.take().ok_or(WeixinPairingError::PollInProgress)?
                }
                Stage::Finished(status) => return Ok(WeixinPairingPoll::Status(*status)),
            }
        };

        let response = self.transport.poll_qr(&code);
        let mut current = self.lock()?;
        let attempt = find_attempt(&mut current, id)?;
        let (pending_code, was_scanned) = match &mut attempt.stage {
            Stage::Pending { code, scanned } if code.is_none() => (code, scanned),
            Stage::Finished(status) => return Ok(WeixinPairingPoll::Status(*status)),
            _ => return Err(WeixinPairingError::StateUnavailable),
        };
        match response {
            Ok(QrStatus::Waiting) => *pending_code = Some(code),
            Ok(QrStatus::Scanned) => {
                *was_scanned = true;
                *pending_code = Some(code);
            }
            Ok(QrStatus::Expired) => attempt.stage = Stage::Finished(WeixinPairingStatus::Expired),
            Ok(QrStatus::Confirmed {
                token,
                account_id,
                user_id,
                base_url,
            }) => {
                attempt.stage = Stage::Finished(WeixinPairingStatus::Confirmed);
                return Ok(WeixinPairingPoll::Confirmed(WeixinPairingCredentials {
                    token,
                    account_id,
                    candidate_user_id: user_id,
                    base_url,
                }));
            }
            Err(error) => {
                *pending_code = Some(code);
                return Err(WeixinPairingError::Transport(error));
            }
        }
        Ok(WeixinPairingPoll::Status(attempt.status()))
    }

    fn lock(&self) -> Result<MutexGuard<'_, Option<Attempt>>, WeixinPairingError> {
        self.current
            .lock()
            .map_err(|_| WeixinPairingError::StateUnavailable)
    }
}

fn find_attempt(
    current: &mut Option<Attempt>,
    id: WeixinPairingId,
) -> Result<&mut Attempt, WeixinPairingError> {
    let attempt = current
        .as_mut()
        .filter(|attempt| attempt.id == id)
        .ok_or(WeixinPairingError::UnknownAttempt)?;
    attempt.expire();
    Ok(attempt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
    use std::thread;

    fn start() -> Result<QrStart, WeixinError> {
        Ok(QrStart {
            qrcode: PairingCode::new("test-poll-code".into())?,
            display_payload: "test-display".into(),
        })
    }

    fn confirmed() -> QrStatus {
        QrStatus::Confirmed {
            token: WeixinToken::new("test-account-token".into()).unwrap(),
            account_id: "bot@native".into(),
            user_id: "user@native".into(),
            base_url: "https://ilinkai.weixin.qq.com/".into(),
        }
    }

    #[derive(Default)]
    struct Scripted(Mutex<VecDeque<QrStatus>>);

    impl WeixinTransport for Scripted {
        fn fetch_qr(&self) -> Result<QrStart, WeixinError> {
            start()
        }

        fn poll_qr(&self, code: &PairingCode) -> Result<QrStatus, WeixinError> {
            assert_eq!(code.expose_secret(), "test-poll-code");
            Ok(self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected wire poll"))
        }
    }

    fn pairing<T: WeixinTransport>(wire: T) -> WeixinPairing<T> {
        WeixinPairing::new(wire, Duration::from_secs(90)).unwrap()
    }

    fn assert_poll_status<T: WeixinTransport>(
        pairing: &WeixinPairing<T>,
        id: WeixinPairingId,
        expected: WeixinPairingStatus,
    ) {
        match pairing.poll(id).unwrap() {
            WeixinPairingPoll::Status(actual) => assert_eq!(actual, expected),
            WeixinPairingPoll::Confirmed(_) => panic!("unexpected credentials"),
        }
    }

    #[test]
    fn confirm_returns_candidate_credentials_exactly_once() {
        let pairing = pairing(Scripted(Mutex::new(VecDeque::from([
            QrStatus::Waiting,
            QrStatus::Scanned,
            QrStatus::Waiting,
            confirmed(),
        ]))));
        let started = pairing.begin().unwrap();
        let id = started.attempt_id;
        assert_eq!(started.display_payload, "test-display");
        assert!(started.expires_at > Instant::now());
        assert!(matches!(
            pairing.begin(),
            Err(WeixinPairingError::AttemptInProgress)
        ));
        assert_poll_status(&pairing, id, WeixinPairingStatus::Waiting);
        assert_poll_status(&pairing, id, WeixinPairingStatus::Scanned);
        assert_poll_status(&pairing, id, WeixinPairingStatus::Scanned);
        let WeixinPairingPoll::Confirmed(credentials) = pairing.poll(id).unwrap() else {
            panic!("confirmation was not returned");
        };
        assert_eq!(credentials.token.expose_secret(), "test-account-token");
        assert_eq!(credentials.account_id, "bot@native");
        assert_eq!(credentials.candidate_user_id, "user@native");
        assert_eq!(credentials.base_url, "https://ilinkai.weixin.qq.com/");
        assert_eq!(pairing.status(id).unwrap(), WeixinPairingStatus::Confirmed);
        assert_eq!(pairing.cancel(id).unwrap(), WeixinPairingStatus::Confirmed);
        assert_poll_status(&pairing, id, WeixinPairingStatus::Confirmed);
    }

    #[test]
    fn platform_expiry_is_terminal_and_a_new_service_rejects_old_ids() {
        let old = pairing(Scripted(Mutex::new(VecDeque::from([QrStatus::Expired]))));
        let id = old.begin().unwrap().attempt_id;
        assert_poll_status(&old, id, WeixinPairingStatus::Expired);
        assert_poll_status(&old, id, WeixinPairingStatus::Expired);
        let restarted = pairing(Scripted::default());
        let new_id = restarted.begin().unwrap().attempt_id;
        assert!(id != new_id);
        assert!(matches!(
            restarted.poll(id),
            Err(WeixinPairingError::UnknownAttempt)
        ));
    }

    struct Gated {
        entered: SyncSender<()>,
        release: Mutex<Receiver<()>>,
    }

    impl WeixinTransport for Gated {
        fn fetch_qr(&self) -> Result<QrStart, WeixinError> {
            start()
        }

        fn poll_qr(&self, _code: &PairingCode) -> Result<QrStatus, WeixinError> {
            self.entered.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            Ok(confirmed())
        }
    }

    fn gated() -> (WeixinPairing<Gated>, Receiver<()>, SyncSender<()>) {
        let (entered_send, entered_recv) = sync_channel(1);
        let (release_send, release_recv) = sync_channel(1);
        (
            pairing(Gated {
                entered: entered_send,
                release: Mutex::new(release_recv),
            }),
            entered_recv,
            release_send,
        )
    }

    #[test]
    fn only_one_poll_runs_and_cancel_discards_late_confirmation() {
        let (pairing, entered, release) = gated();
        let id = pairing.begin().unwrap().attempt_id;
        thread::scope(|scope| {
            let first = scope.spawn(|| pairing.poll(id));
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            let parallel = pairing.poll(id);
            let cancelled = pairing.cancel(id);
            release.send(()).unwrap();
            let late = first.join().unwrap().unwrap();
            assert!(matches!(parallel, Err(WeixinPairingError::PollInProgress)));
            assert_eq!(cancelled.unwrap(), WeixinPairingStatus::Cancelled);
            assert!(matches!(
                late,
                WeixinPairingPoll::Status(WeixinPairingStatus::Cancelled)
            ));
        });
        assert_poll_status(&pairing, id, WeixinPairingStatus::Cancelled);
    }

    #[test]
    fn deadline_is_rechecked_after_wire_poll_and_late_confirmation_is_dropped() {
        let (pairing, entered, release) = gated();
        let id = pairing.begin().unwrap().attempt_id;
        thread::scope(|scope| {
            let first = scope.spawn(|| pairing.poll(id));
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            pairing.current.lock().unwrap().as_mut().unwrap().expires_at = Instant::now();
            release.send(()).unwrap();
            let late = first.join().unwrap().unwrap();
            assert!(matches!(
                late,
                WeixinPairingPoll::Status(WeixinPairingStatus::Expired)
            ));
        });
        assert_poll_status(&pairing, id, WeixinPairingStatus::Expired);
    }

    #[test]
    fn refreshing_a_cancelled_attempt_fences_the_old_poll() {
        let (pairing, entered, release) = gated();
        let expired_id = pairing.begin().unwrap().attempt_id;
        thread::scope(|scope| {
            let first = scope.spawn(|| pairing.poll(expired_id));
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            let cancelled = pairing.cancel(expired_id);
            let refresh = pairing.begin();
            release.send(()).unwrap();
            assert_eq!(cancelled.unwrap(), WeixinPairingStatus::Cancelled);
            assert!(matches!(
                first.join().unwrap(),
                Err(WeixinPairingError::UnknownAttempt)
            ));
            let fresh_id = refresh.unwrap().attempt_id;
            assert_eq!(
                pairing.status(fresh_id).unwrap(),
                WeixinPairingStatus::Waiting
            );
        });
    }
}
