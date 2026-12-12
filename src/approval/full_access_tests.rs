use super::*;

fn home(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("approval-all-{label}-{}", generate_id()))
}

fn subject(kind: &str, revision: u64) -> ApprovalSubject {
    ApprovalSubject {
        kind: kind.into(),
        id: "full-access-test".into(),
        revision,
        sha256: "a".repeat(64),
    }
}

fn wait_for_pending(manager: &ApprovalManager) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while manager.list_pending().is_empty() {
        assert!(
            Instant::now() < deadline,
            "request did not enter the approval queue"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn full_access_covers_source_reviews_and_every_risk_despite_stored_denials() {
    let root = home("source-and-risk");
    let manager = ApprovalManager::new_in(root.clone());
    manager.update_rule("*", "auto_deny").unwrap();
    manager
        .update_profile_with_duration("full_access", true, Some(0))
        .unwrap();
    for key in ["extension.source.install", "extension.source.enable"] {
        manager.update_rule(key, "manual").unwrap();
        assert!(manager
            .request_explicit_capability_approval(key, key.into(), "sha256=test".into())
            .unwrap());
    }
    for risk in ["R1", "R2", "R3", "R4"] {
        manager
            .update_rule(&format!("risk:{risk}"), "auto_deny")
            .unwrap();
        assert!(manager
            .request_capability_approval("test.operation", risk, risk.into(), String::new())
            .unwrap());
    }
    assert!(manager.list_pending().is_empty());
    assert_eq!(manager.list_recent_facts().len(), 6);
    assert!(manager
        .list_recent_facts()
        .iter()
        .all(|fact| fact.resolution_reason == FULL_ACCESS_AUTO_APPROVED));
    manager.update_profile("standard", false).unwrap();
    assert!(matches!(
        manager.effective_mode_for_risk("R4"),
        ApprovalMode::Manual
    ));
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn full_access_covers_all_bound_contracts_with_exact_binding_and_revocation() {
    let root = home("contracts");
    let manager = ApprovalManager::new_in(root.clone());
    manager.update_profile("full_access", true).unwrap();
    let mut grants = Vec::new();
    for kind in [
        "schedule.mission.authorization",
        "schedule.mission.continuation",
        "channel.receiver.scope",
        "channel.workflow.rule",
        CHANNEL_ACTION_SUBJECT,
    ] {
        let contract = subject(kind, 1);
        let fact = if kind == CHANNEL_ACTION_SUBJECT {
            manager.begin_action_subject_approval(contract.clone(), kind.into(), String::new())
        } else {
            manager.begin_subject_approval(contract.clone(), kind.into(), String::new())
        }
        .unwrap();
        assert_eq!(fact.status, ApprovalFactStatus::Approved);
        assert_eq!(fact.resolution_reason, FULL_ACCESS_AUTO_APPROVED);
        manager
            .verify_subject_approval(&fact.id, &contract)
            .unwrap();
        let mut changed = contract.clone();
        changed.revision += 1;
        assert!(manager.verify_subject_approval(&fact.id, &changed).is_err());
        changed = contract.clone();
        changed.sha256 = "b".repeat(64);
        assert!(manager.verify_subject_approval(&fact.id, &changed).is_err());
        grants.push((fact, contract));
    }
    assert!(manager.list_pending().is_empty());
    manager.update_profile("standard", false).unwrap();
    for (fact, contract) in grants {
        assert!(manager
            .verify_subject_approval(&fact.id, &contract)
            .is_err());
    }
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn enabling_full_access_resolves_live_pending_source_and_contract_across_instances() {
    let root = home("pending");
    let requester = Arc::new(ApprovalManager::new_in(root.clone()));
    let settings = ApprovalManager::new_in(root.clone());
    let contract = subject(CHANNEL_ACTION_SUBJECT, 1);
    let grant = requester
        .begin_action_subject_approval(contract.clone(), "channel".into(), String::new())
        .unwrap();
    let worker_manager = Arc::clone(&requester);
    let worker = std::thread::spawn(move || {
        worker_manager.request_explicit_capability_approval(
            "extension.source.install",
            "install".into(),
            String::new(),
        )
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while settings.list_pending().len() < 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    settings
        .update_profile_with_duration("full_access", true, Some(0))
        .unwrap();
    assert!(settings.list_pending().is_empty());
    assert!(worker.join().unwrap().unwrap());
    requester
        .verify_subject_approval(&grant.id, &contract)
        .unwrap();
    assert!(requester
        .list_recent_facts()
        .iter()
        .all(|fact| fact.resolution_reason == FULL_ACCESS_AUTO_APPROVED));
    drop(requester);
    drop(settings);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn revoked_full_access_fact_cannot_resume_a_waiting_capability() {
    let root = home("revoke-before-resume");
    let requester = Arc::new(ApprovalManager::new_in(root.clone()));
    let settings = ApprovalManager::new_in(root.clone());
    let worker_manager = Arc::clone(&requester);
    let worker = std::thread::spawn(move || {
        worker_manager.request_capability_approval_with_cancel_for_invocation(
            "invocation-race-1",
            "test.operation",
            "R3",
            "race fixture".into(),
            "no side effect is attached".into(),
            || Ok(false),
        )
    });
    wait_for_pending(&settings);
    settings.update_profile("full_access", true).unwrap();
    let fact = settings
        .list_recent_facts()
        .into_iter()
        .find(|fact| fact.id == "invocation-race-1")
        .unwrap();
    assert_eq!(fact.status, ApprovalFactStatus::Approved);
    assert_eq!(fact.resolution_reason, FULL_ACCESS_AUTO_APPROVED);
    settings.update_profile("standard", false).unwrap();

    let result = worker.join().unwrap();
    assert!(result.unwrap_err().contains("APPROVAL_POLICY_CHANGED"));
    let retained = settings
        .list_recent_facts()
        .into_iter()
        .find(|fact| fact.id == "invocation-race-1")
        .unwrap();
    assert_eq!(retained.status, ApprovalFactStatus::Approved);
    assert_eq!(retained.resolution_reason, FULL_ACCESS_AUTO_APPROVED);
    drop((requester, settings));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn reenabled_full_access_rejudges_old_workflow_approval() {
    let root = home("reenable-before-execution");
    let requester = ApprovalManager::new_in(root.clone());
    let settings = ApprovalManager::new_in(root.clone());
    let approve = || {
        requester.request_workflow_approval_with_cancel(
            "workflow-reenable",
            "test.operation",
            "R3",
            "workflow fixture".into(),
            String::new(),
            || Ok(false),
        )
    };
    settings.update_profile("full_access", true).unwrap();
    assert_eq!(approve().unwrap(), Some(true));
    let original = requester.latest_fact("workflow-reenable").unwrap().unwrap();
    settings.update_profile("standard", false).unwrap();
    settings.update_profile("full_access", true).unwrap();
    assert!(requester
        .ensure_full_access_decision_current("workflow-reenable")
        .unwrap_err()
        .contains("APPROVAL_POLICY_CHANGED"));
    assert_eq!(approve().unwrap(), Some(true));
    let current = requester.latest_fact("workflow-reenable").unwrap().unwrap();
    assert_ne!(original.full_access_grant_id, current.full_access_grant_id);
    assert_eq!(
        requester
            .list_recent_facts()
            .iter()
            .filter(|fact| fact.id == "workflow-reenable")
            .count(),
        2
    );
    drop((requester, settings));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn enabling_full_access_resolves_live_scope_review_across_instances() {
    let root = home("pending-scope");
    let requester = ApprovalManager::new_in(root.clone());
    let settings = ApprovalManager::new_in(root.clone());
    let contract = subject("local.operation.scope", 1);
    let pending = requester
        .begin_subject_approval(contract.clone(), "scope".into(), "exact local scope".into())
        .unwrap();
    assert_eq!(pending.request_type, "local.operation.scope");
    assert_eq!(pending.status, ApprovalFactStatus::Pending);
    settings
        .update_profile_with_duration("full_access", true, Some(0))
        .unwrap();
    assert_eq!(
        requester
            .verify_subject_approval(&pending.id, &contract)
            .unwrap()
            .resolution_reason,
        FULL_ACCESS_AUTO_APPROVED
    );
    assert!(requester.list_pending().is_empty());
    settings.update_profile("standard", false).unwrap();
    settings.update_profile("full_access", true).unwrap();
    assert!(requester.verify_subject_approval(&pending.id, &contract).is_err());
    drop((requester, settings));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn ordinary_profiles_cannot_skip_explicit_source_review_with_auto_rule() {
    let root = home("ordinary");
    let manager = Arc::new(ApprovalManager::new_in(root.clone()));
    manager.update_profile("standard", false).unwrap();
    manager
        .update_rule("extension.source.install", "auto_approve")
        .unwrap();
    let worker_manager = Arc::clone(&manager);
    let worker = std::thread::spawn(move || {
        worker_manager.request_explicit_capability_approval(
            "extension.source.install",
            "install".into(),
            String::new(),
        )
    });
    wait_for_pending(&manager);
    manager
        .respond(&manager.list_pending()[0].id, false)
        .unwrap();
    assert!(!worker.join().unwrap().unwrap());
    manager.update_profile("full_access", true).unwrap();
    assert_eq!(
        manager.list_recent_facts()[0].resolution_reason,
        "user_rejected"
    );
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn expired_or_corrupt_full_access_cannot_approve_pending_or_bound_grants() {
    let root = home("expiry");
    let manager = ApprovalManager::new_in(root.clone());
    let contract = subject("schedule.mission.authorization", 1);
    let pending = manager
        .begin_subject_approval(contract.clone(), "pending".into(), String::new())
        .unwrap();
    let mut settings = manager.get_settings();
    settings.profile = "full_access".into();
    settings.risk_acknowledged_at = unix_now().saturating_sub(7200);
    settings.risk_acknowledged_duration_seconds = 3600;
    persist_settings_locked(&manager.settings_path, &settings).unwrap();
    assert_eq!(manager.list_pending().len(), 1);
    assert!(manager
        .verify_subject_approval(&pending.id, &contract)
        .is_err());
    fs::write(&manager.settings_path, b"{broken").unwrap();
    assert!(!manager.is_full_access());
    assert!(manager
        .verify_subject_approval(&pending.id, &contract)
        .is_err());
    fs::write(
        &manager.settings_path,
        serde_json::to_vec(&ApprovalSettings::default()).unwrap(),
    )
    .unwrap();
    manager.interrupt(&pending.id, "owner_canceled").unwrap();
    manager.update_profile("full_access", true).unwrap();
    assert_eq!(
        manager
            .subject_approval_fact(&pending.id)
            .unwrap()
            .unwrap()
            .status,
        ApprovalFactStatus::Interrupted
    );
    fs::write(&manager.facts_path, b"{broken").unwrap();
    assert!(manager.reconcile_full_access_pending().is_err());
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn legacy_read_only_grant_remains_valid_only_during_full_access() {
    let root = home("legacy");
    let manager = ApprovalManager::new_in(root.clone());
    manager.update_profile("full_access", true).unwrap();
    let contract = subject("schedule.mission.authorization", 1);
    let fact = manager
        .begin_read_only_schedule_approval(contract.clone(), "legacy".into(), String::new())
        .unwrap();
    let mut facts = load_subject_facts(&manager.facts_path).unwrap();
    facts[0].resolution_reason = READ_ONLY_SCHEDULE_AUTO_APPROVED.into();
    persist_facts_locked(&manager.facts_path, &facts).unwrap();
    manager
        .verify_read_only_schedule_approval(&fact.id, &contract)
        .unwrap();
    assert!(manager
        .verify_subject_approval(&fact.id, &contract)
        .is_err());
    manager.update_profile("standard", false).unwrap();
    assert!(manager
        .verify_read_only_schedule_approval(&fact.id, &contract)
        .is_err());
    drop(manager);
    let _ = fs::remove_dir_all(root);
}
