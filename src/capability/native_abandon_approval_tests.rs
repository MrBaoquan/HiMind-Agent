//! Isolated approval/Gateway regression only. No real Mission, model or CLI.
use super::*;
use crate::approval::types::{ApprovalFactStatus, RequestType};
use crate::capability::types::InvocationSource;

struct Home {
    root: std::path::PathBuf,
    previous: Option<std::ffi::OsString>,
}

impl Home {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("native-abandon-approval-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        Self { root, previous }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
    }
}

fn request(id: &str) -> Value {
    json!({"schema_version":"mission.attempt.abandon.v1",
        "mission_id":"mission_nonexistent_approval_fixture","request_id":id,
        "expected_plan_revision":1,"expected_plan_sha256":"a".repeat(64),
        "task_id":"work","run_id":"nonexistent-run","step_id":"work","attempt":1,
        "expected_native_thread_id":"nonexistent-thread","expected_observed_through_sequence":10,
        "acknowledge_delivery_unknown":true,"acknowledge_native_stop_unproven":true,
        "acknowledge_no_automatic_retry":true,"acknowledge_workspace_claim_retained":true,
        "reason":"Synthetic rejection regression; no real Mission exists"})
}

fn gateway(home: &Home) -> CapabilityGateway {
    assert_eq!(crate::store::paths::agent_home(), home.root);
    let manager = Arc::new(ApprovalManager::new());
    manager.update_profile("standard", false).unwrap();
    for key in ["*", "destructive_action", "mission.attempt.abandon"] {
        manager.update_rule(key, "auto_approve").unwrap();
    }
    let mut options = Options::from_env();
    options.state_path = home.root.join("agent-state.json");
    CapabilityGateway::new_with_approval_manager(
        options,
        Arc::new(Mutex::new(LocalWorkerStatus::default())),
        manager,
    )
}

#[test]
fn native_abandonment_gateway_requires_explicit_rejection_under_standard() {
    let _lock = crate::store::paths::test_env_lock();
    let home = Home::new();
    let gateway = gateway(&home);
    for (index, source) in [
        InvocationSource::Tauri,
        InvocationSource::Mcp,
        InvocationSource::LocalHttp,
        InvocationSource::Cli,
    ]
    .into_iter()
    .enumerate()
    {
        let input = request(&format!("reject-fixture-{index}"));
        let worker_gateway = gateway.clone();
        let worker = std::thread::spawn(move || {
            worker_gateway
                .invoke(
                    &InvocationContext::new(source, "approval-test"),
                    "mission.attempt.abandon",
                    input,
                )
                .map_err(|error| error.to_string())
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let pending = loop {
            if let Some(pending) = gateway.approval_manager.list_pending().first() {
                break pending.clone();
            }
            if worker.is_finished() || Instant::now() > deadline {
                panic!("explicit review did not enter the queue for {source:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(pending.request_type, "mission.attempt.abandon");
        assert!(pending
            .description
            .contains(&format!("reject-fixture-{index}")));
        assert!(pending.description.contains("nonexistent-run"));
        gateway
            .approval_manager
            .respond(&pending.id, false)
            .unwrap();
        let error = worker.join().unwrap().unwrap_err();
        assert!(error.contains("未获批准"), "{error}");
        let fact = gateway
            .approval_manager
            .list_recent_facts()
            .into_iter()
            .find(|fact| fact.id == pending.id)
            .unwrap();
        assert_eq!(fact.status, ApprovalFactStatus::Rejected);
        assert_ne!(fact.resolution_reason, "full_access_profile_auto_approved");
        assert!(!home.root.join("mission-runs.sqlite3").exists());
    }
}

#[test]
fn native_abandonment_standard_ignores_legacy_auto_deny_until_review() {
    let _lock = crate::store::paths::test_env_lock();
    let home = Home::new();
    let gateway = gateway(&home);
    gateway
        .approval_manager
        .update_rule("mission.attempt.abandon", "auto_deny")
        .unwrap();
    let worker_gateway = gateway.clone();
    let worker = std::thread::spawn(move || {
        worker_gateway
            .invoke(
                &InvocationContext::new(InvocationSource::Tauri, "denial-test"),
                "mission.attempt.abandon",
                request("denial-fixture"),
            )
            .map_err(|error| error.to_string())
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let pending = loop {
        if let Some(pending) = gateway.approval_manager.list_pending().first() {
            break pending.clone();
        }
        if worker.is_finished() || Instant::now() > deadline {
            panic!("legacy auto-deny rule bypassed standard review");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(pending.request_type, "mission.attempt.abandon");
    gateway
        .approval_manager
        .respond(&pending.id, false)
        .unwrap();
    let error = worker.join().unwrap().unwrap_err();
    assert!(error.contains("未获批准"), "{error}");
    let facts = gateway.approval_manager.list_recent_facts();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].status, ApprovalFactStatus::Rejected);
    assert_ne!(facts[0].resolution_reason, "local_rule_auto_denied");
    assert!(!home.root.join("mission-runs.sqlite3").exists());
}

#[test]
fn native_abandonment_background_requires_new_human_decision() {
    let _lock = crate::store::paths::test_env_lock();
    let home = Home::new();
    let gateway = gateway(&home);
    let registry = gateway.build_registry_from_snapshot(None).unwrap();
    let descriptor = &registry.get("mission.attempt.abandon").unwrap().descriptor;
    let error = gateway
        .enforce_high_risk_approval(
            &InvocationContext::new(InvocationSource::DashboardWorker, "background-test"),
            descriptor,
            &request("background-fixture"),
        )
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("approval_required"));
    assert!(gateway.approval_manager.list_recent_facts().is_empty());
    assert!(!home.root.join("mission-runs.sqlite3").exists());
}

#[test]
fn native_abandonment_explicit_gate_preserves_other_full_access_policy() {
    let _lock = crate::store::paths::test_env_lock();
    let _home = Home::new();
    let manager = ApprovalManager::new();
    manager.update_profile("full_access", true).unwrap();
    assert!(manager
        .request_approval(
            RequestType::DestructiveAction,
            "Synthetic generic policy check".into(),
            "No handler or side effect".into(),
        )
        .unwrap());
    assert!(manager.list_pending().is_empty());
    assert_eq!(
        manager.list_recent_facts()[0].resolution_reason,
        "full_access_profile_auto_approved"
    );
}

#[test]
fn full_access_approves_exact_native_disposition_for_all_local_adapters() {
    let _lock = crate::store::paths::test_env_lock();
    let home = Home::new();
    let gateway = gateway(&home);
    gateway
        .approval_manager
        .update_profile("full_access", true)
        .unwrap();
    let registry = gateway.build_registry_from_snapshot(None).unwrap();
    for capability in ["mission.attempt.abandon", "mission.attempt.takeover"] {
        let descriptor = &registry.get(capability).unwrap().descriptor;
        for source in [
            InvocationSource::Tauri,
            InvocationSource::Mcp,
            InvocationSource::LocalHttp,
            InvocationSource::Cli,
            InvocationSource::DashboardWorker,
        ] {
            let mut input = request("full-access-disposition");
            if capability == "mission.attempt.takeover" {
                input["schema_version"] = json!("mission.attempt.takeover.v2");
            }
            gateway
                .approval_manager
                .update_rule(capability, "auto_deny")
                .unwrap();
            assert!(gateway
                .enforce_high_risk_approval(
                    &InvocationContext::new(source, "full-access"),
                    descriptor,
                    &input
                )
                .unwrap()
                .is_none());
            let fact = gateway.approval_manager.list_recent_facts()[0].clone();
            assert_eq!(fact.request_type, capability);
            assert_eq!(fact.resolution_reason, "full_access_profile_auto_approved");
            assert!(fact.description.contains("full-access-disposition"));
            input["acknowledge_delivery_unknown"] = json!(false);
            assert!(gateway
                .enforce_high_risk_approval(
                    &InvocationContext::new(source, "invalid-contract"),
                    descriptor,
                    &input
                )
                .is_err());
        }
    }
    assert!(gateway.approval_manager.list_pending().is_empty());
    assert!(!home.root.join("mission-runs.sqlite3").exists());
}

#[test]
fn native_takeover_gateway_requires_exact_explicit_review_under_standard() {
    let _lock = crate::store::paths::test_env_lock();
    let home = Home::new();
    let gateway = gateway(&home);
    for (index, source) in [
        InvocationSource::Tauri,
        InvocationSource::Mcp,
        InvocationSource::LocalHttp,
        InvocationSource::Cli,
    ]
    .into_iter()
    .enumerate()
    {
        let mut input = request(&format!("takeover-reject-{index}"));
        input["schema_version"] = json!("mission.attempt.takeover.v2");
        let worker_gateway = gateway.clone();
        let worker = std::thread::spawn(move || {
            worker_gateway
                .invoke(
                    &InvocationContext::new(source, "native-takeover-fixture"),
                    "mission.attempt.takeover",
                    input,
                )
                .map_err(|e| e.to_string())
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let pending = loop {
            if let Some(pending) = gateway.approval_manager.list_pending().first() {
                break pending.clone();
            }
            if worker.is_finished() || Instant::now() > deadline {
                panic!("native takeover did not enter explicit approval for {source:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(pending.request_type, "mission.attempt.takeover");
        for text in [
            "mission.attempt.takeover.v2",
            "nonexistent-thread",
            "expected_observed_through_sequence",
            "acknowledge_delivery_unknown",
            &format!("takeover-reject-{index}"),
        ] {
            assert!(pending.description.contains(text), "{text}");
        }
        gateway
            .approval_manager
            .respond(&pending.id, false)
            .unwrap();
        assert!(worker.join().unwrap().unwrap_err().contains("未获批准"));
        let fact = gateway
            .approval_manager
            .list_recent_facts()
            .into_iter()
            .find(|f| f.id == pending.id)
            .unwrap();
        assert_eq!(fact.status, ApprovalFactStatus::Rejected);
        assert_ne!(fact.resolution_reason, "full_access_profile_auto_approved");
        assert!(!home.root.join("mission-runs.sqlite3").exists());
    }
}

#[test]
fn native_takeover_gateway_refuses_background_and_ignores_legacy_auto_deny() {
    let _lock = crate::store::paths::test_env_lock();
    let home = Home::new();
    let gateway = gateway(&home);
    let mut input = request("takeover-background-fixture");
    input["schema_version"] = json!("mission.attempt.takeover.v2");
    let registry = gateway.build_registry_from_snapshot(None).unwrap();
    let descriptor = &registry.get("mission.attempt.takeover").unwrap().descriptor;
    let error = gateway
        .enforce_high_risk_approval(
            &InvocationContext::new(InvocationSource::DashboardWorker, "fixture"),
            descriptor,
            &input,
        )
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("approval_required"));
    assert!(gateway.approval_manager.list_recent_facts().is_empty());
    gateway
        .approval_manager
        .update_rule("mission.attempt.takeover", "auto_deny")
        .unwrap();
    let worker_gateway = gateway.clone();
    let worker = std::thread::spawn(move || {
        worker_gateway
            .invoke(
                &InvocationContext::new(InvocationSource::Tauri, "fixture"),
                "mission.attempt.takeover",
                input,
            )
            .map_err(|error| error.to_string())
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let pending = loop {
        if let Some(pending) = gateway.approval_manager.list_pending().first() {
            break pending.clone();
        }
        if worker.is_finished() || Instant::now() > deadline {
            panic!("legacy auto-deny rule bypassed native takeover review");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(pending.request_type, "mission.attempt.takeover");
    gateway
        .approval_manager
        .respond(&pending.id, false)
        .unwrap();
    assert!(worker.join().unwrap().unwrap_err().contains("未获批准"));
    let facts = gateway.approval_manager.list_recent_facts();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].status, ApprovalFactStatus::Rejected);
    assert_ne!(facts[0].resolution_reason, "local_rule_auto_denied");
    assert!(!home.root.join("mission-runs.sqlite3").exists());
}

#[test]
fn native_takeover_registry_and_typed_target_reject_incomplete_or_forged_contracts() {
    let _lock = crate::store::paths::test_env_lock();
    let home = Home::new();
    let gateway = gateway(&home);
    let registry = gateway.build_registry_from_snapshot(None).unwrap();
    let schema = &registry
        .get("mission.attempt.takeover")
        .unwrap()
        .descriptor
        .input_schema;
    let mut input = request("takeover-contract-fixture");
    input["schema_version"] = json!("mission.attempt.takeover.v2");
    validate_capability_input_schema(schema, &input).unwrap();
    assert!(policy::mission_attempt_takeover_target(&input)
        .unwrap()
        .contains("nonexistent-thread"));
    for field in input.as_object().unwrap().keys() {
        let mut missing = input.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            policy::mission_attempt_takeover_target(&missing).is_err(),
            "missing {field}"
        );
    }
    for (field, value) in [
        ("schema_version", json!("mission.attempt.abandon.v1")),
        ("expected_native_thread_id", json!("")),
        ("expected_observed_through_sequence", json!(0)),
        ("expected_observed_through_sequence", json!(20001)),
        ("acknowledge_delivery_unknown", json!(false)),
        ("acknowledge_native_stop_unproven", json!(false)),
        ("acknowledge_no_automatic_retry", json!(false)),
        ("acknowledge_workspace_claim_retained", json!(false)),
        ("confirmed_by", json!("forged")),
        ("expected_proposal_binding_sha256", json!("b".repeat(64))),
    ] {
        let mut changed = input.clone();
        changed[field] = value;
        assert!(
            policy::mission_attempt_takeover_target(&changed).is_err(),
            "{field}"
        );
        assert!(gateway
            .invoke(
                &InvocationContext::new(InvocationSource::Tauri, "fixture"),
                "mission.attempt.takeover",
                changed
            )
            .is_err());
        assert!(gateway.approval_manager.list_pending().is_empty());
    }
    assert!(!home.root.join("mission-runs.sqlite3").exists());
}

#[test]
fn native_takeover_acceptance_uses_only_one_explicit_gate_and_no_storage_initialization() {
    let _lock = crate::store::paths::test_env_lock();
    let home = Home::new();
    let gateway = gateway(&home);
    let mut input = request("takeover-accept-once-fixture");
    input["schema_version"] = json!("mission.attempt.takeover.v2");
    let worker_gateway = gateway.clone();
    let worker = std::thread::spawn(move || {
        worker_gateway
            .invoke(
                &InvocationContext::new(InvocationSource::Tauri, "takeover-once")
                    .without_agent_core_run(),
                "mission.attempt.takeover",
                input,
            )
            .map_err(|e| e.to_string())
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let pending = loop {
        if let Some(p) = gateway.approval_manager.list_pending().first() {
            break p.clone();
        }
        if worker.is_finished() || Instant::now() > deadline {
            panic!("explicit gate absent");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    gateway.approval_manager.respond(&pending.id, true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !worker.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if !worker.is_finished() {
        for p in gateway.approval_manager.list_pending() {
            gateway.approval_manager.respond(&p.id, false).unwrap();
        }
    }
    let error = worker.join().unwrap().unwrap_err();
    assert!(!error.contains("未获批准"), "{error}");
    assert_eq!(gateway.approval_manager.list_recent_facts().len(), 1);
    assert_eq!(
        gateway.approval_manager.list_recent_facts()[0].status,
        ApprovalFactStatus::Approved
    );
    assert!(gateway.approval_manager.list_pending().is_empty());
    assert!(!home.root.join("mission-runs.sqlite3").exists());
}
