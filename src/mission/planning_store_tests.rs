use super::{
    parse_validated_plan_json, MissionCreateInput, MissionPlanProposal, MissionStatus,
    MissionStore, MissionView, PlanningAdmission, PlanningReply,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::PathBuf;

const NATIVE_REQUEST: &str = "plan-original-request";
const MANUAL_REQUEST: &str = "manual-rescue-request";
const GENERATION_EVENT: &str = "mission_plan_generation_state";

struct Fixture {
    root: PathBuf,
    previous_agent_home: Option<OsString>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "himind-planning-store-{:032x}",
            rand::random::<u128>()
        ));
        std::fs::create_dir_all(root.join("workspace")).unwrap();
        let previous_agent_home = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        Self {
            root,
            previous_agent_home,
        }
    }

    fn open(&self) -> MissionStore {
        MissionStore::new(self.root.join("mission-fixture.sqlite3"))
    }

    fn draft(&self) -> MissionView {
        let input: MissionCreateInput = serde_json::from_value(json!({
            "title": "Build status animation",
            "objective": "Keep build progress visible",
            "workspace": {"root": self.root.join("workspace"), "read_scope": ["frontend"], "write_scope": ["frontend/src"]},
            "acceptance_criteria": ["Build progress remains visible"]
        })).unwrap();
        self.open().create(&input).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous_agent_home {
            std::env::set_var("HIMIND_AGENT_HOME", previous);
        } else {
            std::env::remove_var("HIMIND_AGENT_HOME");
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn proposal(summary: &str) -> MissionPlanProposal {
    serde_json::from_value(json!({
        "summary": summary,
        "tasks": [{
            "id": "animate-status",
            "title": "Animate build progress",
            "objective": "Show active build progress",
            "depends_on": [],
            "read_paths": ["frontend"],
            "write_paths": ["frontend/src"],
            "acceptance_criteria": ["Spinner animates while the build is running"],
            "required_checks": ["git diff --check"],
            "execution": {"executor": "personal.codex", "role_id": "implementer", "model": "cli:codex:gpt-test", "service_id": "", "expert": null},
            "repair_of": ""
        }],
        "required_acceptance": ["Build progress remains visible"],
        "budget": {"max_rounds": 2, "max_minutes": 15, "max_repair_attempts": 0}
    })).unwrap()
}

fn response(text: String, run_id: &str) -> PlanningReply {
    let session_id = "private-native-session";
    let receipt = json!({
        "schema_version": "codex_usage_receipt.v1",
        "run_id": run_id,
        "provider_session_id": session_id,
        "run_increment": {"input_tokens": 7, "output_tokens": 3}
    });
    let usage = crate::runtime::codex_usage::increment(&receipt);
    PlanningReply {
        text,
        provider: crate::runtime::PROVIDER_CODEX.into(),
        configured_model: "cli:codex:gpt-test".into(),
        reported_model: None,
        service_source: "native".into(),
        endpoint: String::new(),
        completion_source: "codex_native_checked".into(),
        observed_at: "2026-11-21T00:00:00Z".into(),
        provider_session_id: Some(session_id.into()),
        usage_receipt: Some(receipt),
        native_evidence: None,
        receipt_status: "available".into(),
        usage,
    }
}

fn acp_response(text: String, run: &str) -> PlanningReply {
    let mut reply = response(text, run);
    reply.provider = "acp.opencode".into();
    reply.configured_model = "acp:opencode:himind/test-model".into();
    reply.reported_model = Some("himind/test-model".into());
    reply.completion_source = "acp_native_checked".into();
    reply.receipt_status = "unavailable".into();
    reply.usage_receipt = None;
    reply.native_evidence = Some(json!({
        "schema_version":"acp_planning_evidence.v1", "provider":"acp.opencode",
        "run_id":run, "executor_identity":format!("{run}:1"),
        "runtime_instance_id":"acp.opencode.selected",
        "runtime_profile":crate::runtime::acp::opencode_policy::NativeProfile::CURRENT.id(),
        "session_id":"private-native-session", "permission_mode":"read_only", "permission_policy":"deny",
        "native_permission_mode":"read_only", "stop_reason":"end_turn",
        "installation":{"schema_version":"runtime_launch.v1", "provider_id":"acp.opencode",
            "run_id":run, "instance_id":"acp.opencode.selected", "pid":123,
            "executable":"C:/synthetic-selected-opencode.exe"},
        "journal_evidence":{"native_thread_id":"private-native-session", "turn_started_observed":true,
            "terminal_observation":"completed", "terminal_event_count":1, "events_after_terminal":0}
    }));
    reply
}

#[test]
fn opencode_planning_reply_binds_native_evidence_and_reopens_without_replay() {
    let fixture = Fixture::new();
    let draft = fixture.draft();
    let store = fixture.open();
    let PlanningAdmission::Launch(admitted) = store
        .admit_plan_generation(&draft, NATIVE_REQUEST, &[])
        .unwrap()
    else {
        panic!("fresh admission required");
    };
    let run = &admitted.attempts[0].run_id;
    let reply = acp_response(
        serde_json::to_string(&proposal("OpenCode complete plan")).unwrap(),
        run,
    );
    for (pointer, value) in [
        ("/native_evidence/run_id", json!("foreign:PLAN")),
        (
            "/native_evidence/executor_identity",
            json!(format!("{run}:2")),
        ),
        (
            "/native_evidence/runtime_instance_id",
            json!("acp.opencode.other"),
        ),
        (
            "/native_evidence/installation/instance_id",
            json!("acp.opencode.other"),
        ),
        (
            "/native_evidence/installation/run_id",
            json!("foreign:PLAN"),
        ),
        ("/native_evidence/permission_policy", json!("allow_once")),
        (
            "/native_evidence/native_permission_mode",
            json!("full_access"),
        ),
        (
            "/native_evidence/runtime_profile",
            json!("unrecognized-profile"),
        ),
        (
            "/native_evidence/journal_evidence/native_thread_id",
            json!("foreign-session"),
        ),
        (
            "/native_evidence/journal_evidence/terminal_observation",
            json!("not_observed"),
        ),
        (
            "/native_evidence/journal_evidence/events_after_terminal",
            json!(1),
        ),
        ("/reported_model", json!("different-model")),
        ("/native_evidence", Value::Null),
    ] {
        let mut changed = serde_json::to_value(&reply).unwrap();
        *changed.pointer_mut(pointer).unwrap() = value;
        let changed: PlanningReply = serde_json::from_value(changed).unwrap();
        assert!(
            store
                .record_plan_reply(&draft.mission_id, &admitted.generation_id, run, &changed)
                .is_err(),
            "{pointer}"
        );
    }
    store
        .record_plan_reply(&draft.mission_id, &admitted.generation_id, run, &reply)
        .unwrap();
    drop(store);
    let reopened = fixture.open();
    let PlanningAdmission::Existing(saved) = reopened
        .admit_plan_generation(&draft, NATIVE_REQUEST, &[])
        .unwrap()
    else {
        panic!("complete ACP reply must not relaunch");
    };
    assert_eq!(saved.state, "response_complete");
    let durable = saved.attempts[0].reply.as_ref().unwrap();
    assert_eq!(durable.text, reply.text);
    assert_eq!(durable.native_evidence, reply.native_evidence);
    assert_eq!(durable.usage, reply.usage);
    assert!(reopened
        .admit_plan_format_retry(&draft, &saved.generation_id)
        .is_err());
    let events = reopened.snapshot(&draft.mission_id, 0).unwrap().events;
    let public = events
        .iter()
        .rev()
        .find(|e| e.event_type == GENERATION_EVENT)
        .unwrap();
    let public_reply = &public.payload["attempts"][0]["reply"];
    for private in [
        "text",
        "native_evidence",
        "provider_session_id",
        "usage_receipt",
    ] {
        assert!(public_reply.get(private).is_none(), "{private}");
    }
}

#[test]
fn same_or_different_request_cannot_launch_after_unknown_delivery() {
    let fixture = Fixture::new();
    let draft = fixture.draft();
    let id = &draft.mission_id;
    let store = fixture.open();
    let PlanningAdmission::Launch(original) = store
        .admit_plan_generation(&draft, NATIVE_REQUEST, &[])
        .unwrap()
    else {
        panic!("first request needs one fresh admission");
    };
    store
        .record_plan_unknown(
            id,
            &original.generation_id,
            &original.attempts[0].run_id,
            "provider returned an uncertain acknowledgement",
        )
        .unwrap();
    drop(store);

    let reopened = fixture.open();
    let PlanningAdmission::Existing(held) = reopened
        .admit_plan_generation(&draft, NATIVE_REQUEST, &[])
        .unwrap()
    else {
        panic!("reopening the database must preserve the original admission");
    };
    assert_eq!(held.state, "unknown");
    assert_eq!(held.generation_id, original.generation_id);
    assert_eq!(held.attempts.len(), 1);
    assert!(reopened
        .admit_plan_generation(&draft, "plan-replacement-request", &[])
        .is_err());
    assert!(reopened
        .plan_generation_request(id, "plan-replacement-request")
        .unwrap()
        .is_none());
    assert!(reopened
        .admit_plan_format_retry(&draft, &held.generation_id)
        .is_err());
    assert_eq!(reopened.get(id).unwrap().plan_revision, draft.plan_revision);
}

#[test]
fn complete_response_survives_reopen_and_applies_exact_revision_once() {
    let fixture = Fixture::new();
    let draft = fixture.draft();
    let id = &draft.mission_id;
    let store = fixture.open();
    let PlanningAdmission::Launch(admitted) = store
        .admit_plan_generation(&draft, NATIVE_REQUEST, &[])
        .unwrap()
    else {
        panic!("expected launch");
    };
    let run_id = &admitted.attempts[0].run_id;
    let plan = proposal("Complete stored plan");
    let raw = format!(
        "private-final-marker\n```json\n{}\n```",
        serde_json::to_string(&plan).unwrap()
    );
    let mut mismatch = response(raw.clone(), run_id);
    mismatch.usage_receipt.as_mut().unwrap()["run_id"] = json!("another-run");
    assert!(store
        .record_plan_reply(id, &admitted.generation_id, run_id, &mismatch)
        .is_err());
    assert_eq!(
        store
            .plan_generation_request(id, NATIVE_REQUEST)
            .unwrap()
            .unwrap()
            .state,
        "started"
    );
    store
        .record_plan_reply(
            id,
            &admitted.generation_id,
            run_id,
            &response(raw.clone(), run_id),
        )
        .unwrap();
    drop(store);

    let reopened = fixture.open();
    let record = reopened
        .plan_generation_request(id, NATIVE_REQUEST)
        .unwrap()
        .unwrap();
    assert_eq!(record.state, "response_complete");
    let durable = &record.attempts[0];
    assert_eq!(durable.reply.as_ref().unwrap().text, raw);
    assert_eq!(
        durable.reply_sha256,
        format!("{:x}", Sha256::digest(raw.as_bytes()))
    );
    assert!(reopened
        .record_plan_validation(
            id,
            &record.generation_id,
            None,
            "authorization database unavailable"
        )
        .is_err());
    assert!(reopened
        .admit_plan_format_retry(&draft, &record.generation_id)
        .is_err());
    let saved_proposal = parse_validated_plan_json(&durable.reply.as_ref().unwrap().text).unwrap();
    reopened
        .record_plan_validation(id, &record.generation_id, Some(&saved_proposal), "")
        .unwrap();
    let applied = reopened
        .commit_generated_plan(&draft, &record.generation_id)
        .unwrap();
    assert_eq!(applied.status, MissionStatus::AwaitingConfirmation);
    assert_eq!(applied.plan_revision, draft.plan_revision + 1);
    assert!(applied.confirmation.is_none());
    drop(reopened);

    let reopened = fixture.open();
    let resent = reopened
        .commit_generated_plan(&draft, &record.generation_id)
        .unwrap();
    assert_eq!(resent.plan_revision, applied.plan_revision);
    assert_eq!(resent.plan_sha256, applied.plan_sha256);
    let events = reopened.snapshot(id, 0).unwrap().events;
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "plan_proposed")
            .count(),
        1
    );
    let public = events
        .iter()
        .rev()
        .find(|event| event.event_type == GENERATION_EVENT)
        .unwrap();
    let public_attempt = &public.payload["attempts"][0];
    assert_eq!(
        public_attempt["reply_sha256"].as_str(),
        Some(durable.reply_sha256.as_str())
    );
    assert_eq!(public_attempt["reply"]["receipt_status"], "available");
    for private in ["text", "usage_receipt", "provider_session_id"] {
        assert!(
            public_attempt["reply"].get(private).is_none(),
            "public response exposed {private}"
        );
    }
    assert!(public_attempt.get("validated_proposal").is_none());
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("private-final-marker"));
    let later = reopened
        .propose_manual_plan(
            id,
            applied.plan_revision,
            MANUAL_REQUEST,
            &proposal("Later human revision"),
            "Review correction",
            None,
        )
        .unwrap();
    assert_ne!(later.plan_sha256, applied.plan_sha256);
    assert!(reopened
        .commit_generated_plan(&draft, &record.generation_id)
        .unwrap_err()
        .to_string()
        .contains("stale original"));
}

#[test]
fn manual_rescue_preserves_unknown_delivery_and_keeps_reference_private() {
    let fixture = Fixture::new();
    let draft = fixture.draft();
    let id = &draft.mission_id;
    let store = fixture.open();
    let PlanningAdmission::Launch(original) = store
        .admit_plan_generation(&draft, NATIVE_REQUEST, &[])
        .unwrap()
    else {
        panic!("expected launch");
    };
    let run = &original.attempts[0].run_id;
    store
        .record_plan_unknown(id, &original.generation_id, run, "delivery uncertain")
        .unwrap();
    let fixed = proposal("Human-reviewed correction");
    let reference = "https://invalid.invalid/private-untrusted-reference";
    let applied = store
        .propose_manual_plan(
            id,
            draft.plan_revision,
            MANUAL_REQUEST,
            &fixed,
            "Human reviewed complete plan",
            Some(reference),
        )
        .unwrap();
    assert_eq!(applied.plan_revision, draft.plan_revision + 1);
    assert_eq!(applied.status, MissionStatus::AwaitingConfirmation);
    assert!(applied.confirmation.is_none());
    assert!(applied.tasks.is_empty());
    assert!(store
        .record_plan_reply(
            id,
            &original.generation_id,
            run,
            &response("late response".into(), run)
        )
        .is_err());
    drop(store);

    let reopened = fixture.open();
    let record = reopened
        .plan_generation_request(id, NATIVE_REQUEST)
        .unwrap()
        .unwrap();
    assert_eq!(record.state, "unknown");
    assert!(record.attempts[0].reply.is_none());
    let resolution: Value = record.manual_resolution.unwrap();
    assert_eq!(resolution["native_business_success"], false);
    assert_eq!(
        resolution["input"]["source_reference_trust"],
        "client_provided"
    );
    assert_eq!(resolution["input"]["source_reference"], reference);
    assert_eq!(
        reopened
            .propose_manual_plan(
                id,
                draft.plan_revision,
                MANUAL_REQUEST,
                &fixed,
                "Human reviewed complete plan",
                Some(reference)
            )
            .unwrap()
            .plan_sha256,
        applied.plan_sha256
    );
    assert!(reopened
        .propose_manual_plan(
            id,
            draft.plan_revision,
            MANUAL_REQUEST,
            &fixed,
            "Different request contents",
            Some(reference)
        )
        .is_err());
    assert!(reopened
        .propose_manual_plan(
            id,
            applied.plan_revision,
            "manual-other-request",
            &fixed,
            "invalid\nreason",
            None
        )
        .is_err());
    let events = reopened.snapshot(id, 0).unwrap().events;
    let manual = events
        .iter()
        .filter(|event| event.event_type == "manual_plan_proposed")
        .collect::<Vec<_>>();
    assert_eq!(manual.len(), 1);
    assert_eq!(manual[0].payload["native_business_success"], false);
    assert!(manual[0].payload.get("input").is_none());
    assert!(!serde_json::to_string(&events).unwrap().contains(reference));
    assert_eq!(
        reopened.get(id).unwrap().plan_revision,
        applied.plan_revision
    );
}
