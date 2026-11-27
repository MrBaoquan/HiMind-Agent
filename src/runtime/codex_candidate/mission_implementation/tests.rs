use super::*;
use crate::store::local_runs::mission_proposals::{
    tests as proposal_fixtures, MissionProposalObservation, MissionProposalTokenTotals,
    SealedMissionProposalUsage,
};
use serde_json::Value;
use std::fs;

fn small_scope(text: &str, instructions: &str) -> (WorkspaceBytes, Scope, String) {
    let bytes = WorkspaceBytes::from([("src/file.rs".into(), text.as_bytes().to_vec())]);
    let (scope, input) = capture_scope(&["src/file.rs".into()], &bytes, instructions).unwrap();
    (bytes, scope, input)
}

#[test]
fn expired_authority_never_receives_an_artificial_native_timeout() {
    assert!(remaining_timeout(0).is_err());
    assert_eq!(remaining_timeout(1).unwrap(), Duration::from_secs(1));
    assert_eq!(remaining_timeout(37).unwrap(), Duration::from_secs(37));
}

#[test]
fn exact_scope_rejects_aliases_directories_and_more_than_eight_paths() {
    for paths in [
        vec![],
        vec![".".into()],
        vec!["src/".into()],
        vec!["../outside.rs".into()],
        vec!["C:/outside.rs".into()],
        vec!["src/file.rs".into(), "SRC/FILE.rs".into()],
        vec!["src/file.rs:stream".into()],
        vec![".git/HEAD".into()],
        (0..9).map(|i| format!("src/file{i}.rs")).collect(),
    ] {
        assert!(exact_paths(&paths).is_err(), "{paths:?}");
    }
    assert_eq!(
        exact_paths(&["z.rs".into(), "a.rs".into()]).unwrap(),
        ["a.rs", "z.rs"]
    );
}

#[test]
fn complete_small_utf8_scope_is_deterministic_and_preserves_source_and_crlf() {
    let text = "fn main() {\r\n    let 构建 = false;\r\n}\r\n";
    let (bytes, scope, input) = small_scope(text, "Keep the exact original goal and host checks.");
    let (again, repeated) = capture_scope(
        &["src/file.rs".into()],
        &bytes,
        "Keep the exact original goal and host checks.",
    )
    .unwrap();
    assert_eq!(scope.digest(), again.digest());
    assert_eq!(input, repeated);
    let wire: Value = serde_json::from_str(&input).unwrap();
    assert_eq!(
        wire["files"]["src/file.rs"]["sha256"],
        digest(text.as_bytes())
    );
    assert_eq!(wire["files"]["src/file.rs"]["bytes"], text.len());
    assert_eq!(wire["files"]["src/file.rs"]["excerpts"][0]["text"], text);
    assert!(sparse_edits::is_sparse_input(&input, scope.digest()));
}

#[test]
fn unknown_large_or_nontext_files_never_get_arbitrary_windows() {
    assert!(windows("src/large.rs", &vec![b'a'; MAX_WHOLE_FILE + 1]).is_err());
    assert!(windows("src/binary.rs", b"abc\0def").is_err());
    assert!(windows("src/invalid.rs", &[0xff, 0xfe]).is_err());
    assert!(windows("src/empty.rs", b"").is_err());
    // A known path cannot bypass its frozen preimage by shrinking its bytes.
    assert!(windows("frontend/src/main.tsx", b"small replacement").is_err());
}

#[test]
fn actual_json_encoding_and_instruction_limits_cannot_be_silently_truncated() {
    let paths = (0..8)
        .map(|i| format!("src/file{i}.rs"))
        .collect::<Vec<_>>();
    // Valid UTF-8 control characters encode to six JSON bytes each.
    let bytes = paths
        .iter()
        .map(|path| (path.clone(), vec![1; MAX_WHOLE_FILE]))
        .collect::<WorkspaceBytes>();
    assert!(capture_scope(&paths, &bytes, "Preserve required checks.").is_err());
    let bytes = WorkspaceBytes::from([("src/file.rs".into(), b"hello".to_vec())]);
    assert!(capture_scope(&["src/file.rs".into()], &bytes, &"x".repeat(12 * 1024 + 1)).is_err());
}

#[test]
fn native_input_commitment_is_stable_and_binds_every_host_identity() {
    let original = native_input_id("run", "step", 1, "scope", "exact input", "descriptor").unwrap();
    assert_eq!(
        original,
        native_input_id("run", "step", 1, "scope", "exact input", "descriptor").unwrap()
    );
    for changed in [
        native_input_id("other", "step", 1, "scope", "exact input", "descriptor"),
        native_input_id("run", "other", 1, "scope", "exact input", "descriptor"),
        native_input_id("run", "step", 2, "scope", "exact input", "descriptor"),
        native_input_id("run", "step", 1, "changed", "exact input", "descriptor"),
        native_input_id("run", "step", 1, "scope", "different input", "descriptor"),
        native_input_id("run", "step", 1, "scope", "exact input", "changed"),
    ] {
        assert_ne!(original, changed.unwrap());
    }
}

fn receipt() -> MissionProposalReadback {
    let (bytes, scope, _) = small_scope("old source\r\n", "Fixture only.");
    let answer = json!({
        "schema":"himind.mission.sparse_edits.v1", "scope_sha256":scope.digest(),
        "edits":[{"path":"src/file.rs","excerpt":0,"before":"old","after":"new"}]
    })
    .to_string();
    let batch = scope.freeze(&answer, &bytes).unwrap();
    MissionProposalReadback {
        binding: proposal_fixtures::binding(),
        observation: MissionProposalObservation {
            binding_sha256: digest(b"binding"),
            accepted_turn_id: Some("turn".into()),
            terminal_sha256: Some(digest(answer.as_bytes())),
            target_sha256: Some(digest(b"target")),
        },
        usage: Some(SealedMissionProposalUsage {
            native_turn_id: "turn".into(),
            proposal_sha256: digest(answer.as_bytes()),
            totals: MissionProposalTokenTotals {
                input_tokens: 10,
                output_tokens: 5,
                cached_input_tokens: 0,
                reasoning_output_tokens: 0,
                total_tokens: 15,
            },
        }),
        frozen_sparse: Some(batch),
    }
}

#[test]
fn recovery_snapshot_comparison_rejects_usage_recipe_or_original_attempt_drift() {
    let a = receipt();
    let mut b = receipt();
    assert!(same_receipt(&a, &b));
    b.binding.attempt += 1;
    assert!(!same_receipt(&a, &b));
    b = receipt();
    b.observation.accepted_turn_id = Some("other-turn".into());
    assert!(!same_receipt(&a, &b));
    b = receipt();
    b.usage.as_mut().unwrap().totals.total_tokens += 1;
    assert!(!same_receipt(&a, &b));
    b = receipt();
    b.frozen_sparse = None;
    assert!(!same_receipt(&a, &b));
}

#[test]
fn frozen_build_feedback_recipe_covers_real_four_file_manifest_and_seven_regions() {
    assert_eq!(BUILD_FEEDBACK_V1.len(), 4);
    assert_eq!(
        BUILD_FEEDBACK_V1
            .iter()
            .map(|file| file.bytes)
            .sum::<usize>(),
        1_214_515
    );
    assert_eq!(
        BUILD_FEEDBACK_V1
            .iter()
            .map(|file| file.windows.len())
            .sum::<usize>(),
        7
    );
    for file in BUILD_FEEDBACK_V1 {
        let mut previous = 0;
        for window in file.windows {
            assert!(window.start >= previous && window.start < window.end);
            assert!(window.end <= file.bytes && window.end - window.start <= 8 * 1024);
            previous = window.end;
        }
    }
}

/// Explicit real-source verification, not a synthetic pilot-sized substitute.
/// The root is read-only and must point to a fixture/candidate whose complete
/// four-file preimage matches the host-reviewed R58 manifest. No native process,
/// workspace pins, reservation, model turn or file mutation is used here.
#[test]
#[ignore = "Requires explicit immutable four-file build-feedback source root; read-only scope check"]
fn real_build_feedback_four_file_scope_matches_frozen_recipe_and_encoded_budget() {
    let root = std::path::PathBuf::from(
        std::env::var_os("HIMIND_MISSION_SCOPE_TEST_ROOT").expect("explicit four-file source root"),
    );
    assert!(root.is_absolute());
    let paths = BUILD_FEEDBACK_V1
        .iter()
        .map(|file| file.path.to_owned())
        .collect::<Vec<_>>();
    let before = paths
        .iter()
        .map(|path| (path.clone(), fs::read(root.join(path)).unwrap()))
        .collect::<WorkspaceBytes>();
    let (scope, input) = capture_scope(
        &paths, &before,
        "Optimize the confirmed extension build feedback animation and spinner responsiveness. Preserve all confirmed required checks; the host executes them separately.",
    ).unwrap();
    let wire: Value = serde_json::from_str(&input).unwrap();
    assert_eq!(wire["files"].as_object().unwrap().len(), 4);
    assert_eq!(
        wire["files"]
            .as_object()
            .unwrap()
            .values()
            .map(|file| file["excerpts"].as_array().unwrap().len())
            .sum::<usize>(),
        7
    );
    assert!(input.len() <= 120 * 1024);
    assert!(sparse_edits::is_sparse_input(&input, scope.digest()));
    for (path, bytes) in before {
        assert_eq!(fs::read(root.join(path)).unwrap(), bytes);
    }
}
