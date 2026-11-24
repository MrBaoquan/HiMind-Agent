use super::*;
use crate::mission::{
    ExecutionBinding, MissionAssignmentInput, MissionPlanProposal, MissionRoleAssignment,
    MissionTaskSpec,
};
use crate::scheduler::{candidate, scheduled_mission};
use std::fs;
use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let result = Command::new("git")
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

// Exercise the public save boundary with an invalid authorization. Only the
// unchanged saved plan may be paused; a failed edit must not touch the store.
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
    crate::scheduler::set(&json!({"id":"preauth-plan","kind":"mission","target_id":"workspace","cron":"0 8 * * *","input":{"project_id":"project","title":"代码候选","objective":"实现软件修复","acceptance_criteria":["交付修复候选"],"approval_policy":"human_confirm"}}),now as i64).unwrap();
    let current = crate::scheduler::load().unwrap().remove(0);
    let occurrence =
        scheduled_mission::enqueue_manual(&[current.clone()], &current.id, "template", now as i64)
            .unwrap();
    let created = scheduled_mission::dispatch(occurrence).unwrap();
    let template_id = created["occurrence"]["mission_id"].as_str().unwrap();
    let store = MissionStore::open_default().unwrap();
    let recommendation = crate::mission::team::recommend_team(
        "实现软件修复",
        &crate::expert::list_team_candidates().unwrap(),
    );
    let roles = recommendation
        .roles
        .iter()
        .map(|role| MissionRoleAssignment {
            expert: Some(role.expert.clone()),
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
    let proposed = store.propose_plan(template_id, &plan).unwrap();
    assert_eq!(
        store.proposed_plan(template_id).unwrap(),
        Some(plan.clone())
    );
    store
        .confirm_plan(
            template_id,
            &proposed.plan_sha256,
            &["fix".into()],
            &["src".into()],
            &[],
            &[],
            "fixture-person",
        )
        .unwrap();
    let request_input = json!({"schedule_id":current.id,"template_mission_id":template_id,"read_paths":["."],"write_paths":["src"],"max_tasks":2,"budget":budget,"expires_at":now+3600,"max_occurrences":2});
    let manager = ApprovalManager::global();
    manager.update_profile("full_access", true).unwrap();
    let pending: AuthorizationRecord =
        serde_json::from_value(request(&request_input, now).unwrap()).unwrap();
    assert_eq!(pending.status, "awaiting_approval");
    assert!(enable(&pending.reference.id, now).is_err());
    assert!(active(&pending.reference, now).is_err());
    let repeated: AuthorizationRecord =
        serde_json::from_value(request(&request_input, now).unwrap()).unwrap();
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
    enable(&pending.reference.id, now).unwrap();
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
    crate::scheduler::set(&crate::scheduler::schedule_json(&enabled), now as i64).unwrap();
    assert_invalid_authorization_can_only_pause(&enabled, pending.policy.expires_at);
    assert!(active(&pending.reference, pending.policy.expires_at).is_err());
    crate::scheduler::set(&crate::scheduler::schedule_json(&enabled), now as i64).unwrap();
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
    let conflict = scheduled_mission::enqueue_manual(
        &[current.clone()],
        &current.id,
        "manual-source-conflict",
        now as i64,
    )
    .unwrap();
    let skipped = scheduled_mission::dispatch(conflict).unwrap();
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
    let occurrence =
        scheduled_mission::enqueue_manual(&[current.clone()], &current.id, "candidate", now as i64)
            .unwrap();
    let created = scheduled_mission::dispatch(occurrence).unwrap();
    let mission_id = created["occurrence"]["mission_id"]
        .as_str()
        .unwrap_or_else(|| panic!("candidate dispatch: {created}"));
    let mut bound = for_mission(mission_id).unwrap().unwrap();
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
    let overlap = scheduled_mission::enqueue_manual(
        &[current.clone()],
        &current.id,
        "same-plan-overlap",
        now as i64,
    )
    .unwrap();
    let skipped = scheduled_mission::dispatch(overlap).unwrap();
    assert_eq!(skipped["occurrence"]["status"], "skipped");
    assert_eq!(active(&pending.reference, now).unwrap().used_occurrences, 1);
    crate::scheduler::set(&json!({"id":"other-plan","kind":"mission","target_id":"workspace","cron":"0 9 * * *","input":{"project_id":"project","title":"另一计划","objective":"实现软件修复","acceptance_criteria":["交付修复候选"],"approval_policy":"human_confirm"}}),now as i64).unwrap();
    let other = crate::scheduler::load()
        .unwrap()
        .into_iter()
        .find(|item| item.id == "other-plan")
        .unwrap();
    let template = scheduled_mission::enqueue_manual(
        &[other.clone()],
        &other.id,
        "other-template",
        now as i64,
    )
    .unwrap();
    let template = scheduled_mission::dispatch(template).unwrap();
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
    let other_proposed = store.propose_plan(other_template_id, &plan).unwrap();
    store
        .confirm_plan(
            other_template_id,
            &other_proposed.plan_sha256,
            &["fix".into()],
            &["src".into()],
            &[],
            &[],
            "fixture-person",
        )
        .unwrap();
    let mut other_request = request_input.clone();
    other_request["schedule_id"] = json!(other.id);
    other_request["template_mission_id"] = json!(other_template_id);
    let other_authorization: AuthorizationRecord =
        serde_json::from_value(request(&other_request, now).unwrap()).unwrap();
    manager
        .respond(&other_authorization.approval_id, true)
        .unwrap();
    get(&other_authorization.reference.id, now).unwrap();
    enable(&other_authorization.reference.id, now).unwrap();
    let other = crate::scheduler::load()
        .unwrap()
        .into_iter()
        .find(|item| item.id == "other-plan")
        .unwrap();
    let overlap = scheduled_mission::enqueue_manual(
        &[other.clone()],
        &other.id,
        "cross-plan-overlap",
        now as i64,
    )
    .unwrap();
    let skipped = scheduled_mission::dispatch(overlap).unwrap();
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
    let raced = scheduled_mission::enqueue_manual(
        &[other.clone()],
        &other.id,
        "source-after-reserve",
        now as i64,
    )
    .unwrap();
    let skipped = scheduled_mission::dispatch(raced).unwrap();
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
        "command preflight failed (exit=61)",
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
            "exec-help-rejected-by-fixture",
        ]
        .contains(&method.as_str())
    }));
    let expected = store.get(mission_id).unwrap();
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
