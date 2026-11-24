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
fn subject_review_stays_manual_under_full_access_and_exact_auto_rule() {
    let root = home("manual");
    let manager = ApprovalManager::new_in(root.clone());
    manager.update_profile("full_access", true).unwrap();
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
