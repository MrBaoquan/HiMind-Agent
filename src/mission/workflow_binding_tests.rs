use super::*;
use crate::app::mission_commands::{MissionExecutionOption, MissionModelOption};

#[test]
fn mixed_assignment_accepts_generic_and_selected_specialist_without_rerouting() {
    let specialist = MissionExpertPin {
        expert_id: "com.himind.expert.reviewer".into(),
        expert_version: "1.0.0".into(),
        expert_digest: "sha256:reviewer".into(),
        skill_pins: Vec::new(),
    };
    let assignment = MissionAssignment {
        roles: vec![
            MissionRoleAssignment {
                runtime_instance_id: None,
                role_id: "implementer".into(),
                label: "实现".into(),
                expert: None,
                expert_selection: Some(MissionExpertSelection::Generic),
                executor: "personal.codex".into(),
                service_id: String::new(),
                model: "cli:codex:model".into(),
            },
            MissionRoleAssignment {
                runtime_instance_id: None,
                role_id: "reviewer".into(),
                label: "复核".into(),
                expert: Some(specialist.clone()),
                expert_selection: Some(MissionExpertSelection::Specialized),
                executor: "personal.codex".into(),
                service_id: String::new(),
                model: "cli:codex:model".into(),
            },
        ],
        task_roles: Vec::new(),
        applied_by: "user".into(),
        applied_at: "now".into(),
        recommended: false,
    };
    let mut executors = vec![MissionExecutionOption {
        instances: Vec::new(),
        executor: "personal.codex".into(),
        label: "Codex".into(),
        available: true,
        reason: String::new(),
        models: vec![MissionModelOption {
            alias: "cli:codex:model".into(),
            label: "model".into(),
            service_id: String::new(),
            service_label: String::new(),
        }],
    }];
    let generic = ExecutionBinding {
        runtime_instance_id: None,
        role_id: "implementer".into(),
        executor: "personal.codex".into(),
        service_id: String::new(),
        model: "cli:codex:model".into(),
        expert: None,
    };
    let selected = ExecutionBinding {
        role_id: "reviewer".into(),
        expert: Some(specialist.clone()),
        ..generic.clone()
    };
    validate_assigned_execution(&generic, &assignment, &executors).unwrap();
    validate_assigned_execution(&selected, &assignment, &executors).unwrap();

    for changed in [
        ExecutionBinding {
            expert: Some(specialist),
            ..generic.clone()
        },
        ExecutionBinding {
            model: "cli:codex:other".into(),
            ..generic.clone()
        },
        ExecutionBinding {
            service_id: "other".into(),
            ..generic.clone()
        },
        ExecutionBinding {
            role_id: "unknown".into(),
            ..generic.clone()
        },
        ExecutionBinding {
            expert: None,
            ..selected.clone()
        },
    ] {
        assert!(validate_assigned_execution(&changed, &assignment, &executors).is_err());
    }
    let mut changed_pin = selected;
    changed_pin.expert.as_mut().unwrap().expert_digest = "sha256:changed".into();
    assert!(validate_assigned_execution(&changed_pin, &assignment, &executors).is_err());
    executors[0].available = false;
    assert!(validate_assigned_execution(&generic, &assignment, &executors).is_err());
}
