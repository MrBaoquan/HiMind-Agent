use crate::capability::{service::CapabilityGateway, types::InvocationContext};
use crate::store::local_runs::LocalRunLedger;
use crate::workspace_registry::{normalize_path, Registry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use tauri::{AppHandle, Emitter, Manager};

pub(super) const ENTRY: &str = "host.personal-workbench.handoff.v1";
pub(crate) const PLUGIN: &str = "com.himind.work-log";
const VIEW: &str = "work-log.timeline";
pub(crate) const FEEDBACK_COLLECT: &str = "dingtalk.feedback.collect";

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

fn validate(handoff: &Handoff) -> Result<(), String> {
    if !(8..=90).contains(&handoff.work_item_id.len())
        || !handoff.work_item_id.starts_with("wi-")
        || !handoff
            .work_item_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || handoff.title.trim().is_empty()
        || handoff.title.chars().count() > 240
        || handoff.draft.trim().is_empty()
        || handoff.draft.chars().count() > 12_001
        || handoff.message_refs.len() > 200
        || handoff
            .message_refs
            .iter()
            .any(|reference| reference.len() > 2048 || !reference.starts_with("dingtalk:"))
    {
        return Err("反馈工作项或交接草稿无效".into());
    }
    Ok(())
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
    plugin: &str,
    view: &str,
    input: Value,
) -> Result<Value, String> {
    if plugin != PLUGIN || view != VIEW {
        return Err("插件视图未获准打开个人工作台交接".into());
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
