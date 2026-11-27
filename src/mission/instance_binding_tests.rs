use super::*;
use serde_json::json;

fn role() -> MissionRoleAssignment {
    serde_json::from_value(json!({"role_id":"implementer","executor":"acp.opencode","model":"acp:opencode:fixture-model"})).unwrap()
}

fn proposal() -> MissionPlanProposal {
    serde_json::from_value(json!({
        "summary":"Exact executor instance", "tasks":[{
            "id":"implement", "title":"Implement", "objective":"Implement",
            "read_paths":["src"],"write_paths":["src"],
            "acceptance_criteria":["works"],"required_checks":["node --test tests/check.mjs"],
            "execution":{"executor":"acp.opencode","role_id":"implementer","model":"acp:opencode:fixture-model"}
        }], "required_acceptance":["works"],
        "budget":{"max_rounds":2,"max_minutes":10,"max_repair_attempts":0}
    })).unwrap()
}

#[test]
fn omitted_instances_preserve_legacy_binding_role_and_plan_hash_bytes() {
    const BINDING: &str = r#"{"executor":"acp.opencode","model":"acp:opencode:fixture-model","role_id":"implementer","service_id":""}"#;
    const ROLE: &str = r#"{"role_id":"implementer","label":"","executor":"acp.opencode","service_id":"","model":"acp:opencode:fixture-model"}"#;
    let execution: ExecutionBinding = serde_json::from_str(BINDING).unwrap();
    let role: MissionRoleAssignment = serde_json::from_str(ROLE).unwrap();
    assert_eq!(serde_json::to_string(&execution).unwrap(), BINDING);
    assert_eq!(serde_json::to_string(&role).unwrap(), ROLE);
    let plan = proposal();
    let current = super::contract::plan_hash("mission", "C:/fixture", &[], &plan).unwrap();
    let mut legacy = serde_json::to_value(&plan).unwrap();
    for task in legacy["tasks"].as_array_mut().unwrap() {
        assert!(task["execution"].get("runtime_instance_id").is_none());
        task["execution"]
            .as_object_mut()
            .unwrap()
            .remove("runtime_instance_id");
    }
    let legacy: MissionPlanProposal = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        current,
        super::contract::plan_hash("mission", "C:/fixture", &[], &legacy).unwrap()
    );
}

#[test]
fn assigned_instance_is_copied_and_changes_confirmed_plan_hash() {
    let original = proposal();
    let mut selected = role();
    selected.runtime_instance_id = Some("acp.opencode-second".into());
    let assignment = MissionAssignmentInput {
        roles: vec![selected.clone()],
        task_roles: vec![],
        applied_by: "user".into(),
        recommended: false,
    };
    let applied = super::contract::apply_assignment_to_plan(&original, &assignment).unwrap();
    assert_eq!(
        applied.tasks[0].execution.runtime_instance_id,
        selected.runtime_instance_id
    );
    assert_eq!(applied.tasks[0].execution.executor, "acp.opencode");
    assert_eq!(
        applied.tasks[0].execution.model,
        "acp:opencode:fixture-model"
    );
    assert_ne!(
        super::contract::plan_hash("mission", "C:/fixture", &[], &original).unwrap(),
        super::contract::plan_hash("mission", "C:/fixture", &[], &applied).unwrap()
    );
}

#[test]
fn instance_contract_rejects_unsupported_empty_or_malformed_selection() {
    for (provider, instance) in [
        ("auto", "acp.opencode-second"),
        ("personal.codex", "personal.other"),
        ("acp.claude", "acp.claude-second"),
        ("acp.opencode", ""),
        ("acp.opencode", "acp.bad/path"),
        ("acp.opencode", "acp.space "),
        ("acp.opencode", "acp."),
        ("himind.ai-service", "himind.ai-service"),
    ] {
        assert!(
            crate::workflow::validate_runtime_instance(provider, Some(instance)).is_err(),
            "{provider}/{instance}"
        );
    }
    for provider in ["personal.codex", "acp.claude", "acp.opencode"] {
        crate::workflow::validate_runtime_instance(provider, None).unwrap();
        crate::workflow::validate_runtime_instance(provider, Some(provider)).unwrap();
    }
    let mut task = proposal().tasks.remove(0);
    task.execution.runtime_instance_id = Some("acp.bad/path".into());
    assert!(validate_execution_binding(&task).is_err());
    let mut selected = role();
    selected.runtime_instance_id = Some("acp.bad/path".into());
    assert!(
        super::contract::validate_assignment(&MissionAssignmentInput {
            roles: vec![selected],
            task_roles: vec![],
            applied_by: "user".into(),
            recommended: false,
        })
        .is_err()
    );
}

#[test]
fn assignment_comparison_never_substitutes_another_or_omitted_instance() {
    let mut selected = role();
    selected.runtime_instance_id = Some("acp.second".into());
    let assignment: MissionAssignment = serde_json::from_value(json!({
        "roles":[selected],"applied_by":"user","applied_at":"now"
    }))
    .unwrap();
    let mut execution = proposal().tasks.remove(0).execution;
    execution.runtime_instance_id = Some("acp.second".into());
    let mut executors = vec![crate::app::mission_commands::MissionExecutionOption {
        instances: Vec::new(),
        executor: "acp.opencode".into(),
        label: "OpenCode".into(),
        available: true,
        reason: String::new(),
        models: vec![crate::app::mission_commands::MissionModelOption {
            alias: "acp:opencode:fixture-model".into(),
            label: "fixture".into(),
            service_id: String::new(),
            service_label: String::new(),
        }],
    }];
    let models = executors[0].models.clone();
    executors[0].instances.push(
        crate::app::mission_commands::MissionExecutionInstanceOption {
            runtime_instance_id: "acp.second".into(),
            label: "Second".into(),
            available: true,
            reason: String::new(),
            models,
        },
    );
    validate_assigned_execution(&execution, &assignment, &executors).unwrap();
    for instance in [None, Some("acp.other".into()), Some("acp.opencode".into())] {
        execution.runtime_instance_id = instance;
        assert!(validate_assigned_execution(&execution, &assignment, &executors).is_err());
    }
}

fn instance_catalog(
    default_available: bool,
) -> Vec<crate::app::mission_commands::MissionExecutionOption> {
    serde_json::from_value(json!([{
        "executor":"acp.opencode", "label":"OpenCode", "available":default_available,
        "reason":"default unavailable", "models":[{
            "alias":"acp:opencode:default-model", "label":"default",
            "service_id":"acp.opencode:default", "service_label":"default"
        }],
        "instances":[{
            "runtime_instance_id":"acp.second", "label":"Second", "available":true,
            "reason":"", "models":[{
                "alias":"acp:opencode:selected-model", "label":"selected",
                "service_id":"acp.opencode:selected", "service_label":"selected"
            }]
        }]
    }]))
    .unwrap()
}

#[test]
fn selected_instance_catalog_does_not_require_default_availability() {
    let mut execution = proposal().tasks.remove(0).execution;
    execution.runtime_instance_id = Some("acp.second".into());
    execution.model = "acp:opencode:selected-model".into();
    execution.service_id = "acp.opencode:selected".into();
    super::assignment::validate_execution_catalog(&execution, &instance_catalog(false)).unwrap();
}

#[test]
fn selected_instance_catalog_never_borrows_default_models_or_missing_instance() {
    let mut execution = proposal().tasks.remove(0).execution;
    execution.runtime_instance_id = Some("acp.second".into());
    execution.model = "acp:opencode:default-model".into();
    execution.service_id = "acp.opencode:default".into();
    assert!(
        super::assignment::validate_execution_catalog(&execution, &instance_catalog(true)).is_err()
    );
    execution.runtime_instance_id = Some("acp.missing".into());
    assert!(
        super::assignment::validate_execution_catalog(&execution, &instance_catalog(true)).is_err()
    );
}

#[test]
fn selected_instance_catalog_unavailable_and_omitted_routes_remain_distinct() {
    let mut execution = proposal().tasks.remove(0).execution;
    execution.runtime_instance_id = Some("acp.second".into());
    execution.model = "acp:opencode:selected-model".into();
    execution.service_id = "acp.opencode:selected".into();
    let mut catalog = instance_catalog(true);
    catalog[0].instances[0].available = false;
    assert!(super::assignment::validate_execution_catalog(&execution, &catalog).is_err());
    execution.model.clear();
    execution.service_id.clear();
    assert!(super::assignment::validate_execution_catalog(&execution, &catalog).is_err());
    execution.runtime_instance_id = None;
    super::assignment::validate_execution_catalog(&execution, &catalog).unwrap();
    let catalog = instance_catalog(false);
    assert!(super::assignment::validate_execution_catalog(&execution, &catalog).is_err());
    execution.runtime_instance_id = Some("acp.second".into());
    super::assignment::validate_execution_catalog(&execution, &catalog).unwrap();
}

#[test]
fn selected_instance_catalog_preserves_legacy_directory_and_canonical_pin() {
    const LEGACY: &str =
        r#"{"executor":"personal.codex","label":"Codex","available":true,"reason":"","models":[]}"#;
    let mut option: crate::app::mission_commands::MissionExecutionOption =
        serde_json::from_str(LEGACY).unwrap();
    assert!(option.instances.is_empty());
    assert_eq!(serde_json::to_string(&option).unwrap(), LEGACY);
    option.instances.push(
        crate::app::mission_commands::MissionExecutionInstanceOption {
            runtime_instance_id: "personal.codex".into(),
            label: "Codex".into(),
            available: true,
            reason: String::new(),
            models: Vec::new(),
        },
    );
    let mut execution = proposal().tasks.remove(0).execution;
    execution.executor = "personal.codex".into();
    execution.model.clear();
    execution.service_id.clear();
    execution.runtime_instance_id = Some("personal.codex".into());
    super::assignment::validate_execution_catalog(&execution, &[option]).unwrap();
}
