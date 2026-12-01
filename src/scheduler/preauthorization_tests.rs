use super::*;
use crate::mission::schedule_authorization::LEGACY_POLICY;
use crate::mission::{
    ExecutionBinding, MissionAssignmentInput, MissionPlanProposal, MissionRoleAssignment,
    MissionTaskSpec,
};
use crate::scheduler::{candidate, scheduled_mission};
use std::fs;
use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let result = crate::runtime::process::hidden_command("git")
        .args([
            "-c",
            "core.hooksPath=",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(result.status.success(), "fixture git failed");
    result.stdout
}

fn assert_invalid_authorization_can_only_pause(current: &Schedule, now: u64) {
    assert!(current.enabled);
    let mut pause = crate::scheduler::schedule_json(current);
    pause["enabled"] = json!(false);
    pause
        .as_object_mut()
        .unwrap()
        .remove("mission_workspace_root");
    let before = fs::read(crate::scheduler::store_path()).unwrap();
    for mutation in [
        "name",
        "cron",
        "objective",
        "authorization",
        "target",
        "id",
        "preset",
        "execution",
    ] {
        let mut changed = pause.clone();
        match mutation {
            "name" => changed["name"] = json!("changed name"),
            "cron" => changed["cron"] = json!("0 11 * * *"),
            "objective" => changed["input"]["objective"] = json!("changed objective"),
            "authorization" => changed["input"]["authorization"]["revision"] = json!(999),
            "target" => changed["target_id"] = json!("other-workspace"),
            "id" => changed["id"] = json!("new-invalid-plan"),
            "preset" => changed["preset_id"] = json!("new-preset"),
            "execution" => changed["execution"]["entrypoint"] = json!("new-entrypoint"),
            _ => unreachable!(),
        }
        assert!(
            crate::scheduler::set(&changed, now as i64).is_err(),
            "{mutation}"
        );
        assert_eq!(
            fs::read(crate::scheduler::store_path()).unwrap(),
            before,
            "{mutation}"
        );
    }
    crate::scheduler::set(&pause, now as i64).unwrap();
    let paused = crate::scheduler::load()
        .unwrap()
        .into_iter()
        .find(|item| item.id == current.id)
        .unwrap();
    assert!(!paused.enabled);
    assert_eq!(paused.kind, current.kind);
    assert_eq!(paused.name, current.name);
    assert_eq!(paused.target_id, current.target_id);
    assert_eq!(paused.preset_id, current.preset_id);
    assert_eq!(paused.cron, current.cron);
    assert_eq!(paused.input, current.input);
    assert_eq!(paused.execution, current.execution);
    assert_eq!(
        paused.mission_workspace_root,
        current.mission_workspace_root
    );
    assert_eq!(
        schedule_sha256(&paused).unwrap(),
        schedule_sha256(current).unwrap()
    );
    // A lost save response may be retried after the plan is already disabled.
    crate::scheduler::set(&pause, now as i64).unwrap();
    assert_eq!(
        crate::scheduler::load()
            .unwrap()
            .into_iter()
            .find(|item| item.id == current.id)
            .unwrap(),
        paused
    );
    let after_pause = fs::read(crate::scheduler::store_path()).unwrap();
    let mut enable = pause;
    enable["enabled"] = json!(true);
    assert!(crate::scheduler::set(&enable, now as i64).is_err());
    assert_eq!(
        fs::read(crate::scheduler::store_path()).unwrap(),
        after_pause
    );
}

// A retired plan cannot be reenabled through the public schedule API. This
// test-only restore keeps the later legacy expiry/claim/replay assertions live.
fn restore_legacy_fixture_after_public_refusal(current: &Schedule, now: u64) {
    let before = fs::read(crate::scheduler::store_path()).unwrap();
    let input = crate::scheduler::schedule_json(current);
    assert!(crate::scheduler::set(&input, now as i64).is_err());
    assert_eq!(fs::read(crate::scheduler::store_path()).unwrap(), before);
    crate::scheduler::set_historical_fixture(&input, now as i64).unwrap();
}

/// Historical fixture setup only. The public request handler will reject v1.
fn request_legacy_fixture(input: &Value, now: u64) -> Result<Value> {
    request_contract(serde_json::from_value(input.clone())?, LEGACY_POLICY, now)
}

#[test]
fn new_approval_request_requires_explicit_native_version() {
    let mut input = json!({
        "schedule_id":"not-loaded","template_mission_id":"not-loaded",
        "read_paths":["."],"write_paths":["."],"max_tasks":1,
        "budget":{"max_rounds":4,"max_minutes":10,"max_repair_attempts":0},
        "expires_at":1900000000,"max_occurrences":1,
    });
    let expected = "新预授权必须明确使用 scheduled_candidate_policy.v2 原生合同";
    assert_eq!(request(&input, 1).unwrap_err().to_string(), expected);
    for invalid_version in [LEGACY_POLICY, "", "scheduled_candidate_policy.v3"] {
        input["contract_version"] = json!(invalid_version);
        assert_eq!(request(&input, 1).unwrap_err().to_string(), expected);
    }
}

#[test]
fn isolated_preapproval_lifecycle_and_authority_rejection_paths() {
    let root =
        std::env::temp_dir().join(format!("scheduled-preauth-test-{}", rand::random::<u64>()));
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "scheduler::authorization::tests::preapproval_worker",
            "--nocapture",
        ])
        .env("HIMIND_SCHEDULE_PREAUTH_TEST", "yes")
        .env("HIMIND_AGENT_HOME", &root)
        .env("HIMIND_WORKSPACE_REGISTRY_FILE", root.join("registry.json"))
        .env_remove("HIMIND_EXPERT_DEVELOPMENT_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Preserve this independent evidence directory. No shared production data
    // or global singleton in the parent test process was opened or modified.
}

#[test]
fn isolated_native_v2_preapproval_freezes_contract_and_auto_confirms_exact_plan() {
    let root = std::env::temp_dir().join(format!(
        "scheduled-native-preauth-test-{}",
        rand::random::<u64>()
    ));
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "scheduler::authorization::tests::preapproval_worker",
            "--nocapture",
        ])
        .env("HIMIND_SCHEDULE_PREAUTH_TEST", "yes")
        .env("HIMIND_SCHEDULE_PREAUTH_NATIVE_V2", "yes")
        .env("HIMIND_AGENT_HOME", &root)
        .env("HIMIND_WORKSPACE_REGISTRY_FILE", root.join("registry.json"))
        .env_remove("HIMIND_EXPERT_DEVELOPMENT_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(windows)]
fn isolated_native_v2_execution_case(case: &str) {
    let root = std::env::temp_dir().join(format!(
        "scheduled-native-execution-{case}-{}",
        rand::random::<u64>()
    ));
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "scheduler::authorization::tests::preapproval_worker",
            "--nocapture",
        ])
        .env("HIMIND_SCHEDULE_PREAUTH_TEST", "yes")
        .env("HIMIND_SCHEDULE_PREAUTH_NATIVE_V2", "yes")
        .env("HIMIND_SCHEDULE_PREAUTH_NATIVE_EXECUTION", case)
        .env("HIMIND_AGENT_HOME", &root)
        .env("HIMIND_WORKSPACE_REGISTRY_FILE", root.join("registry.json"))
        .env_remove("HIMIND_EXPERT_DEVELOPMENT_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "native case {case}, evidence={}\n{}\n{}",
        root.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[cfg(windows)]
fn isolated_native_v2_dispatch_runs_tools_functional_checks_and_readonly_verify_once() {
    isolated_native_v2_execution_case("success");
}

#[test]
#[cfg(windows)]
fn isolated_read_only_preauthorization_reconciles_two_natural_occurrences() {
    isolated_native_v2_execution_case("read-only");
}

#[test]
#[cfg(windows)]
fn isolated_native_v2_continuation_executes_runner_with_suspended_original_grant() {
    isolated_native_v2_execution_case("continuation");
}

#[test]
#[cfg(windows)]
fn isolated_native_v2_dispatch_rejects_final_revocation_without_resending() {
    isolated_native_v2_execution_case("revoke");
}

#[test]
#[cfg(windows)]
fn isolated_native_v2_dispatch_rejects_final_lease_loss_without_resending() {
    isolated_native_v2_execution_case("lease");
}

#[test]
#[cfg(windows)]
fn isolated_native_v2_dispatch_drains_manual_pause_and_resumes_existing_review() {
    isolated_native_v2_execution_case("pause");
}

#[test]
#[cfg(windows)]
fn isolated_native_v2_dispatch_rejects_final_wrong_claim_without_resending() {
    isolated_native_v2_execution_case("claim");
}

#[test]
#[ignore = "runs in a dedicated process with a task-owned Agent home"]
fn preapproval_worker() {
    assert_eq!(
        std::env::var("HIMIND_SCHEDULE_PREAUTH_TEST").as_deref(),
        Ok("yes")
    );
    let home = crate::store::paths::agent_home();
    let native_catalog =
        crate::session_service::runtime::codex_models::test_support::Environment::new(
            &home.join("native-catalog-fixture"),
        );
    let workspace = home
        .parent()
        .unwrap()
        .join(format!("preauth-source-{}", rand::random::<u64>()));
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src/file.txt"), "baseline\n").unwrap();
    fs::write(workspace.join(".gitignore"), "target/\n").unwrap();
    git(&workspace, &["init", "--quiet", "--template="]);
    git(&workspace, &["add", "--all"]);
    git(
        &workspace,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "commit",
            "--quiet",
            "-m",
            "baseline",
        ],
    );
    fs::write(workspace.join("src/file.txt"), "original dirty source\n").unwrap();
    fs::create_dir(workspace.join("target")).unwrap();
    fs::write(workspace.join("target/ignored.bin"), "build output").unwrap();
    let source_status = git(&workspace, &["status", "--porcelain=v1", "-z"]);
    fs::create_dir_all(&home).unwrap();
    fs::write(crate::workspace_registry::registry_path(),serde_json::to_vec(&json!({
        "projects":[{"id":"project","name":"项目"}],"workspaces":[{"id":"workspace","project_id":"project","path":workspace,"role":"root","source":"fixture","confidence":"verified","created_at":"1"}],"updated_at":"1"
    })).unwrap()).unwrap();
    for (id, name) in [
        ("software-engineer", "软件工程师"),
        ("quality-engineer", "测试工程师"),
    ] {
        let folder = home.join(format!("experts/com.himind.expert.{id}/versions/1.0.0"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("expert.json"),serde_json::to_vec(&json!({"schema_version":"expert.v1","id":format!("com.himind.expert.{id}"),"version":"1.0.0","name":name,"instructions":"执行固定职责，报告真实候选证据"})).unwrap()).unwrap();
    }
    let now = crate::scheduler::now_epoch().max(0) as u64;
    crate::scheduler::set_historical_fixture(&json!({"id":"preauth-plan","kind":"mission","target_id":"workspace","cron":"0 8 * * *","input":{"project_id":"project","title":"代码候选","objective":"实现软件修复","acceptance_criteria":["交付修复候选"],"approval_policy":"human_confirm"}}),now as i64).unwrap();
    let current = crate::scheduler::load().unwrap().remove(0);
    let occurrence = scheduled_mission::enqueue_historical_fixture(
        &[current.clone()],
        &current.id,
        "template",
        now as i64,
    )
    .unwrap();
    let created = scheduled_mission::dispatch_historical_fixture(occurrence).unwrap();
    let template_id = created["occurrence"]["mission_id"].as_str().unwrap();
    let store = MissionStore::open_default().unwrap();
    let recommendation = crate::mission::team::recommend_team(
        "实现软件修复",
        &crate::expert::list_team_candidates().unwrap(),
    );
    let native_v2 = std::env::var("HIMIND_SCHEDULE_PREAUTH_NATIVE_V2").as_deref() == Ok("yes");
    let roles = recommendation
        .roles
        .iter()
        .map(|role| MissionRoleAssignment {
            runtime_instance_id: None,
            expert: (!native_v2).then(|| role.expert.clone()),
            expert_selection: Some(if native_v2 {
                crate::mission::MissionExpertSelection::Generic
            } else {
                crate::mission::MissionExpertSelection::Specialized
            }),
            role_id: role.role_id.clone(),
            label: role.label.clone(),
            executor: "personal.codex".into(),
            service_id: String::new(),
            model: "cli:codex:fixture".into(),
        })
        .collect::<Vec<_>>();
    let native_options =
        crate::app::mission_commands::mission_assignment_options_sync(template_id).unwrap();
    let codex = native_options
        .executors
        .iter()
        .find(|option| option.executor == "personal.codex")
        .unwrap();
    assert!(codex.available);
    assert_eq!(
        codex
            .models
            .iter()
            .map(|model| model.alias.as_str())
            .collect::<Vec<_>>(),
        ["cli:codex:fixture"]
    );
    assert!(codex.models[0].service_id.is_empty());
    let mut unknown_roles = roles.clone();
    unknown_roles[0].model = "cli:codex:undiscovered".into();
    assert!(store
        .assign_roles(
            template_id,
            &MissionAssignmentInput {
                roles: unknown_roles,
                task_roles: vec![],
                applied_by: "fixture-person".into(),
                recommended: false,
            }
        )
        .is_err());
    store
        .assign_roles(
            template_id,
            &MissionAssignmentInput {
                roles: roles.clone(),
                task_roles: vec![],
                applied_by: "fixture-person".into(),
                recommended: false,
            },
        )
        .unwrap();
    native_catalog.unavailable(true);
    let unavailable_options =
        crate::app::mission_commands::mission_assignment_options_sync(template_id).unwrap();
    let unavailable = unavailable_options
        .executors
        .iter()
        .find(|option| option.executor == "personal.codex")
        .unwrap();
    assert!(unavailable.available);
    assert!(unavailable.models.is_empty());
    assert_eq!(unavailable.reason, "Codex 模型目录暂时不可用，请重新加载");
    assert!(store
        .assign_roles(
            template_id,
            &MissionAssignmentInput {
                roles: roles.clone(),
                task_roles: vec![],
                applied_by: "fixture-person".into(),
                recommended: false,
            }
        )
        .unwrap_err()
        .to_string()
        .contains("模型目录暂时不可用"));
    assert_eq!(
        store.get(template_id).unwrap().assignment.unwrap().roles,
        roles
    );
    native_catalog.unavailable(false);
    let role = roles
        .iter()
        .find(|role| role.role_id != "reviewer")
        .unwrap();
    let budget:MissionBudget=serde_json::from_value(json!({"max_rounds":4,"max_minutes":10,"max_repair_attempts":0,"max_total_tokens":10000,"max_cost":null})).unwrap();
    let plan = MissionPlanProposal {
        scheduling: None,
        summary: "固定候选计划".into(),
        tasks: vec![MissionTaskSpec {
            id: "fix".into(),
            title: "修复".into(),
            objective: "产生代码候选".into(),
            depends_on: vec![],
            read_paths: vec!["src".into()],
            write_paths: vec!["src/file.txt".into()],
            acceptance_criteria: vec!["交付修复候选".into()],
            required_checks: vec![crate::mission::schedule_authorization::DIFF_CHECK.into()],
            execution: ExecutionBinding {
                runtime_instance_id: role.runtime_instance_id.clone(),
                expert: role.expert.clone(),
                executor: role.executor.clone(),
                model: role.model.clone(),
                role_id: role.role_id.clone(),
                service_id: String::new(),
            },
            repair_of: String::new(),
        }],
        required_acceptance: vec!["交付修复候选".into()],
        budget: budget.clone(),
    };
    if native_v2 {
        native_v2_contract_and_auto_confirmation(&workspace, &roles, &plan, &budget, now);
        return;
    }
    crate::mission::draft_workspace::prepare(template_id, 0, "prepare-template").unwrap();
    let proposed = store.propose_plan(template_id, &plan).unwrap();
    assert_eq!(
        store.proposed_plan(template_id).unwrap(),
        Some(plan.clone())
    );
    let unconfirmed = store.get(template_id).unwrap();
    assert!(store
        .confirm_plan(
            template_id,
            &proposed.plan_sha256,
            &["fix".into()],
            &["src".into()],
            &[],
            &[],
            "fixture-person"
        )
        .unwrap_err()
        .to_string()
        .contains("reviewed relative write paths"));
    assert_eq!(store.get(template_id).unwrap(), unconfirmed);
    store
        .confirm_plan(
            template_id,
            &proposed.plan_sha256,
            &["fix".into()],
            &["src/file.txt".into()],
            &[],
            &[],
            "fixture-person",
        )
        .unwrap();
    let request_input = json!({"schedule_id":current.id,"template_mission_id":template_id,"read_paths":["."],"write_paths":["src"],"max_tasks":2,"budget":budget,"expires_at":now+3600,"max_occurrences":2});
    let manager = ApprovalManager::global();
    manager.update_profile("full_access", true).unwrap();
    let pending: AuthorizationRecord =
        serde_json::from_value(request_legacy_fixture(&request_input, now).unwrap()).unwrap();
    assert_eq!(pending.status, "awaiting_approval");
    assert!(enable(&pending.reference.id, now).is_err());
    assert!(active(&pending.reference, now).is_err());
    let repeated: AuthorizationRecord =
        serde_json::from_value(request_legacy_fixture(&request_input, now).unwrap()).unwrap();
    assert_eq!(pending.reference, repeated.reference);
    assert_eq!(pending.approval_id, repeated.approval_id);
    let mut wrong = pending
        .policy
        .subject(&pending.reference.id, pending.reference.revision)
        .unwrap();
    wrong.sha256 = "f".repeat(64);
    assert!(manager
        .verify_subject_approval(&pending.approval_id, &wrong)
        .is_err());
    // Test-only stand-in for the person resolving the global approval queue.
    manager.respond(&pending.approval_id, true).unwrap();
    get(&pending.reference.id, now).unwrap();
    assert!(enable(&pending.reference.id, now).is_err());
    enable_historical_fixture(&pending.reference.id, now).unwrap();
    assert!(active(&pending.reference, now).is_ok());
    assert!(active(&pending.reference, now + 3601).is_err());
    let enabled = crate::scheduler::load()
        .unwrap()
        .into_iter()
        .find(|item| item.id == current.id)
        .unwrap();
    // A suspended grant cannot prevent the user from stopping its schedule.
    suspend(&pending.reference.id).unwrap();
    assert_invalid_authorization_can_only_pause(&enabled, now);
    assert!(active(&pending.reference, now).is_err());
    // Restore only this isolated fixture's grant to exercise expiry separately.
    open()
        .unwrap()
        .execute(
            "UPDATE schedule_authorizations SET status='active' WHERE id=?1",
            [&pending.reference.id],
        )
        .unwrap();
    restore_legacy_fixture_after_public_refusal(&enabled, now);
    assert_invalid_authorization_can_only_pause(&enabled, pending.policy.expires_at);
    assert!(active(&pending.reference, pending.policy.expires_at).is_err());
    restore_legacy_fixture_after_public_refusal(&enabled, now);
    assert!(active(&pending.reference, now).is_ok());
    let source_key = workspace
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");
    let source_key = if cfg!(windows) {
        source_key.to_ascii_lowercase()
    } else {
        source_key
    };
    let claims = Connection::open(home.join("mission-runs.sqlite3")).unwrap();
    let insert_claim = || {
        claims.execute("INSERT INTO mission_workspace_claims(workspace_key,mission_id,task_id,run_id,acquired_at,source_key) VALUES(?1,?2,'fix','manual-source-run','now',?1)",params![source_key,template_id]).unwrap();
    };
    let delete_claim = || {
        claims
            .execute(
                "DELETE FROM mission_workspace_claims WHERE run_id='manual-source-run'",
                [],
            )
            .unwrap();
    };
    insert_claim();
    let current = crate::scheduler::load().unwrap().remove(0);
    let conflict = scheduled_mission::enqueue_historical_fixture(
        &[current.clone()],
        &current.id,
        "manual-source-conflict",
        now as i64,
    )
    .unwrap();
    let skipped = scheduled_mission::dispatch_historical_fixture(conflict).unwrap();
    assert_eq!(skipped["occurrence"]["status"], "skipped");
    assert!(skipped["occurrence"]["error"]
        .as_str()
        .unwrap()
        .contains(template_id));
    assert!(binding("schedule:manual:manual-source-conflict")
        .unwrap()
        .is_none());
    assert_eq!(active(&pending.reference, now).unwrap().used_occurrences, 0);
    delete_claim();
    let current = crate::scheduler::load().unwrap().remove(0);
    let occurrence = scheduled_mission::enqueue_historical_fixture(
        &[current.clone()],
        &current.id,
        "candidate",
        now as i64,
    )
    .unwrap();
    let created = scheduled_mission::dispatch_historical_fixture(occurrence.clone()).unwrap();
    let mission_id = created["occurrence"]["mission_id"]
        .as_str()
        .unwrap_or_else(|| panic!("candidate dispatch: {created}"));
    let mut bound = for_mission(mission_id).unwrap().unwrap();
    retired_candidate_replay(&home, &claims, &occurrence, &bound, &created);
    assert!(store.proposed_plan(mission_id).unwrap().is_none());
    // Exercise both persisted absence formats and refuse to ignore corrupt proposals.
    for (raw, hash, absent) in [
        ("{}", "", true),
        ("null", "claimed-plan", false),
        ("{}", "claimed-plan", false),
        (r#"{"invalid":true}"#, "", false),
        ("{", "", false),
        ("null", "", true),
    ] {
        claims
            .execute(
                "UPDATE mission_runs SET plan_json=?1,plan_sha256=?2 WHERE mission_id=?3",
                params![raw, hash, mission_id],
            )
            .unwrap();
        let proposal = store.proposed_plan(mission_id);
        if absent {
            assert!(proposal.unwrap().is_none(), "plan_json={raw}");
        } else {
            assert!(proposal.is_err(), "plan_json={raw}, hash={hash}");
        }
    }
    let candidate_path = std::path::PathBuf::from(&bound.candidate_root);
    assert!(candidate_path.is_absolute());
    assert!(!bound.candidate_root.starts_with(r"\\?\"));
    assert_ne!(candidate_path, workspace);
    assert!(!candidate_path.join("target").exists());
    assert_eq!(
        fs::read_to_string(candidate_path.join("src/file.txt")).unwrap(),
        "original dirty source\n"
    );
    assert_eq!(
        git(&workspace, &["status", "--porcelain=v1", "-z"]),
        source_status
    );
    // Simulate a restart after the candidate was frozen and persisted, but
    // before its second source-idle check. A new source claim must stop recovery.
    bound.phase = "candidate_ready".into();
    save_binding(&bound).unwrap();
    let prepared_occurrence = scheduled_mission::enqueue_historical_fixture(
        &[current.clone()],
        &current.id,
        "prepared-recovery-source-claim",
        now as i64,
    )
    .unwrap();
    let mut prepared_binding = reserve(&prepared_occurrence.id, &pending.reference, now).unwrap();
    let receipt = candidate::prepare(
        &workspace,
        &home.join("scheduled-code-candidates"),
        &prepared_occurrence.id,
    )
    .unwrap();
    prepared_binding.candidate_root = receipt.candidate_root;
    prepared_binding.source_manifest_sha256 = receipt.source_manifest_sha256;
    prepared_binding.phase = "prepared".into();
    save_binding(&prepared_binding).unwrap();
    insert_claim();
    let recovered =
        scheduled_mission::dispatch_historical_fixture(prepared_occurrence.clone()).unwrap();
    assert_eq!(recovered["occurrence"]["status"], "skipped");
    assert_eq!(
        binding(&prepared_occurrence.id).unwrap().unwrap().phase,
        "skipped"
    );
    assert_eq!(
        prepared_binding.mission_id, "",
        "prepared recovery must not record a Mission after a conflicting claim"
    );
    let created_for_occurrence: i64 = claims
        .query_row(
            "SELECT COUNT(*) FROM mission_runs WHERE idempotency_key=?1",
            [&prepared_occurrence.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(created_for_occurrence, 0);
    assert_eq!(
        active(&pending.reference, now).unwrap().used_occurrences,
        1,
        "skipping the prepared recovery must preserve the existing candidate's quota usage"
    );
    delete_claim();
    bound.phase = "created".into();
    save_binding(&bound).unwrap();
    let overlap = scheduled_mission::enqueue_historical_fixture(
        &[current.clone()],
        &current.id,
        "same-plan-overlap",
        now as i64,
    )
    .unwrap();
    let skipped = scheduled_mission::dispatch_historical_fixture(overlap).unwrap();
    assert_eq!(skipped["occurrence"]["status"], "skipped");
    assert_eq!(active(&pending.reference, now).unwrap().used_occurrences, 1);
    bound.phase = "candidate_ready".into();
    save_binding(&bound).unwrap();
    // Simulate a crash after the Mission transaction commits, before the
    // occurrence binding is updated. Recovery must re-link the exact Mission
    // even if a source-workspace claim appeared in the meantime.
    let recovery_occurrence = scheduled_mission::enqueue_historical_fixture(
        &[current.clone()],
        &current.id,
        "mission-commit-recovery",
        now as i64,
    )
    .unwrap();
    let recovery_result =
        scheduled_mission::dispatch_historical_fixture(recovery_occurrence.clone()).unwrap();
    let recovery_mission_id = recovery_result["occurrence"]["mission_id"]
        .as_str()
        .unwrap_or_else(|| panic!("candidate dispatch: {recovery_result}"))
        .to_string();
    let mut recovery_binding = binding(&recovery_occurrence.id).unwrap().unwrap();
    recovery_binding.phase = "prepared".into();
    recovery_binding.mission_id.clear();
    save_binding(&recovery_binding).unwrap();
    Connection::open(crate::scheduler::store_path().with_file_name("schedule-occurrences.sqlite3"))
        .unwrap()
        .execute(
            "UPDATE scheduled_mission SET status='dispatching',mission_id='',error='' WHERE id=?1",
            [&recovery_occurrence.id],
        )
        .unwrap();
    insert_claim();
    let recovered =
        scheduled_mission::dispatch_historical_fixture(recovery_occurrence.clone()).unwrap();
    assert_eq!(recovered["occurrence"]["status"], "created");
    assert_eq!(recovered["occurrence"]["mission_id"], recovery_mission_id);
    let mut recovered_binding = binding(&recovery_occurrence.id).unwrap().unwrap();
    assert_eq!(recovered_binding.phase, "created");
    assert_eq!(recovered_binding.mission_id, recovery_mission_id);
    let recovered_count: i64 = claims
        .query_row(
            "SELECT COUNT(*) FROM mission_runs WHERE idempotency_key=?1",
            [&recovery_occurrence.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        recovered_count, 1,
        "recovery must not create a duplicate Mission"
    );
    let gateway = crate::capability::service::CapabilityGateway::new(
        crate::Options::from_env(),
        std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::types::LocalWorkerStatus::default(),
        )),
    );
    crate::scheduler::mission_runner::run_one(&gateway, &recovery_occurrence.id).unwrap();
    assert!(store
        .get(&recovery_mission_id)
        .unwrap()
        .assignment
        .is_none());
    delete_claim();
    assert_eq!(active(&pending.reference, now).unwrap().used_occurrences, 2);
    recovered_binding.phase = "candidate_ready".into();
    save_binding(&recovered_binding).unwrap();
    bound.phase = "created".into();
    save_binding(&bound).unwrap();
    crate::scheduler::set_historical_fixture(&json!({"id":"other-plan","kind":"mission","target_id":"workspace","cron":"0 9 * * *","input":{"project_id":"project","title":"另一计划","objective":"实现软件修复","acceptance_criteria":["交付修复候选"],"approval_policy":"human_confirm"}}),now as i64).unwrap();
    let other = crate::scheduler::load()
        .unwrap()
        .into_iter()
        .find(|item| item.id == "other-plan")
        .unwrap();
    let template = scheduled_mission::enqueue_historical_fixture(
        &[other.clone()],
        &other.id,
        "other-template",
        now as i64,
    )
    .unwrap();
    let template = scheduled_mission::dispatch_historical_fixture(template).unwrap();
    let other_template_id = template["occurrence"]["mission_id"].as_str().unwrap();
    store
        .assign_roles(
            other_template_id,
            &MissionAssignmentInput {
                roles: roles.clone(),
                task_roles: vec![],
                applied_by: "fixture-person".into(),
                recommended: false,
            },
        )
        .unwrap();
    crate::mission::draft_workspace::prepare(other_template_id, 0, "prepare-other-template")
        .unwrap();
    let other_proposed = store.propose_plan(other_template_id, &plan).unwrap();
    store
        .confirm_plan(
            other_template_id,
            &other_proposed.plan_sha256,
            &["fix".into()],
            &["src/file.txt".into()],
            &[],
            &[],
            "fixture-person",
        )
        .unwrap();
    let mut other_request = request_input.clone();
    other_request["schedule_id"] = json!(other.id);
    other_request["template_mission_id"] = json!(other_template_id);
    let other_authorization: AuthorizationRecord =
        serde_json::from_value(request_legacy_fixture(&other_request, now).unwrap()).unwrap();
    manager
        .respond(&other_authorization.approval_id, true)
        .unwrap();
    get(&other_authorization.reference.id, now).unwrap();
    enable_historical_fixture(&other_authorization.reference.id, now).unwrap();
    let other = crate::scheduler::load()
        .unwrap()
        .into_iter()
        .find(|item| item.id == "other-plan")
        .unwrap();
    let overlap = scheduled_mission::enqueue_historical_fixture(
        &[other.clone()],
        &other.id,
        "cross-plan-overlap",
        now as i64,
    )
    .unwrap();
    let skipped = scheduled_mission::dispatch_historical_fixture(overlap).unwrap();
    assert_eq!(skipped["occurrence"]["status"], "skipped");
    assert!(skipped["occurrence"]["error"]
        .as_str()
        .unwrap()
        .contains("preauth-plan"));
    assert_eq!(
        active(&other_authorization.reference, now)
            .unwrap()
            .used_occurrences,
        0
    );
    assert!(binding("schedule:manual:cross-plan-overlap")
        .unwrap()
        .is_none());
    // Releasing the first candidate allows another plan on the same source.
    bound.phase = "candidate_ready".into();
    save_binding(&bound).unwrap();
    let released = reserve("cross-after-terminal", &other_authorization.reference, now).unwrap();
    let mut released = Binding {
        continuation_id: String::new(),
        phase: "skipped".into(),
        ..released
    };
    save_binding(&released).unwrap();
    assert_eq!(
        active(&other_authorization.reference, now)
            .unwrap()
            .used_occurrences,
        0
    );
    assert!(!super::pending()
        .unwrap()
        .iter()
        .any(|item| item.occurrence_id == released.occurrence_id));
    let skipped_replay =
        reserve(&released.occurrence_id, &other_authorization.reference, now).unwrap_err();
    assert!(is_skipped(skipped_replay.as_ref()));
    // A source claim acquired after reservation is checked again before freeze.
    released = reserve(
        "schedule:manual:source-after-reserve",
        &other_authorization.reference,
        now,
    )
    .unwrap();
    insert_claim();
    let raced = scheduled_mission::enqueue_historical_fixture(
        &[other.clone()],
        &other.id,
        "source-after-reserve",
        now as i64,
    )
    .unwrap();
    let skipped = scheduled_mission::dispatch_historical_fixture(raced).unwrap();
    assert_eq!(skipped["occurrence"]["status"], "skipped");
    assert_eq!(
        binding(&released.occurrence_id).unwrap().unwrap().phase,
        "skipped"
    );
    assert_eq!(
        active(&other_authorization.reference, now)
            .unwrap()
            .used_occurrences,
        0
    );
    delete_claim();
    let source_resumed = reserve(
        "source-conflict-cleared",
        &other_authorization.reference,
        now,
    )
    .unwrap();
    save_binding(&Binding {
        phase: "skipped".into(),
        ..source_resumed
    })
    .unwrap();
    bound.phase = "created".into();
    save_binding(&bound).unwrap();
    let gateway = crate::capability::service::CapabilityGateway::new(
        crate::Options::from_env(),
        std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::types::LocalWorkerStatus::default(),
        )),
    );
    // Run through automatic assignment and the persisted authorization gate.
    // The fixture ends the planning path at the read-only Codex CLI help probe.
    let planning_error =
        crate::scheduler::mission_runner::run_one(&gateway, &bound.occurrence_id).unwrap_err();
    assert_eq!(
        store.get(mission_id).unwrap().assignment.unwrap().roles,
        roles
    );
    let methods = native_catalog.methods();
    assert!(methods.iter().any(|method| method == "model/list"));
    assert_eq!(
        planning_error.to_string(),
        "规划执行未完成业务交付，已持久 hold；未自动重发: command preflight failed (exit=61)",
        "planning stopped at an unexpected boundary, fixture methods={methods:?}"
    );
    assert_eq!(
        methods.last().map(String::as_str),
        Some("exec-help-rejected-by-fixture")
    );
    assert!(methods.iter().all(|method| {
        [
            "initialize",
            "initialized",
            "model/list",
            "bundled-model-catalog",
            "exec-help-rejected-by-fixture",
        ]
        .contains(&method.as_str())
    }));
    let expected = store.get(mission_id).unwrap();
    let planning_request = format!("plan-scheduled-{}", expected.plan_revision);
    let held = store
        .plan_generation_request(mission_id, &planning_request)
        .unwrap()
        .unwrap();
    assert_eq!(held.state, "unknown");
    assert_eq!(held.attempts.len(), 1);
    assert_eq!(held.attempts[0].state, "unknown");
    assert_eq!(
        held.attempts[0].validation_error,
        "command preflight failed (exit=61)"
    );
    assert!(held.attempts[0].reply.is_none());
    assert_eq!(
        binding(&bound.occurrence_id).unwrap().unwrap().phase,
        "planning"
    );
    let held_bytes = serde_json::to_vec(&held).unwrap();
    let recovery_error =
        crate::scheduler::mission_runner::run_one(&gateway, &bound.occurrence_id).unwrap_err();
    assert_eq!(
        recovery_error.to_string(),
        "规划 unknown 待对账或人工修订；新旧 request_id 均不重发"
    );
    assert_eq!(native_catalog.methods(), methods);
    assert_eq!(
        serde_json::to_vec(
            &store
                .plan_generation_request(mission_id, &planning_request)
                .unwrap()
                .unwrap()
        )
        .unwrap(),
        held_bytes
    );
    assert_eq!(
        serde_json::to_vec(&store.get(mission_id).unwrap()).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
    bound.phase = "planning".into();
    bound.planning_started_at = Some(now);
    save_binding(&bound).unwrap();
    let deadline = bound.deadline_at.unwrap();
    assert!(deadline >= now + 600);
    assert!(deadline <= crate::scheduler::now_epoch().max(0) as u64 + 600);
    assert!(
        !crate::scheduler::mission_runner::planning_is_canceled(&bound, &expected, now).unwrap()
    );
    assert!(
        crate::scheduler::mission_runner::planning_is_canceled(&bound, &expected, now + 480)
            .unwrap()
    );
    assert!(remaining_seconds(&bound, deadline).is_err());
    let mut legacy = serde_json::to_value(&bound).unwrap();
    legacy.as_object_mut().unwrap().remove("deadline_at");
    let legacy: Binding = serde_json::from_value(legacy).unwrap();
    assert!(remaining_seconds(&legacy, now).is_err());
    for mutation in [
        "status",
        "revision",
        "assignment",
        "permission",
        "objective",
        "budget",
    ] {
        let mut snapshot = expected.clone();
        match mutation {
            "status" => snapshot.status = crate::mission::MissionStatus::Waiting,
            "revision" => snapshot.plan_revision += 1,
            "assignment" => {
                snapshot.assignment.as_mut().unwrap().roles[0].model = "cli:codex:changed".into()
            }
            "permission" => snapshot.workspace.permission_mode = "full_access".into(),
            "objective" => snapshot.objective = "changed objective".into(),
            "budget" => snapshot.budget = Some(budget.clone()),
            _ => unreachable!(),
        }
        assert!(
            crate::scheduler::mission_runner::planning_is_canceled(&bound, &snapshot, now).unwrap(),
            "{mutation}"
        );
    }
    let proposed = store.propose_plan(mission_id, &plan).unwrap();
    assert!(
        crate::scheduler::mission_runner::planning_is_canceled(&bound, &expected, now).unwrap()
    );
    let authority = active(&pending.reference, now).unwrap();
    authority.policy.validate_plan(&proposed, &plan).unwrap();
    for mutation in [
        "command",
        "model",
        "scope",
        "metadata",
        "budget",
        "repair",
        "parallel",
        "resource",
        "executor_limit",
    ] {
        let mut unsafe_plan = plan.clone();
        match mutation {
            "command" => unsafe_plan.tasks[0].required_checks = vec!["npm test".into()],
            "model" => unsafe_plan.tasks[0].execution.model = "cli:codex:different".into(),
            "scope" => unsafe_plan.tasks[0].write_paths = vec!["outside/file.txt".into()],
            "metadata" => unsafe_plan.tasks[0].write_paths = vec![".git/config".into()],
            "budget" => unsafe_plan.budget.max_minutes = 11,
            "repair" => unsafe_plan.budget.max_repair_attempts = 1,
            "parallel" => {
                unsafe_plan.scheduling =
                    Some(serde_json::from_value(json!({"max_active_tasks":2})).unwrap())
            }
            "resource" => {
                unsafe_plan.scheduling = Some(
                    serde_json::from_value(
                        json!({"max_active_tasks":1,"task_resources":{"fix":["repo"]}}),
                    )
                    .unwrap(),
                )
            }
            "executor_limit" => {
                unsafe_plan.scheduling = Some(
                    serde_json::from_value(
                        json!({"max_active_tasks":1,"executor_limits":{"personal.codex":1}}),
                    )
                    .unwrap(),
                )
            }
            _ => unreachable!(),
        }
        assert!(
            authority
                .policy
                .validate_plan(&proposed, &unsafe_plan)
                .is_err(),
            "{mutation}"
        );
    }
    bound.plan_sha256 = proposed.plan_sha256.clone();
    bound.phase = "admitted".into();
    save_binding(&bound).unwrap();
    assert!(store
        .confirm_plan(
            mission_id,
            &proposed.plan_sha256,
            &["fix".into()],
            &["src".into()],
            &[],
            &[],
            "fixture-person"
        )
        .is_err());
    let mut changed = plan.clone();
    changed.summary = "新的计划版本".into();
    let revised = store.propose_plan(mission_id, &changed).unwrap();
    assert!(store
        .confirm_scheduled_candidate_plan(mission_id, &proposed.plan_sha256, &pending.reference.id)
        .is_err());
    bound.plan_sha256 = revised.plan_sha256.clone();
    save_binding(&bound).unwrap();
    let confirmed = store
        .confirm_scheduled_candidate_plan(mission_id, &revised.plan_sha256, &pending.reference.id)
        .unwrap();
    assert!(gate(&confirmed, now).unwrap().is_some());
    let mut skipped_binding = bound.clone();
    skipped_binding.phase = "skipped".into();
    save_binding(&skipped_binding).unwrap();
    assert!(gate(&confirmed, now).is_err());
    save_binding(&bound).unwrap();
    open()
        .unwrap()
        .execute(
            "DELETE FROM schedule_candidate_bindings WHERE occurrence_id=?1",
            [&bound.occurrence_id],
        )
        .unwrap();
    assert!(gate(&confirmed, now).is_err());
    open().unwrap().execute("INSERT INTO schedule_candidate_bindings(occurrence_id,schedule_id,authorization_id,binding_json) VALUES(?1,?2,?3,?4)",params![bound.occurrence_id,bound.schedule_id,bound.authorization.id,serde_json::to_string(&bound).unwrap()]).unwrap();
    assert!(
        candidate::run_diff_check(&candidate_path, std::time::Duration::from_secs(30), &|| Ok(
            false
        ))
        .unwrap()
        .exit_code
            == 0
    );
    fs::write(
        candidate_path.join("src/file.txt"),
        "candidate with trailing spaces   \n",
    )
    .unwrap();
    assert_ne!(
        candidate::run_diff_check(&candidate_path, std::time::Duration::from_secs(30), &|| Ok(
            false
        ))
        .unwrap()
        .exit_code,
        0
    );
    assert_eq!(
        fs::read_to_string(workspace.join("src/file.txt")).unwrap(),
        "original dirty source\n"
    );
    verify_source_unchanged(&bound).unwrap();
    fs::write(workspace.join("src/file.txt"), "concurrent user edit\n").unwrap();
    assert!(verify_source_unchanged(&bound).is_err());
    fs::write(workspace.join("src/file.txt"), "original dirty source\n").unwrap();
    let mut altered_budget = confirmed.clone();
    altered_budget.budget.as_mut().unwrap().max_minutes += 1;
    assert!(gate(&altered_budget, now).is_err());

    // Reconstruct the precise durable boundary after the completed Mission
    // committed its result link but before the worker saved candidate_ready.
    // Only the fixture's Mission completion is simulated; recovery uses the
    // production worker and both real stores without starting another model.
    fs::write(candidate_path.join("src/file.txt"), "candidate fix\n").unwrap();
    bound.phase = "running".into();
    save_binding(&bound).unwrap();
    let mission_db = rusqlite::Connection::open(home.join("mission-runs.sqlite3")).unwrap();
    assert_eq!(
        mission_db
            .execute(
                "UPDATE mission_runs SET status='completed' WHERE mission_id=?1",
                [mission_id],
            )
            .unwrap(),
        1
    );
    let published = candidate::write_result(&bound).unwrap();
    store
        .record_scheduled_candidate_result(
            mission_id,
            &bound.occurrence_id,
            &bound.plan_sha256,
            &bound.authorization.id,
            &published,
            &bound.source_manifest_sha256,
        )
        .unwrap();
    let count_links = || -> i64 {
        mission_db
            .query_row(
                "SELECT count(*) FROM mission_events WHERE mission_id=?1 AND event_type='scheduled_candidate_ready'",
                [mission_id],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(count_links(), 1);
    assert_eq!(
        binding(&bound.occurrence_id).unwrap().unwrap().phase,
        "running"
    );
    let result_bytes = fs::read(&published).unwrap();
    let native_calls = native_catalog.methods();
    for _ in 0..2 {
        crate::scheduler::mission_runner::run_worker(&gateway, &bound.occurrence_id).unwrap();
        assert_eq!(
            binding(&bound.occurrence_id).unwrap().unwrap().phase,
            "candidate_ready"
        );
        assert_eq!(count_links(), 1);
        assert_eq!(fs::read(&published).unwrap(), result_bytes);
    }
    assert_eq!(native_catalog.methods(), native_calls);
    assert_eq!(
        git(&workspace, &["status", "--porcelain=v1", "-z"]),
        source_status
    );

    revoke(&pending.reference.id).unwrap();
    assert!(active(&pending.reference, now).is_err());
    assert!(gate(&confirmed, now).is_err());
    assert!(enable(&pending.reference.id, now).is_err());
    let revoked_plan = crate::scheduler::load()
        .unwrap()
        .into_iter()
        .find(|item| item.id == current.id)
        .unwrap();
    assert_invalid_authorization_can_only_pause(&revoked_plan, now);
    assert_eq!(
        git(&workspace, &["status", "--porcelain=v1", "-z"]),
        source_status
    );
}

fn retired_candidate_replay(
    home: &Path,
    claims: &Connection,
    occurrence: &scheduled_mission::Occurrence,
    bound: &Binding,
    original_receipt: &Value,
) {
    let schedule = Connection::open(home.join("schedule-occurrences.sqlite3")).unwrap();
    let auth = open().unwrap();
    let reset_occurrence = || {
        schedule.execute(
            "UPDATE scheduled_mission SET status='dispatching', mission_id='', error='' WHERE id=?1",
            [&occurrence.id],
        ).unwrap();
    };
    let binding_bytes = || -> String {
        auth.query_row(
            "SELECT binding_json FROM schedule_candidate_bindings WHERE occurrence_id=?1",
            [&occurrence.id],
            |row| row.get(0),
        )
        .unwrap()
    };
    let mission_snapshot = || -> (String, String, String) {
        claims
            .query_row(
                "SELECT handoff_json,status,updated_at FROM mission_runs WHERE mission_id=?1",
                [&bound.mission_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    };
    let mission_before = mission_snapshot();
    let mut interrupted = bound.clone();
    interrupted.mission_id.clear();
    interrupted.phase = "prepared".into();
    save_binding(&interrupted).unwrap();
    reset_occurrence();
    let prepared_bytes = binding_bytes();
    let recovered = scheduled_mission::dispatch(occurrence.clone()).unwrap();
    assert_eq!(recovered["occurrence"]["status"], "created");
    assert_eq!(recovered["occurrence"]["mission_id"], bound.mission_id);
    assert_eq!(binding_bytes(), prepared_bytes);
    assert_eq!(mission_snapshot(), mission_before);

    interrupted.mission_id = "misbound-historical-id".into();
    save_binding(&interrupted).unwrap();
    reset_occurrence();
    let misbound_bytes = binding_bytes();
    let failed = scheduled_mission::dispatch(occurrence.clone()).unwrap();
    assert_eq!(failed["occurrence"]["status"], "failed");
    assert!(failed["occurrence"]["error"]
        .as_str()
        .unwrap()
        .contains("历史候选绑定"));
    assert_eq!(binding_bytes(), misbound_bytes);
    assert_eq!(mission_snapshot(), mission_before);

    save_binding(bound).unwrap();
    schedule
        .execute(
            "UPDATE scheduled_mission SET status=?2, mission_id=?3, error=?4 WHERE id=?1",
            params![
                occurrence.id,
                original_receipt["occurrence"]["status"].as_str().unwrap(),
                bound.mission_id,
                original_receipt["occurrence"]["error"]
                    .as_str()
                    .unwrap_or_default()
            ],
        )
        .unwrap();
}

fn native_v2_contract_and_auto_confirmation(
    workspace: &Path,
    roles: &[MissionRoleAssignment],
    legacy_plan: &MissionPlanProposal,
    budget: &MissionBudget,
    now: u64,
) {
    use crate::mission::schedule_authorization::{NativeExecutionPolicy, NATIVE_POLICY};
    let execution_case = std::env::var("HIMIND_SCHEDULE_PREAUTH_NATIVE_EXECUTION").ok();
    #[cfg(windows)]
    if execution_case.as_deref() == Some("read-only") {
        read_only_preauthorized_occurrences(workspace, roles, legacy_plan, budget, now);
        return;
    }
    if execution_case.is_some() {
        // The assertion runs as a real host-required command after the native
        // implementation; it cannot pass on the untouched source snapshot.
        fs::write(
            workspace.join("native-check.mjs"),
            "import assert from 'node:assert/strict';\nimport { nativeFixture } from './native-created.mjs';\nassert.equal(nativeFixture, true);\n",
        )
        .unwrap();
    }
    let input = json!({"project_id":"project","title":"原生定时开发","objective":"实现软件修复",
        "acceptance_criteria":["交付修复候选"],"approval_policy":"human_confirm",
        "execution_mode":"native_tools","permission_mode":"full_access"});
    crate::scheduler::set(
        &json!({"id":"native-preauth-plan","kind":"mission","target_id":"workspace",
        "cron":"0 10 * * *","input":input}),
        now as i64,
    )
    .unwrap();
    let current = crate::scheduler::load()
        .unwrap()
        .into_iter()
        .find(|item| item.id == "native-preauth-plan")
        .unwrap();
    let queued = scheduled_mission::enqueue_manual(
        &[current.clone()],
        &current.id,
        "native-template",
        now as i64,
    )
    .unwrap();
    let created = scheduled_mission::dispatch(queued).unwrap();
    let template_id = created["occurrence"]["mission_id"].as_str().unwrap();
    let store = MissionStore::open_default().unwrap();
    store
        .assign_roles(
            template_id,
            &MissionAssignmentInput {
                roles: roles.to_vec(),
                task_roles: vec![],
                applied_by: "fixture-person".into(),
                recommended: false,
            },
        )
        .unwrap();
    crate::mission::draft_workspace::prepare(template_id, 0, "prepare-native-template").unwrap();
    let mut plan = legacy_plan.clone();
    plan.tasks[0].read_paths = vec![".".into()];
    let writes = if execution_case.is_some() {
        vec!["native-created.mjs".to_string(), "tracked.txt".to_string()]
    } else {
        vec![".".to_string()]
    };
    plan.tasks[0].write_paths = writes.clone();
    plan.tasks[0].required_checks = vec![
        "git diff --check".into(),
        if execution_case.is_some() {
            "node native-check.mjs".into()
        } else {
            "node --test native-check.test.mjs".into()
        },
    ];
    let proposed = store.propose_plan(template_id, &plan).unwrap();
    store
        .confirm_plan(
            template_id,
            &proposed.plan_sha256,
            &["fix".into()],
            &writes,
            &[],
            &[],
            "fixture-person",
        )
        .unwrap();
    let mut request_input = json!({"schedule_id":current.id,"template_mission_id":template_id,"read_paths":["."],"write_paths":writes,
        "max_tasks":2,"budget":budget,"expires_at":now+3600,"max_occurrences":2});
    assert!(
        request(&request_input, now).is_err(),
        "a missing version must not promote a native template into v1 authority"
    );
    request_input["contract_version"] = json!(NATIVE_POLICY);
    let manager = ApprovalManager::global();
    manager.update_profile("full_access", true).unwrap();
    let pending: AuthorizationRecord =
        serde_json::from_value(request(&request_input, now).unwrap()).unwrap();
    assert_eq!(pending.status, "awaiting_approval");
    assert!(pending.policy.is_native());
    assert_eq!(pending.policy.execution_mode(), "native_tools");
    assert_eq!(pending.policy.permission_mode(), "full_access");
    assert_eq!(
        pending.policy.required_checks(),
        plan.tasks[0].required_checks
    );
    assert_eq!(
        pending.policy.native,
        Some(NativeExecutionPolicy::codex(
            "full_access",
            plan.tasks[0].required_checks.clone()
        ))
    );
    assert!(enable(&pending.reference.id, now).is_err());
    assert!(
        validate_native_reference(&pending.reference, "native_tools", "full_access", now).is_err()
    );
    let repeated: AuthorizationRecord =
        serde_json::from_value(request(&request_input, now).unwrap()).unwrap();
    assert_eq!(repeated.reference, pending.reference);
    assert_eq!(repeated.approval_id, pending.approval_id);
    manager.respond(&pending.approval_id, true).unwrap();
    get(&pending.reference.id, now).unwrap();
    validate_native_reference(&pending.reference, "native_tools", "full_access", now).unwrap();
    assert!(
        validate_native_reference(&pending.reference, "native_tools", "workspace_write", now)
            .is_err()
    );
    enable(&pending.reference.id, now).unwrap();
    let current = crate::scheduler::load()
        .unwrap()
        .into_iter()
        .find(|item| item.id == "native-preauth-plan")
        .unwrap();
    let queued = scheduled_mission::enqueue_manual(
        &[current],
        "native-preauth-plan",
        "native-occurrence",
        now as i64,
    )
    .unwrap();
    let created = scheduled_mission::dispatch(queued.clone()).unwrap();
    let mission_id = created["occurrence"]["mission_id"].as_str().unwrap();
    let mut bound = binding(&queued.id).unwrap().unwrap();
    let original_deadline = bound.deadline_at;
    let draft = store.get(mission_id).unwrap();
    assert_eq!(draft.workspace.execution_mode, "native_tools");
    assert_eq!(draft.workspace.permission_mode, "full_access");
    assert_eq!(draft.workspace.read_scope, vec!["."]);
    assert_eq!(draft.workspace.write_scope, plan.tasks[0].write_paths);
    assert!(!crate::workspace_registry::paths_equal(
        &draft.workspace.root,
        &workspace.to_string_lossy()
    ));
    store
        .assign_roles(
            mission_id,
            &MissionAssignmentInput {
                roles: roles.to_vec(),
                task_roles: vec![],
                applied_by: format!("schedule-authorization:{}", pending.reference.id),
                recommended: false,
            },
        )
        .unwrap();
    #[cfg(windows)]
    let proposed = if execution_case.is_none() {
        // Reproduce the actual read-only planner reply for a generic role.
        let mut reply = serde_json::to_value(&plan).unwrap();
        reply["tasks"][0]["execution"]["expert"] =
            json!({"expert_id":"","expert_version":"","expert_digest":""});
        let fixture = crate::mission::draft_workspace::codex_candidate_cli_fixture(
            &crate::store::paths::agent_home(),
            Path::new(&draft.workspace.root),
            &reply,
        );
        fs::write(fixture.join("native-tools-fixture"), b"readonly planning").unwrap();
        std::env::set_var(
            "HIMIND_CODEX_EXECUTABLE",
            fixture.join("candidate-provenance-cli.exe"),
        );
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let proposed = crate::app::mission_commands::generate_scheduled_mission_plan(
            &options,
            mission_id,
            draft.plan_revision,
            &|| Ok(false),
        )
        .unwrap();
        let calls = fs::read_to_string(fixture.join("calls.txt")).unwrap();
        assert_eq!(
            calls
                .lines()
                .filter(|line| *line == "native-review")
                .count(),
            1
        );
        assert!(!calls
            .lines()
            .any(|line| matches!(line, "debug/models" | "native-exec")));
        let args = fs::read_to_string(fixture.join("native-args.txt")).unwrap();
        assert!(args.contains("--model\nfixture\n"));
        let frozen_plan = store.proposed_plan(mission_id).unwrap().unwrap();
        assert_eq!(frozen_plan.tasks.len(), 1);
        assert!(frozen_plan.tasks[0].execution.expert.is_none());
        proposed
    } else {
        store.propose_plan(mission_id, &plan).unwrap()
    };
    #[cfg(not(windows))]
    let proposed = store.propose_plan(mission_id, &plan).unwrap();
    pending
        .policy
        .validate_plan(
            &proposed,
            &store.proposed_plan(mission_id).unwrap().unwrap(),
        )
        .unwrap();
    let mut earlier_policy = pending.policy.clone();
    for role in &mut earlier_policy.roles {
        role.expert_selection = None;
    }
    earlier_policy.validate_plan(&proposed, &plan).unwrap();
    for mutation in [
        "diff_only",
        "extra_command",
        "repair",
        "mode",
        "permission",
        "scope",
        "executor",
        "unapproved_expert",
        "budget",
    ] {
        let mut changed_plan = plan.clone();
        let mut changed_mission = proposed.clone();
        match mutation {
            "diff_only" => changed_plan.tasks[0].required_checks = vec!["git diff --check".into()],
            "extra_command" => changed_plan.tasks[0]
                .required_checks
                .push("npm test".into()),
            "repair" => changed_plan.budget.max_repair_attempts = 1,
            "mode" => changed_mission.workspace.execution_mode.clear(),
            "permission" => changed_mission.workspace.permission_mode = "workspace_write".into(),
            "scope" => changed_mission.workspace.write_scope = vec!["src".into()],
            "executor" => changed_plan.tasks[0].execution.executor = "acp.opencode".into(),
            "unapproved_expert" => {
                changed_plan.tasks[0].execution.expert = Some(crate::mission::MissionExpertPin {
                    expert_id: "foreign-expert".into(),
                    expert_version: "1.0.0".into(),
                    expert_digest: "foreign-digest".into(),
                    skill_pins: vec![],
                });
            }
            "budget" => changed_plan.budget.max_rounds = pending.policy.budget.max_rounds + 1,
            _ => unreachable!(),
        }
        assert!(
            pending
                .policy
                .validate_plan(&changed_mission, &changed_plan)
                .is_err(),
            "{mutation}"
        );
    }
    let gateway = crate::capability::service::CapabilityGateway::new(
        crate::Options::from_env(),
        std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::types::LocalWorkerStatus::default(),
        )),
    );
    crate::scheduler::mission_runner::run_one(&gateway, &queued.id).unwrap();
    bound = binding(&queued.id).unwrap().unwrap();
    assert_eq!(bound.phase, "running");
    let confirmed = store.get(mission_id).unwrap();
    assert!(gate(&confirmed, now).unwrap().is_some());
    let confirmation = confirmed.confirmation.as_ref().unwrap();
    assert_eq!(
        confirmation.confirmed_by,
        format!("schedule-authorization:{}", pending.reference.id)
    );
    assert_eq!(confirmation.plan_sha256, proposed.plan_sha256);
    assert_eq!(confirmation.selected_task_ids, ["fix"]);
    crate::scheduler::mission_runner::run_one(&gateway, &queued.id).unwrap();
    assert_eq!(
        store.get(mission_id).unwrap().confirmation,
        confirmed.confirmation
    );
    assert_eq!(
        store
            .snapshot(mission_id, 0)
            .unwrap()
            .events
            .iter()
            .filter(|event| event.event_type == "plan_confirmed")
            .count(),
        1
    );
    let replay = scheduled_mission::dispatch(queued.clone()).unwrap();
    assert_eq!(replay["occurrence"]["mission_id"], mission_id);
    assert_eq!(
        binding(&queued.id).unwrap().unwrap().deadline_at,
        original_deadline
    );
    assert_eq!(active(&pending.reference, now).unwrap().used_occurrences, 1);
    assert!(remaining_seconds(&bound, original_deadline.unwrap()).is_err());
    assert!(
        candidate::write_result(&bound).is_err(),
        "active state must not manufacture completion evidence"
    );
    assert!(!Path::new(&bound.candidate_root)
        .parent()
        .unwrap()
        .join("result.json")
        .exists());
    let mut invalid = request_input.clone();
    invalid["budget"]["max_repair_attempts"] = json!(1);
    assert!(request(&invalid, now)
        .unwrap_err()
        .to_string()
        .contains("尚未接入"));
    #[cfg(windows)]
    if let Some(case) = execution_case {
        if case == "continuation" {
            native_continuation_keeps_one_occurrence_and_requires_exact_approval(
                &store, &confirmed, &bound, now,
            );
        } else {
            native_v2_execute_and_check(&store, &confirmed, &bound, workspace, &case);
        }
        return;
    }
    native_continuation_keeps_one_occurrence_and_requires_exact_approval(
        &store, &confirmed, &bound, now,
    );
    revoke(&pending.reference.id).unwrap();
    assert!(gate(&confirmed, now).is_err());
    assert!(
        validate_native_reference(&pending.reference, "native_tools", "full_access", now).is_err()
    );
    assert_eq!(
        fs::read_to_string(workspace.join("src/file.txt")).unwrap(),
        "original dirty source\n"
    );
}

fn native_continuation_keeps_one_occurrence_and_requires_exact_approval(
    store: &MissionStore,
    confirmed: &crate::mission::MissionView,
    bound: &Binding,
    now: u64,
) {
    use crate::mission::{
        MissionMessageInput, MissionMessageKind, MissionPlanChangeApply, MissionPlanChangeProposal,
        MissionPlanTaskUpdate,
    };
    let original = record(&open().unwrap(), &bound.authorization.id)
        .unwrap()
        .unwrap();
    #[cfg(windows)]
    let previous_failed = if std::env::var("HIMIND_SCHEDULE_PREAUTH_NATIVE_EXECUTION").as_deref()
        == Ok("continuation")
    {
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        let run_id = format!("workflow_run_mission_{}_fix", confirmed.mission_id);
        let run: crate::agent_core_contracts::LocalRun = serde_json::from_value(json!({
            "schema_version":"local_run.v1","run_id":run_id,"interaction_id":"fixture-failed-before-native",
            "source":"workflow","transport":"local","status":"failed","runtime_provider":"personal.codex",
            "error":"fixture: authorization failed before native launch","created_at":"1","updated_at":"2"})).unwrap();
        ledger.save_run(&run).unwrap();
        store
            .begin_task_attempt(&confirmed.mission_id, "fix", &run_id)
            .unwrap();
        store
            .complete_task_attempt(
                &confirmed.mission_id,
                "fix",
                &run_id,
                false,
                &[],
                "pre-native failure fixture",
            )
            .unwrap();
        let mut prior_review = run.clone();
        prior_review.run_id.push_str("_verify");
        ledger.save_run(&prior_review).unwrap();
        Some((run, prior_review))
    } else {
        None
    };
    let schedule_before = serde_json::to_value(crate::scheduler::load().unwrap()).unwrap();
    let increase = serde_json::from_value(
        json!({"request_id":"candidate-increase", "expected_plan_sha256":confirmed.plan_sha256,
        "additional_rounds":1,"additional_minutes":300}),
    )
    .unwrap();
    #[cfg(windows)]
    if previous_failed.is_some() {
        store.next_ready_task(&confirmed.mission_id).unwrap();
        assert!(
            store
                .increase_budget(&confirmed.mission_id, &increase, "fixture-person")
                .is_err(),
            "automatic repair exhaustion must not admit a native revision extension"
        );
    }
    store.control(&confirmed.mission_id, "pause").unwrap();
    #[cfg(windows)]
    if let Some((run, _)) = &previous_failed {
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        let mut uncertain = run.clone();
        uncertain.error = crate::agent_core_contracts::LocalRun::DELIVERY_UNCERTAIN.into();
        ledger.save_run(&uncertain).unwrap();
        assert!(
            store
                .increase_budget(&confirmed.mission_id, &increase, "fixture-person")
                .is_err(),
            "unknown receipts require reconciliation before funding a revision"
        );
        ledger.save_run(run).unwrap();
    }
    let before_increase = store.get(&confirmed.mission_id).unwrap();
    store
        .increase_budget(&confirmed.mission_id, &increase, "fixture-person")
        .unwrap();
    let increased = store.get(&confirmed.mission_id).unwrap();
    assert_eq!(increased.status, crate::mission::MissionStatus::Waiting);
    assert_eq!(increased.tasks, before_increase.tasks);
    assert_eq!(increased.budget.as_ref().unwrap().max_repair_attempts, 0);
    assert_eq!(
        store
            .increase_budget(&confirmed.mission_id, &increase, "fixture-person")
            .unwrap(),
        increased
    );
    assert!(gate(&store.get(&confirmed.mission_id).unwrap(), now).is_err());
    let input = MissionMessageInput {
        request_id: "agent-ui:communication:continuation".into(),
        expected_plan_revision: confirmed.plan_revision,
        expected_plan_sha256: confirmed.plan_sha256.clone(),
        kind: MissionMessageKind::Instruction,
        target_task_ids: vec!["fix".into()],
        message: "请调整剩余工作为补构建测试".into(),
    };
    store.submit_message(&confirmed.mission_id, &input).unwrap();
    store
        .record_instruction_status(
            &confirmed.mission_id,
            &input.request_id,
            "analyzing",
            "正在分析",
        )
        .unwrap();
    let catalog = serde_json::from_value(json!({"workflow_id":"","workflow_version":"","workflow_sha256":"","source":"fixture",
        "roles":[],"experts":crate::expert::list_versions().unwrap(),
        "executors":[{"executor":"personal.codex","label":"Codex","available":true,"reason":"",
            "models":confirmed.assignment.as_ref().unwrap().roles.iter().map(|r| json!({"alias":r.model,"label":"fixture","service_id":"","service_label":""})).collect::<Vec<_>>() }]})).unwrap();
    let change = MissionPlanChangeProposal {
        mission_id: confirmed.mission_id.clone(),
        request_id: "continuation-plan-change".into(),
        instruction_request_id: input.request_id.clone(),
        expected_plan_revision: confirmed.plan_revision,
        expected_plan_sha256: confirmed.plan_sha256.clone(),
        summary: "补构建测试".into(),
        rationale: "用户明确要求".into(),
        added_roles: vec![],
        added_tasks: vec![],
        cancel_task_ids: vec![],
        required_acceptance: vec![],
        updates: vec![MissionPlanTaskUpdate {
            task_id: "fix".into(),
            priority: None,
            title: Some("补构建测试".into()),
            objective: Some("读取现有代码并运行冻结检查".into()),
            depends_on: None,
            acceptance_criteria: None,
            required_checks: None,
            role_id: None,
        }],
    };
    store
        .record_plan_change_proposal(&change, &catalog)
        .unwrap();
    let apply = MissionPlanChangeApply {
        mission_id: confirmed.mission_id.clone(),
        request_id: change.request_id,
        expected_plan_revision: confirmed.plan_revision,
        expected_plan_sha256: confirmed.plan_sha256.clone(),
        authorization: None,
    };
    store
        .apply_plan_change(&apply, &catalog, Some("agent-ui-user"))
        .unwrap();
    let changed = store.get(&confirmed.mission_id).unwrap();
    assert_eq!(changed.plan_revision, confirmed.plan_revision + 1);
    assert!(gate(&changed, now).is_err());
    let request = json!({"mission_id":confirmed.mission_id,"request_id":"agent-ui:continuation:fixture", "expected_plan_sha256":changed.plan_sha256,"expires_at":now+1800});
    let lock_root = crate::store::paths::agent_home().join("schedule-candidate-locks");
    fs::create_dir_all(&lock_root).unwrap();
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_root.join(format!("{}.lock", sha256(&bound.occurrence_id).unwrap())))
        .unwrap();
    fs4::fs_std::FileExt::try_lock_exclusive(&lock).unwrap();
    assert!(continuation::request(&request, now)
        .unwrap_err()
        .to_string()
        .contains("尚未收尾"));
    fs4::fs_std::FileExt::unlock(&lock).unwrap();
    let mut denied_request = request.clone();
    denied_request["request_id"] = json!("candidate-continuation-denied");
    let denied = continuation::request(&denied_request, now).unwrap();
    ApprovalManager::global()
        .respond(denied["approval_id"].as_str().unwrap(), false)
        .unwrap();
    assert_eq!(
        continuation::request(&denied_request, now).unwrap()["status"],
        "approval_rejected"
    );
    assert!(continuation::enable(denied["id"].as_str().unwrap(), now).is_err());
    let pending = continuation::request(&request, now).unwrap();
    let continuation_policy: CandidatePolicy =
        serde_json::from_value(pending["contract"]["policy"].clone()).unwrap();
    assert!(continuation_policy.budget.max_minutes > 240);
    assert!(
        continuation_policy.validate(now).is_err(),
        "cumulative continuation budget must never become an initial grant"
    );
    continuation_policy.validate_continuation(now).unwrap();
    let mut outside_window = continuation_policy.clone();
    outside_window.expires_at = now + 240 * 60 + 1;
    assert!(outside_window.validate_continuation(now).is_err());
    outside_window.expires_at = now;
    assert!(outside_window.validate_continuation(now).is_err());
    outside_window.expires_at = now + 1800;
    outside_window.budget.max_minutes = 525_601;
    assert!(outside_window.validate_continuation(now).is_err());
    let id = pending["id"].as_str().unwrap();
    assert_eq!(pending["status"], "awaiting_approval");
    assert_eq!(continuation::request(&request, now).unwrap(), pending);
    assert_eq!(
        continuation::request(&request, now + 1790).unwrap(),
        pending
    );
    assert_eq!(
        continuation::request(&request, now + 1800).unwrap()["status"],
        "expired"
    );
    let mut expired_conflict = request.clone();
    expired_conflict["expires_at"] = json!(now + 1799);
    assert!(continuation::request(&expired_conflict, now + 1800).is_err());
    expired_conflict["request_id"] = json!("new-expired-request");
    assert!(continuation::request(&expired_conflict, now + 1800).is_err());
    assert!(continuation::enable(id, now).is_err());
    ApprovalManager::global()
        .respond(pending["approval_id"].as_str().unwrap(), true)
        .unwrap();
    assert!(continuation::enable(id, now + 1800).is_err());
    assert_eq!(
        continuation::get(id, now + 1800).unwrap()["status"],
        "expired"
    );
    fs4::fs_std::FileExt::try_lock_exclusive(&lock).unwrap();
    assert!(continuation::enable(id, now).is_err());
    assert_eq!(
        serde_json::to_value(for_mission(&confirmed.mission_id).unwrap().unwrap()).unwrap(),
        serde_json::to_value(bound).unwrap()
    );
    fs4::fs_std::FileExt::unlock(&lock).unwrap();
    let activated = continuation::enable(id, now).unwrap();
    assert_eq!(activated["status"], "active");
    assert_eq!(continuation::enable(id, now).unwrap(), activated);
    let effective = gate(&changed, now).unwrap().unwrap();
    assert_eq!(effective.continuation_id, id);
    assert_eq!(effective.occurrence_id, bound.occurrence_id);
    assert_eq!(effective.candidate_root, bound.candidate_root);
    assert_eq!(effective.deadline_at, Some(now + 1800));
    assert_eq!(
        store.get(&confirmed.mission_id).unwrap().status,
        crate::mission::MissionStatus::Waiting
    );
    let mut tampered = changed.clone();
    tampered.budget.as_mut().unwrap().max_rounds += 1;
    assert!(gate(&tampered, now).is_err());
    let after = record(&open().unwrap(), &bound.authorization.id)
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(&after).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    assert_eq!(
        serde_json::to_value(crate::scheduler::load().unwrap()).unwrap(),
        schedule_before
    );
    let mut bad = request;
    bad["expires_at"] = json!(now + 1799);
    assert!(continuation::request(&bad, now).is_err());
    #[cfg(windows)]
    if std::env::var("HIMIND_SCHEDULE_PREAUTH_NATIVE_EXECUTION").as_deref() == Ok("continuation") {
        suspend(&bound.authorization.id).unwrap();
        let schedule = crate::scheduler::load()
            .unwrap()
            .into_iter()
            .find(|s| s.id == bound.schedule_id)
            .unwrap();
        let mut disabled = crate::scheduler::schedule_json(&schedule);
        disabled["enabled"] = json!(false);
        crate::scheduler::set(&disabled, now as i64).unwrap();
        assert!(active(&bound.authorization, now).is_err());
        let resumed = store.control(&confirmed.mission_id, "resume").unwrap();
        native_v2_execute_and_check(
            store,
            &resumed,
            &effective,
            Path::new(&original.policy.source_root),
            "success",
        );
        let (failed, failed_review) = previous_failed.unwrap();
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        assert_eq!(ledger.get_run(&failed.run_id).unwrap().unwrap(), failed);
        assert_eq!(
            ledger.get_run(&failed_review.run_id).unwrap().unwrap(),
            failed_review
        );
        let current = store.get(&confirmed.mission_id).unwrap();
        assert!(current.tasks[0].attempt_run_id.contains("_change_"));
        assert!(current.tasks[0].verification_run_id.contains("_change_"));
        assert_eq!(
            store
                .snapshot(&confirmed.mission_id, 0)
                .unwrap()
                .events
                .iter()
                .filter(|e| e.event_type == "task_dispatched")
                .count(),
            2
        );
        assert_eq!(
            record(&open().unwrap(), &bound.authorization.id)
                .unwrap()
                .unwrap()
                .status,
            "needs_attention"
        );
        assert!(
            !crate::scheduler::load()
                .unwrap()
                .into_iter()
                .find(|s| s.id == bound.schedule_id)
                .unwrap()
                .enabled
        );
        return;
    }
    revoke(&bound.authorization.id).unwrap();
    assert_eq!(continuation::get(id, now).unwrap()["status"], "revoked");
    assert!(gate(&changed, now).is_err());
    assert!(continuation::enable(id, now).is_err());
}

#[cfg(windows)]
fn read_only_preauthorized_occurrences(
    source: &Path,
    roles: &[MissionRoleAssignment],
    template_plan: &MissionPlanProposal,
    budget: &MissionBudget,
    now: u64,
) {
    use crate::mission::schedule_authorization::{DIFF_CHECK, NATIVE_POLICY};

    let schedule_id = "read-only-plan";
    crate::scheduler::set(&json!({
        "id":schedule_id,"kind":"mission","target_id":"workspace","cron":"* * * * *",
        "input":{"project_id":"project","title":"定时只读检查","objective":"实现前检查文件并报告",
            "acceptance_criteria":["交付修复候选"],"approval_policy":"human_confirm",
            "execution_mode":"native_tools","permission_mode":"read_only",
            "result_notification":"personal_weixin","result_notification_route":{
                "instance_id":"weixin-fixture","generation":2,
                "revision":"cafebabe-cafe-4abe-8afe-000000000001"
            }}
    }), now as i64).unwrap();
    let initial = schedule(schedule_id).unwrap();
    let queued = scheduled_mission::enqueue_manual(
        &[initial],
        schedule_id,
        "read-only-template",
        now as i64,
    )
    .unwrap();
    let created = scheduled_mission::dispatch(queued).unwrap();
    let template_id = created["occurrence"]["mission_id"].as_str().unwrap();
    let store = MissionStore::open_default().unwrap();
    let assignment = MissionAssignmentInput {
        roles: roles.to_vec(),
        task_roles: vec![],
        applied_by: "fixture".into(),
        recommended: false,
    };
    store.assign_roles(template_id, &assignment).unwrap();
    crate::mission::draft_workspace::prepare(template_id, 0, "prepare-read-only-template").unwrap();
    let mut plan = template_plan.clone();
    plan.tasks[0].read_paths = vec![".".into()];
    plan.tasks[0].write_paths.clear();
    plan.tasks[0].required_checks = vec![DIFF_CHECK.into()];
    plan.budget = budget.clone();
    let proposed = store.propose_plan(template_id, &plan).unwrap();
    store
        .confirm_plan(
            template_id,
            &proposed.plan_sha256,
            &["fix".into()],
            &[],
            &[],
            &[],
            "fixture",
        )
        .unwrap();
    let manager = ApprovalManager::global();
    manager.update_profile("full_access", true).unwrap();
    let authorization: AuthorizationRecord = serde_json::from_value(request(&json!({
        "contract_version":NATIVE_POLICY,"schedule_id":schedule_id,"template_mission_id":template_id,
        "read_paths":["."],"write_paths":[],"max_tasks":1,"budget":budget,
        "expires_at":now+3600,"max_occurrences":2
    }), now).unwrap()).unwrap();
    assert_eq!(authorization.status, "active");
    assert!(!manager
        .list_pending()
        .iter()
        .any(|item| item.id == authorization.approval_id));
    enable(&authorization.reference.id, now).unwrap();
    let enabled = schedule(schedule_id).unwrap();
    manager.update_profile("balanced", false).unwrap();
    assert!(active(&authorization.reference, now).is_err());
    manager.update_profile("full_access", true).unwrap();
    assert!(active(&authorization.reference, now).is_ok());
    let mut completed_ids = Vec::new();
    for offset in [60, 120] {
        let due = now as i64 - now as i64 % 60 + offset;
        let queued = scheduled_mission::enqueue_automatic(&enabled, due, due).unwrap();
        let created = scheduled_mission::dispatch(queued.clone()).unwrap();
        let id = created["occurrence"]["mission_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let replay = scheduled_mission::dispatch(
            scheduled_mission::enqueue_automatic(&enabled, due, due).unwrap(),
        )
        .unwrap();
        assert_eq!(replay["occurrence"]["mission_id"], id);
        store.assign_roles(&id, &assignment).unwrap();
        let proposal = store.propose_plan(&id, &plan).unwrap();
        let mut bound = binding(&queued.id).unwrap().unwrap();
        bound.plan_sha256 = proposal.plan_sha256.clone();
        bound.phase = "admitted".into();
        save_binding(&bound).unwrap();
        let mission = store
            .confirm_scheduled_candidate_plan(
                &id,
                &proposal.plan_sha256,
                &authorization.reference.id,
            )
            .unwrap();
        let root = Path::new(&mission.workspace.root);
        let check =
            candidate::run_diff_check(root, std::time::Duration::from_secs(20), &|| Ok(false))
                .unwrap();
        assert_eq!(check.exit_code, 0);
        store
            .begin_task_attempt_in_workspace(
                &id,
                "fix",
                "fixture-read",
                Some(&mission.workspace.root),
            )
            .unwrap();
        store
            .await_task_verification(&id, "fix", "fixture-read", "review")
            .unwrap();
        store
            .begin_verification_attempt(&id, "fix", "fixture-review")
            .unwrap();
        let event = store.append_event(&id, "host_verification_checked", "fix", "fixture verification", json!({
            "passed":true,"plan_sha256":mission.plan_sha256,"implementation_run_id":"fixture-read",
            "verification_run_id":"fixture-review","checks":[check]
        })).unwrap();
        let completed = store
            .record_verification_result(
                &id,
                "fix",
                "fixture-read",
                "fixture-review",
                true,
                &[format!("mission-event:{}", event.event_id)],
                "",
            )
            .unwrap();
        let result =
            scheduled_mission::recover_completed_result(&store, &completed, &queued.id).unwrap();
        assert_eq!(result["occurrence_id"], queued.id);
        assert!(result.get("checkpoint").is_none());
        scheduled_mission::persist_terminal_result(&queued.id, &id, &result).unwrap();
        scheduled_mission::persist_terminal_result(&queued.id, &id, &result).unwrap();
        bound.phase = "read_only_ready".into();
        save_binding(&bound).unwrap();
        completed_ids.push(id);
    }
    assert_ne!(completed_ids[0], completed_ids[1]);
    scheduled_mission::reconcile_tracked().unwrap();
    scheduled_mission::reconcile_notices(now as i64).unwrap();
    let notices = scheduled_mission::weixin_notices("weixin-fixture", 2, 0).unwrap();
    assert_eq!(
        notices
            .iter()
            .filter_map(|(_, notice)| notice.as_ref())
            .count(),
        2
    );
    let projection = || {
        let db = rusqlite::Connection::open(
            crate::scheduler::store_path().with_file_name("schedule-occurrences.sqlite3"),
        )
        .unwrap();
        let mut statement = db
            .prepare(
                "SELECT id,result_json FROM scheduled_mission
             WHERE schedule_id=?1 AND trigger='automatic' AND status='completed'
             ORDER BY cursor",
            )
            .unwrap();
        statement
            .query_map([schedule_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let original = projection();
    assert_eq!(original.len(), 2);
    for (occurrence, raw) in &original {
        let result: Value = serde_json::from_str(raw).unwrap();
        let mission = result["mission_id"].as_str().unwrap();
        assert!(completed_ids.iter().any(|id| id == mission));
        let marker = &result["personal_weixin_notification"];
        assert_eq!(
            marker["notification_id"],
            format!("scheduled-mission:{occurrence}:read_only_ready")
        );
        assert_eq!(
            marker["result_sha256"],
            crate::scheduler::result_refs::published_digest(&result, occurrence, mission).unwrap()
        );
        assert!(result.get("terminal_notification_attempts").is_none());
    }
    scheduled_mission::reconcile_tracked().unwrap();
    scheduled_mission::reconcile_notices(now as i64).unwrap();
    assert_eq!(projection(), original);
    assert_eq!(
        scheduled_mission::weixin_notices("weixin-fixture", 2, 0)
            .unwrap()
            .len(),
        2
    );
    revoke(&authorization.reference.id).unwrap();
    assert!(scheduled_mission::weixin_notices("weixin-fixture", 2, 0)
        .unwrap()
        .iter()
        .all(|(_, notice)| notice.is_none()));
    assert_eq!(
        fs::read_to_string(source.join("src/file.txt")).unwrap(),
        "original dirty source\n"
    );
}

/// Real scheduler authorization and WorkflowRunner lifecycle with a synthetic
/// tools-capable process. This is deliberately not native-model acceptance.
#[cfg(windows)]
fn native_v2_execute_and_check(
    store: &MissionStore,
    confirmed: &crate::mission::MissionView,
    bound: &Binding,
    source: &Path,
    case: &str,
) {
    use crate::agent_core_contracts::{LocalRunStatus, RuntimeEventType};
    use crate::store::local_runs::LocalRunLedger;
    use sha2::{Digest, Sha256};

    let home = crate::store::paths::agent_home();
    let candidate = Path::new(&confirmed.workspace.root);
    let source_state = candidate::capture_source_state(source).unwrap();
    let fixture = crate::mission::draft_workspace::codex_candidate_cli_fixture(
        &home,
        candidate,
        &json!({"passed":true,"summary":"synthetic native tools implementation","evidence":[]}),
    );
    // Dispatch revalidates assignments through app-server on this same CLI.
    fs::write(
        fixture.join("model-list-response.json"),
        serde_json::to_vec(&json!({
            "id":2,
            "result":{"data":[{"model":"fixture","displayName":"Native fixture","hidden":false,"isDefault":true}],"nextCursor":null},
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        fixture.join("native-tools-fixture"),
        b"native execution test",
    )
    .unwrap();
    std::env::set_var(
        "HIMIND_CODEX_EXECUTABLE",
        fixture.join("candidate-provenance-cli.exe"),
    );
    let calls = || {
        fs::read_to_string(fixture.join("calls.txt"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mut options = crate::Options::from_env();
    options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
    let gateway = crate::capability::service::CapabilityGateway::new(
        options.clone(),
        std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::types::LocalWorkerStatus::default(),
        )),
    );

    struct ResetHook;
    impl Drop for ResetHook {
        fn drop(&mut self) {
            crate::workflow::BEFORE_NATIVE_RESULT_ACCEPT.with(|hook| *hook.borrow_mut() = None);
        }
    }
    let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if case != "success" {
        let observed = fired.clone();
        let case = case.to_string();
        let mission_id = confirmed.mission_id.clone();
        let authorization_id = bound.authorization.id.clone();
        let candidate = confirmed.workspace.root.clone();
        let source = source.to_path_buf();
        crate::workflow::BEFORE_NATIVE_RESULT_ACCEPT.with(|hook| {
            assert!(hook.borrow().is_none());
            *hook.borrow_mut() = Some(Box::new(move || {
                match case.as_str() {
                    "revoke" => {
                        revoke(&authorization_id).unwrap();
                    }
                    "lease" => {
                        let leases = crate::workspace_lease::list(
                            &json!({"workspace_root":candidate}),
                        )
                        .unwrap();
                        let lease = leases["leases"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|lease| lease["runtime_managed"] == true)
                            .unwrap();
                        assert_eq!(
                            crate::workspace_lease::release(
                                &json!({"lease_id":lease["lease_id"]}),
                            )
                            .unwrap()["pending_runtime_drain"],
                            true
                        );
                    }
                    "pause" | "waiting" => {
                        MissionStore::open_default()
                            .unwrap()
                            .control(&mission_id, "pause")
                            .unwrap();
                    }
                    "claim" => {
                        let connection = rusqlite::Connection::open(
                            crate::store::paths::agent_home().join("mission-runs.sqlite3"),
                        )
                        .unwrap();
                        assert_eq!(
                            connection
                                .execute(
                                    "UPDATE mission_workspace_claims SET execution_root=?2 WHERE mission_id=?1 AND task_id='fix'",
                                    params![mission_id, source.to_str().unwrap()],
                                )
                                .unwrap(),
                            1
                        );
                    }
                    _ => panic!("unknown native execution case"),
                }
                observed.store(true, std::sync::atomic::Ordering::Release);
            }));
        });
    }
    let reset = ResetHook;
    let result =
        crate::app::mission_dispatch::dispatch_next(&gateway, &options, &confirmed.mission_id);
    drop(reset);
    let run_id = format!(
        "workflow_run_{}",
        store
            .implementation_request_id(&confirmed.mission_id, "fix")
            .unwrap()
    );
    let ledger = LocalRunLedger::open_default().unwrap();
    let run = ledger.get_run(&run_id).unwrap().unwrap_or_else(|| {
        panic!("dispatch did not create the expected LocalRun {run_id}: {result:?}")
    });
    assert_eq!(run.steps[0].attempt, 1);
    assert!(ledger
        .mission_proposal_readback(&run_id, "fix", 1)
        .unwrap()
        .is_none());
    assert_eq!(
        fs::read_to_string(candidate.join("tracked.txt")).unwrap(),
        "native fixture implementation\n"
    );
    assert_eq!(
        fs::read_to_string(candidate.join("native-created.mjs")).unwrap_or_else(|error| {
            panic!(
                "{case}: missing native fixture output: {error}; LocalRun error={}; dispatch={result:?}",
                run.error
            )
        }),
        "export const nativeFixture = true;\n"
    );
    assert_eq!(
        candidate::capture_source_state(source).unwrap(),
        source_state
    );
    assert!(!source.join("native-created.mjs").exists());
    let args = fs::read_to_string(fixture.join("native-args.txt")).unwrap();
    assert!(args.contains("-s\ndanger-full-access\n"), "{args}");
    assert!(args.contains("-a\nnever\n"), "{args}");
    assert!(!args.contains("--strict-config"), "{args}");
    assert!(!args.contains("mcp_servers"), "{args}");
    assert_eq!(
        calls().iter().filter(|call| *call == "native-exec").count(),
        1
    );

    if !matches!(case, "success" | "pause") {
        assert!(fired.load(std::sync::atomic::Ordering::Acquire));
        assert_ne!(
            run.status,
            LocalRunStatus::Succeeded,
            "{case}: {result:?}; {run:?}"
        );
        assert!(!ledger.list_events(&run_id).unwrap().iter().any(|event| {
            event.event_type == RuntimeEventType::ToolCompleted
                && event.payload["runtime_attempt"] == 1
        }));
        // Neither a stale final report nor another dispatch can invent a new
        // implementation attempt after its original authority was withdrawn.
        let before = calls();
        let _ =
            crate::app::mission_dispatch::dispatch_next(&gateway, &options, &confirmed.mission_id);
        let after = calls();
        assert!(after.starts_with(&before));
        assert!(
            after[before.len()..]
                .iter()
                .all(|call| matches!(call.as_str(), "version" | "model/list")),
            "{case}: failed authority must not resend; observed {after:?} after {before:?}"
        );
        assert_eq!(ledger.get_run(&run_id).unwrap().unwrap(), run);
        assert!(candidate::write_result(bound).is_err());
        return;
    }

    let result = result.unwrap();
    assert_eq!(result["run_status"], "succeeded", "{result}");
    assert_eq!(result["verification_pending"], true, "{result}");
    assert_eq!(run.status, LocalRunStatus::Succeeded);
    let mut current = store.get(&confirmed.mission_id).unwrap();
    if case == "pause" {
        assert!(fired.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(current.status, crate::mission::MissionStatus::Waiting);
        assert_eq!(
            current.effective_wait.as_ref().unwrap().reason,
            "manual_pause"
        );
        let paused_task = current
            .tasks
            .iter()
            .find(|task| task.spec.id == "fix")
            .unwrap();
        assert_eq!(
            paused_task.status,
            crate::mission::TaskStatus::AwaitingVerification
        );
        let original_attempt = paused_task.attempt_run_id.clone();
        let calls_before_pause_dispatch = calls();
        let deferred =
            crate::app::mission_dispatch::dispatch_next(&gateway, &options, &confirmed.mission_id)
                .unwrap();
        assert_eq!(deferred["dispatched"], false, "{deferred}");
        assert_eq!(calls(), calls_before_pause_dispatch);
        assert_eq!(ledger.list_runs(10).unwrap().len(), 1);
        assert_eq!(
            calls()
                .iter()
                .filter(|call| *call == "native-review")
                .count(),
            0
        );
        current = store.control(&confirmed.mission_id, "resume").unwrap();
        assert_eq!(current.status, crate::mission::MissionStatus::Active);
        assert_eq!(current.tasks[0].attempt_run_id, original_attempt);
        assert_eq!(
            current.tasks[0].status,
            crate::mission::TaskStatus::AwaitingVerification
        );
        assert!(current.tasks[0].verification_run_id.is_empty());
    }
    let task = current
        .tasks
        .iter()
        .find(|task| task.spec.id == "fix")
        .unwrap();
    store
        .require_native_candidate_claim_authority(
            &current,
            task,
            &current.workspace.root,
            &bound.occurrence_id,
        )
        .unwrap();
    assert!(store
        .require_native_candidate_claim_authority(
            &current,
            task,
            source.to_str().unwrap(),
            &bound.occurrence_id
        )
        .is_err());
    assert!(store
        .require_native_candidate_claim_authority(
            &current,
            task,
            &current.workspace.root,
            "other-occurrence"
        )
        .is_err());
    let mut wrong_task = task.clone();
    wrong_task.attempt_run_id = "unrelated-run".into();
    assert!(store
        .require_native_candidate_claim_authority(
            &current,
            &wrong_task,
            &current.workspace.root,
            &bound.occurrence_id
        )
        .is_err());
    let identity = crate::mission::scoped_candidate_identity(
        candidate,
        task.spec.read_paths.iter().chain(&task.spec.write_paths),
    )
    .unwrap();
    // Both actual commands are silent on success. The persisted host event is
    // still checked below; this fixture cannot replace host command evidence.
    let output_digest = format!("{:x}", Sha256::digest(b"\n"));
    let checks = task.spec.required_checks.iter().map(|command| json!({
        "command":command,"exit_code":0,"detail":format!("source=host; output_sha256={output_digest}"),
    })).collect::<Vec<_>>();
    fs::write(
        fixture.join("verify-final.json"),
        serde_json::to_vec(&json!({
            "passed":true,"verified_task_ids":["fix"],"plan_sha256":current.plan_sha256,
        "candidate":{
            "candidate_id":identity["candidate"]["candidate_id"],
            "commit_sha":identity["candidate"]["commit_sha"],
            "tree_digest":identity["candidate"]["tree_digest"],
            "status_digest":identity["candidate"]["status_digest"],
        },"checks":checks,"reasons":[],
        }))
        .unwrap(),
    )
    .unwrap();
    let verified =
        crate::app::mission_dispatch::dispatch_next(&gateway, &options, &confirmed.mission_id)
            .unwrap();
    assert_eq!(verified["passed"], true, "{verified}");
    assert_eq!(verified["verification"], true, "{verified}");
    let final_state = store.get(&confirmed.mission_id).unwrap();
    assert_eq!(
        final_state.status,
        crate::mission::MissionStatus::Completed,
        "{verified}"
    );
    let snapshot = store.snapshot(&confirmed.mission_id, 0).unwrap();
    let evidence = snapshot
        .events
        .iter()
        .find(|event| event.event_type == "host_verification_checked")
        .unwrap();
    assert_eq!(evidence.payload["passed"], true);
    let actual_checks = evidence.payload["checks"].as_array().unwrap();
    assert_eq!(actual_checks.len(), task.spec.required_checks.len());
    for command in &task.spec.required_checks {
        assert!(
            actual_checks
                .iter()
                .any(|check| check["command"] == *command
                    && check["exit_code"] == 0
                    && check["output_sha256"] == output_digest),
            "missing actual functional check: {evidence:?}"
        );
    }
    let preparation = store
        .scheduled_completion_preparation(&confirmed.mission_id)
        .unwrap()
        .expect("verified native Mission must freeze its result");
    let checkpoint = &preparation["checkpoint"];
    assert_eq!(checkpoint["project_id"], "project");
    assert_eq!(checkpoint["target_id"], "workspace");
    let diff = &checkpoint["artifacts"][0];
    assert_eq!(diff["schema_version"], "scheduled_mission_diff.v1");
    assert_eq!(diff["mission_id"], confirmed.mission_id);
    assert_eq!(diff["occurrence_id"], bound.occurrence_id);
    assert_eq!(diff["checkpoint_id"], checkpoint["checkpoint_id"]);
    assert_eq!(
        diff["changed_paths"],
        json!(["native-created.mjs", "tracked.txt"])
    );
    let patch = fs::read(diff["uri"].as_str().unwrap()).unwrap();
    assert!(!patch.is_empty());
    assert_eq!(diff["size_bytes"], patch.len());
    assert_eq!(diff["sha256"], format!("{:x}", Sha256::digest(&patch)));
    let patch = std::str::from_utf8(&patch).unwrap();
    assert!(patch.contains("+native fixture implementation"));
    assert!(patch.contains("+export const nativeFixture = true;"));
    let occurrence = scheduled_mission::latest(&bound.schedule_id)
        .unwrap()
        .unwrap();
    assert_eq!(occurrence.id, bound.occurrence_id);
    assert_eq!(occurrence.mission_id, confirmed.mission_id);
    let occurrence_result = occurrence.result.unwrap();
    let canonical = &occurrence_result["scheduled_result"];
    assert_eq!(canonical["schema_version"], "scheduled_mission_result.v1");
    assert_eq!(
        canonical["checkpoint"]["checkpoint_id"],
        checkpoint["checkpoint_id"]
    );
    assert!(canonical["artifacts"].as_array().unwrap().contains(diff));
    let published = candidate::write_result(bound).unwrap();
    assert_eq!(candidate::write_result(bound).unwrap(), published);
    let archived: serde_json::Value =
        serde_json::from_slice(&fs::read(&published).unwrap()).unwrap();
    assert_eq!(
        archived["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|change| change["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["native-created.mjs", "tracked.txt"]
    );
    assert!(
        !fs::read_to_string(archived["patch_path"].as_str().unwrap())
            .unwrap()
            .contains(".himind/checkpoints/")
    );
    let gateway = crate::capability::service::CapabilityGateway::new(
        options.clone(),
        std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::types::LocalWorkerStatus::default(),
        )),
    );
    crate::scheduler::mission_runner::run_one(&gateway, &bound.occurrence_id).unwrap();
    assert_eq!(
        binding(&bound.occurrence_id).unwrap().unwrap().phase,
        "candidate_ready"
    );
    assert_eq!(
        authority_for_binding(bound, crate::scheduler::now_epoch() as u64)
            .unwrap()
            .status,
        if bound.continuation_id.is_empty() {
            "active"
        } else {
            "needs_attention"
        }
    );
    let before = calls();
    let repeated =
        crate::app::mission_dispatch::dispatch_next(&gateway, &options, &confirmed.mission_id)
            .unwrap();
    assert_eq!(repeated["dispatched"], false, "{repeated}");
    assert_eq!(calls(), before);
    assert_eq!(
        before.iter().filter(|call| *call == "native-exec").count(),
        1
    );
    assert_eq!(
        before
            .iter()
            .filter(|call| *call == "native-review")
            .count(),
        1
    );
    assert!(!before
        .iter()
        .any(|call| call == "exec" || call == "config/read" || call == "debug/models"));
    assert_eq!(ledger.get_run(&run_id).unwrap().unwrap(), run);
    assert_eq!(
        candidate::capture_source_state(source).unwrap(),
        source_state
    );
    verify_source_unchanged(bound).unwrap();
}
