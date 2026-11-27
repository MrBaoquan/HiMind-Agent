//! Read-only proof of an unsuccessful original native turn. This value owns
//! only read pins; it cannot send input, freeze a recipe or apply candidate edits.
use super::proposal_readback::{recovered_usage::RecoveredReadback, Observation};
use super::sparse_application::PinnedCandidate;
use super::sparse_edits::{Scope, WorkspaceBytes};
use crate::agent_core_contracts::LocalRunExecutionPlan;
use crate::store::local_runs::mission_proposals::{
    MissionProposalBinding, MissionProposalObservation, MissionProposalReadback,
};
use sha2::{Digest, Sha256};
use std::error::Error;

const INVALID: &str = "CODEX_MISSION_NATIVE_TERMINAL_EVIDENCE_CONFLICT";

/// Opaque, owned and deliberately neither cloneable nor deserializable. The
/// only production factory consumes attested HostLaunch history and rechecks
/// the original input scope against read-only pinned candidate preimages.
pub(crate) struct VerifiedNativeTerminal {
    binding: MissionProposalBinding,
    observation: MissionProposalObservation,
    plan: LocalRunExecutionPlan,
    turn_id: String,
    state: &'static str,
    evidence_sha256: String,
    pins: PinnedCandidate,
    preimages: WorkspaceBytes,
}

impl VerifiedNativeTerminal {
    pub(super) fn attest(
        recovered: &RecoveredReadback<'_>,
        original: &MissionProposalReadback,
        mut pins: PinnedCandidate,
        paths: &[String],
        plan: LocalRunExecutionPlan,
    ) -> Result<Option<Self>, Box<dyn Error>> {
        let history = recovered.history();
        let (turn_id, state) = match history
            .observe()
            .map_err(|e| -> Box<dyn Error> { e.into() })?
        {
            Observation::Failed { turn_id } => (turn_id, "failed"),
            Observation::Interrupted { turn_id } => (turn_id, "interrupted"),
            _ => return Ok(None),
        };
        let binding = &original.binding;
        binding.require_implementation()?;
        if recovered.binding() != binding
            || original.observation.accepted_turn_id.as_deref() != Some(turn_id)
            || original.observation.terminal_sha256.is_some()
            || original.observation.target_sha256.is_some()
            || original.frozen_sparse.is_some()
            || original.usage.is_some()
            || recovered
                .qualified_usage()
                .map_err(|e| -> Box<dyn Error> { e.into() })?
                .is_some()
            || binding.pinned_scope_sha256.as_deref() != Some(pins.digest())
            || plan.plan_digest != binding.workflow_plan_digest
            || plan.workflow_id != binding.expected_workflow_id()
        {
            return Err(INVALID.into());
        }
        let preimages = pins.current_bytes()?;
        let input = history
            .bound_input()
            .map_err(|e| -> Box<dyn Error> { e.into() })?
            .ok_or(INVALID)?;
        // This verifies the original per-file byte lengths/hashes as well as
        // the exact scope and input digests. Physical identity alone is not a
        // proof that an original file's contents have remained unchanged.
        Scope::from_bound_input(
            input,
            &binding.input_sha256,
            binding.scope_sha256.as_deref().ok_or(INVALID)?,
            &paths.iter().map(String::as_str).collect::<Vec<_>>(),
            &preimages,
        )
        .map_err(|_| INVALID)?;
        let evidence_sha256 = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(
                "himind.mission.native_terminal.v1",
                &original.observation.binding_sha256,
                turn_id,
                state,
            ))?)
        );
        Ok(Some(Self {
            binding: binding.clone(),
            observation: original.observation.clone(),
            plan,
            turn_id: turn_id.into(),
            state,
            evidence_sha256,
            pins,
            preimages,
        }))
    }

    pub(crate) fn binding(&self) -> &MissionProposalBinding {
        &self.binding
    }
    pub(crate) fn observation(&self) -> &MissionProposalObservation {
        &self.observation
    }
    pub(crate) fn plan(&self) -> &LocalRunExecutionPlan {
        &self.plan
    }
    pub(crate) fn turn_id(&self) -> &str {
        &self.turn_id
    }
    pub(crate) fn state(&self) -> &str {
        self.state
    }
    pub(crate) fn evidence_sha256(&self) -> &str {
        &self.evidence_sha256
    }

    pub(crate) fn verify_unchanged(&mut self) -> Result<(), Box<dyn Error>> {
        if self.binding.pinned_scope_sha256.as_deref() != Some(self.pins.digest())
            || self.pins.current_bytes()? != self.preimages
        {
            return Err(INVALID.into());
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn test_native_terminal_scope(
    candidate: &std::path::Path,
    source: &std::path::Path,
) -> (String, String, String) {
    use super::sparse_edits::ApprovedFile;
    let mut pins = PinnedCandidate::open(candidate, source, ["a.rs"], false).unwrap();
    let bytes = pins.current_bytes().unwrap();
    let current = &bytes["a.rs"];
    let hash = format!("{:x}", Sha256::digest(current));
    let scope = Scope::capture(
        &[ApprovedFile {
            path: "a.rs",
            bytes: current.len(),
            sha256: &hash,
            windows: &[0..current.len()],
        }],
        &bytes,
    )
    .unwrap();
    (
        scope.input("Fixture only.").unwrap(),
        scope.digest().into(),
        pins.digest().into(),
    )
}

#[cfg(test)]
pub(crate) fn test_native_terminal(
    original: &MissionProposalReadback,
    input: &str,
    state: &str,
    candidate: &std::path::Path,
    source: &std::path::Path,
    plan: LocalRunExecutionPlan,
) -> Result<Option<VerifiedNativeTerminal>, Box<dyn Error>> {
    let recovered =
        super::proposal_readback::recovered_usage::test_unsealed_readback(original, input, state);
    VerifiedNativeTerminal::attest(
        &recovered,
        original,
        PinnedCandidate::open(candidate, source, ["a.rs"], false)?,
        &["a.rs".into()],
        plan,
    )
}
