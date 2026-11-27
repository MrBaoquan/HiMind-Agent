//! Read only the original native history of a sealed retained Mission attempt.
//! This path has no execution owner, send/apply permit or usage-recovery path.
use super::proposal_readback::{sender::HostLaunch, Observation};
use crate::mission::RetainedAttemptHistory;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::error::Error;
use std::time::Duration;

const READBACK_TIMEOUT: Duration = Duration::from_secs(20);
const CANCELED: &str = "CODEX_RETAINED_HISTORY_OBSERVATION_CANCELED";

/// Digest-only historical data. A completed native proposal is neither an
/// applied result nor evidence that the original turn has stopped safely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct NativeHistoryObservation {
    pub(crate) state: &'static str,
    pub(crate) native_turn_id: Option<String>,
    pub(crate) proposal_sha256: Option<String>,
    pub(crate) automatic_retry_allowed: bool,
    pub(crate) native_stop_proven: bool,
}

impl NativeHistoryObservation {
    fn from_observation(observation: Observation<'_>) -> Self {
        let (state, native_turn_id, proposal_sha256) = match observation {
            Observation::NoEvidence => ("no_evidence", None, None),
            Observation::InProgress { turn_id } => ("in_progress", Some(turn_id.into()), None),
            Observation::Failed { turn_id } => ("failed", Some(turn_id.into()), None),
            Observation::Interrupted { turn_id } => ("interrupted", Some(turn_id.into()), None),
            Observation::Completed { turn_id, proposal } => (
                "completed",
                Some(turn_id.into()),
                Some(format!("{:x}", Sha256::digest(proposal.as_bytes()))),
            ),
        };
        Self {
            state,
            native_turn_id,
            proposal_sha256,
            automatic_retry_allowed: false,
            native_stop_proven: false,
        }
    }
}

pub(crate) fn observe_retained_mission_history(
    attempt: &RetainedAttemptHistory,
    canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<NativeHistoryObservation, Box<dyn Error>> {
    require_observation_active(canceled)?;
    let host = HostLaunch::recover_retained(attempt, canceled)?;
    require_observation_active(canceled)?;
    let history = host
        .readback(attempt.receipt(), READBACK_TIMEOUT)
        .map_err(|error| -> Box<dyn Error> { error.into() })?;
    require_observation_active(canceled)?;
    let observation = history
        .observe()
        .map_err(|error| -> Box<dyn Error> { error.into() })?;
    Ok(NativeHistoryObservation::from_observation(observation))
}

fn require_observation_active(
    canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    if canceled()? {
        return Err(CANCELED.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::codex_candidate::proposal_readback::read_history;
    use crate::store::local_runs::mission_proposals::{
        MissionProposalBinding, MissionProposalObservation, MissionProposalReadback,
    };
    use serde_json::{json, Value};

    const WORKSPACE: &str = "C:/HiMind fixtures/retained-candidate";
    const THREAD: &str = "retained-thread";
    const TURN: &str = "retained-turn";
    const INPUT: &str = "Original private input that must not escape.";
    const PROPOSAL: &str = r#"{"private":"original proposal must not escape"}"#;

    fn receipt() -> MissionProposalReadback {
        let binding: MissionProposalBinding = serde_json::from_value(json!({
            "run_id":"run", "step_id":"implement", "attempt":1,
            "mission_id":"mission", "occurrence_id":"occurrence",
            "mission_plan_sha256":"a".repeat(64), "workflow_plan_digest":"sha256:plan",
            "workspace_ref":WORKSPACE, "workspace_claim_sha256":"b".repeat(64),
            "relative_file":"src/file.rs", "base_sha256":"c".repeat(64),
            "input_sha256":format!("{:x}", Sha256::digest(INPUT.as_bytes())),
            "provider":"personal.codex", "instance_id":"retained-instance",
            "native_provider_id":"native", "native_config_sha256":"d".repeat(64),
            "model":"gpt-6.1-sol", "native_session_id":THREAD,
            "native_input_id":"retained-request"
        }))
        .unwrap();
        MissionProposalReadback {
            binding,
            observation: MissionProposalObservation {
                binding_sha256: "e".repeat(64),
                accepted_turn_id: Some(TURN.into()),
                terminal_sha256: None,
                target_sha256: None,
            },
            usage: None,
            frozen_sparse: None,
        }
    }

    fn metadata() -> Value {
        json!({"thread":{"id":THREAD,"cwd":WORKSPACE,"modelProvider":"native"}})
    }

    fn turns() -> Value {
        json!({"nextCursor":null,"data":[{"id":TURN,"status":"completed","itemsView":"full",
        "items":[
            {"type":"userMessage","id":"user","clientId":"retained-request",
                "content":[{"type":"text","text":INPUT}]},
            {"type":"agentMessage","id":"answer","phase":"final_answer","text":PROPOSAL}
        ]}]})
    }

    #[test]
    fn retained_history_summary_never_grants_retry_or_stop_and_exports_only_digests() {
        let digest = format!("{:x}", Sha256::digest(PROPOSAL.as_bytes()));
        for (observation, state, turn, proposal) in [
            (Observation::NoEvidence, "no_evidence", None, None),
            (
                Observation::InProgress { turn_id: TURN },
                "in_progress",
                Some(TURN),
                None,
            ),
            (
                Observation::Failed { turn_id: TURN },
                "failed",
                Some(TURN),
                None,
            ),
            (
                Observation::Interrupted { turn_id: TURN },
                "interrupted",
                Some(TURN),
                None,
            ),
            (
                Observation::Completed {
                    turn_id: TURN,
                    proposal: PROPOSAL,
                },
                "completed",
                Some(TURN),
                Some(digest.as_str()),
            ),
        ] {
            let summary = NativeHistoryObservation::from_observation(observation);
            let encoded = serde_json::to_value(summary).unwrap();
            assert_eq!(
                encoded,
                json!({
                    "state":state, "native_turn_id":turn, "proposal_sha256":proposal,
                    "automatic_retry_allowed":false, "native_stop_proven":false
                })
            );
            assert!(!encoded.to_string().contains(INPUT));
            assert!(!encoded.to_string().contains("original proposal"));
        }
    }

    #[test]
    fn retained_history_summary_uses_only_the_exact_existing_thread_read_methods() {
        let receipt = receipt();
        let mut calls = Vec::new();
        let history = read_history(
            &receipt,
            "retained-instance",
            &receipt.binding.native_config_sha256,
            |method, params| {
                calls.push((method, params));
                Ok(match method {
                    "thread/read" => metadata(),
                    "thread/turns/list" => turns(),
                    _ => panic!("historical observation must not start/resume/send/interrupt"),
                })
            },
        )
        .unwrap();
        let summary = NativeHistoryObservation::from_observation(history.observe().unwrap());
        assert_eq!(summary.state, "completed");
        assert_eq!(summary.native_turn_id.as_deref(), Some(TURN));
        assert_eq!(
            calls,
            vec![
                (
                    "thread/read",
                    json!({"threadId":THREAD,"includeTurns":false})
                ),
                (
                    "thread/turns/list",
                    json!({"threadId":THREAD,"limit":2,"itemsView":"full"})
                ),
            ]
        );
        assert!(!summary.automatic_retry_allowed);
        assert!(!summary.native_stop_proven);
    }

    #[test]
    fn retained_history_identity_mismatch_refuses_before_turn_read() {
        let receipt = receipt();
        for (instance, config) in [
            (
                "other-instance",
                receipt.binding.native_config_sha256.as_str(),
            ),
            ("retained-instance", "other-config"),
        ] {
            assert!(read_history(&receipt, instance, config, |_, _| {
                panic!("wrong instance/config must not reach a native read")
            })
            .is_err());
        }
        for (key, value) in [
            ("id", "other-thread"),
            ("cwd", "C:/another-workspace"),
            ("modelProvider", "other-provider"),
        ] {
            let mut meta = metadata();
            meta["thread"][key] = json!(value);
            let mut calls = 0;
            assert!(read_history(
                &receipt,
                "retained-instance",
                &receipt.binding.native_config_sha256,
                |method, _| {
                    calls += 1;
                    assert_eq!(method, "thread/read");
                    Ok(meta.clone())
                }
            )
            .is_err());
            assert_eq!(calls, 1);
        }
    }
}
