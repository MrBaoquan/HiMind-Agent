//! Formal bridge from one confirmed Mission attempt to the existing sparse
//! proposal/application boundary. Native code only proposes bytes; this host
//! retains the Mission claim, workspace lease, durable one-use permit and pins.
use super::proposal_readback::{sender::HostLaunch, Observation};
use super::sparse_application::{PinnedCandidate, VerifiedSparseApplication};
use super::sparse_edits::{self, ApprovedFile, Scope, WorkspaceBytes};
use crate::store::local_runs::mission_proposals::{
    MissionProposalAdmission, MissionProposalBinding, MissionProposalReadback,
};
use crate::workflow::{ConfirmedCodexImplementation, PrivateMissionAttempt};
use crate::workspace_lease::RuntimeLeaseGuard;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::error::Error;
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

const IDENTITY: &str = "CODEX_MISSION_IMPLEMENTATION_IDENTITY_MISMATCH";
const SCOPE: &str = "CODEX_MISSION_IMPLEMENTATION_SCOPE_UNSUPPORTED";
const CANCELED: &str = "CODEX_MISSION_IMPLEMENTATION_CANCELED";
const DEADLINE: &str = "CODEX_MISSION_IMPLEMENTATION_DEADLINE";
const HOLD: &str = "CODEX_MISSION_IMPLEMENTATION_READBACK_REQUIRED";
const MAX_WHOLE_FILE: usize = 8 * 1024;

pub(crate) enum ImplementationReadback {
    Applied(VerifiedSparseApplication),
    Unsuccessful(super::VerifiedNativeTerminal),
}

/// Called only with a context observed by the real Runner owner. No native
/// discovery, allocation or thread creation occurs before that observation.
pub(crate) fn first(
    context: &PrivateMissionAttempt<'_, '_>,
    lease: &RuntimeLeaseGuard,
    canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<VerifiedSparseApplication, Box<dyn Error>> {
    context.require_first()?;
    require_running(canceled)?;
    let authority = ConfirmedCodexImplementation::first(context, lease)?;
    let paths = exact_paths(authority.write_paths())?;
    let mut pins = PinnedCandidate::open(
        Path::new(authority.candidate_root()),
        Path::new(authority.source_root()),
        paths.iter().map(String::as_str),
        true,
    )?;
    let current = pins.current_bytes()?;
    let instructions = instructions(&authority)?;
    let (scope, exact_input) = capture_scope(&paths, &current, &instructions)?;
    let preflight = || -> Result<bool, Box<dyn Error>> {
        if canceled()? {
            return Ok(true);
        }
        authority.recheck(lease)?;
        context.require_first()?;
        Ok(false)
    };
    if preflight()? {
        return Err(CANCELED.into());
    }
    let host = HostLaunch::prepare_first(context, &preflight)?;
    if preflight()? {
        return Err(CANCELED.into());
    }
    let thread = host.start_first(context, remaining_timeout(authority.remaining_seconds())?)?;
    // HostLaunch owns the exact provider/model/process and immutable descriptor.
    // No business input or stored argv supplies an execution capability.
    let launch = host.launch();
    let binding = MissionProposalBinding {
        run_id: authority.run_id().into(),
        step_id: authority.step_id().into(),
        attempt: authority.attempt(),
        mission_id: authority.mission_id().into(),
        occurrence_id: authority.occurrence_id().into(),
        mission_plan_sha256: authority.plan_sha256().into(),
        workflow_plan_digest: authority.workflow_plan_digest().into(),
        workspace_ref: launch.workspace.into(),
        workspace_claim_sha256: authority.workspace_claim_sha256().into(),
        relative_file: String::new(),
        base_sha256: String::new(),
        input_sha256: digest(exact_input.as_bytes()),
        provider: "personal.codex".into(),
        instance_id: launch.instance_id.into(),
        native_provider_id: launch.native_provider.into(),
        native_config_sha256: thread.config_sha256().into(),
        model: launch.model.into(),
        native_session_id: thread.thread_id().into(),
        native_input_id: native_input_id(
            authority.run_id(),
            authority.step_id(),
            authority.attempt(),
            scope.digest(),
            &exact_input,
            host.descriptor_sha256(),
        )?,
        scope_sha256: Some(scope.digest().into()),
        pinned_scope_sha256: Some(pins.digest().into()),
        host_descriptor_sha256: Some(host.descriptor_sha256().into()),
        purpose: None,
        readonly_review_packet_sha256: None,
    };
    require_running(canceled)?;
    authority.recheck_binding(lease, &binding)?;
    // A concurrent/reopened observer never becomes a second native sender.
    let permit = match context.reserve(&binding)? {
        MissionProposalAdmission::First(permit) => permit,
        MissionProposalAdmission::Observed(_) => return Err(HOLD.into()),
    };
    let cancel_reason = std::cell::Cell::new(None);
    let live = thread
        .send(
            permit,
            &exact_input,
            &sparse_edits::output_schema(),
            &|| {
                let reason = match canceled() {
                    Err(_) => Some("canceled_reader_error"),
                    Ok(true) => Some("mission_stop"),
                    Ok(false) => match authority.recheck(lease) {
                        Ok(()) => None,
                        Err(error) => Some(match error.downcast_ref::<rusqlite::Error>() {
                            Some(rusqlite::Error::SqliteFailure(code, _))
                                if code.code == rusqlite::ErrorCode::DatabaseBusy =>
                            {
                                "authority_sqlite_busy"
                            }
                            Some(rusqlite::Error::SqliteFailure(code, _))
                                if code.code == rusqlite::ErrorCode::DatabaseLocked =>
                            {
                                "authority_sqlite_locked"
                            }
                            _ => "authority_recheck_error",
                        }),
                    },
                };
                if cancel_reason.get().is_none() {
                    cancel_reason.set(reason);
                }
                reason.is_some()
            },
        )
        .map_err(|error| {
            use super::proposal_readback::sender::SendFailure;
            let (code, send_class) = match error {
                SendFailure::Hold(code) => (code, "hold"),
                SendFailure::NotSent(code) => (code, "not_sent"),
            };
            crate::agent_core_contracts::PrivateMissionSendError {
                code,
                send_class,
                cancel_code: cancel_reason.get(),
            }
        })?;
    require_running(canceled)?;
    authority.recheck_binding(lease, &binding)?;
    let live_receipt = context
        .ledger()
        .mission_proposal_readback(&binding.run_id, &binding.step_id, binding.attempt)?
        .ok_or(HOLD)?;
    if live_receipt.binding != binding {
        return Err(IDENTITY.into());
    }
    let live_usage = live_receipt.usage.as_ref().ok_or(HOLD)?.totals;
    authority.recheck_usage_budget(lease, &binding, live_usage)?;
    let batch = scope
        .freeze(&live.answer, &pins.current_bytes()?)
        .map_err(|error| format!("CODEX_MISSION_SPARSE_REJECTED: {error:?}"))?;
    let apply = live
        .permit
        .freeze_sparse_for_application(&live.turn_id, &batch, pins.digest())?;
    // apply holds a LocalRun write transaction. This callback must only read
    // Mission/workspace authority; never call the LocalRun cancellation reader.
    pins.apply(apply, &batch, |bound| {
        authority.recheck_usage_budget(lease, bound, live_usage)
    })?;
    require_running(canceled)?;
    authority.recheck_binding(lease, &binding)?;
    let saved = context
        .ledger()
        .mission_proposal_readback(&binding.run_id, &binding.step_id, binding.attempt)?
        .ok_or(HOLD)?;
    if saved.binding != binding
        || saved
            .frozen_sparse
            .as_ref()
            .and_then(|value| value.encode_receipt())
            != batch.encode_receipt()
    {
        return Err(IDENTITY.into());
    }
    pins.into_completion(context.ledger(), saved)?
        .ok_or_else(|| HOLD.into())
}

/// Reconcile only the original native turn. A fresh observer may finish its
/// exact frozen host recipe, but never creates a session or sends input again.
pub(crate) fn readback(
    context: &PrivateMissionAttempt<'_, '_>,
    lease: &RuntimeLeaseGuard,
    canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<Option<ImplementationReadback>, Box<dyn Error>> {
    require_running(canceled)?;
    let authority = ConfirmedCodexImplementation::recover(context, lease)?;
    let original = context.readback().ok_or(HOLD)?;
    authority.recheck_binding(lease, &original.binding)?;
    let paths = exact_paths(authority.write_paths())?;
    let host = HostLaunch::recover(context, &|| {
        if canceled()? {
            return Ok(true);
        }
        authority.recheck_binding(lease, &original.binding)?;
        Ok(false)
    })?;
    require_running(canceled)?;
    authority.recheck_binding(lease, &original.binding)?;
    let recovered = host
        .readback_with_usage(original, remaining_timeout(authority.remaining_seconds())?)
        .map_err(|error| -> Box<dyn Error> { error.into() })?;
    let history = recovered.history();
    if matches!(
        history
            .observe()
            .map_err(|e| -> Box<dyn Error> { e.into() })?,
        Observation::Failed { .. } | Observation::Interrupted { .. }
    ) {
        require_running(canceled)?;
        authority.recheck_binding(lease, &original.binding)?;
        let pins = PinnedCandidate::open(
            Path::new(authority.candidate_root()),
            Path::new(authority.source_root()),
            paths.iter().map(String::as_str),
            false,
        )?;
        let evidence = super::VerifiedNativeTerminal::attest(
            &recovered,
            original,
            pins,
            &paths,
            context.run().execution_plan.clone().ok_or(IDENTITY)?,
        )?;
        require_running(canceled)?;
        authority.recheck_binding(lease, &original.binding)?;
        return Ok(evidence.map(ImplementationReadback::Unsuccessful));
    }
    let Observation::Completed { turn_id, proposal } = history
        .observe()
        .map_err(|error| -> Box<dyn Error> { error.into() })?
    else {
        return Ok(None);
    };
    let Some(usage) = recovered
        .qualified_usage()
        .map_err(|error| -> Box<dyn Error> { error.into() })?
    else {
        return Ok(None);
    };
    require_running(canceled)?;
    authority.recheck_binding(lease, &original.binding)?;
    // The store consumes the opaque native evidence under this original
    // observer. Sealing past usage never creates another native send permit.
    let recovery = context
        .recovery_authority(|bound| authority.recheck_binding(lease, bound))?
        .seal_recovered_completion(&recovered, |bound, totals| {
            authority.recheck_usage_budget(lease, bound, totals)
        })?;
    let batch = if let Some(frozen) = original.frozen_sparse.as_ref() {
        let encoded = frozen.encode_receipt().ok_or(IDENTITY)?;
        sparse_edits::FrozenBatch::decode_receipt(&encoded).ok_or(IDENTITY)?
    } else {
        // Only the pre-freeze window can reconstruct scope, and only from the
        // exact original user input plus every original pinned preimage.
        let mut pins = PinnedCandidate::open(
            Path::new(authority.candidate_root()),
            Path::new(authority.source_root()),
            paths.iter().map(String::as_str),
            false,
        )?;
        if original.binding.pinned_scope_sha256.as_deref() != Some(pins.digest()) {
            return Err(IDENTITY.into());
        }
        let current = pins.current_bytes()?;
        let input = history
            .bound_input()
            .map_err(|error| -> Box<dyn Error> { error.into() })?
            .ok_or(HOLD)?;
        let scope = Scope::from_bound_input(
            input,
            &original.binding.input_sha256,
            original.binding.scope_sha256.as_deref().ok_or(IDENTITY)?,
            &paths.iter().map(String::as_str).collect::<Vec<_>>(),
            &current,
        )
        .map_err(|error| format!("CODEX_MISSION_RECOVERED_SCOPE_REJECTED: {error:?}"))?;
        scope
            .freeze(proposal, &current)
            .map_err(|error| format!("CODEX_MISSION_RECOVERED_REPLY_REJECTED: {error:?}"))?
    };
    if original.binding.scope_sha256.as_deref() != Some(batch.scope_sha256())
        || batch.answer_sha256() != digest(proposal.as_bytes())
    {
        return Err(IDENTITY.into());
    }
    let state = if original.frozen_sparse.is_some() {
        context
            .ledger()
            .sparse_application_state(&original.binding, &batch)?
    } else {
        // The recovery permit below must persist this recipe before any
        // application-state query; an in-memory recipe has no ledger state.
        crate::store::local_runs::mission_proposals::SparseApplicationState::Frozen
    };
    let pins = if matches!(
        state,
        crate::store::local_runs::mission_proposals::SparseApplicationState::Completed(_)
    ) {
        // Also retain read-only completion for older applications without a
        // journal. Completion never enters a rename callback a second time.
        PinnedCandidate::open(
            Path::new(authority.candidate_root()),
            Path::new(authority.source_root()),
            paths.iter().map(String::as_str),
            false,
        )?
    } else {
        let recovery = recovery.freeze_sparse_for_application(
            turn_id,
            &batch,
            original
                .binding
                .pinned_scope_sha256
                .as_deref()
                .ok_or(IDENTITY)?,
        )?;
        PinnedCandidate::recover(
            context.ledger(),
            Path::new(authority.candidate_root()),
            Path::new(authority.source_root()),
            paths.iter().map(String::as_str),
            recovery,
            &batch,
            |bound| authority.recheck_binding(lease, bound),
        )?
    };
    require_running(canceled)?;
    authority.recheck_binding(lease, &original.binding)?;
    let saved = context
        .ledger()
        .mission_proposal_readback(
            &original.binding.run_id,
            &original.binding.step_id,
            original.binding.attempt,
        )?
        .ok_or(HOLD)?;
    if (original.frozen_sparse.is_some() && !same_receipt(original, &saved))
        || saved.binding != original.binding
        || saved.observation.accepted_turn_id.as_deref() != Some(turn_id)
        || saved
            .frozen_sparse
            .as_ref()
            .and_then(|value| value.encode_receipt())
            != batch.encode_receipt()
        || !saved.usage.as_ref().is_some_and(|sealed| {
            sealed.native_turn_id == turn_id
                && sealed.proposal_sha256 == batch.answer_sha256()
                && sealed.totals == usage
        })
    {
        return Err(IDENTITY.into());
    }
    let completion = pins.into_completion(context.ledger(), saved)?;
    require_running(canceled)?;
    authority.recheck_binding(lease, &original.binding)?;
    Ok(completion.map(ImplementationReadback::Applied))
}

fn remaining_timeout(seconds: u64) -> Result<Duration, Box<dyn Error>> {
    if seconds == 0 {
        return Err(DEADLINE.into());
    }
    Ok(Duration::from_secs(seconds))
}

fn require_running(
    canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    if canceled()? {
        return Err(CANCELED.into());
    }
    Ok(())
}

fn same_receipt(a: &MissionProposalReadback, b: &MissionProposalReadback) -> bool {
    a.binding == b.binding
        && a.observation == b.observation
        && a.frozen_sparse
            .as_ref()
            .and_then(|value| value.encode_receipt())
            == b.frozen_sparse
                .as_ref()
                .and_then(|value| value.encode_receipt())
        && match (&a.usage, &b.usage) {
            (Some(a), Some(b)) => {
                a.native_turn_id == b.native_turn_id
                    && a.proposal_sha256 == b.proposal_sha256
                    && a.totals == b.totals
            }
            (None, None) => true,
            _ => false,
        }
}

fn exact_paths(paths: &[String]) -> Result<Vec<String>, Box<dyn Error>> {
    let mut names = BTreeSet::new();
    if paths.is_empty()
        || paths.len() > sparse_edits::MAX_FILES
        || paths
            .iter()
            .any(|path| !sparse_edits::valid_path(path) || !names.insert(path.to_ascii_lowercase()))
    {
        return Err(SCOPE.into());
    }
    let mut paths = paths.to_vec();
    paths.sort_unstable();
    Ok(paths)
}

fn instructions(authority: &ConfirmedCodexImplementation) -> Result<String, Box<dyn Error>> {
    let task = authority.task();
    // Deliberately do not include runtime.prompt: its passed/summary/evidence
    // report contract conflicts with sparse edits and confers no host verdict.
    Ok(serde_json::to_string(&json!({
        "mission_objective": authority.mission_objective(),
        "mission_acceptance_criteria": authority.mission_acceptance_criteria(),
        "required_acceptance": authority.required_acceptance(),
        "task_id": task.id,
        "title": task.title,
        "objective": task.objective,
        "role_id": task.execution.role_id,
        "role_brief": authority.role_brief(),
        "role_method": authority.role_prompt(),
        "read_paths": task.read_paths,
        "write_paths": task.write_paths,
        "acceptance_criteria": task.acceptance_criteria,
        "required_checks": task.required_checks,
        "constraints": [
            "Propose edits only within the supplied source excerpts and approved exact files.",
            "Do not read or write files, invoke tools, run checks, install dependencies, access the network or operate Git.",
            "The host independently applies the proposal and executes the frozen required_checks; their status is pending_host_checks.",
            "The separate host VERIFY owns verification. A proposal does not prove tests passed or Mission completion."
        ],
        "output_protocol": "Return only the sparse_edits outputSchema object. This replaces report-format instructions in role methods; preserve their substantive task and engineering constraints."
    }))?)
}

fn native_input_id(
    run: &str,
    step: &str,
    attempt: u32,
    scope: &str,
    input: &str,
    descriptor: &str,
) -> Result<String, Box<dyn Error>> {
    let commitment = serde_json::to_vec(&(
        run,
        step,
        attempt,
        scope,
        digest(input.as_bytes()),
        descriptor,
    ))?;
    Ok(format!("mission-sparse-{}", digest(&commitment)))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct Window {
    start: usize,
    end: usize,
    sha256: &'static str,
}
struct KnownFile {
    path: &'static str,
    bytes: usize,
    sha256: &'static str,
    windows: &'static [Window],
}

// Host-reviewed R58/r060 preimages and seven useful build/spinner regions.
// These are a source recipe, never a grant: task.write_paths and the live
// confirmation still govern every path. Changed large files fail closed rather
// than silently choosing unrelated head/tail snippets or accepting model offsets.
const BUILD_FEEDBACK_V1: &[KnownFile] = &[
    KnownFile {
        path: "frontend/src/main.tsx",
        bytes: 166_538,
        sha256: "c1b678e59d8f8df2dbb4d24590d2be55453cea5b54eadf414b646cccad68a9fe",
        windows: &[
            Window {
                start: 85_882,
                end: 92_076,
                sha256: "53215567843cd0cf4e3ecb7d8840f7fe18d6ae137ddf8928fb7568fef754e738",
            },
            Window {
                start: 150_488,
                end: 153_905,
                sha256: "397b5a8781db7bc6ddadca39bf7d55404e2479f841dbb0112f3a06012860ff3f",
            },
        ],
    },
    KnownFile {
        path: "frontend/src/pages/ExtensionDevelopmentPage.tsx",
        bytes: 102_979,
        sha256: "97b080d3150af8db1216d4fbe1ab2f9a49b8fbd38ab12a453dda00d7d1616671",
        windows: &[Window {
            start: 41_909,
            end: 49_713,
            sha256: "e4a20ffcf6ad14d320bbe6df6704cb267ad0ddf369c7e69c5491e1e2e6666f8a",
        }],
    },
    KnownFile {
        path: "frontend/styles.css",
        bytes: 584_950,
        sha256: "633825a07a340974d9d95ac0a0d915d3f16ac9dfe1691dbac19c0ab29850c47e",
        windows: &[
            Window {
                start: 308_181,
                end: 309_195,
                sha256: "3b9f5a9e486990ff5b0e62017700ac5f70941274e35e69cdc96c2a46037638e3",
            },
            Window {
                start: 385_640,
                end: 387_898,
                sha256: "615f800e382a20658ffbddbbe6c8a97cffd236b94406e41b055f6272aecdc146",
            },
            Window {
                start: 516_700,
                end: 517_367,
                sha256: "16502fc21de42deb88e0a3897d0784c6412c6a1040a8cb416c15752dc11bf662",
            },
        ],
    },
    KnownFile {
        path: "src/app/commands.rs",
        bytes: 360_048,
        sha256: "e67c029188b0e348ecd13574412bd904056b4257cd17eb493e1f238aeb491cd5",
        windows: &[Window {
            start: 153_595,
            end: 154_310,
            sha256: "800331af143e5f6f9187b1e5cc799e7bf996265fea5ab6c2e0d98404fec0c995",
        }],
    },
];

fn windows(path: &str, bytes: &[u8]) -> Result<Vec<Range<usize>>, Box<dyn Error>> {
    let text = std::str::from_utf8(bytes).map_err(|_| SCOPE)?;
    if text.contains('\0') || bytes.is_empty() {
        return Err(SCOPE.into());
    }
    if let Some(known) = BUILD_FEEDBACK_V1.iter().find(|known| known.path == path) {
        if known.bytes != bytes.len() || known.sha256 != digest(bytes) {
            return Err(SCOPE.into());
        }
        return known
            .windows
            .iter()
            .map(|window| {
                let range = window.start..window.end;
                let excerpt = text.get(range.clone()).ok_or(SCOPE)?;
                if digest(excerpt.as_bytes()) != window.sha256 {
                    return Err(SCOPE.into());
                }
                Ok(range)
            })
            .collect();
    }
    if bytes.len() > MAX_WHOLE_FILE {
        return Err(SCOPE.into());
    }
    Ok(vec![0..bytes.len()])
}

fn capture_scope(
    paths: &[String],
    current: &WorkspaceBytes,
    instructions: &str,
) -> Result<(Scope, String), Box<dyn Error>> {
    let specifications = paths
        .iter()
        .map(|path| {
            let bytes = current.get(path).ok_or(SCOPE)?;
            Ok((path, bytes.len(), digest(bytes), windows(path, bytes)?))
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let approved = specifications
        .iter()
        .map(|(path, bytes, sha256, windows)| ApprovedFile {
            path,
            bytes: *bytes,
            sha256,
            windows,
        })
        .collect::<Vec<_>>();
    let scope = Scope::capture(&approved, current)
        .map_err(|error| format!("CODEX_MISSION_SCOPE_REJECTED: {error:?}"))?;
    // Scope owns both source and final JSON-encoding budgets. Never truncate
    // the real goal, checks, source or Unicode to manufacture an accepted input.
    let input = scope
        .input(instructions)
        .map_err(|error| format!("CODEX_MISSION_INPUT_REJECTED: {error:?}"))?;
    Ok((scope, input))
}

#[cfg(test)]
mod tests;
