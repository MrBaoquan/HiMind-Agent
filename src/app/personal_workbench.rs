use crate::capability::{service::CapabilityGateway, types::InvocationContext};
use crate::store::local_runs::LocalRunLedger;
use crate::workspace_registry::{normalize_path, Registry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use tauri::{AppHandle, Emitter, Manager};

pub(crate) const ENTRY: &str = "host.work-item.handoff.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Handoff {
    work_item_id: String,
    project_id: String,
    workspace_id: String,
    route: String,
    title: String,
    draft: String,
    #[serde(default)]
    permission: String,
    #[serde(default)]
    message_refs: Vec<String>,
}

fn valid_work_item_id(id: &str) -> bool {
    (8..=90).contains(&id.len())
        && id.starts_with("wi-")
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn validate(handoff: &Handoff) -> Result<(), String> {
    if !valid_work_item_id(&handoff.work_item_id)
        || handoff.title.trim().is_empty()
        || handoff.title.chars().count() > 240
        || handoff.draft.trim().is_empty()
        || handoff.draft.chars().count() > 12_001
        || handoff.message_refs.len() > 200
        || handoff.message_refs.iter().any(|reference| {
            reference.is_empty()
                || reference.len() > 2048
                || reference.chars().any(char::is_control)
        })
    {
        return Err("反馈工作项或交接草稿无效".into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MissionLookup {
    operation: MissionLookupOperation,
    work_item_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MissionLookupOperation {
    ReadMission,
    OpenMission,
}

fn project_mission(mission: &crate::mission::MissionView) -> Value {
    let verified: Vec<_> = mission
        .tasks
        .iter()
        .filter(|task| {
            task.status == crate::mission::TaskStatus::Completed
                && task.verification_passed == Some(true)
        })
        .map(|task| json!({"title":task.spec.title,"evidence_count":task.evidence_refs.len()}))
        .collect();
    json!({
        "mission_id": mission.mission_id,
        "status": mission.status,
        "verified_deliveries": verified,
    })
}

fn lookup_mission(app: &AppHandle, input: Value) -> Result<Value, String> {
    let request: MissionLookup =
        serde_json::from_value(input).map_err(|error| error.to_string())?;
    if !valid_work_item_id(&request.work_item_id) {
        return Err("工作项 ID 无效".into());
    }
    let mission = crate::mission::MissionStore::handoff_source_snapshot_default(
        "personal-workbench",
        &format!("work-item:{}", request.work_item_id),
    )
    .map_err(|error| error.to_string())?;
    let Some(mission) = mission else {
        return Ok(json!({ "mission_id": null }));
    };
    if matches!(request.operation, MissionLookupOperation::OpenMission) {
        app.get_webview_window("main").ok_or("Agent 主窗口不可用")?;
        app.emit_to("main", "himind:mission-navigate", json!({
            "mission_id": mission.mission_id,
            "mission_view": if mission.status == crate::mission::MissionStatus::Completed { "delivery" } else { "collaboration" },
        })).map_err(|error| error.to_string())?;
        super::ui::show_main_window(app);
    }
    Ok(project_mission(&mission))
}

fn registered_workspace(
    registry: &Registry,
    handoff: &Handoff,
) -> Result<(String, String), String> {
    let project = registry
        .project(&handoff.project_id)
        .filter(|project| project.status != "archived")
        .ok_or("反馈项目已不在 Agent 登记中")?;
    let binding = registry
        .workspaces
        .iter()
        .find(|binding| binding.id == handoff.workspace_id && binding.project_id == project.id)
        .ok_or("反馈目录已不在该 Agent 项目下")?;
    let path = normalize_path(&binding.path)?;
    if !Path::new(&path).is_dir() || registry.path_owner(&path) != project.id {
        return Err("反馈目录不可用或归属已变化".into());
    }
    Ok((project.display_name().to_owned(), path))
}

fn conversation_target(
    ledger: &LocalRunLedger,
    handoff: &Handoff,
    project_name: &str,
    path: &str,
) -> Result<Value, String> {
    let scope = format!("work-item:{}", handoff.work_item_id);
    for attempt in 0..100 {
        let id = format!("{scope}:{attempt}");
        let record = ledger
            .session_request(&id)
            .map_err(|error| error.to_string())?;
        let mut target = json!({
            "scope": scope, "request_id": id, "project_id": handoff.project_id,
            "project_name": project_name, "path": path, "draft": handoff.draft
        });
        if let Some(record) = record {
            if record.operation != "create" {
                return Err("反馈交接的会话请求身份冲突".into());
            }
            if record.state == "rejected" {
                continue;
            }
            if record.state == "accepted" {
                let session_id = record.payload["session"]["session_id"]
                    .as_str()
                    .ok_or("Agent 会话回执缺少会话 ID")?;
                let binding = ledger
                    .get_public_session_binding(session_id)
                    .map_err(|error| error.to_string())?
                    .ok_or("关联的 Agent 会话已不可用")?;
                if binding.project_id.as_deref() != Some(handoff.project_id.as_str())
                    || normalize_path(binding.workspace_ref.as_deref().unwrap_or_default())? != path
                {
                    return Err("关联的 Agent 会话与反馈项目或目录不符".into());
                }
                target["session_id"] = json!(session_id);
            }
        }
        return Ok(target);
    }
    Err("该反馈工作项的会话已连续拒绝创建，请检查执行器配置".into())
}

fn create_mission_draft(
    gateway: &CapabilityGateway,
    context: &InvocationContext,
    handoff: &Handoff,
    path: &str,
) -> Result<Value, String> {
    let scope = format!("work-item:{}", handoff.work_item_id);
    let objective = handoff
        .draft
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(2000)
        .collect::<String>();
    gateway.invoke(context, "mission.intent.create", json!({
        "idempotency_key": scope, "source_client": "personal-workbench",
        "source_reference": scope, "source_message_refs": handoff.message_refs,
        "title": handoff.title, "objective": objective,
        "workspace": {"root": path, "permission_mode": handoff.permission, "execution_mode": "native_tools"}
    })).map_err(|error| error.to_string())
}

pub(super) fn invoke(
    app: &AppHandle,
    gateway: &CapabilityGateway,
    context: &InvocationContext,
    input: Value,
) -> Result<Value, String> {
    if input.get("operation").is_some() {
        return lookup_mission(app, input);
    }
    let handoff: Handoff = serde_json::from_value(input).map_err(|error| error.to_string())?;
    validate(&handoff)?;
    let registry = Registry::load().map_err(|error| error.to_string())?;
    let (project_name, path) = registered_workspace(&registry, &handoff)?;
    match handoff.route.as_str() {
        "conversation" if handoff.permission.is_empty() => {
            let ledger = LocalRunLedger::open_default().map_err(|error| error.to_string())?;
            let target = conversation_target(&ledger, &handoff, &project_name, &path)?;
            app.get_webview_window("main").ok_or("Agent 主窗口不可用")?;
            app.emit_to("main", "himind:work-item-conversation", &target)
                .map_err(|error| error.to_string())?;
            super::ui::show_main_window(app);
            Ok(json!({"session_id": target["session_id"], "request_id": target["request_id"]}))
        }
        "mission"
            if matches!(
                handoff.permission.as_str(),
                "workspace_write" | "full_access"
            ) =>
        {
            let mission = create_mission_draft(gateway, context, &handoff, &path)?;
            let id = mission["mission_id"]
                .as_str()
                .ok_or("Mission 草稿回执缺少 ID")?;
            super::ui::open_agent_open_target(
                app,
                crate::AgentOpenTarget::MissionAssignment(id.to_owned()),
            );
            Ok(json!({"mission_id": id, "status": mission["status"]}))
        }
        _ => Err("请选择交接入口和有效的权限意图".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::control::SessionRuntimeReference;
    use crate::workspace_registry::{RegistryProject, RegistryWorkspace};

    #[test]
    #[ignore = "requires a draft created in the isolated workbench desktop acceptance profile"]
    fn workbench_desktop_checklist_delivery() {
        use crate::mission::{
            MissionAssignmentInput, MissionPlanProposal, MissionStatus, MissionStore,
        };
        use std::{fs, path::PathBuf, time::Duration};

        let root = PathBuf::from(std::env::var_os("HIMIND_AGENT_HOME").unwrap());
        assert!(root.ends_with(".tmp/mission-closure/agent-profile"));
        let receipts = PathBuf::from(std::env::var_os("HIMIND_WORKBENCH_DRAFT_RECEIPTS").unwrap());
        let receipts: Value = serde_json::from_slice(&fs::read(receipts).unwrap()).unwrap();
        let store = MissionStore::open_default().unwrap();
        let workflows = crate::workflow::WorkflowStore::open_default().unwrap();
        let work_items = receipts["workItems"].as_array().unwrap();
        assert_eq!(work_items.len(), 2);
        for (index, item) in work_items.iter().enumerate() {
            let scope = format!("work-item:{}", item["itemId"].as_str().unwrap());
            let mission = store
                .handoff_source_snapshot("personal-workbench", &scope)
                .unwrap()
                .unwrap();
            assert_eq!(item["missionId"], mission.mission_id);
            assert!(store
                .handoff_source_snapshot("different-client", &scope)
                .unwrap()
                .is_none());
            assert_eq!(mission.status, MissionStatus::AwaitingAssignment);
            assert_eq!(project_mission(&mission)["verified_deliveries"], json!([]));
            let workspace = PathBuf::from(&mission.workspace.root);
            assert!(workspace.ends_with(".tmp/mission-closure/test-project"));

            let pin = mission.workflow.as_ref().unwrap();
            let (package, _) = workflows
                .load_pinned_version(
                    &pin.workflow_id,
                    &pin.workflow_version,
                    &pin.workflow_sha256,
                )
                .unwrap();
            let mut roles: Vec<_> = package.roles.keys().collect();
            roles.sort();
            let role = roles[0];
            let assignment: MissionAssignmentInput = serde_json::from_value(json!({
                "applied_by": "local-checklist-test",
                "roles": roles.into_iter().map(|role_id| json!({
                    "role_id": role_id, "executor": "personal.codex", "expert_selection": "generic"
                })).collect::<Vec<_>>(),
            }))
            .unwrap();
            let id = &mission.mission_id;
            store
                .assign_roles_with_store(id, &assignment, &workflows)
                .unwrap();
            let output = format!("checklist-result-{index}.json");
            let check = format!("node --test verify-checklist-{index}.cjs");
            let plan: MissionPlanProposal = serde_json::from_value(json!({
                "summary":"核对清单里的非空行，并生成一份本地结果",
                "tasks":[{
                    "id":"checklist", "title":"核对清单并生成结果", "objective":"核对非空行",
                    "read_paths":["checklist.txt"], "write_paths":[output],
                    "acceptance_criteria":["清单有 3 行"], "required_checks":[check],
                    "execution":{"executor":"personal.codex","role_id":role}
                }],
                "required_acceptance":["验收脚本通过"],
                "budget":{"max_rounds":4,"max_minutes":15,"max_repair_attempts":1}
            }))
            .unwrap();
            let planned = store.propose_plan(id, &plan).unwrap();
            store
                .confirm_plan(
                    id,
                    &planned.plan_sha256,
                    &["checklist".into()],
                    &[output.clone()],
                    &[],
                    &[],
                    "local-checklist-test",
                )
                .unwrap();
            let implementation = format!("local-checklist-implementation-{index}");
            let verification = format!("local-checklist-verification-{index}");
            store
                .begin_task_attempt(id, "checklist", &implementation)
                .unwrap();
            let run = std::process::Command::new("node")
                .args(["count-checklist.cjs", &output])
                .current_dir(&workspace)
                .output()
                .unwrap();
            assert!(run.status.success(), "{:?}", run);
            store
                .await_task_verification(id, "checklist", &implementation, "已生成本地清单结果")
                .unwrap();
            store
                .begin_verification_attempt(id, "checklist", &verification)
                .unwrap();
            let checks = crate::mission::run_required_checks(
                &workspace,
                &[check],
                Duration::from_secs(30),
                &|| Ok(false),
            );
            assert_eq!(checks.len(), 1);
            assert_eq!(checks[0].exit_code, 0, "{:?}", checks);
            store
                .append_event(
                    id,
                    "host_verification_checked",
                    "checklist",
                    "本地清单验收通过",
                    json!({
                        "plan_sha256": planned.plan_sha256, "implementation_run_id": implementation,
                        "verification_run_id": verification, "passed":true, "checks": checks
                    }),
                )
                .unwrap();
            let completed = store
                .record_verification_result(
                    id,
                    "checklist",
                    &implementation,
                    &verification,
                    true,
                    &[output],
                    "独立 Node 检查读回 3 行",
                )
                .unwrap();
            assert_eq!(completed.status, MissionStatus::Completed);
            let snapshot = store
                .handoff_source_snapshot("personal-workbench", &scope)
                .unwrap()
                .unwrap();
            assert_eq!(
                project_mission(&snapshot)["verified_deliveries"],
                json!([{
                    "title":"核对清单并生成结果", "evidence_count":1
                }])
            );
            println!("{} {}", scope, project_mission(&snapshot));
        }
    }

    fn feedback_handoff() -> Handoff {
        serde_json::from_value(json!({
            "work_item_id": "wi-feedback-fixture",
            "project_id": "fixture-project",
            "workspace_id": "fixture-binding",
            "route": "conversation",
            "title": "反馈验证",
            "draft": "反馈材料",
            "message_refs": ["dingtalk:org/group/message"]
        }))
        .unwrap()
    }

    #[test]
    #[ignore = "run with the isolated browser fixture and a fresh Agent profile"]
    fn workbench_browser_fixture_creates_one_local_mission_draft() {
        let fixture_path = std::env::var_os("HIMIND_WORKBENCH_FIXTURE").unwrap();
        let fixture: Value = serde_json::from_slice(&std::fs::read(fixture_path).unwrap()).unwrap();
        let handoff: Handoff = serde_json::from_value(fixture["handoff"].clone()).unwrap();
        assert_eq!(handoff.route, "mission");
        assert_eq!(handoff.permission, "workspace_write");
        assert!(handoff
            .message_refs
            .iter()
            .all(|reference| reference.starts_with("dingtalk:fixture-org/fixture-group/")));
        assert!(!handoff.message_refs.is_empty());
        validate(&handoff).unwrap();
        let root = std::path::PathBuf::from(std::env::var_os("HIMIND_AGENT_HOME").unwrap());
        assert!(root
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("private-pilot-"));
        assert!(std::fs::read_dir(&root).unwrap().next().is_none());
        let expert = root.join("experts/com.himind.expert.software-engineer/versions/1.0.0");
        std::fs::create_dir_all(&expert).unwrap();
        std::fs::write(
            expert.join("expert.json"),
            serde_json::to_vec(&json!({
                "schema_version": "expert.v1", "id": "com.himind.expert.software-engineer",
                "version": "1.0.0", "name": "Local fixture engineer",
                "instructions": "Review the local fixture."
            }))
            .unwrap(),
        )
        .unwrap();
        let workspace = fixture["workspace"].as_str().unwrap();
        let registry = Registry {
            projects: vec![RegistryProject {
                id: handoff.project_id.clone(),
                name: "Local fixture project".into(),
                status: "active".into(),
                ..Default::default()
            }],
            workspaces: vec![RegistryWorkspace {
                id: handoff.workspace_id.clone(),
                project_id: handoff.project_id.clone(),
                path: workspace.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let (_, workspace) = registered_workspace(&registry, &handoff).unwrap();
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway = CapabilityGateway::new(
            options,
            std::sync::Arc::new(std::sync::Mutex::new(
                crate::store::types::LocalWorkerStatus::default(),
            )),
        );
        let context = InvocationContext::tauri();
        let first = create_mission_draft(&gateway, &context, &handoff, &workspace).unwrap();
        let replay = create_mission_draft(&gateway, &context, &handoff, &workspace).unwrap();
        let id = first["mission_id"].as_str().unwrap();
        assert_eq!(replay["mission_id"], id);
        let missions = crate::mission::MissionStore::open_default().unwrap();
        let stored = missions.get(id).unwrap();
        assert_eq!(missions.list(20).unwrap().len(), 1);
        assert_eq!(
            stored.status,
            crate::mission::MissionStatus::AwaitingAssignment
        );
        assert!(handoff.draft.contains('\n'));
        assert!(!stored.objective.chars().any(char::is_control));
        assert!(stored.objective.contains(&handoff.work_item_id));
        assert!(
            stored.assignment.is_none() && stored.confirmation.is_none() && stored.tasks.is_empty()
        );
        let source = stored.handoff.unwrap();
        assert_eq!(
            source.source_reference,
            format!("work-item:{}", handoff.work_item_id)
        );
        assert_eq!(source.source_message_refs, handoff.message_refs);
        let readback = gateway
            .invoke(&context, "mission.get", json!({"mission_id": id}))
            .unwrap();
        assert_eq!(readback["mission_id"], id);
        println!(
            "work_item={} mission={} status={:?} source_count={} stored=1",
            handoff.work_item_id,
            id,
            stored.status,
            source.source_message_refs.len()
        );
    }

    #[test]
    fn workbench_handoff_requires_registered_directory_from_selected_project() {
        let current = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let mut registry = Registry::default();
        registry.projects.push(RegistryProject {
            id: "fixture-project".into(),
            name: "反馈项目".into(),
            status: "active".into(),
            ..Default::default()
        });
        registry.workspaces.push(RegistryWorkspace {
            id: "fixture-binding".into(),
            project_id: "fixture-project".into(),
            path: current.clone(),
            ..Default::default()
        });
        let mut request = feedback_handoff();
        assert!(validate(&request).is_ok());
        assert_eq!(
            registered_workspace(&registry, &request).unwrap().1,
            normalize_path(&current).unwrap()
        );
        request.workspace_id = "unregistered-binding".into();
        assert!(registered_workspace(&registry, &request).is_err());
        request.workspace_id = "fixture-binding".into();
        registry.projects[0].status = "archived".into();
        assert!(registered_workspace(&registry, &request).is_err());
    }

    #[test]
    fn workbench_handoff_reuses_unknown_and_accepted_session_requests() {
        let root = std::env::temp_dir().join(format!(
            "himind-feedback-handoff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let ledger = LocalRunLedger::new(root.join("runs.sqlite3"));
        let current = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let path = normalize_path(&current).unwrap();
        let request = feedback_handoff();
        let key = "work-item:wi-feedback-fixture:0";
        assert_eq!(
            conversation_target(&ledger, &request, "反馈项目", &path).unwrap()["request_id"],
            key
        );
        let fingerprint = "a".repeat(64);
        ledger
            .reserve_session_request(key, "create", &fingerprint, &json!({}))
            .unwrap();
        assert_eq!(
            conversation_target(&ledger, &request, "反馈项目", &path).unwrap()["request_id"],
            key
        );
        ledger
            .update_session_request(key, "prepared", "rejected", &json!({}))
            .unwrap();
        let retry = "work-item:wi-feedback-fixture:1";
        assert_eq!(
            conversation_target(&ledger, &request, "反馈项目", &path).unwrap()["request_id"],
            retry
        );
        ledger
            .reserve_session_request(retry, "create", &fingerprint, &json!({}))
            .unwrap();
        let session = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_CODEX,
            "fixture-native-session",
            Some(path.clone()),
            Some(request.project_id.clone()),
        )
        .unwrap();
        ledger.register_session_binding(&session).unwrap();
        ledger
            .update_session_request(retry, "prepared", "accepted", &json!({"session": session}))
            .unwrap();
        let reopened = conversation_target(
            &LocalRunLedger::new(root.join("runs.sqlite3")),
            &request,
            "反馈项目",
            &path,
        )
        .unwrap();
        assert_eq!(reopened["session_id"], session.session_id);
        assert_eq!(reopened["request_id"], retry);
        assert!(conversation_target(&ledger, &request, "反馈项目", "other-workspace").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
