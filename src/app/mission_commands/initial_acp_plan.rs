//! One approved scheduled planner, using the existing ACP transport and plan
//! generation ledger. This module cannot admit, retry, confirm or dispatch work.
use crate::mission::{MissionRoleAssignment, MissionView, PlanningReply};
use crate::scheduler::authorization::{AuthorizationRecord, Binding};
use serde_json::json;
use std::error::Error;

pub(super) fn selected_role(
    mission: &MissionView,
    authority: Option<&AuthorizationRecord>,
) -> Result<MissionRoleAssignment, String> {
    let roles = &mission.assignment.as_ref().ok_or("请先完成团队指派")?.roles;
    if let Some(authority) = authority {
        let native = authority.policy.native.as_ref();
        if native.is_some_and(|n| {
            matches!(
                n.provider().ok(),
                Some(
                    crate::mission::native_runtime::Provider::OpenCode
                        | crate::mission::native_runtime::Provider::Harness
                )
            )
        }) {
            if !authority.policy.is_native() || !authority.policy.matches_roles(roles) {
                return Err("原生 ACP 规划团队与冻结合同不一致；未发送请求".into());
            }
            let role = roles
                .iter()
                .find(|r| r.role_id == "coordinator")
                .or_else(|| roles.iter().find(|r| r.role_id == "implementer"))
                .ok_or("原生 ACP 定时规划缺少已授权的协调或实现职责")?;
            validate_role(role)?;
            return Ok(role.clone());
        }
    }
    // Keep manual/legacy planning and coordinator messages on their existing
    // route. Supporting scheduled ACP planning does not enable an ordinary fallback.
    let (executor, model) = super::coordinator_binding(mission)?;
    roles
        .iter()
        .find(|r| r.executor == executor && r.model == model)
        .cloned()
        .ok_or_else(|| "规划职责缺失".into())
}

fn validate_role(role: &MissionRoleAssignment) -> Result<(), String> {
    use crate::mission::native_runtime::Provider;
    let provider = Provider::from_id(&role.executor)
        .filter(|provider| matches!(provider, Provider::OpenCode | Provider::Harness))
        .ok_or("原生 ACP 定时规划执行器不受支持；未替换执行器")?;
    if role.runtime_instance_id.is_none() {
        return Err("原生 ACP 定时规划必须固定具体实例；未替换执行器".into());
    }
    crate::workflow::validate_runtime_instance(
        &role.executor,
        role.runtime_instance_id.as_deref(),
    )?;
    crate::workflow::validate_native_pinned_model(provider, &role.model, &role.service_id)
        .map_err(|error| error.to_string())
}

pub(super) fn execute(
    mission: &MissionView,
    role: &MissionRoleAssignment,
    binding: &Binding,
    authority: &AuthorizationRecord,
    prompt: &str,
    run_id: &str,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<PlanningReply, Box<dyn Error>> {
    validate_role(role)?;
    let native = authority
        .policy
        .native
        .as_ref()
        .ok_or("原生 ACP 定时规划缺少冻结合同")?;
    let provider = native.provider()?;
    if provider.id() != role.executor {
        return Err("原生 ACP 规划执行器与冻结合同不一致".into());
    }
    let profile = native.opencode_profile();
    if provider == crate::mission::native_runtime::Provider::OpenCode && profile.is_none() {
        return Err("OpenCode 定时规划缺少已冻结原生配置".into());
    }
    let remaining = crate::scheduler::authorization::remaining_seconds(
        binding,
        chrono::Utc::now().timestamp().max(0) as u64,
    )?;
    let base = run_id
        .strip_suffix(":PLAN")
        .ok_or("规划 run 缺少固定步骤身份")?;
    let observation =
        crate::runtime::acp::workflow_events::Binding::new(&role.executor, base, "PLAN", 1)?;
    let (namespace, scope, model) =
        crate::workflow::model_alias_parts(&role.model).ok_or("原生 ACP 规划模型命名空间不一致")?;
    if namespace != "acp" || scope != role.executor.trim_start_matches("acp.") {
        return Err("原生 ACP 规划模型命名空间不一致".into());
    }
    // The caller owns the fresh, durably reserved planning attempt and plan
    // lock. Do not create a Workflow or impersonate a WorkflowStepAttempt.
    // None options deliberately prevents injecting a writable HiMind MCP.
    let result = crate::runtime::acp::execute_workflow_observed(
        &role.executor,
        &mission.workspace.root,
        prompt,
        remaining.min(240),
        run_id,
        Some(model),
        "read_only",
        None,
        is_canceled,
        Some(observation.clone()),
        None,
        role.runtime_instance_id.as_deref(),
        profile,
    )?;
    // Preserve complete text before parsing or deciding whether a format retry
    // is allowed. Missing native observations stay explicit, never inferred.
    let journal = crate::runtime::codex_native_events::read_after_acp(
        &crate::store::paths::agent_home(),
        &observation.identity,
        &role.executor,
        0,
        1,
    )
    .ok()
    .and_then(|page| page.evidence);
    let native_evidence = json!({
        "schema_version":"acp_planning_evidence.v1", "provider":role.executor,
        "run_id":run_id, "executor_identity":observation.identity,
        "runtime_instance_id":role.runtime_instance_id, "runtime_profile":native.runtime_profile,
        "session_id":result.session_id, "permission_mode":"read_only", "permission_policy":"deny",
        "native_permission_mode":result.native_permission_mode, "stop_reason":result.stop_reason,
        "installation":result.installation, "journal":result.native_events, "journal_evidence":journal,
    });
    Ok(PlanningReply {
        text: result.final_text,
        provider: role.executor.clone(),
        configured_model: role.model.clone(),
        reported_model: Some(result.model),
        service_source: "native".into(),
        endpoint: String::new(),
        completion_source: "acp_native_checked".into(),
        observed_at: chrono::Utc::now().to_rfc3339(),
        provider_session_id: Some(result.session_id),
        usage_receipt: None,
        native_evidence: Some(native_evidence),
        receipt_status: "unavailable".into(),
        usage: result.usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_opencode_role_requires_explicit_instance_and_native_model() {
        let role: MissionRoleAssignment = serde_json::from_value(json!({
            "role_id":"implementer", "label":"实现", "executor":"acp.opencode",
            "runtime_instance_id":"acp.opencode.second", "service_id":"acp.opencode:himind",
            "model":"acp:opencode:himind/test-model"
        }))
        .unwrap();
        validate_role(&role).unwrap();
        for (key, value) in [
            ("runtime_instance_id", serde_json::Value::Null),
            ("runtime_instance_id", json!("personal.codex")),
            ("executor", json!("acp.claude")),
            ("model", json!("cli:codex:test-model")),
            ("service_id", json!("acp.claude:himind")),
        ] {
            let mut input = serde_json::to_value(&role).unwrap();
            input[key] = value;
            let changed = serde_json::from_value(input).unwrap();
            assert!(validate_role(&changed).is_err(), "{key}");
        }
    }

    #[test]
    fn only_matching_native_scheduled_team_selects_opencode_without_fallback() {
        let _lock = crate::store::paths::test_env_lock();
        let env = crate::runtime::process::codex_test_support::Environment::new();
        let store = crate::mission::MissionStore::new(env.root.join("planning.sqlite3"));
        let mut mission = store
            .create(
                &serde_json::from_value(json!({
                    "title":"scheduled native planner", "workspace":{"root":env.root}
                }))
                .unwrap(),
            )
            .unwrap();
        mission.assignment = Some(serde_json::from_value(json!({
            "roles":[{"role_id":"implementer", "label":"实现", "executor":"acp.opencode",
                "runtime_instance_id":"acp.opencode.selected", "service_id":"acp.opencode:himind",
                "model":"acp:opencode:himind/test-model"},
                {"role_id":"reviewer", "label":"复核", "executor":"acp.opencode",
                "runtime_instance_id":"acp.opencode.selected", "service_id":"acp.opencode:himind",
                "model":"acp:opencode:himind/test-model"}],
            "task_roles":[], "applied_by":"fixture", "applied_at":"2026-11-26T00:00:00Z", "recommended":false
        })).unwrap());
        let authority: AuthorizationRecord = serde_json::from_value(json!({
            "reference":{"id":"auth-fixture","revision":1,"policy_sha256":"a".repeat(64)},
            "status":"active", "approval_id":"approval-fixture", "used_occurrences":0, "created_at":1,
            "policy":{"schema_version":"scheduled_candidate_policy.v2", "schedule_id":"schedule",
                "schedule_sha256":"b".repeat(64), "project_id":"project", "workspace_id":"workspace",
                "source_root":env.root, "title":"native planner", "objective":"plan", "acceptance_criteria":["test"],
                "workflow":{"workflow_id":"workflow", "workflow_version":"1.0.0", "workflow_sha256":"c".repeat(64), "entrypoint":""},
                "roles":mission.assignment.as_ref().unwrap().roles, "read_paths":["."], "write_paths":["src"],
                "max_tasks":1, "budget":{"max_rounds":1,"max_minutes":12,"max_repair_attempts":0},
                "expires_at":1900000000u64,"max_occurrences":1,"delivery":"candidate_review",
                "checks":["host.required-checks.v1","read-only-review.v1"],"overlap":"skip",
                "native":{"execution_mode":"native_tools","permission_mode":"full_access",
                    "runtime_profile":crate::runtime::acp::opencode_policy::NativeProfile::CURRENT.id(),
                    "approval_policy":"allow_once","network_policy":"config_default_not_isolated",
                    "required_checks":["node --test test.mjs"]}}
        })).unwrap();
        assert!(
            selected_role(&mission, None).is_err(),
            "ordinary route remains unsupported"
        );
        let chosen = selected_role(&mission, Some(&authority)).unwrap();
        assert_eq!(
            chosen.runtime_instance_id.as_deref(),
            Some("acp.opencode.selected")
        );
        assert_eq!(chosen.executor, "acp.opencode");
        assert_eq!(chosen.role_id, "implementer");
        let original = mission.assignment.clone();
        for (field, value) in [
            ("runtime_instance_id", json!("acp.opencode.other")),
            ("model", json!("acp:opencode:himind/other")),
            ("executor", json!("personal.codex")),
        ] {
            let mut changed = serde_json::to_value(original.as_ref().unwrap()).unwrap();
            changed["roles"][0][field] = value;
            mission.assignment = Some(serde_json::from_value(changed).unwrap());
            assert!(
                selected_role(&mission, Some(&authority)).is_err(),
                "{field}"
            );
        }
    }
    #[test]
    fn only_matching_native_scheduled_team_selects_harness_without_fallback() {
        let _lock = crate::store::paths::test_env_lock();
        let env = crate::runtime::process::codex_test_support::Environment::new();
        let store = crate::mission::MissionStore::new(env.root.join("planning.sqlite3"));
        let mut mission = store
            .create(
                &serde_json::from_value(json!({
                    "title":"scheduled native planner", "workspace":{"root":env.root}
                }))
                .unwrap(),
            )
            .unwrap();
        mission.assignment = Some(serde_json::from_value(json!({
            "roles":[{"role_id":"implementer", "label":"实现", "executor":"acp.deepseek-harness",
                "runtime_instance_id":"acp.deepseek-harness", "service_id":"acp.deepseek-harness:default",
                "model":r#"acp:deepseek-harness:["fixture-route","fixture-model"]"#},
                {"role_id":"reviewer", "label":"复核", "executor":"acp.deepseek-harness",
                "runtime_instance_id":"acp.deepseek-harness", "service_id":"acp.deepseek-harness:default",
                "model":r#"acp:deepseek-harness:["fixture-route","fixture-model"]"#}],
            "task_roles":[], "applied_by":"fixture", "applied_at":"2026-11-26T00:00:00Z", "recommended":false
        })).unwrap());
        let authority: AuthorizationRecord = serde_json::from_value(json!({
            "reference":{"id":"auth-fixture","revision":1,"policy_sha256":"a".repeat(64)},
            "status":"active", "approval_id":"approval-fixture", "used_occurrences":0, "created_at":1,
            "policy":{"schema_version":"scheduled_candidate_policy.v2", "schedule_id":"schedule",
                "schedule_sha256":"b".repeat(64), "project_id":"project", "workspace_id":"workspace",
                "source_root":env.root, "title":"native planner", "objective":"plan", "acceptance_criteria":["test"],
                "workflow":{"workflow_id":"workflow", "workflow_version":"1.0.0", "workflow_sha256":"c".repeat(64), "entrypoint":""},
                "roles":mission.assignment.as_ref().unwrap().roles, "read_paths":["."], "write_paths":["src"],
                "max_tasks":1, "budget":{"max_rounds":1,"max_minutes":12,"max_repair_attempts":0},
                "expires_at":1900000000u64,"max_occurrences":1,"delivery":"candidate_review",
                "checks":["host.required-checks.v1","read-only-review.v1"],"overlap":"skip",
                "native":{"execution_mode":"native_tools","permission_mode":"full_access",
                    "runtime_profile":crate::mission::native_runtime::Provider::Harness.policy_profile(),
                    "approval_policy":"never","network_policy":"config_default_not_isolated",
                    "required_checks":["node --test test.mjs"]}}
        })).unwrap();
        assert!(
            selected_role(&mission, None).is_err(),
            "ordinary route remains unsupported"
        );
        let chosen = selected_role(&mission, Some(&authority)).unwrap();
        assert_eq!(
            chosen.runtime_instance_id.as_deref(),
            Some("acp.deepseek-harness")
        );
        assert_eq!(chosen.executor, "acp.deepseek-harness");
        assert_eq!(chosen.role_id, "implementer");
        let original = mission.assignment.clone();
        for (field, value) in [
            ("runtime_instance_id", json!("acp.opencode.other")),
            ("model", json!("acp:opencode:himind/other")),
            ("executor", json!("personal.codex")),
        ] {
            let mut changed = serde_json::to_value(original.as_ref().unwrap()).unwrap();
            changed["roles"][0][field] = value;
            mission.assignment = Some(serde_json::from_value(changed).unwrap());
            assert!(
                selected_role(&mission, Some(&authority)).is_err(),
                "{field}"
            );
        }
    }
}
