use super::*;
use serde_json::json;

fn model(provider: Provider) -> &'static str {
    match provider {
        Provider::Codex => "cli:codex:fixture-model",
        Provider::Claude => "acp:claude:fixture-model",
        Provider::OpenCode => "acp:opencode:fixture-model",
        Provider::Harness => r#"acp:deepseek-harness:["fixture-route","fixture-model"]"#,
    }
}

#[test]
fn native_acp_model_receipt_requires_the_exact_confirmed_adapter_model() {
    for provider in [Provider::Claude, Provider::OpenCode] {
        for alias in [
            model(provider).to_owned(),
            format!("acp:{}:fixture-model", provider.id()),
        ] {
            require_acp_model_receipt(provider, Some(&alias), "fixture-model").unwrap();
            for reported in [
                "",
                "fixture-model-other",
                " fixture-model",
                "fixture-model ",
                &alias,
            ] {
                assert!(require_acp_model_receipt(provider, Some(&alias), reported).is_err());
            }
        }
        assert!(require_acp_model_receipt(provider, None, "fixture-model").is_err());
        for other in [
            Provider::Codex,
            Provider::Claude,
            Provider::OpenCode,
            Provider::Harness,
        ] {
            if other != provider {
                assert!(
                    require_acp_model_receipt(provider, Some(model(other)), "fixture-model")
                        .is_err()
                );
            }
        }
    }
    assert!(require_acp_model_receipt(
        Provider::Codex,
        Some(model(Provider::Codex)),
        "fixture-model"
    )
    .is_err());
}

fn fixture(provider: Provider, review: bool) -> (MissionView, WorkflowPackage, Value) {
    let task = json!({
        "spec":{"id":"task","title":"fixture","write_paths":["."],
            "execution":{"executor":provider.id(),"model":model(provider),"role_id":"implementer"}},
        "status":if review {"awaiting_verification"} else {"running"},
        "attempt_run_id":"original-implementation", "verification_run_id":"original-verification",
        "verification_passed":null,"evidence_refs":[]
    });
    let mission: MissionView = serde_json::from_value(json!({
        "schema_version":"mission.v1","mission_id":"fixture","title":"fixture","objective":"fixture",
        "status":"active","workspace":{"root":"unused","execution_mode":"native_tools","permission_mode":"full_access"},
        "acceptance_criteria":[],"plan_revision":1,"plan_sha256":"original-plan","plan_summary":"fixture",
        "required_acceptance":[],"budget":null,
        "confirmation":{"plan_sha256":"original-plan","selected_task_ids":["task"],"approved_paths":["."],
            "confirmed_by":"fixture","confirmed_at":"2026-11-25T00:00:00Z"},
        "assignment":{"roles":[{"role_id":"reviewer","executor":provider.id(),"model":model(provider)}],
            "applied_by":"fixture","applied_at":"2026-11-25T00:00:00Z"},
        "tasks":[task],"created_at":"fixture","updated_at":"fixture"
    })).unwrap();
    let id = if review {
        "com.himind.mission.verify.fixture"
    } else {
        "com.himind.mission.fixture"
    };
    let package = serde_json::from_value(json!({
        "schema_version":"workflow_package.v1","id":id,"version":"1.0.0","name":"fixture",
        "description":"synthetic identity validation, no transport","min_agent_version":"0.3.90",
        "supported_runtimes":[provider.id()],"roles":{},
        "steps":[{"id":if review {"VERIFY"} else {"task"},"title":"fixture","kind":"runtime",
            "role_id":if review {"verifier"} else {"implementer"},
            "risk_level":if review {"read_only"} else {"local_write"},"execution_mode":"long_running",
            "runtime":{"provider":provider.id(),"model":model(provider),"prompt":"never sent"}}],
        "artifacts":[],"ui":{"mode":"standard"}
    })).unwrap();
    let input = json!({"mission_id":"fixture","task_id":"task",
        "workflow_context":{"run":{"run_id":if review {"original-verification"} else {"original-implementation"}}},
        "implementation_run_id":"original-implementation","expected_plan_sha256":"original-plan"});
    (mission, package, input)
}

fn check(
    mission: &MissionView,
    package: &WorkflowPackage,
    input: &Value,
) -> Result<(), Box<dyn Error>> {
    let runtime = package.steps[0].runtime.as_ref().unwrap();
    check_task(
        package,
        &package.steps[0],
        input,
        mission,
        &mission.tasks[0],
        &runtime.provider,
        Some(&runtime.model),
        &mission.assignment.as_ref().unwrap().roles,
        false,
    )
}

#[test]
fn native_models_require_exact_executor_namespace_and_no_service_substitution() {
    for provider in [
        Provider::Codex,
        Provider::Claude,
        Provider::OpenCode,
        Provider::Harness,
    ] {
        pinned_model(provider, model(provider), "").unwrap();
        let (mission, package, input) = fixture(provider, false);
        check(&mission, &package, &input).unwrap();
        for foreign in [
            Provider::Codex,
            Provider::Claude,
            Provider::OpenCode,
            Provider::Harness,
        ] {
            if foreign != provider {
                assert!(pinned_model(provider, model(foreign), "").is_err());
            }
        }
        for bad in [
            "",
            "bare-model",
            "himind:service:fixture-model",
            "acp:claude:",
            "cli:codex:",
        ] {
            assert!(
                pinned_model(provider, bad, "").is_err(),
                "{provider:?}: {bad}"
            );
        }
        assert!(pinned_model(provider, model(provider), "foreign-service").is_err());
        let mut other = package.clone();
        other.steps[0]
            .runtime
            .as_mut()
            .unwrap()
            .model
            .push_str("-other");
        assert!(check(&mission, &other, &input).is_err());
        let mut other = package.clone();
        other.steps[0].runtime.as_mut().unwrap().provider = "himind.ai-service".into();
        assert!(check(&mission, &other, &input).is_err());
    }
    pinned_model(Provider::Claude, "acp:acp.claude:fixture-model", "").unwrap();
    pinned_model(Provider::OpenCode, "acp:acp.opencode:fixture-model", "").unwrap();
}

#[test]
fn native_implementation_rejects_substituted_task_plan_role_state_and_run() {
    for provider in [
        Provider::Codex,
        Provider::Claude,
        Provider::OpenCode,
        Provider::Harness,
    ] {
        let (mission, package, input) = fixture(provider, false);
        for pointer in ["/mission_id", "/task_id", "/workflow_context/run/run_id"] {
            let mut other = input.clone();
            *other.pointer_mut(pointer).unwrap() = json!("foreign");
            assert!(check(&mission, &package, &other).is_err(), "{pointer}");
        }
        for field in [
            "package", "step", "role", "risk", "status", "plan", "selected", "mode", "service",
            "override",
        ] {
            let (mut m, mut p) = (mission.clone(), package.clone());
            match field {
                "package" => p.id.push_str("-other"),
                "step" => p.steps[0].id.push_str("-other"),
                "role" => p.steps[0].role_id = "reviewer".into(),
                "risk" => p.steps[0].risk_level = "read_only".into(),
                "status" => m.tasks[0].status = TaskStatus::Completed,
                "plan" => m.confirmation.as_mut().unwrap().plan_sha256 = "foreign".into(),
                "selected" => m.confirmation.as_mut().unwrap().selected_task_ids.clear(),
                "mode" => m.workspace.execution_mode.clear(),
                "service" => m.tasks[0].spec.execution.service_id = "foreign".into(),
                "override" => {
                    p.roles.insert(
                        "implementer".into(),
                        crate::workflow::WorkflowRole {
                            runtime_provider: "acp.foreign".into(),
                            ..Default::default()
                        },
                    );
                }
                _ => unreachable!(),
            }
            assert!(check(&m, &p, &input).is_err(), "{field}");
        }
        let mut readonly = mission.clone();
        readonly.tasks[0].spec.write_paths.clear();
        let mut package = package.clone();
        package.steps[0].risk_level = "read_only".into();
        check(&readonly, &package, &input).unwrap();
    }
}

#[test]
fn native_review_requires_unique_pinned_reviewer_and_distinct_original_run() {
    for provider in [
        Provider::Codex,
        Provider::Claude,
        Provider::OpenCode,
        Provider::Harness,
    ] {
        let (mission, package, input) = fixture(provider, true);
        check(&mission, &package, &input).unwrap();
        for field in [
            "missing",
            "duplicate",
            "executor",
            "model",
            "service",
            "status",
            "same-run",
            "role",
            "risk",
            "step",
        ] {
            let (mut m, mut p) = (mission.clone(), package.clone());
            let roles = &mut m.assignment.as_mut().unwrap().roles;
            match field {
                "missing" => roles.clear(),
                "duplicate" => roles.push(roles[0].clone()),
                "executor" => roles[0].executor = "personal.github-copilot".into(),
                "model" => roles[0].model = "acp:foreign:fixture-model".into(),
                "service" => roles[0].service_id = "foreign".into(),
                "status" => m.tasks[0].status = TaskStatus::Running,
                "same-run" => m.tasks[0].attempt_run_id = m.tasks[0].verification_run_id.clone(),
                "role" => p.steps[0].role_id = "implementer".into(),
                "risk" => p.steps[0].risk_level = "local_write".into(),
                "step" => p.steps[0].id = "task".into(),
                _ => unreachable!(),
            }
            assert!(check(&m, &p, &input).is_err(), "{field}");
        }
        for pointer in [
            "/implementation_run_id",
            "/expected_plan_sha256",
            "/workflow_context/run/run_id",
        ] {
            let mut other = input.clone();
            *other.pointer_mut(pointer).unwrap() = json!("foreign");
            assert!(check(&mission, &package, &other).is_err(), "{pointer}");
        }
    }
}

#[cfg(windows)]
#[test]
fn native_localrun_binding_checks_original_runner_and_persisted_interaction() {
    use crate::workflow::{
        WorkflowRunner, WorkflowStepAttempt, WorkflowStepExecution, WorkflowStepExecutor,
    };
    struct Inspect;
    impl WorkflowStepExecutor for Inspect {
        fn execute(
            &self,
            _: &WorkflowPackage,
            _: &WorkflowStep,
            _: &Value,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            panic!("host-held attempt required");
        }
        fn execute_attempt(
            &self,
            package: &WorkflowPackage,
            step: &WorkflowStep,
            input: &Value,
            attempt: &WorkflowStepAttempt<'_>,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            let ledger = LocalRunLedger::open_default()?;
            let run = attempt.require_active(&ledger, package, step, input)?;
            let provider = Provider::from_id(&step.runtime.as_ref().unwrap().provider).unwrap();
            let workspace = input["workspace_root"].as_str().unwrap();
            let verify = |r: &LocalRun| {
                require_original_localrun(
                    provider, &ledger, r, package, step, "fixture", "task", workspace,
                )
            };
            assert!(
                run.steps[0].model.is_empty(),
                "live steps have no final model report yet"
            );
            verify(&run)?;
            let mut forged = input.clone();
            forged["workflow_context"]["runtime_attempt"] = json!(999);
            assert!(attempt
                .require_active(&ledger, package, step, &forged)
                .is_err());
            for field in ["provider", "step-provider", "role", "workspace"] {
                let mut other = run.clone();
                match field {
                    "provider" => other.runtime_provider = "foreign".into(),
                    "step-provider" => other.steps[0].runtime_provider = "foreign".into(),
                    "role" => other.steps[0].role_id = "foreign".into(),
                    "workspace" => other.workspace_ref.clear(),
                    _ => unreachable!(),
                }
                assert!(verify(&other).is_err(), "{field}");
            }
            let db = rusqlite::Connection::open(ledger.path())?;
            let original: String = db.query_row(
                "SELECT payload_json FROM local_interactions WHERE interaction_id=?1",
                [&run.interaction_id],
                |row| row.get(0),
            )?;
            for pointer in [
                "/business_context/workflow/id",
                "/business_context/input/mission_id",
                "/business_context/input/task_id",
                "/business_context/input/workspace_root",
            ] {
                let mut changed: Value = serde_json::from_str(&original)?;
                *changed.pointer_mut(pointer).unwrap() = json!("");
                db.execute(
                    "UPDATE local_interactions SET payload_json=?2 WHERE interaction_id=?1",
                    rusqlite::params![run.interaction_id, changed.to_string()],
                )?;
                assert!(verify(&run).is_err(), "{pointer}");
                db.execute(
                    "UPDATE local_interactions SET payload_json=?2 WHERE interaction_id=?1",
                    rusqlite::params![run.interaction_id, original],
                )?;
            }
            verify(&run)?;
            assert!(!crate::store::paths::agent_home()
                .join("acp-native-events")
                .exists());
            Ok(WorkflowStepExecution::output(Value::Null))
        }
    }
    let _lock = crate::store::paths::test_env_lock();
    let _env = crate::runtime::process::codex_test_support::Environment::new();
    let workspace = crate::store::paths::agent_home().join("native-candidate");
    std::fs::create_dir_all(&workspace).unwrap();
    for provider in [
        Provider::Codex,
        Provider::Claude,
        Provider::OpenCode,
        Provider::Harness,
    ] {
        let (_, mut package, _) = fixture(provider, false);
        package.steps[0].runtime.as_mut().unwrap().workspace_path =
            workspace.to_string_lossy().into_owned();
        let input = json!({"mission_id":"fixture","task_id":"task","workspace_root":workspace});
        let runner = WorkflowRunner::with_ledger(LocalRunLedger::open_default().unwrap());
        let run = runner
            .start("fixture", &package, provider.id(), &input)
            .unwrap();
        let outcome = runner.run_ready(&package, run, &input, &Inspect).unwrap();
        assert_eq!(
            outcome.run.status,
            crate::agent_core_contracts::LocalRunStatus::Succeeded
        );
    }
}

#[test]
fn native_instance_authority_binds_implementation_and_formal_reviewer_separately() {
    for review in [false, true] {
        let (mut mission, mut package, input) = fixture(Provider::OpenCode, review);
        mission.tasks[0].spec.execution.runtime_instance_id = Some("acp.implementation".into());
        let roles = &mut mission.assignment.as_mut().unwrap().roles;
        roles
            .iter_mut()
            .find(|r| r.role_id == "reviewer")
            .unwrap()
            .runtime_instance_id = Some("acp.reviewer".into());
        let expected = if review {
            "acp.reviewer"
        } else {
            "acp.implementation"
        };
        package.steps[0]
            .runtime
            .as_mut()
            .unwrap()
            .runtime_instance_id = Some(expected.into());
        check(&mission, &package, &input).unwrap();
        for instance in [None, Some("acp.other".into()), Some("acp.opencode".into())] {
            package.steps[0]
                .runtime
                .as_mut()
                .unwrap()
                .runtime_instance_id = instance;
            assert!(check(&mission, &package, &input).is_err());
        }
    }
}

#[test]
fn harness_receipt_requires_exact_route_and_never_substitutes_a_model_or_provider() {
    let provider = Provider::Harness;
    let raw = r#"["fixture-route","fixture-model"]"#;
    for alias in [
        model(provider).to_owned(),
        format!("acp:{}:{raw}", provider.id()),
    ] {
        require_acp_model_receipt(provider, Some(&alias), raw).unwrap();
        for reported in [
            "",
            "fixture-model",
            r#"["other-route","fixture-model"]"#,
            r#"["fixture-route","other-model"]"#,
            &alias,
        ] {
            assert!(require_acp_model_receipt(provider, Some(&alias), reported).is_err());
        }
    }
    for alias in [
        "acp:deepseek-harness:fixture-model",
        "acp:deepseek-harness:[]",
        "acp:deepseek-harness:[\"one\"]",
        "acp:deepseek-harness:[\"\",\"model\"]",
        "acp:opencode:fixture/model",
    ] {
        assert!(pinned_model(provider, alias, "").is_err(), "{alias}");
    }
}
