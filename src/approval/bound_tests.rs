use super::*;

fn subject(revision: u64) -> ApprovalSubject {
    ApprovalSubject {
        kind: "schedule.mission.authorization".into(),
        id: "schedule-test".into(),
        revision,
        sha256: "a".repeat(64),
    }
}

fn home(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("approval-bound-{label}-{}", generate_id()))
}

#[test]
fn facts_reader_waits_for_the_durable_write() {
    let root = home("reader-lock");
    let writer = ApprovalManager::new_in(root.clone());
    let reader = ApprovalManager::new_in(root.clone());
    let pending = writer
        .begin_subject_approval(subject(1), "定时合同".into(), String::new())
        .unwrap();
    let write_lock = crate::store::atomic_file::lock(&writer.facts_path).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (observed_tx, observed_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        observed_tx.send(reader.list_recent_facts()).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early_read = observed_rx.recv_timeout(Duration::from_millis(150));

    let mut approved = pending.clone();
    approved.status = ApprovalFactStatus::Approved;
    approved.resolved_at_unix = unix_now();
    approved.resolution_reason = "user_approved".into();
    persist_facts_locked(&writer.facts_path, &[approved]).unwrap();
    drop(write_lock);

    assert!(matches!(early_read, Err(mpsc::RecvTimeoutError::Timeout)));
    let observed = observed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].id, pending.id);
    assert_eq!(observed[0].status, ApprovalFactStatus::Approved);
    drop(writer);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn subject_review_stays_manual_under_trusted_and_exact_auto_rule() {
    let root = home("manual");
    let manager = ApprovalManager::new_in(root.clone());
    manager.update_profile("trusted", true).unwrap();
    manager
        .update_rule("schedule.mission.authorize", "auto_approve")
        .unwrap();
    let contract = subject(1);
    let first = manager
        .begin_subject_approval(contract.clone(), "定时合同".into(), "候选待应用".into())
        .unwrap();
    assert_eq!(first.status, ApprovalFactStatus::Pending);
    assert_eq!(manager.list_pending()[0].id, first.id);
    assert!(manager
        .verify_subject_approval(&first.id, &contract)
        .is_err());
    let repeated = manager
        .begin_subject_approval(contract.clone(), "定时合同".into(), "候选待应用".into())
        .unwrap();
    assert_eq!(repeated.id, first.id);
    assert_eq!(manager.list_pending().len(), 1);
    manager.respond(&first.id, true).unwrap();
    let approved = manager
        .verify_subject_approval(&first.id, &contract)
        .unwrap();
    assert_eq!(approved.resolution_reason, "user_approved");
    assert!(manager
        .verify_subject_approval(&first.id, &subject(2))
        .is_err());
    let mut changed = contract.clone();
    changed.sha256 = "b".repeat(64);
    assert!(manager
        .verify_subject_approval(&first.id, &changed)
        .is_err());
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn action_subject_uses_its_own_request_type_and_requires_an_exact_review() {
    let root = home("action-subject");
    let manager = ApprovalManager::new_in(root.clone());
    let contract = ApprovalSubject {
        kind: "channel.action.authorization".into(),
        id: "stream:test:group:small-talk".into(),
        revision: 1,
        sha256: "c".repeat(64),
    };
    let pending = manager
        .begin_action_subject_approval(
            contract.clone(),
            "批准群闲聊回复".into(),
            "精确群和动作".into(),
        )
        .unwrap();
    assert_eq!(pending.request_type, "channel.action.authorization");
    assert_eq!(pending.status, ApprovalFactStatus::Pending);
    manager.respond(&pending.id, true).unwrap();
    assert_eq!(
        manager
            .verify_subject_approval(&pending.id, &contract)
            .unwrap()
            .resolution_reason,
        "user_approved"
    );
    let mut changed = contract;
    changed.revision += 1;
    assert!(manager
        .verify_subject_approval(&pending.id, &changed)
        .is_err());
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn read_only_schedule_uses_effective_full_access_without_queuing_a_review() {
    let root = home("read-only-full-access");
    let manager = ApprovalManager::new_in(root.clone());
    let request = |contract| {
        manager
            .begin_read_only_schedule_approval(contract, "只读定时合同".into(), String::new())
            .unwrap()
    };
    manager.update_profile("full_access", true).unwrap();
    let contract = subject(1);
    let fact = request(contract.clone());
    assert_eq!(fact.status, ApprovalFactStatus::Approved);
    assert_eq!(fact.resolution_reason, FULL_ACCESS_AUTO_APPROVED);
    assert_eq!(request(contract.clone()).id, fact.id);
    assert!(manager.list_pending().is_empty());
    manager
        .verify_subject_approval(&fact.id, &contract)
        .unwrap();
    assert!(manager
        .verify_read_only_schedule_approval(&fact.id, &subject(2))
        .is_err());
    let mut changed = contract.clone();
    changed.sha256 = "b".repeat(64);
    assert!(manager
        .verify_read_only_schedule_approval(&fact.id, &changed)
        .is_err());
    changed = contract.clone();
    changed.kind = "schedule.mission.continuation".into();
    assert!(manager
        .verify_read_only_schedule_approval(&fact.id, &changed)
        .is_err());
    assert!(manager
        .begin_read_only_schedule_approval(changed, "续跑合同".into(), String::new())
        .is_err());
    manager
        .verify_read_only_schedule_approval(&fact.id, &contract)
        .unwrap();

    manager
        .update_rule(SCHEDULE_APPROVAL_KEY, "manual")
        .unwrap();
    manager
        .verify_read_only_schedule_approval(&fact.id, &contract)
        .unwrap();
    manager.update_profile("balanced", false).unwrap();
    assert!(manager
        .verify_read_only_schedule_approval(&fact.id, &contract)
        .is_err());
    let manual = request(subject(2));
    assert_eq!(manual.status, ApprovalFactStatus::Pending);
    manager.respond(&manual.id, true).unwrap();
    manager
        .verify_read_only_schedule_approval(&manual.id, &subject(2))
        .unwrap();
    manager
        .update_rule(SCHEDULE_APPROVAL_KEY, "auto_deny")
        .unwrap();
    let denied = request(subject(3));
    assert_eq!(denied.status, ApprovalFactStatus::Rejected);
    assert!(manager.list_pending().is_empty());

    manager
        .update_rule(SCHEDULE_APPROVAL_KEY, "inherit")
        .unwrap();
    assert_eq!(request(subject(3)).status, ApprovalFactStatus::Rejected);
    manager.update_profile("trusted", true).unwrap();
    assert!(manager
        .verify_read_only_schedule_approval(&fact.id, &contract)
        .is_err());
    let pending = request(subject(4));
    assert_eq!(pending.status, ApprovalFactStatus::Pending);
    manager.update_profile("full_access", true).unwrap();
    let resubmitted = request(subject(4));
    assert_eq!(resubmitted.id, pending.id);
    assert_eq!(resubmitted.status, ApprovalFactStatus::Approved);
    assert!(manager.list_pending().is_empty());
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn continuation_subject_cannot_reuse_a_schedule_approval() {
    let root = home("continuation-purpose");
    let manager = ApprovalManager::new_in(root.clone());
    let schedule = subject(1);
    let grant = manager
        .begin_subject_approval(schedule.clone(), "定时授权".into(), String::new())
        .unwrap();
    manager.respond(&grant.id, true).unwrap();
    let mut continuation = schedule.clone();
    continuation.kind = "schedule.mission.continuation".into();
    assert!(manager
        .verify_subject_approval(&grant.id, &continuation)
        .is_err());
    let pending = manager
        .begin_subject_approval(continuation.clone(), "候选续跑".into(), String::new())
        .unwrap();
    assert_ne!(pending.id, grant.id);
    assert_eq!(pending.status, ApprovalFactStatus::Pending);
    manager.respond(&pending.id, true).unwrap();
    manager
        .verify_subject_approval(&pending.id, &continuation)
        .unwrap();
    assert!(manager
        .verify_subject_approval(&pending.id, &schedule)
        .is_err());
    continuation.kind = "schedule.mission.unrecognized".into();
    assert!(manager
        .begin_subject_approval(continuation, "未知用途".into(), String::new())
        .is_err());
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn automatic_or_legacy_approval_never_proves_a_bound_grant() {
    let root = home("legacy");
    let manager = ApprovalManager::new_in(root.clone());
    let contract = subject(1);
    let first = manager
        .begin_subject_approval(contract.clone(), "定时合同".into(), String::new())
        .unwrap();
    manager.respond(&first.id, true).unwrap();
    let mut facts = load_subject_facts(&manager.facts_path).unwrap();
    facts[0].resolution_reason = "full_access_profile_auto_approved".into();
    persist_facts_locked(&manager.facts_path, &facts).unwrap();
    assert!(manager
        .verify_subject_approval(&first.id, &contract)
        .is_err());
    facts[0].resolution_reason = "user_approved".into();
    facts[0].subject = None;
    persist_facts_locked(&manager.facts_path, &facts).unwrap();
    assert!(manager
        .verify_subject_approval(&first.id, &contract)
        .is_err());
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn bound_approval_fails_closed_on_corrupt_primary_and_survives_routine_retention() {
    let root = home("durability");
    let manager = ApprovalManager::new_in(root.clone());
    let contract = subject(1);
    let first = manager
        .begin_subject_approval(contract.clone(), "定时合同".into(), String::new())
        .unwrap();
    manager.respond(&first.id, true).unwrap();
    let approved = manager
        .verify_subject_approval(&first.id, &contract)
        .unwrap();
    let mut facts = vec![approved.clone()];
    for index in 0..1100 {
        let mut ordinary = approved.clone();
        ordinary.id = format!("ordinary-{index}");
        ordinary.subject = None;
        facts.push(ordinary);
    }
    retain_recent_and_bound_facts(&mut facts);
    assert_eq!(facts.len(), 1001);
    assert_eq!(facts[0].subject.as_ref(), Some(&contract));
    persist_facts_locked(&manager.facts_path, &facts).unwrap();
    let backup = crate::store::atomic_file::backup_path(&manager.facts_path);
    fs::write(&backup, serde_json::to_vec(&vec![approved]).unwrap()).unwrap();
    fs::write(&manager.facts_path, b"{broken").unwrap();
    assert!(manager
        .verify_subject_approval(&first.id, &contract)
        .is_err());
    assert!(manager
        .begin_subject_approval(subject(2), "定时合同".into(), String::new())
        .is_err());
    drop(manager);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn interrupted_subject_requires_a_new_revision_after_restart() {
    let root = home("restart");
    let contract = subject(1);
    let manager = ApprovalManager::new_in(root.clone());
    let first = manager
        .begin_subject_approval(contract.clone(), "定时合同".into(), String::new())
        .unwrap();
    drop(manager);
    let restarted = ApprovalManager::new_in(root.clone());
    let old = restarted
        .begin_subject_approval(contract.clone(), "定时合同".into(), String::new())
        .unwrap();
    assert_eq!(old.status, ApprovalFactStatus::Interrupted);
    assert!(restarted
        .verify_subject_approval(&first.id, &contract)
        .is_err());
    let fresh = restarted
        .begin_subject_approval(subject(2), "定时合同".into(), String::new())
        .unwrap();
    assert_eq!(fresh.status, ApprovalFactStatus::Pending);
    assert_ne!(first.id, fresh.id);
    drop(restarted);
    let _ = fs::remove_dir_all(root);
}
