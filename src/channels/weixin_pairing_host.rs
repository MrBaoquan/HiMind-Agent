//! Local desktop coordinator for QR staging and a dedicated sender probe.

use std::fmt;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};

use super::contracts::{require_identifier, ChannelInstance, ChannelRealm};
use super::credentials::{
    ChannelSecretStore, SecretError, SecretPurpose, SecretValue, MAX_SECRET_BYTES,
};
use super::providers::weixin::{UpdateBatch, WeixinClient, WeixinError, WeixinToken};
use super::weixin_pairing::{
    WeixinPairing, WeixinPairingCredentials, WeixinPairingError, WeixinPairingId,
    WeixinPairingPoll, WeixinPairingStatus, WeixinTransport,
};
use super::weixin_self_proof::WeixinSelfProof;
use crate::store::local_runs::weixin_provisioning::{
    WeixinProvisioning, WeixinProvisioningState, MAX_WEIXIN_PROVISIONING_LIST,
};
use crate::store::local_runs::LocalRunLedger;

const QR_TTL: Duration = Duration::from_secs(180);
const PROBE_POLL_MS: u32 = 15_000;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct WeixinHostAttemptId([u8; 16]);

impl WeixinHostAttemptId {
    fn fresh() -> HostResult<Self> {
        let mut bytes = [0; 16];
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| WeixinPairingHostError::EntropyUnavailable)?;
        Ok(Self(bytes))
    }

    pub(crate) fn encode(self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    pub(crate) fn decode(value: &str) -> HostResult<Self> {
        if value.len() != 22 {
            return Err(WeixinPairingHostError::UnknownAttempt);
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(value)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(WeixinPairingHostError::UnknownAttempt)?;
        Ok(Self(bytes))
    }
}

pub(crate) struct WeixinHostQrStart {
    pub(crate) attempt_id: WeixinHostAttemptId,
    pub(crate) expires_at: Instant,
    pub(crate) display_payload: String,
}

pub(crate) struct WeixinHostProbeStart {
    pub(crate) attempt_id: WeixinHostAttemptId,
    pub(crate) challenge: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WeixinHostProvisioning {
    pub(crate) instance_id: String,
    pub(crate) generation: u64,
    pub(crate) sender_verified: bool,
    pub(crate) reconnect_required: bool,
}

impl From<&WeixinProvisioning> for WeixinHostProvisioning {
    fn from(value: &WeixinProvisioning) -> Self {
        Self {
            instance_id: value.instance.instance_id.clone(),
            generation: value.instance.generation,
            sender_verified: matches!(value.state, WeixinProvisioningState::SenderVerified { .. }),
            reconnect_required: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WeixinPairingHostStatus {
    WaitingForScan,
    Scanned,
    Staged(WeixinHostProvisioning),
    WaitingForSender,
    SenderVerified(WeixinHostProvisioning),
    ReconnectRequired(WeixinHostProvisioning),
    Expired,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WeixinPairingHostError {
    InvalidOwner,
    EntropyUnavailable,
    StateUnavailable,
    UnknownAttempt,
    Busy,
    WireUnavailable,
    EscrowFailed,
    StoreFailed,
    AccountNotPending,
    AccountChanged,
    ProofUnavailable,
}

impl fmt::Display for WeixinPairingHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidOwner => "WEIXIN_PAIRING_HOST_OWNER_INVALID",
            Self::EntropyUnavailable => "WEIXIN_PAIRING_HOST_ENTROPY_UNAVAILABLE",
            Self::StateUnavailable => "WEIXIN_PAIRING_HOST_STATE_UNAVAILABLE",
            Self::UnknownAttempt => "WEIXIN_PAIRING_HOST_ATTEMPT_UNKNOWN",
            Self::Busy => "WEIXIN_PAIRING_HOST_BUSY",
            Self::WireUnavailable => "WEIXIN_PAIRING_HOST_WIRE_UNAVAILABLE",
            Self::EscrowFailed => "WEIXIN_PAIRING_HOST_ESCROW_FAILED",
            Self::StoreFailed => "WEIXIN_PAIRING_HOST_STORE_FAILED",
            Self::AccountNotPending => "WEIXIN_PAIRING_HOST_ACCOUNT_NOT_PENDING",
            Self::AccountChanged => "WEIXIN_PAIRING_HOST_ACCOUNT_CHANGED",
            Self::ProofUnavailable => "WEIXIN_PAIRING_HOST_PROOF_UNAVAILABLE",
        })
    }
}

impl std::error::Error for WeixinPairingHostError {}

type HostResult<T> = Result<T, WeixinPairingHostError>;
use WeixinPairingHostError as Fault;
use WeixinPairingHostStatus as Status;

pub(crate) trait WeixinHostProofPoller {
    fn poll(&self, token: WeixinToken, cursor: &str) -> Result<UpdateBatch, WeixinError>;
}

pub(crate) struct OfficialWeixinProofPoller;

impl WeixinHostProofPoller for OfficialWeixinProofPoller {
    fn poll(&self, token: WeixinToken, cursor: &str) -> Result<UpdateBatch, WeixinError> {
        WeixinClient::official(token, None)?.get_updates(cursor, PROBE_POLL_MS)
    }
}

struct Probe {
    staged: WeixinProvisioning,
    verifier: WeixinSelfProof,
    cursor: String,
}

enum ProbePoll {
    Updates(UpdateBatch),
    AuthorizationExpired,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttemptKind {
    Qr,
    Proof,
}

enum State {
    Idle,
    StartingQr,
    Qr {
        id: WeixinHostAttemptId,
        inner_id: WeixinPairingId,
    },
    Probe {
        id: WeixinHostAttemptId,
        work: Box<Probe>,
    },
    PollingProbe {
        id: WeixinHostAttemptId,
        cancelled: bool,
    },
    Finished {
        id: WeixinHostAttemptId,
        kind: AttemptKind,
        status: Status,
    },
}

/// The desktop host supplies a stable authenticated owner and shares this coordinator
/// across its commands. Start and poll methods are blocking calls for a worker.
pub(crate) struct WeixinPairingHost<T = WeixinClient, P = OfficialWeixinProofPoller> {
    qr: WeixinPairing<T>,
    probe_poller: P,
    ledger: LocalRunLedger,
    secrets: ChannelSecretStore,
    installation_id: String,
    local_principal_id: String,
    state: Mutex<State>,
}

impl WeixinPairingHost {
    pub(crate) fn official(
        ledger: LocalRunLedger,
        secrets: ChannelSecretStore,
        installation_id: String,
        local_principal_id: String,
    ) -> HostResult<Self> {
        Self::new(
            ledger,
            secrets,
            installation_id,
            local_principal_id,
            WeixinClient::pairing().map_err(|_| Fault::WireUnavailable)?,
            OfficialWeixinProofPoller,
        )
    }
}

impl<T: WeixinTransport, P: WeixinHostProofPoller> WeixinPairingHost<T, P> {
    fn new(
        ledger: LocalRunLedger,
        secrets: ChannelSecretStore,
        installation_id: String,
        local_principal_id: String,
        transport: T,
        probe_poller: P,
    ) -> HostResult<Self> {
        require_identifier("INSTALLATION_ID", &installation_id).map_err(|_| Fault::InvalidOwner)?;
        require_identifier("LOCAL_PRINCIPAL_ID", &local_principal_id)
            .map_err(|_| Fault::InvalidOwner)?;
        Ok(Self {
            qr: WeixinPairing::new(transport, QR_TTL).map_err(|_| Fault::StateUnavailable)?,
            probe_poller,
            ledger,
            secrets,
            installation_id,
            local_principal_id,
            state: Mutex::new(State::Idle),
        })
    }

    pub(crate) fn begin_pairing(&self) -> HostResult<WeixinHostQrStart> {
        let id = WeixinHostAttemptId::fresh()?;
        {
            let mut state = self.lock()?;
            self.require_free_slot(&mut state)?;
            *state = State::StartingQr;
        }
        let start = self.qr.begin();
        let mut state = self.lock()?;
        match start {
            Ok(start) => {
                *state = State::Qr {
                    id,
                    inner_id: start.attempt_id,
                };
                Ok(WeixinHostQrStart {
                    attempt_id: id,
                    expires_at: start.expires_at,
                    display_payload: start.display_payload,
                })
            }
            Err(error) => {
                *state = State::Idle;
                Err(map_qr_error(error))
            }
        }
    }

    pub(crate) fn poll_pairing(&self, id: WeixinHostAttemptId) -> HostResult<Status> {
        let inner_id = {
            let state = self.lock()?;
            match &*state {
                State::Qr {
                    id: current,
                    inner_id,
                } if *current == id => *inner_id,
                _ => return terminal(&state, id, AttemptKind::Qr),
            }
        };
        let result = self.qr.poll(inner_id);
        let mut state = self.lock()?;
        if !matches!(*state, State::Qr { id: current, .. } if current == id) {
            return terminal(&state, id, AttemptKind::Qr);
        }
        match result.map_err(map_qr_error)? {
            WeixinPairingPoll::Status(WeixinPairingStatus::Confirmed) => Err(Fault::Busy),
            WeixinPairingPoll::Status(status) => {
                let status = scan_status(status);
                if matches!(status, Status::Expired | Status::Cancelled) {
                    finish(&mut state, id, AttemptKind::Qr, status.clone());
                }
                Ok(status)
            }
            WeixinPairingPoll::Confirmed(credentials) => match self.stage(credentials) {
                Ok(receipt) => {
                    let status = Status::Staged(receipt);
                    finish(&mut state, id, AttemptKind::Qr, status.clone());
                    Ok(status)
                }
                Err(error) => {
                    finish(&mut state, id, AttemptKind::Qr, Status::Failed);
                    Err(error)
                }
            },
        }
    }

    pub(crate) fn cancel_pairing(&self, id: WeixinHostAttemptId) -> HostResult<Status> {
        let mut state = self.lock()?;
        match &*state {
            State::Qr {
                id: current,
                inner_id,
            } if *current == id => {
                let status = self.qr.cancel(*inner_id).map_err(map_qr_error)?;
                // If the wire response has arrived but staging has not acquired the host
                // lock, cancelling here prevents all credential and ledger writes.
                let status = if status == WeixinPairingStatus::Expired {
                    Status::Expired
                } else {
                    Status::Cancelled
                };
                finish(&mut state, id, AttemptKind::Qr, status.clone());
                Ok(status)
            }
            _ => terminal(&state, id, AttemptKind::Qr),
        }
    }

    pub(crate) fn provisioning_status(
        &self,
        instance_id: &str,
    ) -> HostResult<Option<WeixinHostProvisioning>> {
        self.read(instance_id)?
            .as_ref()
            .map(|record| self.provisioning_view(record))
            .transpose()
    }

    pub(crate) fn list_provisioning(&self) -> HostResult<Vec<WeixinHostProvisioning>> {
        let records = self
            .ledger
            .list_weixin_provisioning(
                &self.installation_id,
                &self.local_principal_id,
                MAX_WEIXIN_PROVISIONING_LIST,
            )
            .map_err(|_| Fault::StoreFailed)?;
        records
            .iter()
            .map(|record| self.provisioning_view(record))
            .collect()
    }

    pub(crate) fn begin_sender_proof(&self, instance_id: &str) -> HostResult<WeixinHostProbeStart> {
        let mut state = self.lock()?;
        self.require_free_slot(&mut state)?;
        let staged = self
            .read(instance_id)?
            .filter(|value| matches!(value.state, WeixinProvisioningState::AwaitingSelfProof))
            .ok_or(Fault::AccountNotPending)?;
        self.with_resolved_token(&staged.instance, |_| Ok(()))?;
        let id = WeixinHostAttemptId::fresh()?;
        let mut verifier = WeixinSelfProof::begin(&staged.instance, &staged.candidate_user_id)
            .map_err(|_| Fault::ProofUnavailable)?;
        let challenge = verifier
            .display_text()
            .ok_or(Fault::ProofUnavailable)?
            .to_owned();
        *state = State::Probe {
            id,
            work: Box::new(Probe {
                staged,
                verifier,
                cursor: String::new(),
            }),
        };
        Ok(WeixinHostProbeStart {
            attempt_id: id,
            challenge,
        })
    }

    pub(crate) fn poll_sender_proof(&self, id: WeixinHostAttemptId) -> HostResult<Status> {
        let mut work = {
            let mut state = self.lock()?;
            match &*state {
                State::PollingProbe {
                    id: current,
                    cancelled,
                } if *current == id => {
                    return if *cancelled {
                        Ok(Status::Cancelled)
                    } else {
                        Err(Fault::Busy)
                    };
                }
                State::Probe { id: current, .. } if *current == id => {}
                _ => return terminal(&state, id, AttemptKind::Proof),
            }
            let State::Probe { work, .. } = std::mem::replace(
                &mut *state,
                State::PollingProbe {
                    id,
                    cancelled: false,
                },
            ) else {
                unreachable!("checked probe state while holding the lock");
            };
            work
        };
        let batch = if work.verifier.display_text().is_some() {
            self.poll_probe(&work).map(Some)
        } else {
            Ok(None)
        };
        let mut state = self.lock()?;
        match &*state {
            State::PollingProbe {
                id: current,
                cancelled: true,
            } if *current == id => {
                finish(&mut state, id, AttemptKind::Proof, Status::Cancelled);
                return Ok(Status::Cancelled);
            }
            State::PollingProbe {
                id: current,
                cancelled: false,
            } if *current == id => {}
            _ => return Err(Fault::StateUnavailable),
        }
        let mut batch = match (work.verifier.display_text().is_some(), batch) {
            (_, Ok(Some(ProbePoll::AuthorizationExpired))) => {
                let result = self.expire_probe_credential(&work.staged);
                let status = result.as_ref().cloned().unwrap_or(Status::Failed);
                finish(&mut state, id, AttemptKind::Proof, status);
                return result;
            }
            (false, _) | (_, Ok(None)) => {
                finish(&mut state, id, AttemptKind::Proof, Status::Expired);
                return Ok(Status::Expired);
            }
            (_, Ok(Some(ProbePoll::Updates(batch)))) => batch,
            (_, Err(Fault::WireUnavailable)) => {
                *state = State::Probe { id, work };
                return Err(Fault::WireUnavailable);
            }
            (_, Err(error)) => {
                finish(&mut state, id, AttemptKind::Proof, Status::Failed);
                return Err(error);
            }
        };
        if let Err(error) = self.check_probe_account(&work.staged) {
            finish(&mut state, id, AttemptKind::Proof, Status::Failed);
            return Err(error);
        }
        let instance_id = &work.staged.instance.instance_id;
        if let Some(proof) = work.verifier.verify_authenticated_batch(&batch) {
            if let Err(error) = self.with_resolved_token(&work.staged.instance, |_| Ok(())) {
                finish(&mut state, id, AttemptKind::Proof, Status::Failed);
                return Err(error);
            }
            let verified = self.ledger.verify_weixin_provisioning(
                instance_id,
                &self.installation_id,
                &self.local_principal_id,
                work.staged.revision,
                &proof,
            );
            return match verified {
                Ok(verified) => {
                    let status = Status::SenderVerified(WeixinHostProvisioning::from(&verified));
                    finish(&mut state, id, AttemptKind::Proof, status.clone());
                    Ok(status)
                }
                Err(_) => {
                    finish(&mut state, id, AttemptKind::Proof, Status::Failed);
                    Err(Fault::StoreFailed)
                }
            };
        }
        if work.verifier.display_text().is_none() {
            finish(&mut state, id, AttemptKind::Proof, Status::Expired);
            return Ok(Status::Expired);
        }
        if let Some(cursor) = batch.next_cursor.take() {
            if cursor.len() > MAX_SECRET_BYTES || cursor.contains('\0') {
                finish(&mut state, id, AttemptKind::Proof, Status::Failed);
                return Err(Fault::WireUnavailable);
            }
            work.cursor = cursor;
        }
        *state = State::Probe { id, work };
        Ok(Status::WaitingForSender)
    }

    pub(crate) fn cancel_sender_proof(&self, id: WeixinHostAttemptId) -> HostResult<Status> {
        let mut state = self.lock()?;
        match &mut *state {
            State::Probe { id: current, .. } if *current == id => {
                finish(&mut state, id, AttemptKind::Proof, Status::Cancelled);
                Ok(Status::Cancelled)
            }
            State::PollingProbe {
                id: current,
                cancelled,
            } if *current == id => {
                *cancelled = true;
                Ok(Status::Cancelled)
            }
            _ => terminal(&state, id, AttemptKind::Proof),
        }
    }

    fn stage(&self, credentials: WeixinPairingCredentials) -> HostResult<WeixinHostProvisioning> {
        require_identifier("WEIXIN_ACCOUNT_ID", &credentials.account_id)
            .and_then(|_| require_identifier("WEIXIN_USER_ID", &credentials.candidate_user_id))
            .map_err(|_| Fault::WireUnavailable)?;
        if credentials.account_id == credentials.candidate_user_id {
            return Err(Fault::WireUnavailable);
        }
        let mut instance = ChannelInstance {
            instance_id: format!("wxim-{}", WeixinHostAttemptId::fresh()?.encode()),
            installation_id: self.installation_id.clone(),
            provider_id: "weixin".into(),
            external_account_id: credentials.account_id,
            realm: ChannelRealm::Personal,
            generation: 1,
            enabled: false,
            credential_handle: None,
        };
        let summary = self
            .secrets
            .put(
                &instance,
                &SecretPurpose::AccountToken,
                None,
                credentials.token.expose_secret(),
            )
            .map_err(|_| Fault::EscrowFailed)?;
        instance.credential_handle = Some(summary.handle);
        drop(credentials.token);
        match self.ledger.stage_weixin_provisioning(
            &instance,
            &self.local_principal_id,
            &credentials.candidate_user_id,
            &self.secrets,
        ) {
            Ok(value) => Ok(WeixinHostProvisioning::from(&value)),
            Err(_) => match self.read(&instance.instance_id) {
                Ok(Some(value))
                    if value.instance == instance
                        && value.candidate_user_id == credentials.candidate_user_id =>
                {
                    Ok(WeixinHostProvisioning::from(&value))
                }
                Ok(None) => {
                    self.secrets
                        .revoke_instance(&instance)
                        .map_err(|_| Fault::EscrowFailed)?;
                    Err(Fault::StoreFailed)
                }
                _ => Err(Fault::StoreFailed),
            },
        }
    }

    fn poll_probe(&self, work: &Probe) -> HostResult<ProbePoll> {
        self.check_probe_account(&work.staged)?;
        let token = self.with_resolved_token(&work.staged.instance, |value| {
            WeixinToken::new(value.to_owned()).map_err(|_| Fault::EscrowFailed)
        })?;
        match self.probe_poller.poll(token, &work.cursor) {
            Ok(batch) => Ok(ProbePoll::Updates(batch)),
            Err(error) if error.requires_reconnect_after_getupdates() => {
                Ok(ProbePoll::AuthorizationExpired)
            }
            Err(_) => Err(Fault::WireUnavailable),
        }
    }

    fn expire_probe_credential(&self, staged: &WeixinProvisioning) -> HostResult<Status> {
        // Validate the ledger binding on each side of the exact broker update.
        // The broker revokes only the handle held by this in-flight probe.
        self.check_probe_account(staged)?;
        self.secrets
            .revoke_account_token(&staged.instance)
            .map_err(|_| Fault::EscrowFailed)?;
        self.check_probe_account(staged)?;
        let view = self.provisioning_view(staged)?;
        if !view.reconnect_required {
            return Err(Fault::EscrowFailed);
        }
        Ok(Status::ReconnectRequired(view))
    }

    fn provisioning_view(&self, record: &WeixinProvisioning) -> HostResult<WeixinHostProvisioning> {
        let mut view = WeixinHostProvisioning::from(record);
        view.reconnect_required = self.resolve_account_token(&record.instance)?.is_none();
        Ok(view)
    }

    fn resolve_account_token(&self, instance: &ChannelInstance) -> HostResult<Option<SecretValue>> {
        let Some(handle) = instance.credential_handle.as_deref() else {
            return Ok(None);
        };
        match self
            .secrets
            .resolve(instance, &SecretPurpose::AccountToken, handle)
        {
            Ok(secret) => Ok(Some(secret)),
            Err(
                SecretError::HandleUnavailable
                | SecretError::HandleRevoked
                | SecretError::HandleExpired,
            ) => Ok(None),
            Err(_) => Err(Fault::EscrowFailed),
        }
    }

    fn with_resolved_token<R>(
        &self,
        instance: &ChannelInstance,
        use_value: impl FnOnce(&str) -> HostResult<R>,
    ) -> HostResult<R> {
        let secret = self
            .resolve_account_token(instance)?
            .ok_or(Fault::EscrowFailed)?;
        use_value(secret.expose_secret())
    }

    fn read(&self, id: &str) -> HostResult<Option<WeixinProvisioning>> {
        self.ledger
            .weixin_provisioning(id, &self.installation_id, &self.local_principal_id)
            .map_err(|_| Fault::StoreFailed)
    }

    fn check_probe_account(&self, staged: &WeixinProvisioning) -> HostResult<()> {
        let current = self
            .read(&staged.instance.instance_id)?
            .ok_or(Fault::AccountChanged)?;
        if current.instance != staged.instance
            || current.revision != staged.revision
            || current.candidate_user_id != staged.candidate_user_id
            || !matches!(current.state, WeixinProvisioningState::AwaitingSelfProof)
        {
            return Err(Fault::AccountChanged);
        }
        Ok(())
    }

    fn require_free_slot(&self, state: &mut State) -> HostResult<()> {
        let available = match state {
            State::Idle | State::Finished { .. } => true,
            State::Qr { inner_id, .. } => matches!(
                self.qr.status(*inner_id).map_err(map_qr_error)?,
                WeixinPairingStatus::Expired | WeixinPairingStatus::Cancelled
            ),
            State::Probe { work, .. } => work.verifier.display_text().is_none(),
            State::StartingQr | State::PollingProbe { .. } => false,
        };
        if available {
            Ok(())
        } else {
            Err(Fault::Busy)
        }
    }

    fn lock(&self) -> HostResult<MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| Fault::StateUnavailable)
    }
}

fn finish(state: &mut State, id: WeixinHostAttemptId, kind: AttemptKind, status: Status) {
    *state = State::Finished { id, kind, status };
}

fn terminal(state: &State, id: WeixinHostAttemptId, kind: AttemptKind) -> HostResult<Status> {
    match state {
        State::Finished {
            id: current,
            kind: current_kind,
            status,
        } if *current == id && *current_kind == kind => Ok(status.clone()),
        _ => Err(Fault::UnknownAttempt),
    }
}

fn scan_status(status: WeixinPairingStatus) -> Status {
    match status {
        WeixinPairingStatus::Waiting => Status::WaitingForScan,
        WeixinPairingStatus::Scanned => Status::Scanned,
        WeixinPairingStatus::Expired => Status::Expired,
        WeixinPairingStatus::Cancelled => Status::Cancelled,
        WeixinPairingStatus::Confirmed => Status::Failed,
    }
}

fn map_qr_error(error: WeixinPairingError) -> Fault {
    match error {
        WeixinPairingError::AttemptInProgress | WeixinPairingError::PollInProgress => Fault::Busy,
        WeixinPairingError::UnknownAttempt => Fault::UnknownAttempt,
        WeixinPairingError::EntropyUnavailable => Fault::EntropyUnavailable,
        WeixinPairingError::Transport(_) => Fault::WireUnavailable,
        _ => Fault::StateUnavailable,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::channels::providers::weixin::{
        PairingCode, QrStart, QrStatus, WeixinErrorKind, WeixinItem, WeixinMessage,
    };
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
    use std::{fs, thread};

    const BOT: &str = "bot@fixture";
    const OWNER: &str = "user@fixture";
    const TOKEN: &str = "fixture-weixin-pairing-token";

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let suffix = WeixinHostAttemptId::fresh().unwrap().encode();
            let path = std::env::temp_dir().join(format!("himind-weixin-pairing-host-{suffix}"));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn host<P: WeixinHostProofPoller>(&self, probe: P) -> WeixinPairingHost<QrFixture, P> {
            WeixinPairingHost::new(
                LocalRunLedger::new(self.0.join("ledger.sqlite3")),
                ChannelSecretStore::at(self.0.join("secrets.json")),
                "host-installation".into(),
                "host-owner".into(),
                QrFixture(Mutex::new(VecDeque::from([
                    QrStatus::Waiting,
                    QrStatus::Scanned,
                    QrStatus::Confirmed {
                        token: WeixinToken::new(TOKEN.into()).unwrap(),
                        account_id: BOT.into(),
                        user_id: OWNER.into(),
                        base_url: "https://ilinkai.weixin.qq.com/".into(),
                    },
                ]))),
                probe,
            )
            .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct QrFixture(Mutex<VecDeque<QrStatus>>);

    impl WeixinTransport for QrFixture {
        fn fetch_qr(&self) -> Result<QrStart, WeixinError> {
            Ok(QrStart {
                qrcode: PairingCode::new("fixture-private-code".into())?,
                display_payload: "fixture-local-qr".into(),
            })
        }

        fn poll_qr(&self, code: &PairingCode) -> Result<QrStatus, WeixinError> {
            assert_eq!(code.expose_secret(), "fixture-private-code");
            Ok(self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected QR poll"))
        }
    }

    #[derive(Default)]
    struct ProbeFixture(Mutex<VecDeque<(String, Result<UpdateBatch, WeixinError>)>>);

    impl WeixinHostProofPoller for ProbeFixture {
        fn poll(&self, token: WeixinToken, cursor: &str) -> Result<UpdateBatch, WeixinError> {
            assert_eq!(token.expose_secret(), TOKEN);
            let (expected, result) = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected proof poll");
            assert_eq!(cursor, expected);
            result
        }
    }

    fn message(challenge: &str, sender: &str) -> WeixinMessage {
        WeixinMessage {
            message_id: "fixture-event".into(),
            sequence: None,
            from_user_id: sender.into(),
            to_user_id: Some(BOT.into()),
            session_id: None,
            create_time_ms: None,
            message_type: 1,
            items: vec![WeixinItem {
                item_type: 1,
                text: Some(challenge.into()),
            }],
            context_token: None,
        }
    }

    fn batch(next_cursor: Option<&str>, messages: Vec<WeixinMessage>) -> UpdateBatch {
        UpdateBatch {
            next_cursor: next_cursor.map(str::to_owned),
            long_poll_timeout_ms: 35_000,
            messages,
        }
    }

    fn authorization_expired() -> WeixinError {
        WeixinError {
            kind: WeixinErrorKind::GetUpdatesAuthorizationExpired,
            http_status: None,
            api_code: Some(-14),
            reason: "fixture paired session expired",
        }
    }

    fn stage<P: WeixinHostProofPoller>(
        host: &WeixinPairingHost<QrFixture, P>,
    ) -> WeixinHostProvisioning {
        let started = host.begin_pairing().unwrap();
        let encoded = started.attempt_id.encode();
        let id = WeixinHostAttemptId::decode(&encoded).unwrap();
        assert!(id == started.attempt_id);
        assert_eq!(started.display_payload, "fixture-local-qr");
        assert_eq!(host.poll_pairing(id).unwrap(), Status::WaitingForScan);
        assert_eq!(host.poll_pairing(id).unwrap(), Status::Scanned);
        let Status::Staged(staged) = host.poll_pairing(id).unwrap() else {
            panic!("account not staged")
        };
        assert_eq!(
            host.poll_pairing(id).unwrap(),
            Status::Staged(staged.clone())
        );
        staged
    }

    #[test]
    fn staged_account_reopens_then_verifies_without_activating_channel_or_saving_cursor() {
        let fixture = Fixture::new();
        let host = fixture.host(ProbeFixture::default());
        assert!(host.list_provisioning().unwrap().is_empty());
        let staged = stage(&host);
        assert!(!staged.sender_verified);
        drop(host);
        let host = fixture.host(ProbeFixture::default());
        assert_eq!(host.list_provisioning().unwrap(), vec![staged.clone()]);
        assert_eq!(
            host.provisioning_status(&staged.instance_id).unwrap(),
            Some(staged.clone())
        );
        let probe = host.begin_sender_proof(&staged.instance_id).unwrap();
        host.probe_poller.0.lock().unwrap().extend([
            (
                String::new(),
                Ok(batch(
                    Some("isolated-cursor-1"),
                    vec![message(&probe.challenge, "other@fixture")],
                )),
            ),
            (
                "isolated-cursor-1".into(),
                Ok(batch(None, vec![message(&probe.challenge, OWNER)])),
            ),
        ]);
        assert_eq!(
            host.poll_sender_proof(probe.attempt_id).unwrap(),
            Status::WaitingForSender
        );
        let Status::SenderVerified(verified) = host.poll_sender_proof(probe.attempt_id).unwrap()
        else {
            panic!("sender not verified")
        };
        assert!(verified.sender_verified);
        assert_eq!(host.list_provisioning().unwrap(), vec![verified.clone()]);
        assert_eq!(
            host.provisioning_status(&staged.instance_id).unwrap(),
            Some(verified.clone())
        );
        assert_eq!(
            host.poll_sender_proof(probe.attempt_id).unwrap(),
            Status::SenderVerified(verified)
        );
        assert!(matches!(
            host.begin_sender_proof(&staged.instance_id),
            Err(Fault::AccountNotPending)
        ));

        let stored = host
            .ledger
            .channel_instance(&staged.instance_id)
            .unwrap()
            .unwrap();
        assert!(!stored.enabled);
        assert!(stored.credential_handle.is_some());
        assert!(host
            .ledger
            .channel_cursor(&staged.instance_id)
            .unwrap()
            .is_none());
        let database = fs::read(host.ledger.path()).unwrap();
        for private in [TOKEN, probe.challenge.as_str(), "isolated-cursor-1"] {
            assert!(!database
                .windows(private.len())
                .any(|bytes| bytes == private.as_bytes()));
        }
        let _fresh_qr = host.begin_pairing().unwrap();
        assert_eq!(
            host.poll_sender_proof(probe.attempt_id),
            Err(Fault::UnknownAttempt)
        );
    }

    #[test]
    fn explicit_getupdates_expiry_requires_reconnect_and_survives_host_restart() {
        let fixture = Fixture::new();
        let host = fixture.host(ProbeFixture::default());
        let staged = stage(&host);
        let probe = host.begin_sender_proof(&staged.instance_id).unwrap();
        let instance = host
            .ledger
            .channel_instance(&staged.instance_id)
            .unwrap()
            .unwrap();
        let context_purpose = SecretPurpose::SendContext {
            external_sender_id: OWNER.into(),
        };
        let context = host
            .secrets
            .put(
                &instance,
                &context_purpose,
                None,
                "fixture-unrelated-context",
            )
            .unwrap();
        host.probe_poller.0.lock().unwrap().extend([
            (
                String::new(),
                Err(WeixinError {
                    kind: WeixinErrorKind::Rejected,
                    http_status: Some(401),
                    api_code: None,
                    reason: "fixture unclassified rejection",
                }),
            ),
            (String::new(), Err(authorization_expired())),
        ]);
        assert_eq!(
            host.poll_sender_proof(probe.attempt_id),
            Err(Fault::WireUnavailable)
        );
        assert_eq!(host.list_provisioning().unwrap(), vec![staged.clone()]);
        let expired = WeixinHostProvisioning {
            reconnect_required: true,
            ..staged
        };
        let terminal = Status::ReconnectRequired(expired.clone());
        assert_eq!(host.poll_sender_proof(probe.attempt_id).unwrap(), terminal);
        assert_eq!(host.poll_sender_proof(probe.attempt_id).unwrap(), terminal);
        assert!(matches!(
            host.secrets.resolve(
                &instance,
                &SecretPurpose::AccountToken,
                instance.credential_handle.as_deref().unwrap()
            ),
            Err(SecretError::HandleRevoked)
        ));
        assert_eq!(
            host.secrets
                .resolve(&instance, &context_purpose, &context.handle)
                .unwrap()
                .expose_secret(),
            "fixture-unrelated-context"
        );
        assert!(host
            .ledger
            .channel_cursor(&expired.instance_id)
            .unwrap()
            .is_none());
        drop(host);

        let host = fixture.host(ProbeFixture::default());
        assert_eq!(host.list_provisioning().unwrap(), vec![expired.clone()]);
        assert!(matches!(
            host.begin_sender_proof(&expired.instance_id),
            Err(Fault::EscrowFailed)
        ));
    }

    struct GatedProbe {
        entered: SyncSender<()>,
        release: Mutex<Receiver<Result<UpdateBatch, WeixinError>>>,
    }

    impl WeixinHostProofPoller for GatedProbe {
        fn poll(&self, _token: WeixinToken, _cursor: &str) -> Result<UpdateBatch, WeixinError> {
            self.entered.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(8))
                .unwrap()
        }
    }

    #[test]
    fn cancelling_in_flight_drops_challenge_result_and_fences_the_next_probe() {
        let fixture = Fixture::new();
        let (entered, observed) = sync_channel(1);
        let (release, response) = sync_channel(1);
        let host = fixture.host(GatedProbe {
            entered,
            release: Mutex::new(response),
        });
        let staged = stage(&host);
        let probe = host.begin_sender_proof(&staged.instance_id).unwrap();
        thread::scope(|scope| {
            let polling = scope.spawn(|| host.poll_sender_proof(probe.attempt_id));
            observed.recv_timeout(Duration::from_secs(8)).unwrap();
            let competing = host.poll_sender_proof(probe.attempt_id);
            let cancelled = host.cancel_sender_proof(probe.attempt_id);
            let still_in_flight = host.begin_sender_proof(&staged.instance_id);
            assert!(release
                .send(Ok(batch(None, vec![message(&probe.challenge, OWNER)])))
                .is_ok());
            assert_eq!(competing, Err(Fault::Busy));
            assert_eq!(cancelled.unwrap(), Status::Cancelled);
            assert!(matches!(still_in_flight, Err(Fault::Busy)));
            assert_eq!(polling.join().unwrap().unwrap(), Status::Cancelled);
        });
        assert_eq!(
            host.provisioning_status(&staged.instance_id).unwrap(),
            Some(staged.clone())
        );
        let refreshed = host.begin_sender_proof(&staged.instance_id).unwrap();
        assert_ne!(refreshed.challenge, probe.challenge);
    }

    #[test]
    fn broker_revocation_during_probe_prevents_persisting_verified_state() {
        let fixture = Fixture::new();
        let (entered, observed) = sync_channel(1);
        let (release, response) = sync_channel(1);
        let host = fixture.host(GatedProbe {
            entered,
            release: Mutex::new(response),
        });
        let staged = stage(&host);
        let probe = host.begin_sender_proof(&staged.instance_id).unwrap();
        thread::scope(|scope| {
            let polling = scope.spawn(|| host.poll_sender_proof(probe.attempt_id));
            observed.recv_timeout(Duration::from_secs(8)).unwrap();
            let instance = host
                .ledger
                .channel_instance(&staged.instance_id)
                .unwrap()
                .unwrap();
            let revoked = host.secrets.revoke_instance(&instance);
            assert!(release
                .send(Ok(batch(None, vec![message(&probe.challenge, OWNER)])))
                .is_ok());
            assert_eq!(revoked.unwrap(), 1);
            assert_eq!(polling.join().unwrap(), Err(Fault::EscrowFailed));
        });
        assert_eq!(
            host.provisioning_status(&staged.instance_id).unwrap(),
            Some(WeixinHostProvisioning {
                reconnect_required: true,
                ..staged.clone()
            })
        );
        assert!(matches!(
            host.begin_sender_proof(&staged.instance_id),
            Err(Fault::EscrowFailed)
        ));
    }

    #[test]
    fn remote_expiry_after_disconnect_cannot_update_stale_staging() {
        let fixture = Fixture::new();
        let (entered, observed) = sync_channel(1);
        let (release, response) = sync_channel(1);
        let host = fixture.host(GatedProbe {
            entered,
            release: Mutex::new(response),
        });
        let staged = stage(&host);
        let probe = host.begin_sender_proof(&staged.instance_id).unwrap();
        let instance = host.read(&staged.instance_id).unwrap().unwrap().instance;
        thread::scope(|scope| {
            let polling = scope.spawn(|| host.poll_sender_proof(probe.attempt_id));
            observed.recv_timeout(Duration::from_secs(8)).unwrap();
            // Apply only the ledger part of disconnect to observe whether the stale poll
            // reaches the broker before the disconnect path performs its cleanup.
            host.ledger
                .disconnect_weixin_provisioning(
                    &staged.instance_id,
                    &host.installation_id,
                    &host.local_principal_id,
                    staged.generation,
                    1,
                )
                .unwrap();
            assert!(release.send(Err(authorization_expired())).is_ok());
            assert_eq!(polling.join().unwrap(), Err(Fault::AccountChanged));
        });
        assert!(host.list_provisioning().unwrap().is_empty());
        assert!(host.resolve_account_token(&instance).unwrap().is_some());
    }
}
