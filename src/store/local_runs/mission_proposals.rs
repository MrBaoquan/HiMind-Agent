//! Private outbox receipt for one already-admitted Mission implementation step.
//! None of these types is a capability/session request or a provider payload.
use super::{unix_now_i64, unix_now_string, LocalRunLedger};
use crate::agent_core_contracts::{
    InteractionSource, InteractionTransport, LocalRun, LocalRunStatus, LocalStepStatus,
    RunPauseKind, RuntimeEvent, RuntimeEventType, RUNTIME_EVENT_SCHEMA_VERSION,
};
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::error::Error;

mod application;
#[cfg(windows)]
mod native_terminal;
mod readonly_completion;
pub(super) mod readonly_review;
mod recovery;
mod sparse;
use crate::runtime::codex_candidate::sparse_edits::FrozenBatch;
pub(crate) use application::{FrozenSparseApplyPermit, SparseApplicationState};
pub(crate) use readonly_review::ReadonlyReviewReadback;
#[cfg(test)]
pub(crate) use recovery::test_recovery_sparse_permit;
pub(crate) use recovery::{MissionProposalRecoveryAuthority, RecoverySparseApplyPermit};

const MAX_REPLACEMENT: usize = 8 * 1024;
const MAX_ID: usize = 256;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS private_mission_proposals_v1 (
    run_id TEXT NOT NULL REFERENCES local_runs(run_id) ON DELETE RESTRICT,
    step_id TEXT NOT NULL,
    attempt INTEGER NOT NULL CHECK (attempt BETWEEN 1 AND 4294967295),
    owner TEXT NOT NULL,
    binding_json TEXT NOT NULL CHECK (length(CAST(binding_json AS BLOB)) BETWEEN 1 AND 32768),
    binding_sha256 TEXT NOT NULL CHECK (length(binding_sha256) = 64),
    instance_id TEXT NOT NULL,
    native_session_id TEXT NOT NULL,
    native_input_id TEXT NOT NULL,
    prepared_at INTEGER NOT NULL,
    accepted_turn_id TEXT CHECK (length(accepted_turn_id) BETWEEN 1 AND 256),
    terminal_sha256 TEXT CHECK (length(terminal_sha256) = 64),
    target_sha256 TEXT CHECK (length(target_sha256) = 64),
    replacement BLOB CHECK (length(replacement) <= 8192),
    frozen_at INTEGER,
    CHECK (
        (terminal_sha256 IS NULL AND target_sha256 IS NULL AND replacement IS NULL AND frozen_at IS NULL)
        OR
        (terminal_sha256 IS NOT NULL AND target_sha256 IS NOT NULL AND replacement IS NOT NULL AND frozen_at IS NOT NULL)
    ),
    PRIMARY KEY (run_id, step_id, attempt),
    UNIQUE (instance_id, native_session_id, native_input_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS private_mission_proposal_usage_v1 (
    run_id TEXT NOT NULL,
    step_id TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    native_turn_id TEXT NOT NULL CHECK (length(native_turn_id) BETWEEN 1 AND 256),
    input_tokens INTEGER NOT NULL CHECK (input_tokens >= 0),
    output_tokens INTEGER NOT NULL CHECK (output_tokens >= 0),
    cached_input_tokens INTEGER NOT NULL CHECK (cached_input_tokens BETWEEN 0 AND input_tokens),
    reasoning_output_tokens INTEGER NOT NULL CHECK (reasoning_output_tokens BETWEEN 0 AND output_tokens),
    total_tokens INTEGER NOT NULL CHECK (total_tokens > 0 AND total_tokens = input_tokens + output_tokens),
    proposal_sha256 TEXT CHECK (length(proposal_sha256) = 64),
    PRIMARY KEY (run_id, step_id, attempt),
    FOREIGN KEY (run_id, step_id, attempt)
        REFERENCES private_mission_proposals_v1(run_id, step_id, attempt) ON DELETE RESTRICT
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS private_mission_sparse_batches_v1 (
    run_id TEXT NOT NULL,
    step_id TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    native_turn_id TEXT NOT NULL CHECK (length(native_turn_id) BETWEEN 1 AND 256),
    body_json TEXT NOT NULL CHECK (length(CAST(body_json AS BLOB)) BETWEEN 1 AND 65536),
    body_sha256 TEXT NOT NULL CHECK (length(body_sha256) = 64),
    frozen_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, step_id, attempt),
    FOREIGN KEY (run_id, step_id, attempt)
        REFERENCES private_mission_proposal_usage_v1(run_id, step_id, attempt) ON DELETE RESTRICT
) WITHOUT ROWID;
";

/// All fields come from trusted host checks. In particular, Mission confirmation,
/// candidate workspace claim and the held workspace lease are verified upstream;
/// the store checks the LocalRun execution fence and pins the results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MissionProposalPurpose {
    ReadonlyVerifyV1,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionProposalBinding {
    pub run_id: String,
    pub step_id: String,
    pub attempt: u32,
    pub mission_id: String,
    pub occurrence_id: String,
    pub mission_plan_sha256: String,
    pub workflow_plan_digest: String,
    pub workspace_ref: String,
    pub workspace_claim_sha256: String,
    pub relative_file: String,
    pub base_sha256: String,
    pub input_sha256: String,
    pub provider: String,
    pub instance_id: String,
    pub native_provider_id: String,
    pub native_config_sha256: String,
    pub model: String,
    pub native_session_id: String,
    pub native_input_id: String,
    /// Present only for a bounded multi-file scope. Kept at the end and
    /// omitted when absent so legacy binding bytes and hashes stay stable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_sha256: Option<String>,
    /// Physical identity of the complete pinned scope, captured before send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_scope_sha256: Option<String>,
    /// Durable hash of the immutable host launch record; omitted by legacy
    /// receipts. Native recovery checks it before trusting a stored EXE path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_descriptor_sha256: Option<String>,
    /// Omitted for every pre-review receipt, preserving its exact binding hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<MissionProposalPurpose>,
    /// Review-only immutable input packet. This is not a sparse edit scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readonly_review_packet_sha256: Option<String>,
}

pub(crate) enum MissionProposalAdmission<'a> {
    First(MissionProposalSendPermit<'a>),
    Observed(MissionProposalObservation),
}

/// A reservation written by its first owner. An observer, resumed worker or
/// replacement owner cannot construct this permit. An error still spends it.
#[must_use]
pub(crate) struct MissionProposalSendPermit<'a> {
    ledger: &'a LocalRunLedger,
    binding: MissionProposalBinding,
    owner: String,
}

/// Only a permit whose synchronous adapter accepted the exact bound input can
/// freeze a terminal. None of the permits are cloneable or deserializable.
#[must_use]
pub(crate) struct MissionProposalSentPermit<'a>(MissionProposalSendPermit<'a>);
/// Private digest-only projection; there is deliberately no Serialize impl.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MissionProposalObservation {
    pub binding_sha256: String,
    pub accepted_turn_id: Option<String>,
    pub terminal_sha256: Option<String>,
    pub target_sha256: Option<String>,
}

/// Restart input for native history lookup only. The caller must recheck the
/// live Mission and workspace claim against this binding before connecting.
/// Neither this value nor a missing record permits sending or applying bytes.
pub(crate) struct MissionProposalReadback {
    pub binding: MissionProposalBinding,
    pub observation: MissionProposalObservation,
    pub usage: Option<SealedMissionProposalUsage>,
    pub(crate) frozen_sparse: Option<FrozenBatch>,
}

/// Cumulative counters from a newly created, single-turn native thread.
/// Repeated updates replace a prefix; adding them would overstate usage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MissionProposalTokenTotals {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub reasoning_output_tokens: u64,
    pub total_tokens: u64,
}

impl MissionProposalTokenTotals {
    pub(crate) fn is_valid(self) -> bool {
        self.total_tokens > 0
            && self.total_tokens <= i64::MAX as u64
            && self.input_tokens.checked_add(self.output_tokens) == Some(self.total_tokens)
            && self.cached_input_tokens <= self.input_tokens
            && self.reasoning_output_tokens <= self.output_tokens
    }

    fn contains(self, previous: Self) -> bool {
        self.input_tokens >= previous.input_tokens
            && self.output_tokens >= previous.output_tokens
            && self.cached_input_tokens >= previous.cached_input_tokens
            && self.reasoning_output_tokens >= previous.reasoning_output_tokens
    }
}

/// Sealed by an authenticated live completion carrying the final answer.
/// This evidence can verify history, but cannot send, freeze, or apply edits.
pub(crate) struct SealedMissionProposalUsage {
    pub native_turn_id: String,
    pub proposal_sha256: String,
    pub totals: MissionProposalTokenTotals,
}

/// Construct only from a successful, fully validated native stream. The adapter
/// verifies single input replay, strict model/session correlation, native final
/// success and disabled tool inventory; the store rechecks persisted identity.
pub(crate) struct MissionProposalNativeTerminal<'a> {
    pub instance_id: &'a str,
    pub native_session_id: &'a str,
    pub native_input_id: &'a str,
    pub native_turn_id: &'a str,
    pub model: &'a str,
    pub terminal_sha256: &'a str,
    pub relative_file: &'a str,
    pub base_sha256: &'a str,
    pub replacement: &'a str,
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Non-authorizing digest for the one trusted ToolStarted marker. It binds
/// the original dispatch claim without serializing the lease token itself.
pub(crate) fn mission_proposal_start_commitment(
    owner: &str,
    run_id: &str,
    step_id: &str,
    attempt: u32,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"himind:private-proposal:start:v1");
    for value in [owner, run_id, step_id] {
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(value.as_bytes());
    }
    hasher.update(attempt.to_be_bytes());
    format!("{:x}", hasher.finalize())
}

fn is_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn bounded_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

impl MissionProposalBinding {
    pub(crate) fn is_readonly_review(&self) -> bool {
        self.purpose == Some(MissionProposalPurpose::ReadonlyVerifyV1)
    }

    pub(crate) fn require_implementation(&self) -> Result<(), Box<dyn Error>> {
        if self.purpose.is_some() || self.readonly_review_packet_sha256.is_some() {
            return Err("MISSION_PROPOSAL_READONLY_WRITE_FORBIDDEN".into());
        }
        Ok(())
    }

    pub(crate) fn require_readonly_review(&self) -> Result<&str, Box<dyn Error>> {
        if !self.is_readonly_review() {
            return Err("MISSION_READONLY_REVIEW_PURPOSE_REQUIRED".into());
        }
        let packet = self
            .readonly_review_packet_sha256
            .as_deref()
            .filter(|value| is_hash(value))
            .ok_or("MISSION_READONLY_REVIEW_PACKET_REQUIRED")?;
        if self.provider != "personal.codex"
            || self.step_id != "VERIFY"
            || !self.relative_file.is_empty()
            || !self.base_sha256.is_empty()
            || self.scope_sha256.is_some()
            || self.pinned_scope_sha256.is_some()
            || self
                .host_descriptor_sha256
                .as_deref()
                .is_none_or(|hash| !is_hash(hash))
        {
            return Err("MISSION_READONLY_REVIEW_BINDING_INVALID".into());
        }
        Ok(packet)
    }

    pub(crate) fn expected_workflow_id(&self) -> String {
        if self.is_readonly_review() {
            format!("com.himind.mission.verify.{}", self.mission_id)
        } else {
            format!("com.himind.mission.{}", self.mission_id)
        }
    }

    pub(super) fn require_review_run_shape(&self, run: &LocalRun) -> Result<(), Box<dyn Error>> {
        if !self.is_readonly_review() {
            return Ok(());
        }
        self.require_readonly_review()?;
        if !run.execution_plan.as_ref().is_some_and(|plan| {
            plan.workflow_id == self.expected_workflow_id()
                && plan.active_step_ids == [self.step_id.clone()]
                && plan.entry_step_id == self.step_id
                && plan.exit_step_id == self.step_id
        }) || run.steps.len() != 1
            || !run.steps.first().is_some_and(|step| {
                step.step_id == "VERIFY"
                    && step.role_id == "verifier"
                    && step.runtime_provider == "personal.codex"
                    && step.attempt == self.attempt
            })
        {
            return Err("MISSION_READONLY_REVIEW_ATTEMPT_MISMATCH".into());
        }
        Ok(())
    }

    fn encoded(&self) -> Result<String, Box<dyn Error>> {
        let valid_scope = match &self.scope_sha256 {
            Some(scope) => {
                is_hash(scope) && self.relative_file.is_empty() && self.base_sha256.is_empty()
            }
            None => {
                is_hash(&self.base_sha256)
                    && bounded_text(&self.relative_file, 1024)
                    && !self.relative_file.split('/').any(|part| {
                        part.is_empty()
                            || part.ends_with(['.', ' '])
                            || part.eq_ignore_ascii_case(".git")
                            || part.chars().any(|ch| r#"\":*?<>|"#.contains(ch))
                    })
            }
        };
        let valid_scope = if self.is_readonly_review() {
            self.require_readonly_review().is_ok()
        } else {
            self.purpose.is_none() && self.readonly_review_packet_sha256.is_none() && valid_scope
        };
        if self.attempt == 0
            || !valid_scope
            || self
                .host_descriptor_sha256
                .as_ref()
                .is_some_and(|hash| !is_hash(hash))
            || self
                .pinned_scope_sha256
                .as_ref()
                .is_some_and(|digest| self.scope_sha256.is_none() || !is_hash(digest))
            || ![
                &self.run_id,
                &self.step_id,
                &self.mission_id,
                &self.occurrence_id,
                &self.provider,
                &self.instance_id,
                &self.native_provider_id,
                &self.model,
                &self.native_session_id,
                &self.native_input_id,
            ]
            .iter()
            .all(|value| bounded_text(value, MAX_ID))
            || ![
                &self.mission_plan_sha256,
                &self.workspace_claim_sha256,
                &self.input_sha256,
                &self.native_config_sha256,
            ]
            .iter()
            .all(|value| is_hash(value))
            || !self
                .workflow_plan_digest
                .strip_prefix("sha256:")
                .is_some_and(is_hash)
            || !bounded_text(&self.workspace_ref, 4096)
        {
            return Err("MISSION_PROPOSAL_BINDING_INVALID".into());
        }
        let encoded = serde_json::to_string(self)?;
        if encoded.len() > 32_768 {
            return Err("MISSION_PROPOSAL_BINDING_INVALID".into());
        }
        Ok(encoded)
    }
}

impl LocalRunLedger {
    /// Write the start evidence and the one-use reservation atomically, before
    /// any provider input can be sent. Existing rows only permit observation.
    pub(crate) fn reserve_mission_proposal(
        &self,
        binding: &MissionProposalBinding,
        owner: &str,
    ) -> Result<MissionProposalAdmission<'_>, Box<dyn Error>> {
        let encoded = binding.encoded()?;
        let fingerprint = sha256(encoded.as_bytes());
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(observed) = observe_row(&tx, binding, &encoded, &fingerprint)? {
            return Ok(MissionProposalAdmission::Observed(observed));
        }
        let capability_id = active_attempt_capability(&tx, binding, owner)?;
        if delivery_boundaries(&tx, binding, owner)? != (0, 0) {
            return Err("MISSION_PROPOSAL_DELIVERY_BOUNDARY_REQUIRED".into());
        }
        let identity_taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM private_mission_proposals_v1
              WHERE instance_id=?1 AND native_session_id=?2 AND native_input_id=?3)",
            params![
                binding.instance_id,
                binding.native_session_id,
                binding.native_input_id
            ],
            |row| row.get(0),
        )?;
        if identity_taken {
            return Err("MISSION_PROPOSAL_NATIVE_INPUT_ALREADY_BOUND".into());
        }
        let sequence = Self::next_runtime_sequence_in(&tx, &binding.run_id)?;
        Self::append_event_in(
            &tx,
            &RuntimeEvent {
                schema_version: RUNTIME_EVENT_SCHEMA_VERSION.into(),
                event_id: format!("{}:{}:{sequence}", binding.run_id, binding.step_id),
                run_id: binding.run_id.clone(),
                step_id: binding.step_id.clone(),
                capability_id,
                sequence,
                occurred_at: unix_now_string(),
                provider: binding.provider.clone(),
                event_type: RuntimeEventType::ToolStarted,
                payload: serde_json::json!({
                    "runtime_attempt": binding.attempt,
                    "delivery_mode": "private_proposal_v1",
                    "dispatch_claim_sha256": mission_proposal_start_commitment(
                        owner, &binding.run_id, &binding.step_id, binding.attempt,
                    )
                }),
            },
        )?;
        tx.execute(
            "INSERT INTO private_mission_proposals_v1(
                run_id,step_id,attempt,owner,binding_json,binding_sha256,instance_id,
                native_session_id,native_input_id,prepared_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                binding.run_id,
                binding.step_id,
                binding.attempt,
                owner,
                encoded,
                fingerprint,
                binding.instance_id,
                binding.native_session_id,
                binding.native_input_id,
                unix_now_i64()
            ],
        )?;
        tx.commit()?;
        Ok(MissionProposalAdmission::First(MissionProposalSendPermit {
            ledger: self,
            binding: binding.clone(),
            owner: owner.into(),
        }))
    }

    /// Visibility that cannot initialize/migrate the ledger, reserve, or reveal
    /// replacement bytes. A pre-upgrade ledger must migrate through its host
    /// bootstrap first; SQL errors never mean "not sent".
    pub(crate) fn observe_mission_proposal(
        &self,
        binding: &MissionProposalBinding,
    ) -> Result<Option<MissionProposalObservation>, Box<dyn Error>> {
        let encoded = binding.encoded()?;
        let fingerprint = sha256(encoded.as_bytes());
        let mut connection = self.mission_proposal_read_connection()?;
        let snapshot = connection.transaction()?;
        observe_in(&snapshot, binding, &encoded, &fingerprint)
    }

    /// Look up a durable attempt without reconstructing or starting native input.
    /// Recovery must still match the binding digest against authenticated local
    /// evidence before using this observation; it is not a grant to apply bytes.
    pub(crate) fn observe_mission_proposal_by_attempt(
        &self,
        run_id: &str,
        step_id: &str,
        attempt: u32,
    ) -> Result<Option<MissionProposalObservation>, Box<dyn Error>> {
        Ok(self
            .mission_proposal_readback(run_id, step_id, attempt)?
            .map(|receipt| receipt.observation))
    }

    pub(crate) fn mission_proposal_readback(
        &self,
        run_id: &str,
        step_id: &str,
        attempt: u32,
    ) -> Result<Option<MissionProposalReadback>, Box<dyn Error>> {
        const CORRUPT: &str = "MISSION_PROPOSAL_RECEIPT_CORRUPT";
        if attempt == 0 || !bounded_text(run_id, MAX_ID) || !bounded_text(step_id, MAX_ID) {
            return Err("MISSION_PROPOSAL_BINDING_INVALID".into());
        }
        let mut connection = self.mission_proposal_read_connection()?;
        let snapshot = connection.transaction()?;
        let Some(row) = read_row(&snapshot, run_id, step_id, attempt)? else {
            require_no_orphan_start(&snapshot, run_id, step_id, attempt)?;
            return Ok(None);
        };
        let observation = row.observation?;
        let binding: MissionProposalBinding =
            serde_json::from_str(&row.encoded).map_err(|_| CORRUPT)?;
        if binding.run_id != run_id
            || binding.step_id != step_id
            || binding.attempt != attempt
            || binding.encoded().map_err(|_| CORRUPT)? != row.encoded
            || binding.instance_id != row.instance_id
            || binding.native_session_id != row.native_session_id
            || binding.native_input_id != row.native_input_id
        {
            return Err(CORRUPT.into());
        }
        let usage = read_usage(&snapshot, &binding)?;
        if usage.as_ref().is_some_and(|usage| {
            observation.accepted_turn_id.as_deref() != Some(usage.native_turn_id.as_str())
        }) {
            return Err(CORRUPT.into());
        }
        let frozen_sparse = sparse::read_frozen(&snapshot, &binding, &observation)?;
        Ok(Some(MissionProposalReadback {
            binding,
            observation,
            frozen_sparse,
            usage: usage.and_then(|usage| {
                Some(SealedMissionProposalUsage {
                    native_turn_id: usage.native_turn_id,
                    proposal_sha256: usage.proposal_sha256?,
                    totals: usage.totals,
                })
            }),
        }))
    }

    fn mission_proposal_read_connection(&self) -> Result<Connection, Box<dyn Error>> {
        let connection =
            Connection::open_with_flags(self.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(self.busy_timeout)?;
        connection.pragma_update(None, "query_only", true)?;
        Ok(connection)
    }
}

impl<'a> MissionProposalSendPermit<'a> {
    pub(crate) fn binding(&self) -> &MissionProposalBinding {
        &self.binding
    }

    /// Consume this permit and invoke the native sender once with the exact
    /// bytes that were hashed before reservation. The trusted adapter must not
    /// retry an uncertain send and must verify the exact session/input ID.
    /// No database lock is held over native I/O.
    pub(crate) fn send_once<T>(
        self,
        exact_input: &[u8],
        sender: impl FnOnce(&[u8]) -> Result<T, Box<dyn Error>>,
    ) -> Result<(MissionProposalSentPermit<'a>, T), Box<dyn Error>> {
        if sha256(exact_input) != self.binding.input_sha256 {
            return Err("MISSION_PROPOSAL_INPUT_MISMATCH".into());
        }
        {
            let encoded = self.binding.encoded()?;
            let fingerprint = sha256(encoded.as_bytes());
            let mut connection = self.ledger.connection()?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            require_active_attempt(&tx, &self.binding, &self.owner)?;
            if !observe_in(&tx, &self.binding, &encoded, &fingerprint)?
                .is_some_and(|receipt| receipt.terminal_sha256.is_none())
            {
                return Err("MISSION_PROPOSAL_SEND_RECEIPT_REQUIRED".into());
            }
            tx.commit()?;
        }
        let result = sender(exact_input)?;
        Ok((MissionProposalSentPermit(self), result))
    }
}

impl MissionProposalSentPermit<'_> {
    /// Persist an authenticated turn/start acknowledgement. It narrows later
    /// readback to this turn, but does not record business success.
    pub(crate) fn record_accepted_turn(&self, turn_id: &str) -> Result<(), Box<dyn Error>> {
        if !bounded_text(turn_id, MAX_ID) {
            return Err("MISSION_PROPOSAL_TURN_INVALID".into());
        }
        let permit = &self.0;
        let binding = &permit.binding;
        let encoded = binding.encoded()?;
        let fingerprint = sha256(encoded.as_bytes());
        let mut connection = permit.ledger.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_active_attempt(&tx, binding, &permit.owner)?;
        let changed = tx.execute(
            "UPDATE private_mission_proposals_v1 SET accepted_turn_id=?5
             WHERE run_id=?1 AND step_id=?2 AND attempt=?3 AND owner=?4
                 AND binding_json=?6 AND binding_sha256=?7 AND frozen_at IS NULL
                 AND (accepted_turn_id IS NULL OR accepted_turn_id=?5)",
            params![
                binding.run_id,
                binding.step_id,
                binding.attempt,
                permit.owner,
                turn_id,
                encoded,
                fingerprint,
            ],
        )?;
        if changed != 1 {
            return Err("MISSION_PROPOSAL_TURN_OR_OWNERSHIP_CHANGED".into());
        }
        tx.commit()?;
        Ok(())
    }

    /// Persist cumulative usage before processing later notifications. Until a
    /// matching completion seals it, this is a prefix and cannot settle budget.
    pub(crate) fn record_live_usage(
        &self,
        thread_id: &str,
        turn_id: &str,
        totals: MissionProposalTokenTotals,
    ) -> Result<(), Box<dyn Error>> {
        if !totals.is_valid() {
            return Err("MISSION_PROPOSAL_USAGE_INVALID".into());
        }
        let binding = &self.0.binding;
        let mut connection = self.0.ledger.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.require_usage_authority(&tx, thread_id, turn_id)?;
        if read_usage(&tx, binding)?.is_some_and(|previous| {
            previous.native_turn_id != turn_id
                || previous.proposal_sha256.is_some()
                || !totals.contains(previous.totals)
        }) {
            return Err("MISSION_PROPOSAL_USAGE_CONFLICT".into());
        }
        tx.execute(
            "INSERT INTO private_mission_proposal_usage_v1
             (run_id,step_id,attempt,native_turn_id,input_tokens,output_tokens,cached_input_tokens,
              reasoning_output_tokens,total_tokens) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(run_id,step_id,attempt) DO UPDATE SET input_tokens=excluded.input_tokens,
                output_tokens=excluded.output_tokens,cached_input_tokens=excluded.cached_input_tokens,
                reasoning_output_tokens=excluded.reasoning_output_tokens,total_tokens=excluded.total_tokens",
            params![
                binding.run_id, binding.step_id, binding.attempt, turn_id,
                totals.input_tokens, totals.output_tokens, totals.cached_input_tokens,
                totals.reasoning_output_tokens, totals.total_tokens,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The dedicated live adapter calls this after a validated same-turn
    /// completion, in wire order after the final usage and final answer.
    pub(crate) fn seal_live_usage(
        &self,
        thread_id: &str,
        turn_id: &str,
        proposal_sha256: &str,
    ) -> Result<(), Box<dyn Error>> {
        if !is_hash(proposal_sha256) {
            return Err("MISSION_PROPOSAL_USAGE_INVALID".into());
        }
        let binding = &self.0.binding;
        let mut connection = self.0.ledger.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.require_usage_authority(&tx, thread_id, turn_id)?;
        let changed = tx.execute(
            "UPDATE private_mission_proposal_usage_v1 SET proposal_sha256=?5
             WHERE run_id=?1 AND step_id=?2 AND attempt=?3 AND native_turn_id=?4
               AND (proposal_sha256 IS NULL OR proposal_sha256=?5)",
            params![
                binding.run_id,
                binding.step_id,
                binding.attempt,
                turn_id,
                proposal_sha256
            ],
        )?;
        if changed != 1 {
            return Err("MISSION_PROPOSAL_USAGE_MISSING_OR_CHANGED".into());
        }
        tx.commit()?;
        Ok(())
    }

    fn require_usage_authority(
        &self,
        tx: &Transaction<'_>,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<(), Box<dyn Error>> {
        let permit = &self.0;
        let binding = &permit.binding;
        if thread_id != binding.native_session_id || !bounded_text(turn_id, MAX_ID) {
            return Err("MISSION_PROPOSAL_USAGE_IDENTITY_MISMATCH".into());
        }
        require_active_attempt(tx, binding, &permit.owner)?;
        let encoded = binding.encoded()?;
        let fingerprint = sha256(encoded.as_bytes());
        if !observe_in(tx, binding, &encoded, &fingerprint)?.is_some_and(|receipt| {
            receipt.accepted_turn_id.as_deref() == Some(turn_id)
                && receipt.terminal_sha256.is_none()
        }) {
            return Err("MISSION_PROPOSAL_USAGE_ACK_REQUIRED".into());
        }
        Ok(())
    }

    /// Store a bounded, proven result once, on the same ledger that issued
    /// this permit. A wrong or ambiguous terminal spends the permit and leaves
    /// a prepared receipt that may be observed but cannot authorize new input.
    pub(crate) fn freeze(
        self,
        terminal: &MissionProposalNativeTerminal<'_>,
    ) -> Result<MissionProposalObservation, Box<dyn Error>> {
        let Self(permit) = self;
        let binding = &permit.binding;
        binding.require_implementation()?;
        let replacement = terminal.replacement.as_bytes();
        if binding.scope_sha256.is_some()
            || terminal.instance_id != binding.instance_id
            || terminal.native_session_id != binding.native_session_id
            || terminal.native_input_id != binding.native_input_id
            || !bounded_text(terminal.native_turn_id, MAX_ID)
            || terminal.model != binding.model
            || terminal.relative_file != binding.relative_file
            || terminal.base_sha256 != binding.base_sha256
            || !is_hash(terminal.terminal_sha256)
            || replacement.len() > MAX_REPLACEMENT
            || replacement.contains(&0)
        {
            return Err("MISSION_PROPOSAL_TERMINAL_INVALID".into());
        }
        let target_sha256 = sha256(replacement);
        if target_sha256 == binding.base_sha256 {
            return Err("MISSION_PROPOSAL_NO_CHANGE".into());
        }
        let encoded = binding.encoded()?;
        let fingerprint = sha256(encoded.as_bytes());
        let mut connection = permit.ledger.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_active_attempt(&tx, binding, &permit.owner)?;
        let changed = tx.execute(
            "UPDATE private_mission_proposals_v1 SET
                terminal_sha256=?5,target_sha256=?6,replacement=?7,frozen_at=?8,
                accepted_turn_id=?11
             WHERE run_id=?1 AND step_id=?2 AND attempt=?3 AND owner=?4
                 AND binding_json=?9 AND binding_sha256=?10 AND frozen_at IS NULL
                 AND (accepted_turn_id IS NULL OR accepted_turn_id=?11)",
            params![
                binding.run_id,
                binding.step_id,
                binding.attempt,
                permit.owner,
                terminal.terminal_sha256,
                target_sha256,
                replacement,
                unix_now_i64(),
                encoded,
                fingerprint,
                terminal.native_turn_id,
            ],
        )?;
        if changed != 1 {
            return Err("MISSION_PROPOSAL_FROZEN_OR_OWNERSHIP_CHANGED".into());
        }
        tx.commit()?;
        Ok(MissionProposalObservation {
            binding_sha256: fingerprint,
            accepted_turn_id: Some(terminal.native_turn_id.into()),
            terminal_sha256: Some(terminal.terminal_sha256.into()),
            target_sha256: Some(target_sha256),
        })
    }
}

struct StoredUsage {
    native_turn_id: String,
    totals: MissionProposalTokenTotals,
    proposal_sha256: Option<String>,
}

fn read_usage(
    connection: &Connection,
    binding: &MissionProposalBinding,
) -> Result<Option<StoredUsage>, Box<dyn Error>> {
    let row = connection
        .query_row(
            "SELECT native_turn_id,input_tokens,output_tokens,cached_input_tokens,
                    reasoning_output_tokens,total_tokens,proposal_sha256
             FROM private_mission_proposal_usage_v1 WHERE run_id=?1 AND step_id=?2 AND attempt=?3",
            params![binding.run_id, binding.step_id, binding.attempt],
            |row| {
                Ok(StoredUsage {
                    native_turn_id: row.get(0)?,
                    totals: MissionProposalTokenTotals {
                        input_tokens: row.get(1)?,
                        output_tokens: row.get(2)?,
                        cached_input_tokens: row.get(3)?,
                        reasoning_output_tokens: row.get(4)?,
                        total_tokens: row.get(5)?,
                    },
                    proposal_sha256: row.get(6)?,
                })
            },
        )
        .optional()?;
    if row.as_ref().is_some_and(|usage| {
        !usage.totals.is_valid()
            || !bounded_text(&usage.native_turn_id, MAX_ID)
            || usage
                .proposal_sha256
                .as_ref()
                .is_some_and(|digest| !is_hash(digest))
    }) {
        return Err("MISSION_PROPOSAL_RECEIPT_CORRUPT".into());
    }
    Ok(row)
}

struct StoredObservation {
    encoded: String,
    instance_id: String,
    native_session_id: String,
    native_input_id: String,
    observation: Result<MissionProposalObservation, Box<dyn Error>>,
}

fn read_row(
    db: &Connection,
    run_id: &str,
    step_id: &str,
    attempt: u32,
) -> Result<Option<StoredObservation>, Box<dyn Error>> {
    let row = db
        .query_row(
            "SELECT binding_json,binding_sha256,terminal_sha256,target_sha256,accepted_turn_id,
                    instance_id,native_session_id,native_input_id
             FROM private_mission_proposals_v1 WHERE run_id=?1 AND step_id=?2 AND attempt=?3",
            params![run_id, step_id, attempt],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                ))
            },
        )
        .optional()?;
    Ok(row.map(
        |(
            encoded,
            binding_sha256,
            terminal_sha256,
            target_sha256,
            accepted_turn_id,
            instance_id,
            native_session_id,
            native_input_id,
        )| {
            let phase_valid = match (&terminal_sha256, &target_sha256) {
                (None, None) => true,
                (Some(terminal), Some(target)) => {
                    is_hash(terminal) && is_hash(target) && accepted_turn_id.is_some()
                }
                _ => false,
            };
            let observation = if phase_valid
                && accepted_turn_id
                    .as_ref()
                    .is_none_or(|id| bounded_text(id, MAX_ID))
                && is_hash(&binding_sha256)
                && sha256(encoded.as_bytes()) == binding_sha256
            {
                Ok(MissionProposalObservation {
                    binding_sha256,
                    accepted_turn_id,
                    terminal_sha256,
                    target_sha256,
                })
            } else {
                Err("MISSION_PROPOSAL_RECEIPT_CORRUPT".into())
            };
            StoredObservation {
                encoded,
                instance_id,
                native_session_id,
                native_input_id,
                observation,
            }
        },
    ))
}

fn observe_in(
    db: &Connection,
    binding: &MissionProposalBinding,
    encoded: &str,
    fingerprint: &str,
) -> Result<Option<MissionProposalObservation>, Box<dyn Error>> {
    let result = observe_row(db, binding, encoded, fingerprint)?;
    if result.is_none() {
        require_no_orphan_start(db, &binding.run_id, &binding.step_id, binding.attempt)?;
    }
    Ok(result)
}

fn require_no_orphan_start(
    db: &Connection,
    run_id: &str,
    step_id: &str,
    attempt: u32,
) -> Result<(), Box<dyn Error>> {
    let found: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM runtime_events
         WHERE run_id=?1 AND step_id=?2 AND event_type='tool_started'
           AND json_extract(payload_json,'$.payload.delivery_mode')='private_proposal_v1'
           AND (json_type(payload_json,'$.payload.runtime_attempt') IS NOT 'integer'
                OR json_extract(payload_json,'$.payload.runtime_attempt')=?3))",
        params![run_id, step_id, attempt],
        |row| row.get(0),
    )?;
    if found {
        return Err("MISSION_PROPOSAL_RECEIPT_MISSING_AFTER_START".into());
    }
    Ok(())
}

fn observe_row(
    db: &Connection,
    binding: &MissionProposalBinding,
    encoded: &str,
    fingerprint: &str,
) -> Result<Option<MissionProposalObservation>, Box<dyn Error>> {
    let Some(row) = read_row(db, &binding.run_id, &binding.step_id, binding.attempt)? else {
        return Ok(None);
    };
    let observation = row.observation?;
    if row.encoded != encoded
        || observation.binding_sha256 != fingerprint
        || row.instance_id != binding.instance_id
        || row.native_session_id != binding.native_session_id
        || row.native_input_id != binding.native_input_id
    {
        return Err("MISSION_PROPOSAL_BINDING_CONFLICT".into());
    }
    sparse::read_frozen(db, binding, &observation)?;
    Ok(Some(observation))
}

fn require_active_attempt(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    owner: &str,
) -> Result<(), Box<dyn Error>> {
    active_attempt_capability(tx, binding, owner)?;
    if delivery_boundaries(tx, binding, owner)? != (1, 1) {
        return Err("MISSION_PROPOSAL_DELIVERY_BOUNDARY_REQUIRED".into());
    }
    Ok(())
}

fn active_attempt_capability(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    owner: &str,
) -> Result<String, Box<dyn Error>> {
    // A lease token is an in-process workflow runner detail. Even a copied
    // token for another living process does not admit work in this process.
    if owner
        .strip_prefix("workflow-pid-")
        .and_then(|rest| rest.split_once('-'))
        .and_then(|(pid, nonce)| {
            (!nonce.is_empty())
                .then(|| pid.parse::<u32>().ok())
                .flatten()
        })
        != Some(std::process::id())
    {
        return Err("MISSION_PROPOSAL_ACTIVE_LEASE_REQUIRED".into());
    }
    let run_json: Option<String> = tx
        .query_row(
            "SELECT r.payload_json
             FROM local_runs r JOIN local_run_leases l ON l.run_id=r.run_id
             WHERE r.run_id=?1 AND r.status='running' AND l.owner=?2 AND l.expires_at>?3",
            params![binding.run_id, owner, unix_now_i64()],
            |row| row.get(0),
        )
        .optional()?;
    let run: LocalRun =
        serde_json::from_str(&run_json.ok_or("MISSION_PROPOSAL_ACTIVE_LEASE_REQUIRED")?)?;
    binding.require_review_run_shape(&run)?;
    let workflow_id = binding.expected_workflow_id();
    if run.run_id != binding.run_id
        || run.source != InteractionSource::Workflow
        || run.transport != InteractionTransport::Local
        || run.status != LocalRunStatus::Running
        || run.pause_kind != RunPauseKind::None
        || run.current_step_id != binding.step_id
        || run.workspace_ref != binding.workspace_ref
        || run.runtime_provider != binding.provider
        || !run.execution_plan.as_ref().is_some_and(|plan| {
            plan.workflow_id == workflow_id
                && plan.plan_digest == binding.workflow_plan_digest
                && plan.active_step_ids.contains(&binding.step_id)
        })
    {
        return Err("MISSION_PROPOSAL_ACTIVE_ATTEMPT_REQUIRED".into());
    }
    run.steps
        .into_iter()
        .find(|step| {
            step.step_id == binding.step_id
                && step.status == LocalStepStatus::Running
                && step.attempt == binding.attempt
                && step.runtime_provider == binding.provider
        })
        .map(|step| step.capability_id)
        .ok_or_else(|| "MISSION_PROPOSAL_ACTIVE_ATTEMPT_REQUIRED".into())
}

fn delivery_boundaries(
    tx: &Transaction<'_>,
    binding: &MissionProposalBinding,
    owner: &str,
) -> Result<(i64, i64), Box<dyn Error>> {
    // A generic or legacy start might already have sent native input. Require
    // exactly one purpose-marked, same-attempt start and no ambiguous starts,
    // outcomes, or uncertain-delivery holds for this attempt. Receipts written
    // after hold_uncertain_mission_delivery's event but before its snapshot are
    // thus rejected as well.
    let commitment = mission_proposal_start_commitment(
        owner,
        &binding.run_id,
        &binding.step_id,
        binding.attempt,
    );
    Ok(tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE
             WHEN event_type='tool_started' AND provider=?4
              AND json_type(payload_json,'$.payload.runtime_attempt')='integer'
              AND json_extract(payload_json,'$.payload.runtime_attempt')=?3
              AND json_extract(payload_json,'$.payload.delivery_mode')='private_proposal_v1'
              AND json_extract(payload_json,'$.payload.dispatch_claim_sha256')=?5
             THEN 1 ELSE 0 END), 0)
         FROM runtime_events WHERE run_id=?1 AND step_id=?2 AND (
             (event_type='tool_started' AND (
                 json_type(payload_json,'$.payload.runtime_attempt') IS NOT 'integer'
                 OR json_extract(payload_json,'$.payload.runtime_attempt')=?3
             ))
             OR (event_type IN ('tool_completed','error')
                 AND json_extract(payload_json,'$.payload.runtime_attempt')=?3)
         )",
        params![
            binding.run_id,
            binding.step_id,
            binding.attempt,
            binding.provider,
            commitment
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

#[cfg(test)]
#[path = "mission_proposal_tests.rs"]
pub(crate) mod tests;
