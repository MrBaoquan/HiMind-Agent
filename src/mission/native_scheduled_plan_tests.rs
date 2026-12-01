use super::*;
use serde_json::json;

fn native() -> (super::super::MissionWorkspace, MissionPlanProposal) {
    let workspace = serde_json::from_value(json!({
        "root":"C:/native-fixture", "execution_mode":"native_tools",
        "permission_mode":"full_access", "read_scope":["."], "write_scope":["."]
    }))
    .unwrap();
    let proposal = serde_json::from_value(json!({
        "summary":"Implement line counting using native tools",
        "tasks":[{"id":"implement","title":"Implement","objective":"Create modules and run tests",
            "read_paths":["."],"write_paths":["."],
            "acceptance_criteria":["UTF-8 stdin line counting is correct"],
            "required_checks":["node --test test/count-lines.test.mjs","git diff --check"],
            "execution":{"executor":"personal.codex","model":"cli:codex:gpt-6.1-sol","role_id":"implementer"}}],
        "required_acceptance":["Functional tests pass"],
        "budget":{"max_rounds":3,"max_minutes":15,"max_repair_attempts":1}
    })).unwrap();
    (workspace, proposal)
}

#[test]
fn native_scheduled_plan_accepts_workspace_scope_full_access_and_bounded_repairs() {
    let (mut workspace, plan) = native();
    validate_native_scheduled_plan(&workspace, &plan).unwrap();
    workspace.permission_mode = "workspace_write".into();
    validate_native_scheduled_plan(&workspace, &plan).unwrap();
}

#[test]
fn native_read_only_plan_rejects_writes_repairs_and_project_commands() {
    let (mut workspace, mut plan) = native();
    workspace.permission_mode = "read_only".into();
    workspace.write_scope.clear();
    plan.tasks[0].required_checks = vec![super::super::completion::READ_ONLY_CHECK.into()];
    assert!(validate_native_scheduled_plan(&workspace, &plan).is_err());
    plan.tasks[0].write_paths.clear();
    validate_native_scheduled_plan(&workspace, &plan).unwrap();
    let provider = crate::mission::native_runtime::Provider::Codex;
    let native_access = |risk| provider.permissions("native_tools", "read_only", "", false, risk);
    assert_eq!(
        native_access(true).unwrap(),
        Some(crate::runtime::deepseek_harness::WorkflowAccess::Read),
    );
    assert!(native_access(false).is_err());
    plan.tasks[0]
        .required_checks
        .insert(0, "node check.js".into());
    assert!(validate_native_scheduled_plan(&workspace, &plan).is_err());
}

#[test]
fn native_scheduled_plan_refuses_legacy_inference_unsupported_executor_and_diff_only() {
    let (workspace, plan) = native();
    let mut wrong = workspace.clone();
    wrong.execution_mode.clear();
    assert!(validate_native_scheduled_plan(&wrong, &plan).is_err());
    wrong = workspace.clone();
    wrong.permission_mode.clear();
    assert!(validate_native_scheduled_plan(&wrong, &plan).is_err());
    let mut wrong_plan = plan.clone();
    wrong_plan.tasks[0].execution.executor = "acp.opencode".into();
    assert!(validate_native_scheduled_plan(&workspace, &wrong_plan).is_err());
    wrong_plan = plan;
    wrong_plan.tasks[0].required_checks = vec!["git diff --check".into()];
    assert!(validate_native_scheduled_plan(&workspace, &wrong_plan).is_err());
}

#[test]
fn native_scheduled_plan_preserves_module_scope_without_per_file_allowlists() {
    let (mut workspace, mut plan) = native();
    workspace.read_scope = vec!["src".into(), "test".into()];
    workspace.write_scope = vec!["src".into()];
    plan.tasks[0].read_paths = vec!["src".into(), "test".into()];
    plan.tasks[0].write_paths = vec!["src".into()];
    validate_native_scheduled_plan(&workspace, &plan).unwrap();
    for outside in [
        "test/new.test.mjs",
        "src-other/new.mjs",
        "src/../other.mjs",
        "C:/outside/file",
    ] {
        let mut wrong = plan.clone();
        wrong.tasks[0].write_paths = vec![outside.into()];
        assert!(
            validate_native_scheduled_plan(&workspace, &wrong).is_err(),
            "{outside}"
        );
    }
    workspace.write_scope = vec!["src/..".into()];
    assert!(validate_native_scheduled_plan(&workspace, &plan).is_err());
}

#[test]
fn native_scheduled_plan_rejects_diff_only_argv_variations() {
    let (workspace, plan) = native();
    for command in [
        "git  diff --check",
        "git diff --check --color=never",
        "\"git\" \"diff\" \"--check\"",
    ] {
        let mut wrong = plan.clone();
        wrong.tasks[0].required_checks = vec![command.into()];
        assert!(
            validate_native_scheduled_plan(&workspace, &wrong).is_err(),
            "{command}"
        );
    }
    let mut wrong = plan;
    wrong.tasks[0].required_checks.push("pwsh test.ps1".into());
    assert!(validate_native_scheduled_plan(&workspace, &wrong).is_err());
}

fn providers() -> [(&'static str, &'static str); 3] {
    [
        ("personal.codex", "cli:codex:gpt-6.1-sol"),
        ("acp.claude", "acp:claude:fixture-model"),
        ("acp.opencode", "acp:opencode:fixture-model"),
    ]
}

#[test]
fn native_scheduled_provider_checks_pin_and_permission_before_admission() {
    let (workspace, _) = native();
    for (executor, model) in providers() {
        for review in [false, true] {
            validate_native_scheduled_executor(&workspace, executor, model, "", review).unwrap();
            for (other_executor, other_model) in providers() {
                if other_executor != executor {
                    assert!(
                        validate_native_scheduled_executor(
                            &workspace,
                            executor,
                            other_model,
                            "",
                            review
                        )
                        .is_err(),
                        "a model from {other_executor} cannot reach {executor} admission"
                    );
                }
            }
            for invalid in ["", "auto", "himind:fixture", "cli:codex:", "acp:claude:"] {
                assert!(
                    validate_native_scheduled_executor(&workspace, executor, invalid, "", review)
                        .is_err(),
                    "{executor}/{invalid}/{review}"
                );
            }
            for invalid in [format!(" {model}"), format!("{model} ")] {
                assert!(validate_native_scheduled_executor(
                    &workspace, executor, &invalid, "", review
                )
                .is_err());
            }
            assert!(validate_native_scheduled_executor(
                &workspace, executor, model, "override", review
            )
            .is_err());
            let mut sandbox = workspace.clone();
            sandbox.permission_mode = "workspace_write".into();
            let result = validate_native_scheduled_executor(&sandbox, executor, model, "", review);
            if executor == "personal.codex" {
                result.unwrap();
            } else {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("WORKSPACE_SANDBOX_UNAVAILABLE"));
            }
            let mut read_only = workspace.clone();
            read_only.permission_mode = "read_only".into();
            read_only.write_scope.clear();
            validate_native_scheduled_executor(&read_only, executor, model, "", review).unwrap();
            for mode in ["", "read_only", "full_access ", "unknown"] {
                let mut unsupported = workspace.clone();
                unsupported.permission_mode = mode.into();
                assert!(validate_native_scheduled_executor(
                    &unsupported,
                    executor,
                    model,
                    "",
                    review
                )
                .is_err());
            }
        }
    }
    for executor in ["", "auto", "personal.claude", "acp.other", "acp.claude "] {
        assert!(validate_native_scheduled_executor(
            &workspace,
            executor,
            "acp:claude:fixture-model",
            "",
            false
        )
        .is_err());
    }
}

#[test]
fn native_scheduled_plan_uses_actual_provider_admission_and_adapter_permission() {
    let (workspace, plan) = native();
    for (executor, model) in providers().into_iter().skip(1) {
        let mut proposal = plan.clone();
        proposal.tasks[0].execution.executor = executor.into();
        proposal.tasks[0].execution.model = model.into();
        validate_native_scheduled_plan(&workspace, &proposal).unwrap();
        let mut sandbox = workspace.clone();
        sandbox.permission_mode = "workspace_write".into();
        assert!(validate_native_scheduled_plan(&sandbox, &proposal)
            .unwrap_err()
            .to_string()
            .contains("WORKSPACE_SANDBOX_UNAVAILABLE"));
        proposal.tasks[0].write_paths = vec!["../outside".into()];
        assert!(
            validate_native_scheduled_plan(&workspace, &proposal).is_err(),
            "scope validation must still precede provider admission"
        );
    }
}

fn scheduled_reviewer(executor: &str, model: &str) -> MissionView {
    let (workspace, _) = native();
    serde_json::from_value(json!({
        "schema_version":"mission.v1", "mission_id":"native-entry-fixture",
        "title":"Scheduled entry", "objective":"Implement and test", "status":"planned",
        "workspace":workspace,"acceptance_criteria":["Functional behavior passes"],
        "plan_revision":0,"plan_sha256":"","plan_summary":"","required_acceptance":[],
        "budget":null,"confirmation":null,"tasks":[],"created_at":"fixture","updated_at":"fixture",
        "handoff":{"idempotency_key":"native-entry-fixture","source_client":"scheduler",
            "source_reference":"native-entry-fixture","request_sha256":"0".repeat(64),"received_at":"fixture"},
        "assignment":{"roles":[{"role_id":"reviewer","executor":executor,"model":model}],
            "applied_by":"fixture","applied_at":"fixture"}
    }))
    .unwrap()
}

#[test]
fn native_scheduled_reviewer_uses_gate_while_legacy_keeps_codex_contract() {
    for (executor, model) in providers() {
        let mut mission = scheduled_reviewer(executor, model);
        assert_eq!(human_scheduled_reviewer(&mission).unwrap().model, model);
        mission.workspace.permission_mode = "workspace_write".into();
        if executor != "personal.codex" {
            assert!(human_scheduled_reviewer(&mission)
                .unwrap_err()
                .to_string()
                .contains("WORKSPACE_SANDBOX_UNAVAILABLE"));
        }
        mission.workspace.execution_mode.clear();
        if executor == "personal.codex" {
            assert_eq!(human_scheduled_reviewer(&mission).unwrap().model, model);
        } else {
            assert_eq!(
                human_scheduled_reviewer(&mission).unwrap_err().to_string(),
                "scheduled Mission requires a pinned Codex reviewer"
            );
        }
    }
    let mut mission = scheduled_reviewer("personal.codex", "cli:codex:gpt-6.1-sol");
    let roles = &mut mission.assignment.as_mut().unwrap().roles;
    roles.push(roles[0].clone());
    assert!(human_scheduled_reviewer(&mission)
        .unwrap_err()
        .to_string()
        .contains("reviewer is ambiguous"));
    mission.assignment.as_mut().unwrap().roles.clear();
    assert!(human_scheduled_reviewer(&mission).is_err());
}

#[test]
fn native_scheduled_plan_hash_still_requires_original_prepared_workspace() {
    let root = std::env::temp_dir().join(format!("native-entry-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let store = MissionStore::new(root.join(MISSION_DB_FILE));
    let connection = store.connection().unwrap();
    let (_, plan) = native();
    for (executor, model) in providers() {
        let mut mission = scheduled_reviewer(executor, model);
        let mut proposal = plan.clone();
        proposal.tasks[0].execution.executor = executor.into();
        proposal.tasks[0].execution.model = model.into();
        assert_eq!(
            plan_hash_with_prepared_workspace_on(&connection, &mission, &proposal)
                .unwrap_err()
                .to_string(),
            "prepare the scheduled Mission's independent workspace before proposing a plan"
        );
        mission.handoff = None;
        assert_eq!(
            plan_hash_with_prepared_workspace_on(&connection, &mission, &proposal).unwrap(),
            plan_hash(
                &mission.mission_id,
                &mission.workspace,
                &mission.acceptance_criteria,
                &proposal
            )
            .unwrap()
        );
    }
    let events: i64 = connection
        .query_row("SELECT COUNT(*) FROM mission_events", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        events, 0,
        "rejected plan validation must not insert authority"
    );
}
