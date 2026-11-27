use super::*;
use serde_json::json;

fn facts() -> ClaimFacts {
    ClaimFacts {
        contract: "confirmed_scheduled_codex_claim.v1".into(),
        mission_id: "mission".into(), occurrence_id: "occurrence".into(),
        mission_plan_sha256: "1".repeat(64), plan_revision: 1,
        confirmation: serde_json::from_value(json!({
            "plan_sha256":"1".repeat(64),"selected_task_ids":["task"],
            "approved_paths":["src/file.rs"],"confirmed_by":"host-confirmation",
            "confirmed_at":"2026-11-22T00:00:00Z"
        })).unwrap(),
        candidate_root: "C:/candidate".into(), source_root: "C:/source".into(),
        candidate_receipt_sha256: "2".repeat(64), frozen_target_sha256: "3".repeat(64),
        mission_objective: "original Mission goal".into(),
        mission_acceptance_criteria: vec!["real result".into()], required_acceptance: vec!["review".into()],
        task: serde_json::from_value(json!({"id":"task","title":"Task","objective":"task goal",
            "write_paths":["src/file.rs"],"acceptance_criteria":["unchanged boundaries"],
            "required_checks":["host check"],"execution":{"executor":"personal.codex", "model":"cli:codex:native-model", "role_id":"implementer"}})).unwrap(),
        run_id: "run".into(), step_id: "task".into(), attempt: 2,
        workflow_plan_digest: "4".repeat(64), role_brief: "one task".into(), role_prompt: "bounded method".into(),
    }
}

fn binding(facts: &ClaimFacts) -> MissionProposalBinding {
    MissionProposalBinding {
        run_id: facts.run_id.clone(),
        step_id: facts.step_id.clone(),
        attempt: facts.attempt,
        mission_id: facts.mission_id.clone(),
        occurrence_id: facts.occurrence_id.clone(),
        mission_plan_sha256: facts.mission_plan_sha256.clone(),
        workflow_plan_digest: facts.workflow_plan_digest.clone(),
        workspace_ref: facts.candidate_root.clone(),
        workspace_claim_sha256: facts.digest().unwrap(),
        relative_file: String::new(),
        base_sha256: String::new(),
        input_sha256: "5".repeat(64),
        provider: "personal.codex".into(),
        instance_id: "host-instance".into(),
        native_provider_id: "native-provider".into(),
        native_config_sha256: "6".repeat(64),
        model: "native-model".into(),
        native_session_id: "native-session".into(),
        native_input_id: "native-input".into(),
        scope_sha256: Some("7".repeat(64)),
        pinned_scope_sha256: Some("8".repeat(64)),
        host_descriptor_sha256: Some("9".repeat(64)),
        purpose: None,
        readonly_review_packet_sha256: None,
    }
}

#[test]
fn first_and_recovery_never_exchange_reservation_modes() {
    let binding = binding(&facts());
    assert!(reservation_for_mode(false, None).unwrap().is_none());
    assert!(reservation_for_mode(true, None).is_err());
    assert!(reservation_for_mode(false, Some(&binding)).is_err());
    assert!(reservation_for_mode(true, Some(&binding)).unwrap().as_ref() == Some(&binding));
}

#[test]
fn stable_binding_rejects_other_missions_attempts_models_and_legacy_delivery() {
    let facts = facts();
    let original = binding(&facts);
    let claim = facts.digest().unwrap();
    assert!(require_stable_binding(&facts, &claim, "native-model", &original).is_ok());
    for field in [
        "provider",
        "mission_id",
        "occurrence_id",
        "mission_plan_sha256",
        "workflow_plan_digest",
        "run_id",
        "step_id",
        "attempt",
        "workspace_ref",
        "workspace_claim_sha256",
        "model",
        "scope_sha256",
        "pinned_scope_sha256",
        "host_descriptor_sha256",
        "relative_file",
        "base_sha256",
    ] {
        let mut changed = original.clone();
        match field {
            "provider" => changed.provider = "acp.claude".into(),
            "mission_id" => changed.mission_id.push('x'),
            "occurrence_id" => changed.occurrence_id.push('x'),
            "mission_plan_sha256" => changed.mission_plan_sha256 = "a".repeat(64),
            "workflow_plan_digest" => changed.workflow_plan_digest = "a".repeat(64),
            "run_id" => changed.run_id.push('x'),
            "step_id" => changed.step_id.push('x'),
            "attempt" => changed.attempt += 1,
            "workspace_ref" => changed.workspace_ref.push('x'),
            "workspace_claim_sha256" => changed.workspace_claim_sha256 = "a".repeat(64),
            "model" => changed.model = "cli:codex:native-model".into(),
            "scope_sha256" => changed.scope_sha256 = None,
            "pinned_scope_sha256" => changed.pinned_scope_sha256 = None,
            "host_descriptor_sha256" => changed.host_descriptor_sha256 = None,
            "relative_file" => changed.relative_file = "src/file.rs".into(),
            "base_sha256" => changed.base_sha256 = "a".repeat(64),
            _ => unreachable!(),
        }
        assert!(
            require_stable_binding(&facts, &claim, "native-model", &changed).is_err(),
            "{field}"
        );
    }
}

#[test]
fn recovered_binding_keeps_every_original_native_fact() {
    let original = binding(&facts());
    assert!(require_original_binding(Some(&original), &original).is_ok());
    for field in [
        "instance_id",
        "native_provider_id",
        "native_config_sha256",
        "native_session_id",
        "native_input_id",
        "input_sha256",
        "scope_sha256",
        "pinned_scope_sha256",
        "host_descriptor_sha256",
    ] {
        let mut changed = original.clone();
        match field {
            "instance_id" => changed.instance_id.push('x'),
            "native_provider_id" => changed.native_provider_id.push('x'),
            "native_config_sha256" => changed.native_config_sha256 = "a".repeat(64),
            "native_session_id" => changed.native_session_id.push('x'),
            "native_input_id" => changed.native_input_id.push('x'),
            "input_sha256" => changed.input_sha256 = "a".repeat(64),
            "scope_sha256" => changed.scope_sha256 = Some("a".repeat(64)),
            "pinned_scope_sha256" => changed.pinned_scope_sha256 = Some("a".repeat(64)),
            "host_descriptor_sha256" => changed.host_descriptor_sha256 = Some("a".repeat(64)),
            _ => unreachable!(),
        }
        assert!(
            require_original_binding(Some(&original), &changed).is_err(),
            "{field}"
        );
    }
}

#[test]
fn claim_digest_pins_original_task_scope_and_confirmation_without_live_lease_fields() {
    let original = facts();
    let digest = original.digest().unwrap();
    let serialized = serde_json::to_string(&original).unwrap();
    for field in [
        "lease_id",
        "expires_at_unix",
        "heartbeat_at_unix",
        "owner_session",
    ] {
        assert!(!serialized.contains(field));
    }
    for field in [
        "occurrence",
        "plan",
        "candidate",
        "source",
        "task",
        "check",
        "confirmation",
        "run",
        "attempt",
        "role",
    ] {
        let mut changed = original.clone();
        match field {
            "occurrence" => changed.occurrence_id.push('x'),
            "plan" => changed.mission_plan_sha256 = "a".repeat(64),
            "candidate" => changed.candidate_root.push('x'),
            "source" => changed.source_root.push('x'),
            "task" => changed.task.write_paths.push("unexpected.rs".into()),
            "check" => changed.task.required_checks.push("different check".into()),
            "confirmation" => changed.confirmation.selected_task_ids.push("other".into()),
            "run" => changed.run_id.push('x'),
            "attempt" => changed.attempt += 1,
            "role" => changed.role_prompt.push('x'),
            _ => unreachable!(),
        }
        assert_ne!(changed.digest().unwrap(), digest, "{field}");
    }
}
