use crate::session_service::{workspace_history_snapshot_scoped, workspace_transcript_page};
use serde::Serialize;
use serde_json::json;
use serde_json::Value;
use std::collections::HashSet;
use std::error::Error;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

use crate::api::distribution::ExtensionDesiredState;
use crate::api::types::AgentTaskHistoryItem;
use crate::app::control_plane_provider;
use crate::app::extension_lock::ADHOC_SOURCE;
use crate::app::remote_clients;
use crate::app::status::local_worker_snapshot;
use crate::app::system::{
    is_agent_auto_start_enabled, local_agent_executable_metadata, open_agent_install_directory,
    open_folder as open_system_folder, open_url, set_agent_auto_start,
};
use crate::approval::manager::ApprovalManager;
use crate::capability::plugin::{registry_json, registry_json_for_control_plane};
use crate::capability::service::CapabilityGateway;
use crate::capability::types::InvocationContext;
use crate::remote::client::inner_admin_base;
use crate::skill::catalog_json;
use crate::store::credentials::{
    clear_local_inner_admin_credentials, local_login_status_json, local_unity_editor_settings,
    save_local_inner_admin_credentials, save_local_unity_editor_path,
};
use crate::store::types::LocalWorkerStatus;
use crate::{Options, VERSION};

#[derive(Clone)]
pub(crate) struct AgentState {
    pub worker_status: Arc<Mutex<LocalWorkerStatus>>,
    pub approval_manager: Arc<ApprovalManager>,
    pub capability_gateway: CapabilityGateway,
    pub port: u16,
    pub state_path: PathBuf,
    pub options: Options,
    pub dashboard_authorization: Arc<Mutex<crate::app::identity::DashboardAuthorizationFlow>>,
}

/// Native resource UI uses the same policy and contracts as MCP consumers.
#[tauri::command]
pub(crate) async fn asset_pack_request(
    state: State<'_, AgentState>,
    operation: String,
    input: Value,
) -> Result<Value, String> {
    if !crate::asset_pack::operations()
        .iter()
        .any(|(name, _, _)| *name == operation)
    {
        return Err("未知素材包操作".into());
    }
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        gateway
            .invoke(
                &InvocationContext::tauri(),
                &format!("asset.pack.{operation}"),
                input,
            )
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn pick_asset_pack_package() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("导入素材包")
        .add_filter("HiMind 素材包", &["hmpack"])
        .pick_file()
        .map(|path| crate::extension_workspace::display_path(&path))
}

#[tauri::command]
pub(crate) fn list_experts() -> Result<Vec<crate::expert::ExpertSummary>, String> {
    crate::expert::list().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn active_expert(
    workspace_root: Option<String>,
) -> Result<Option<crate::expert::ExpertActivation>, String> {
    let workspace = workspace_root
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    crate::expert::active_for_workspace(workspace.as_deref()).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn activate_expert(
    expert_id: String,
    version: Option<String>,
    workspace_root: Option<String>,
) -> Result<crate::expert::ExpertActivation, String> {
    let workspace = workspace_root
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    crate::expert::activate(&expert_id, version.as_deref(), workspace.as_deref())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn save_expert(
    input: crate::expert::ExpertDraftInput,
) -> Result<crate::expert::ExpertSummary, String> {
    crate::expert::save(input).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn pick_expert_package() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("选择 HiMind 专家包")
        .add_filter("HiMind 专家包", &["hmexpert", "zip"])
        .pick_file()
        .map(|path| crate::extension_workspace::display_path(&path))
}

#[tauri::command]
pub(crate) fn import_expert_package(path: String) -> Result<crate::expert::ExpertSummary, String> {
    crate::expert::import_package(std::path::Path::new(path.trim()))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn export_expert_package(
    expert_id: String,
    version: String,
) -> Result<crate::expert::ExpertPackageResult, String> {
    let file_name = format!("{}-{}.hmexpert", expert_id.trim(), version.trim());
    let Some(destination) = rfd::FileDialog::new()
        .set_title("导出专家包")
        .set_file_name(&file_name)
        .add_filter("HiMind 专家包", &["hmexpert"])
        .save_file()
    else {
        return Err("已取消导出".into());
    };
    crate::expert::export_package(&expert_id, &version, &destination)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn project_expert_to_client(
    expert_id: String,
    version: Option<String>,
    client_id: String,
    workspace_root: String,
) -> Result<crate::expert::ExpertProjectionReceipt, String> {
    crate::expert::project_to_client(
        &expert_id,
        version.as_deref(),
        &client_id,
        std::path::Path::new(workspace_root.trim()),
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn materialize_expert_project(
    workspace_root: String,
    expert_id: String,
    version: Option<String>,
) -> Result<crate::extension_projects::ExtensionProject, String> {
    let parent = crate::extension_workspace::validate_authoring_root(workspace_root.trim())?;
    crate::extension_projects::materialize_expert_project(&parent, &expert_id, version.as_deref())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn materialize_instruction_project(
    workspace_root: String,
    instruction_pack_id: String,
    version: Option<String>,
) -> Result<crate::extension_projects::ExtensionProject, String> {
    let parent = crate::extension_workspace::validate_authoring_root(workspace_root.trim())?;
    crate::extension_projects::materialize_instruction_project(
        &parent,
        &instruction_pack_id,
        version.as_deref(),
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn list_expert_drafts() -> Result<Vec<crate::expert::ExpertAuthoringDraft>, String> {
    crate::expert_authoring::list().map_err(|error| error.to_string())
}

fn require_candidate_sha256(expected: &str, actual: &str) -> Result<(), String> {
    let expected = expected.trim();
    if expected.len() != 64
        || !expected.bytes().all(|byte| {
            byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) || (b'A'..=b'F').contains(&byte)
        })
    {
        return Err("candidate_sha256 must be a 64-character hexadecimal digest".into());
    }
    if !expected.eq_ignore_ascii_case(actual) {
        return Err(
            "candidate changed; test or confirm the exact returned candidate SHA again".into(),
        );
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn test_expert_draft(
    window: tauri::Webview,
    expert_id: String,
    version: String,
    candidate_sha256: String,
) -> Result<crate::expert::ExpertAuthoringDraft, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let before =
        crate::expert_authoring::read(&expert_id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let tested =
        crate::expert_authoring::test(&expert_id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &tested.candidate_sha256)?;
    Ok(tested)
}

#[tauri::command]
pub(crate) fn confirm_expert_draft(
    window: tauri::Webview,
    expert_id: String,
    version: String,
    candidate_sha256: String,
) -> Result<crate::expert::ExpertAuthoringDraft, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let before =
        crate::expert_authoring::read(&expert_id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let confirmed = crate::expert_authoring::confirm(&expert_id, &version)
        .map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &confirmed.candidate_sha256)?;
    Ok(confirmed)
}

#[tauri::command]
pub(crate) async fn submit_expert_draft(
    expert_id: String,
    version: String,
    state: State<'_, AgentState>,
) -> Result<crate::expert::ExpertAuthoringDraft, String> {
    require_dashboard(&state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::expert_authoring::submit(&options, &agent_id, &expert_id, &version)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

fn dashboard_agent_user_client(
    state: &AgentState,
    required_scope: &str,
) -> Result<(String, String, reqwest::blocking::Client), String> {
    require_dashboard(state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    if agent_id.is_empty() {
        return Err("HiMind 账号尚未授权".to_string());
    }
    let access = crate::api::oauth::platform_access_token(&state.options, required_scope)
        .map_err(|error| error.to_string())?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    Ok((agent_id, access.token, client))
}

fn require_dashboard(state: &AgentState) -> Result<(), String> {
    if control_plane_provider::available(&state.options) {
        Ok(())
    } else {
        Err(control_plane_provider::unavailable_error(&state.options))
    }
}

#[tauri::command]
pub(crate) async fn get_dashboard_identity_status(
    state: State<'_, AgentState>,
) -> Result<crate::app::identity::DashboardIdentityStatus, String> {
    if !control_plane_provider::status(&state.options).enabled_by_user {
        // Independent mode has no Dashboard identity of its own. Clear only a
        // leftover Dashboard binding (e.g. after switching from connected
        // mode); a locally confirmed, unbounded full_access approval posture
        // must survive restarts instead of being reset on every identity poll.
        let settings = state.approval_manager.get_settings();
        if !settings.owner_user_id.trim().is_empty() || !settings.agent_id.trim().is_empty() {
            state.approval_manager.clear_identity()?;
        }
        return Ok(crate::app::identity::independent_status(&state.options));
    }
    let options = state.options.clone();
    let manager = Arc::clone(&state.approval_manager);
    tauri::async_runtime::spawn_blocking(move || {
        let status = crate::app::identity::identity_status(&options);
        match status.state.as_str() {
            // 读取本地授权文件失败（破损、被占用、正在被其它进程重写）不等于账号
            // 被撤销。以前这里会顺手 clear_identity()，于是瞬时的读失败会把本地
            // 授权姿态整块抹掉，用户被迫重新授权——一次读不到文件就清绑定是本末
            // 倒置。这里保留既有绑定，由 UI 提示「本地授权异常」并引导重新授权。
            "invalid_local_authorization" => {}
            _ if !status.user_id.trim().is_empty() && !status.agent_id.trim().is_empty() => {
                manager.bind_identity(&status.user_id, &status.agent_id)?;
            }
            _ => {
                // 只有工作台明确回答了「没有授权」时才清理本地绑定。
                manager.clear_identity()?;
            }
        }
        Ok(status)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_builtin_ai_activity(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let (agent_id, token, client) =
        dashboard_agent_user_client(&state, crate::api::oauth::AI_CONVERSATION_SCOPE)?;
    let response = client
        .get(format!(
            "{}/api/integrations/ai/runtime/sessions/activity",
            state.options.api_base().trim_end_matches('/')
        ))
        .bearer_auth(token)
        .header("X-HiMind-Agent-ID", agent_id)
        .header("X-HiMind-AI-Client", "himind-agent")
        .send()
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("Dashboard returned HTTP {}", response.status()));
    }
    response.json().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn start_dashboard_authorization(
    state: State<'_, AgentState>,
) -> Result<crate::app::identity::DashboardAuthorizationProgress, String> {
    // Explicitly choosing authorization is the user action that enables the
    // workbench provider preference. Availability remains false until the
    // binding is registered and authorization completes.
    if !state.options.mode().dashboard_enabled() {
        crate::app::runtime_mode::save(
            &state.state_path,
            crate::app::runtime_mode::AgentMode::Connected,
        )
        .map_err(|error| error.to_string())?;
        state
            .options
            .set_mode(crate::app::runtime_mode::AgentMode::Connected);
        state
            .approval_manager
            .add_log("info", "已启用 AI 工作台对接，等待账号授权");
    }
    crate::app::identity::start_authorization(
        state.options.clone(),
        Arc::clone(&state.dashboard_authorization),
        Arc::clone(&state.approval_manager),
    )
}

#[tauri::command]
pub(crate) fn get_dashboard_authorization_progress(
    state: State<'_, AgentState>,
) -> Result<crate::app::identity::DashboardAuthorizationProgress, String> {
    Ok(crate::app::identity::authorization_progress(
        &state.dashboard_authorization,
    ))
}

#[tauri::command]
pub(crate) fn cancel_dashboard_authorization(
    state: State<'_, AgentState>,
) -> Result<crate::app::identity::DashboardAuthorizationProgress, String> {
    crate::app::identity::cancel_authorization(&state.dashboard_authorization)
}

#[tauri::command]
pub(crate) fn open_dashboard_authorization_page(
    state: State<'_, AgentState>,
) -> Result<(), String> {
    let progress = crate::app::identity::authorization_progress(&state.dashboard_authorization);
    if progress.verification_uri_complete.trim().is_empty() {
        return Err("当前没有可打开的 Dashboard 授权页面".to_string());
    }
    open_url(&progress.verification_uri_complete).map_err(|error| error.to_string())
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct DashboardRevocationResult {
    pub mode: String,
    pub mode_persisted: bool,
    pub remote_revoked: bool,
    pub local_cleared: bool,
    pub warning: String,
}

#[tauri::command]
pub(crate) async fn revoke_dashboard_authorization(
    state: State<'_, AgentState>,
) -> Result<DashboardRevocationResult, String> {
    // Leaving Dashboard mode is a local decision. Persist it before any
    // network work so an unavailable or already-expired Dashboard can never
    // trap the Agent in connected mode.
    let mut warning = String::new();
    let mode_persisted = match crate::app::runtime_mode::save(
        &state.state_path,
        crate::app::runtime_mode::AgentMode::Independent,
    ) {
        Ok(()) => true,
        Err(error) => {
            state
                .approval_manager
                .add_log("error", &format!("停止工作台对接时无法保存偏好: {error}"));
            warning.push_str(
                "当前进程已停止工作台对接，但偏好无法写入本机；重启前请修复数据目录权限或完整性。",
            );
            false
        }
    };
    state
        .options
        .set_mode(crate::app::runtime_mode::AgentMode::Independent);
    let _ = crate::app::identity::cancel_authorization(&state.dashboard_authorization);

    let mut local_cleared = true;
    if let Err(error) = state.approval_manager.clear_identity() {
        local_cleared = false;
        state.approval_manager.add_log(
            "warn",
            &format!("停止工作台对接时清理审批身份失败: {error}"),
        );
    }

    let options = state.options.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        crate::api::oauth::revoke_authorization_best_effort(&options)
    })
    .await
    .unwrap_or_else(|error| crate::api::oauth::AuthorizationRevocationOutcome {
        remote_revoked: false,
        local_cleared: false,
        remote_error: error.to_string(),
        local_error: String::new(),
    });
    local_cleared &= outcome.local_cleared;

    if !outcome.remote_revoked {
        state.approval_manager.add_log(
            "warn",
            &format!(
                "已停止工作台对接，但远端撤销授权失败: {}",
                outcome.remote_error
            ),
        );
        if !warning.is_empty() {
            warning.push(' ');
        }
        warning.push_str("暂时无法通知工作台撤销远端授权，设备注册可能仍需在组织侧解除。");
    } else {
        state
            .approval_manager
            .add_log("info", "已退出 Dashboard 账号授权");
    }
    if !local_cleared {
        if !outcome.local_error.is_empty() {
            state.approval_manager.add_log(
                "warn",
                &format!("停止工作台对接时清理本地授权失败: {}", outcome.local_error),
            );
        }
        if !warning.is_empty() {
            warning.push(' ');
        }
        warning.push_str("本机授权记录未能完全清理，但重启后仍不会自动恢复工作台对接。");
    } else {
        state
            .approval_manager
            .add_log("info", "已取消 AI 工作台授权，停止对接");
    }
    Ok(DashboardRevocationResult {
        mode: crate::app::runtime_mode::AgentMode::Independent
            .as_str()
            .to_string(),
        mode_persisted,
        remote_revoked: outcome.remote_revoked,
        local_cleared,
        warning,
    })
}

#[tauri::command]
pub(crate) async fn test_mcp_connection(
    state: State<'_, AgentState>,
) -> Result<crate::app::ai_clients::McpConnectionTestResult, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::ai_clients::test_connection(&options).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_mcp_registry_snapshot(
    state: State<'_, AgentState>,
) -> Result<crate::app::mcp_registry::McpRegistrySnapshot, String> {
    crate::app::mcp_registry::public_snapshot(&state.state_path).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn get_mcp_targets(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::app::mcp_targets::McpTargetDescriptor>, String> {
    // 探测本机 AI 客户端要遍历安装目录与配置文件，秒级耗时。同步命令会在
    // WebView2 主线程上跑，期间整条 IPC 队列都会堵住，所以这里必须下沉到
    // 阻塞线程池。
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::mcp_targets::list(&options).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_instruction_targets(
    workspace_root: String,
) -> Result<Vec<crate::instruction_targets::InstructionTargetDescriptor>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::instruction_targets::discover_instruction_targets(std::path::Path::new(
            workspace_root.trim(),
        ))
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_workspace_instruction_context(
    workspace_root: String,
) -> Result<crate::instruction_pack::WorkspaceInstructionContext, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let workspace = crate::extension_workspace::validate_authoring_root(workspace_root.trim())?;
        crate::instruction_pack::workspace_context(&workspace).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn save_workspace_instruction_selection(
    state: State<'_, AgentState>,
    workspace_root: String,
    selected: Vec<crate::instruction_pack::InstructionPackRef>,
) -> Result<crate::instruction_pack::WorkspaceInstructionContext, String> {
    let workspace = crate::extension_workspace::validate_authoring_root(workspace_root.trim())?;
    let result = crate::instruction_pack::save_workspace_selection(&workspace, selected)
        .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!(
            "已更新工作区指令选择，会话将在下次启动时加载: {}",
            crate::extension_workspace::display_path(&workspace)
        ),
    );
    Ok(result)
}

#[tauri::command]
pub(crate) async fn inspect_ecc_repository(
    root: String,
) -> Result<crate::ecc_import::EccInspection, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::ecc_import::inspect_repository(std::path::Path::new(root.trim()))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn plan_instruction_projection(
    workspace_root: String,
    target: crate::instruction_projection::ProjectionTarget,
) -> Result<crate::instruction_projection::ProjectionPlan, String> {
    use crate::instruction_projection::InstructionAdapter;
    tauri::async_runtime::spawn_blocking(move || {
        let workspace = std::path::Path::new(workspace_root.trim());
        let home = crate::instruction_targets::instruction_home_for_client(&target.client_id);
        let overlays = crate::instruction_projection::overlays_from_target(&target)
            .map_err(|error| error.to_string())?;
        let snapshot =
            crate::workspace_instructions::resolve_with_overlays(workspace, &home, &overlays)
                .map_err(|error| error.to_string())?;
        let adapter = crate::instruction_projection::ManagedMarkdownAdapter::himind(
            target.adapter_id.clone(),
        );
        let mut observation = adapter
            .inspect(&target)
            .map_err(|error| error.to_string())?;
        if let Some(receipt) = crate::instruction_targets::load_projection_receipt(&target)
            .map_err(|error| error.to_string())?
        {
            observation.expected_managed_digest = receipt.managed_digest;
        }
        adapter
            .plan(&snapshot, &target, &observation)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn apply_instruction_projection(
    state: State<'_, AgentState>,
    plan: crate::instruction_projection::ProjectionPlan,
) -> Result<crate::instruction_projection::ProjectionReceipt, String> {
    use crate::instruction_projection::InstructionAdapter;
    let adapter =
        crate::instruction_projection::ManagedMarkdownAdapter::himind(plan.adapter_id.clone());
    let receipt = adapter.apply(&plan).map_err(|error| error.to_string())?;
    crate::instruction_targets::save_projection_receipt(&receipt)
        .map_err(|error| error.to_string())?;
    state
        .approval_manager
        .add_log("info", &format!("已应用工作区指令投影: {}", plan.client_id));
    Ok(receipt)
}

#[tauri::command]
pub(crate) fn rollback_instruction_projection(
    state: State<'_, AgentState>,
    receipt: crate::instruction_projection::ProjectionReceipt,
) -> Result<(), String> {
    use crate::instruction_projection::InstructionAdapter;
    let adapter =
        crate::instruction_projection::ManagedMarkdownAdapter::himind(receipt.adapter_id.clone());
    adapter
        .rollback(&receipt)
        .map_err(|error| error.to_string())?;
    crate::instruction_targets::remove_projection_receipt(&receipt)
        .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!("已回滚工作区指令投影: {}", receipt.client_id),
    );
    Ok(())
}

#[tauri::command]
pub(crate) fn inspect_mcp_target(
    state: State<'_, AgentState>,
    target_id: String,
) -> Result<serde_json::Value, String> {
    crate::app::mcp_targets::inspect(&state.options, &target_id).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn plan_mcp_registration(
    state: State<'_, AgentState>,
    target_id: String,
) -> Result<crate::app::mcp_registry::McpRegistrationPlan, String> {
    crate::app::mcp_targets::plan(&state.options, &target_id).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn apply_mcp_registration(
    state: State<'_, AgentState>,
    target_id: String,
    reset_invalid: Option<bool>,
) -> Result<crate::app::mcp_targets::McpTargetOperationResult, String> {
    let result =
        crate::app::mcp_targets::apply(&state.options, &target_id, reset_invalid.unwrap_or(false))
            .map_err(|error| error.to_string())?;
    state
        .approval_manager
        .add_log("info", &format!("已应用 MCP 注册目标: {target_id}"));
    Ok(result)
}

#[tauri::command]
pub(crate) fn apply_all_mcp_registrations(
    state: State<'_, AgentState>,
    detected_only: Option<bool>,
    reset_invalid: Option<bool>,
) -> Result<crate::app::mcp_targets::McpTargetBatchResult, String> {
    let result = crate::app::mcp_targets::apply_all(
        &state.options,
        detected_only.unwrap_or(true),
        reset_invalid.unwrap_or(false),
    )
    .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!(
            "已批量应用 MCP 注册目标: {} 成功, {} 失败",
            result.results.len(),
            result.failures.len()
        ),
    );
    Ok(result)
}

#[tauri::command]
pub(crate) fn remove_mcp_registration(
    state: State<'_, AgentState>,
    target_id: String,
) -> Result<crate::app::mcp_targets::McpTargetOperationResult, String> {
    let result = crate::app::mcp_targets::remove(&state.options, &target_id)
        .map_err(|error| error.to_string())?;
    state
        .approval_manager
        .add_log("info", &format!("已移除 MCP 注册目标: {target_id}"));
    Ok(result)
}

#[tauri::command]
pub(crate) fn remove_all_mcp_registrations(
    state: State<'_, AgentState>,
    detected_only: Option<bool>,
) -> Result<crate::app::mcp_targets::McpTargetBatchResult, String> {
    let result = crate::app::mcp_targets::remove_all(&state.options, detected_only.unwrap_or(true))
        .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!(
            "已批量移除 MCP 注册目标: {} 成功, {} 失败",
            result.results.len(),
            result.failures.len()
        ),
    );
    Ok(result)
}

#[tauri::command]
pub(crate) async fn test_mcp_server(
    state: State<'_, AgentState>,
    server_id: String,
) -> Result<crate::app::mcp_probe::McpProbeResult, String> {
    let state_path = state.state_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let server = crate::app::mcp_registry::get(&state_path, &server_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("MCP server not found: {server_id}"))?;
        Ok(crate::app::mcp_probe::probe_report(&server))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_agent_status(state: State<'_, AgentState>) -> Result<serde_json::Value, String> {
    let worker = local_worker_snapshot(&state.worker_status);
    let executable = local_agent_executable_metadata();
    let pending = state.approval_manager.list_pending();
    let login = local_login_status_json();
    let provider = control_plane_provider::status(&state.options);
    let current_task =
        state
            .options
            .task_execution()
            .map(|(task_id, task_type, execution_id, _)| {
                json!({
                    "task_id": task_id,
                    "task_type": task_type,
                    "execution_id": execution_id,
                    "status": "running",
                })
            });

    Ok(json!({
        "status": "online",
        "version": VERSION,
        "profile": crate::store::paths::profile_name(),
        "mode": state.options.mode().as_str(),
        "effective_mode": state.options.mode().as_str(),
        "pending_mode": state.options.pending_mode().as_str(),
        "requires_restart": state.options.mode() != state.options.pending_mode(),
        "dashboard_enabled": provider.enabled_by_user,
        "provider": provider.clone(),
        "control_plane": {
            "kind": state.options.mode().control_plane(),
            "enabled": provider.enabled_by_user,
            "available": provider.available,
            "worker_state": worker["dashboard_worker_state"],
            "worker_expected": worker["dashboard_worker_expected"],
            "worker_reason_code": worker["dashboard_worker_reason_code"],
        },
        "local_port": state.port,
        "dashboard_base": state.options.api_base(),
        "executable_name": executable["name"],
        "executable_path": executable["path"],
        "login_status": login["status"],
        "login_label": login["label"],
        "login_account": login["account"],
        "dashboard_worker_online": worker["dashboard_worker_online"],
        "dashboard_agent_id": worker["dashboard_agent_id"],
        "dashboard_worker_error": worker["dashboard_worker_error"],
        "dashboard_worker_state": worker["dashboard_worker_state"],
        "dashboard_worker_expected": worker["dashboard_worker_expected"],
        "dashboard_worker_reason_code": worker["dashboard_worker_reason_code"],
        "mcp_transport": worker["mcp_transport"],
        "local_service_expected": worker["local_service_expected"],
        "local_service_online": worker["local_service_online"],
        "local_service_error": worker["local_service_error"],
        "pending_approvals": pending.len(),
        "current_task": current_task,
    }))
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct AgentModeSettings {
    /// The value shown in settings. This is the pending value when a restart
    /// is required, so the panel can reflect the user's choice immediately.
    pub mode: String,
    pub effective_mode: String,
    pub pending_mode: String,
    pub dashboard_enabled: bool,
    pub requires_restart: bool,
}

#[tauri::command]
pub(crate) fn get_agent_mode(state: State<'_, AgentState>) -> Result<AgentModeSettings, String> {
    let effective = state.options.mode();
    let pending = state.options.pending_mode();
    Ok(AgentModeSettings {
        mode: pending.as_str().to_string(),
        effective_mode: effective.as_str().to_string(),
        pending_mode: pending.as_str().to_string(),
        dashboard_enabled: pending.dashboard_enabled(),
        requires_restart: effective != pending,
    })
}

#[tauri::command]
pub(crate) fn set_agent_mode(
    state: State<'_, AgentState>,
    mode: String,
) -> Result<AgentModeSettings, String> {
    let mode = crate::app::runtime_mode::AgentMode::parse(&mode)
        .ok_or_else(|| "AI 工作台开关只能是 connected 或 independent".to_string())?;
    crate::app::runtime_mode::save(&state.state_path, mode).map_err(|error| error.to_string())?;
    // 立即作用于运行时：Worker、投影与能力可见性都读同一个共享状态，
    // 因此不需要重启 Agent。
    state.options.set_mode(mode);
    state.approval_manager.add_log(
        "info",
        if mode.dashboard_enabled() {
            "已开启 AI 工作台对接"
        } else {
            "已关闭 AI 工作台对接，Agent 继续在本机运行"
        },
    );
    Ok(AgentModeSettings {
        mode: mode.as_str().to_string(),
        effective_mode: mode.as_str().to_string(),
        pending_mode: mode.as_str().to_string(),
        dashboard_enabled: mode.dashboard_enabled(),
        // 开关直接作用于运行时，不再存在“重启后生效”。
        requires_restart: false,
    })
}

#[tauri::command]
pub(crate) fn get_agent_update_status(
    state: State<'_, AgentState>,
) -> Result<crate::app::update_manager::AgentUpdateStatus, String> {
    crate::app::update_manager::load(&state.state_path).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn check_agent_update(
    state: State<'_, AgentState>,
) -> Result<crate::app::update_manager::AgentUpdateStatus, String> {
    let options = state.options.clone();
    let logs = Arc::clone(&state.approval_manager);
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::update_manager::check_now(&options)
            .inspect(|status| {
                logs.add_log(
                    "info",
                    if status.available_version.is_empty() {
                        "软件更新检查完成，当前已是最新版本".to_string()
                    } else {
                        format!("软件更新检查完成，发现 v{}", status.available_version)
                    }
                    .as_str(),
                )
            })
            .map_err(|error| {
                logs.add_log("error", &format!("软件更新检查失败: {error}"));
                error.to_string()
            })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn download_agent_update(
    state: State<'_, AgentState>,
) -> Result<crate::app::update_manager::AgentUpdateStatus, String> {
    let options = state.options.clone();
    let logs = Arc::clone(&state.approval_manager);
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::update_manager::download(&options)
            .inspect(|status| {
                logs.add_log(
                    "info",
                    &format!("软件更新下载完成: v{}", status.available_version),
                )
            })
            .map_err(|error| {
                logs.add_log("error", &format!("软件更新下载失败: {error}"));
                error.to_string()
            })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn cancel_agent_update_download(
    state: State<'_, AgentState>,
) -> Result<crate::app::update_manager::AgentUpdateStatus, String> {
    let status = crate::app::update_manager::cancel_download(&state.state_path)
        .map_err(|error| error.to_string())?;
    state
        .approval_manager
        .add_log("info", "已请求取消软件更新下载");
    Ok(status)
}

#[tauri::command]
pub(crate) fn set_agent_update_preferences(
    auto_check: bool,
    auto_download: bool,
    state: State<'_, AgentState>,
) -> Result<crate::app::update_manager::AgentUpdateStatus, String> {
    let status =
        crate::app::update_manager::set_preferences(&state.state_path, auto_check, auto_download)
            .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!(
            "软件更新策略已调整: 自动检查={}，自动下载={}",
            if status.auto_check {
                "开启"
            } else {
                "关闭"
            },
            if status.auto_download {
                "开启"
            } else {
                "关闭"
            },
        ),
    );
    Ok(status)
}

#[tauri::command]
pub(crate) fn install_agent_update(
    state: State<'_, AgentState>,
) -> Result<crate::app::update_manager::AgentUpdateStatus, String> {
    crate::app::update_manager::install(&state.options).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn get_pending_approvals(
    window: tauri::Webview,
    state: State<'_, AgentState>,
) -> Result<Vec<serde_json::Value>, String> {
    if !super::plugin_view_host::trusted_approval_view(&window) {
        return Err("APPROVAL_HOST_REQUIRED".into());
    }
    let approvals = state.approval_manager.list_pending();
    Ok(approvals
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "request_type": a.request_type,
                "title": a.title,
                "description": a.description,
                "timeout_seconds": a.timeout_seconds,
                "remaining_seconds": a.remaining_seconds,
                "created_at": a.created_at,
            })
        })
        .collect())
}

#[tauri::command]
pub(crate) fn get_approval_history(
    window: tauri::Webview,
    state: State<'_, AgentState>,
) -> Result<Vec<crate::approval::types::ApprovalFact>, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("APPROVAL_HOST_REQUIRED".into());
    }
    Ok(state.approval_manager.list_recent_facts())
}

#[tauri::command]
pub(crate) fn get_mission_follow_up_review(digest: String) -> Result<serde_json::Value, String> {
    crate::approval::policy::read_mission_follow_up_review(&digest)
}

#[tauri::command]
pub(crate) fn respond_approval(
    window: tauri::Webview,
    state: State<'_, AgentState>,
    id: String,
    approved: bool,
) -> Result<(), String> {
    if !super::plugin_view_host::trusted_approval_view(&window) {
        return Err("APPROVAL_HOST_REQUIRED".into());
    }
    state.approval_manager.respond(&id, approved)
}

#[tauri::command]
pub(crate) async fn get_approval_settings(
    window: tauri::Webview,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("APPROVAL_HOST_REQUIRED".into());
    }
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || approval_settings_snapshot(&state))
        .await
        .map_err(|error| error.to_string())?
}

fn approval_settings_snapshot(state: &AgentState) -> Result<serde_json::Value, String> {
    match crate::api::oauth::persisted_authorization_identity(&state.state_path) {
        Some((agent_id, user_id)) => state.approval_manager.bind_identity(&user_id, &agent_id)?,
        None => state.approval_manager.clear_identity()?,
    };
    let settings = state.approval_manager.get_settings();
    let effective_r1 = state.approval_manager.effective_mode_for_risk("R1");
    let effective_r2 = state.approval_manager.effective_mode_for_risk("R2");
    let effective_r3 = state.approval_manager.effective_mode_for_risk("R3");
    let effective_r4 = state.approval_manager.effective_mode_for_risk("R4");
    let now_unix = crate::approval::manager::unix_now();
    let acknowledged_valid = settings.risk_acknowledgement_valid(now_unix);
    let acknowledged_remaining =
        if acknowledged_valid && settings.risk_acknowledged_duration_seconds > 0 {
            settings
                .risk_acknowledged_at
                .saturating_add(settings.risk_acknowledged_duration_seconds)
                .saturating_sub(now_unix)
        } else {
            0
        };
    let auto_start =
        is_agent_auto_start_enabled(&state.options.api_base(), state.port, &state.state_path)
            .unwrap_or(false);
    Ok(json!({
        "schema_version": settings.schema_version,
        "effective_full_access": state.approval_manager.is_full_access(),
        "instance_id": state.approval_manager.instance_id(),
        "timeout_seconds": settings.timeout_seconds,
        "profile": settings.profile,
        "notification_mode": settings.notification_mode,
        "owner_user_id": settings.owner_user_id,
        "agent_id": settings.agent_id,
        "binding_updated_at": settings.binding_updated_at,
        "risk_acknowledged_at": settings.risk_acknowledged_at,
        "risk_acknowledged": acknowledged_valid,
        "risk_acknowledged_duration_seconds": settings.risk_acknowledged_duration_seconds,
        "risk_acknowledged_remaining_seconds": acknowledged_remaining,
        "effective_modes": {
            "read": effective_r1,
            "write": effective_r2,
            "high_risk": effective_r3,
            "system": effective_r4,
        },
        "auto_start": auto_start,
        "editors": local_unity_editor_settings().map_err(|error| error.to_string())?,
    }))
}

#[tauri::command]
pub(crate) fn set_approval_profile(
    window: tauri::Webview,
    state: State<'_, AgentState>,
    profile: String,
    confirmed: bool,
    duration_seconds: Option<u64>,
) -> Result<serde_json::Value, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("APPROVAL_HOST_REQUIRED".into());
    }
    state
        .approval_manager
        .update_profile_with_duration(&profile, confirmed, duration_seconds)?;
    state
        .approval_manager
        .add_log("warn", &format!("审批档位已调整为: {}", profile.trim()));
    let settings = state.approval_manager.get_settings();
    let acknowledged_valid =
        settings.risk_acknowledgement_valid(crate::approval::manager::unix_now());
    Ok(serde_json::json!({
        "profile": settings.profile,
        "notification_mode": settings.notification_mode,
        "owner_user_id": settings.owner_user_id,
        "agent_id": settings.agent_id,
        "risk_acknowledged": acknowledged_valid,
        "risk_acknowledged_duration_seconds": settings.risk_acknowledged_duration_seconds,
    }))
}

#[tauri::command]
pub(crate) fn set_approval_notification_mode(
    window: tauri::Webview,
    state: State<'_, AgentState>,
    mode: String,
) -> Result<serde_json::Value, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("APPROVAL_HOST_REQUIRED".into());
    }
    state.approval_manager.update_notification_mode(&mode)?;
    state
        .approval_manager
        .add_log("info", &format!("审批提醒方式已调整为: {}", mode.trim()));
    Ok(serde_json::json!({
        "profile": state.approval_manager.get_settings().profile,
        "notification_mode": state.approval_manager.get_settings().notification_mode,
    }))
}

#[tauri::command]
pub(crate) async fn get_remote_execution_settings(
    state: State<'_, AgentState>,
) -> Result<crate::app::remote_execution::RemoteExecutionSettings, String> {
    let state_path = state.state_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::remote_execution::load(&state_path).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn save_remote_execution_settings(
    state: State<'_, AgentState>,
    settings: crate::app::remote_execution::RemoteExecutionSettings,
    full_access_confirmed: Option<bool>,
) -> Result<crate::app::remote_execution::RemoteExecutionSettings, String> {
    let current =
        crate::app::remote_execution::load(&state.state_path).map_err(|error| error.to_string())?;
    // `full_access_confirmed` is the compatibility name of the Tauri payload;
    // it confirms the remote runtime sandbox change, not approval.profile.
    let entering_machine_unrestricted = settings.access_mode
        == crate::app::remote_execution::ACCESS_MODE_MACHINE_UNRESTRICTED
        && (current.access_mode != crate::app::remote_execution::ACCESS_MODE_MACHINE_UNRESTRICTED
            || (!current.enabled && settings.enabled));
    if entering_machine_unrestricted && full_access_confirmed != Some(true) {
        return Err("解除远程 AI 工作区限制必须在本机明确确认".to_string());
    }
    crate::app::remote_execution::save(&state.state_path, &settings)
        .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        if settings.enabled {
            "已更新远程任务设置"
        } else {
            "已关闭远程任务"
        },
    );
    Ok(settings)
}

#[tauri::command]
pub(crate) async fn get_remote_clients(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let state_path = state.state_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        remote_clients::overview(&state_path).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn detect_remote_clients(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let state_path = state.state_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        remote_clients::detect(&state_path).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn configure_remote_client(
    state: State<'_, AgentState>,
    vendor: String,
    path: String,
) -> Result<serde_json::Value, String> {
    remote_clients::configure(&vendor, &path, &state.state_path).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn pick_remote_client(vendor: String) -> Result<serde_json::Value, String> {
    let title = if vendor.to_ascii_lowercase().contains("todesk") {
        "选择 ToDesk 客户端程序"
    } else {
        "选择向日葵客户端程序"
    };
    let path = rfd::FileDialog::new()
        .set_title(title)
        .add_filter("Windows 可执行文件", &["exe"])
        .pick_file()
        .map(|value| value.to_string_lossy().to_string());
    Ok(json!({ "path": path }))
}

#[tauri::command]
pub(crate) async fn get_builtin_ai_runtime_status(
    _state: State<'_, AgentState>,
) -> Result<crate::runtime::builtin::BuiltinAIRuntimeStatus, String> {
    tauri::async_runtime::spawn_blocking(crate::runtime::builtin::status)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn set_approval_timeout(
    window: tauri::Webview,
    state: State<'_, AgentState>,
    seconds: u64,
) -> Result<(), String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("APPROVAL_HOST_REQUIRED".into());
    }
    state.approval_manager.update_timeout(seconds)?;
    state
        .approval_manager
        .add_log("info", &format!("审批超时已调整为 {seconds} 秒"));
    Ok(())
}

#[tauri::command]
pub(crate) fn get_local_login_status() -> Result<serde_json::Value, String> {
    Ok(local_login_status_json())
}

#[tauri::command]
pub(crate) fn save_local_login(
    state: State<'_, AgentState>,
    username: String,
    password: String,
) -> Result<serde_json::Value, String> {
    save_local_inner_admin_credentials(&username, &password).map_err(|e| e.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!("已更新内网平台登录账号: {}", username.trim()),
    );
    Ok(local_login_status_json())
}

#[tauri::command]
pub(crate) fn logout_local_login(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    clear_local_inner_admin_credentials().map_err(|e| e.to_string())?;
    state
        .approval_manager
        .add_log("info", "已清除内网平台本地登录凭据");
    Ok(local_login_status_json())
}

#[tauri::command]
pub(crate) fn open_dashboard_page(state: State<'_, AgentState>) -> Result<(), String> {
    open_url(&state.options.api_base()).map_err(|e| e.to_string())
}

/// Open an HTTP(S) link from the embedded DSH surface in the system browser.
/// The iframe cannot call Tauri IPC directly, so the proxy bridge forwards only
/// the narrow `himind:open-external` message and this command validates it again.
#[tauri::command]
pub(crate) fn open_external_url(url: String) -> Result<(), String> {
    crate::app::system::open_external_url_once(&url)
}

#[tauri::command]
pub(crate) async fn start_builtin_ai_session(
    state: State<'_, AgentState>,
    project_id: Option<String>,
    workspace_root: Option<String>,
) -> Result<String, String> {
    // Keep the legacy IPC arguments for callers from older frontends.
    let _ = (state, project_id, workspace_root);
    Err(crate::runtime::deepseek_harness::RETIRED.into())
}

#[tauri::command]
pub(crate) fn get_builtin_ai_session_notice(workspace_root: Option<String>) -> Option<String> {
    let _ = workspace_root;
    None
}

#[tauri::command]
pub(crate) fn list_builtin_ai_sessions() -> Vec<crate::app::ui::BuiltinAiSessionSnapshot> {
    Vec::new()
}

#[tauri::command]
pub(crate) fn stop_builtin_ai_session(workspace_root: String) -> Result<bool, String> {
    let _ = workspace_root;
    Ok(false)
}

#[tauri::command]
pub(crate) async fn open_builtin_ai_web(
    state: State<'_, AgentState>,
    project_id: Option<String>,
    workspace_root: Option<String>,
) -> Result<String, String> {
    start_builtin_ai_session(state, project_id, workspace_root).await
}

#[tauri::command]
pub(crate) async fn open_builtin_ai_window(
    state: State<'_, AgentState>,
    project_id: Option<String>,
    workspace_root: Option<String>,
) -> Result<String, String> {
    start_builtin_ai_session(state, project_id, workspace_root).await
}

#[tauri::command]
pub(crate) async fn sync_builtin_ai_models(
    state: State<'_, AgentState>,
) -> Result<crate::app::builtin_ai_model_sync::BuiltinAiModelSyncResult, String> {
    let _ = state;
    Err(crate::runtime::deepseek_harness::RETIRED.into())
}

#[tauri::command]
pub(crate) async fn get_builtin_ai_tool_context_summary(
    state: State<'_, AgentState>,
) -> Result<crate::runtime::builtin::BuiltinAIToolContextSummary, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::runtime::builtin::interactive_tool_context_summary(&options)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_builtin_ai_mcp_servers(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::app::mcp_registry::McpServerConfig>, String> {
    crate::app::mcp_registry::list_configs(&state.state_path).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn save_builtin_ai_mcp_server(
    state: State<'_, AgentState>,
    server: crate::app::mcp_registry::McpServerConfig,
) -> Result<crate::app::mcp_registry::McpServerConfig, String> {
    let server = crate::app::mcp_registry::upsert_config(&state.state_path, server)
        .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!("已保存 HiMind AI MCP 服务: {}", server.server_name),
    );
    Ok(server)
}

#[tauri::command]
pub(crate) fn delete_builtin_ai_mcp_server(
    state: State<'_, AgentState>,
    server_name: String,
) -> Result<bool, String> {
    let removed = crate::app::mcp_registry::remove_config(&state.state_path, &server_name)
        .map_err(|error| error.to_string())?;
    if removed {
        state
            .approval_manager
            .add_log("info", &format!("已删除 HiMind AI MCP 服务: {server_name}"));
    }
    Ok(removed)
}

#[tauri::command]
pub(crate) fn validate_builtin_ai_mcp_server(
    server: crate::app::mcp_registry::McpServerConfig,
) -> Result<(), String> {
    crate::app::mcp_registry::validate_config(&server)
}

#[tauri::command]
pub(crate) fn get_mcp_runtime_requirements() -> serde_json::Value {
    crate::app::mcp_probe::probe_requirements()
}

#[tauri::command]
pub(crate) fn get_mcp_catalog(
    state: State<'_, AgentState>,
) -> crate::app::mcp_catalog::CatalogView {
    crate::app::mcp_catalog::view(&state.state_path)
}

#[tauri::command]
pub(crate) async fn refresh_mcp_catalog(
    state: State<'_, AgentState>,
) -> Result<crate::app::mcp_catalog::CatalogView, String> {
    // 刷新要联网，必须离开主线程，否则窗口会卡住。
    let state_path = state.state_path.clone();
    tauri::async_runtime::spawn_blocking(move || crate::app::mcp_catalog::refresh(&state_path))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn install_mcp_catalog_entry(
    state: State<'_, AgentState>,
    request: crate::app::mcp_catalog::InstallRequest,
) -> Result<crate::app::mcp_registry::McpServerConfig, String> {
    let config = crate::app::mcp_catalog::install(&state.state_path, &request)?;
    state.approval_manager.add_log(
        "info",
        &format!("已从目录安装 HiMind AI MCP 服务: {}", config.server_name),
    );
    Ok(config)
}

#[tauri::command]
pub(crate) fn reload_builtin_ai_tool_context() {}

#[tauri::command]
pub(crate) fn open_inner_admin_page() -> Result<(), String> {
    open_url(&format!(
        "{}/admin/personal/software_code",
        inner_admin_base()
    ))
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn open_agent_directory() -> Result<(), String> {
    open_agent_install_directory().map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn show_main_window(app: AppHandle) -> Result<(), String> {
    let Some(window) = app.get_webview_window("main") else {
        crate::app::crash::record_event("error", "用户请求显示主窗口，但主窗口不存在");
        return Err("主窗口不存在；请运行 diagnostics check 并导出诊断包".to_string());
    };
    window.show().map_err(|error| {
        crate::app::crash::record_event("error", &format!("用户请求显示主窗口失败：{error}"));
        error.to_string()
    })?;
    window.set_focus().map_err(|error| {
        crate::app::crash::record_event("warn", &format!("主窗口置前失败：{error}"));
        error.to_string()
    })
}

#[tauri::command]
pub(crate) async fn open_settings_window(
    app: AppHandle,
    panel: Option<String>,
    section: Option<String>,
    tab: Option<String>,
    ai_tab: Option<String>,
    field: Option<String>,
) -> Result<(), String> {
    crate::app::ui::open_settings_window_at_field(
        &app,
        panel.as_deref(),
        section.as_deref(),
        tab.as_deref(),
        ai_tab.as_deref(),
        field.as_deref(),
    )
}

#[tauri::command]
pub(crate) fn window_start_dragging(window: WebviewWindow) -> Result<(), String> {
    window.start_dragging().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn window_minimize(window: WebviewWindow) -> Result<(), String> {
    window.minimize().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn window_toggle_maximize(window: WebviewWindow) -> Result<(), String> {
    let maximized = window.is_maximized().map_err(|error| error.to_string())?;
    if maximized {
        window.unmaximize().map_err(|error| error.to_string())
    } else {
        window.maximize().map_err(|error| error.to_string())
    }
}

#[tauri::command]
pub(crate) fn window_close(window: WebviewWindow) -> Result<(), String> {
    // 关闭窗口保留 Agent 常驻托盘，与原生关闭行为一致。
    window.hide().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn quit_agent(app: AppHandle) -> Result<(), String> {
    super::plugin_view_host::guard_exit()?;
    app.exit(0);
    Ok(())
}

#[tauri::command]
pub(crate) fn set_auto_start(
    state: State<'_, AgentState>,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    let auto_start = set_agent_auto_start(
        enabled,
        &state.options.api_base(),
        state.port,
        &state.state_path,
    )
    .map_err(|e| e.to_string())?;
    state.approval_manager.add_log(
        "info",
        if auto_start {
            "已启用 Agent 开机自启"
        } else {
            "已关闭 Agent 开机自启"
        },
    );
    Ok(json!({ "auto_start": auto_start }))
}

#[tauri::command]
pub(crate) fn pick_unity_editor() -> Result<serde_json::Value, String> {
    let path = rfd::FileDialog::new()
        .set_title("选择 Unity 编辑器")
        .add_filter("Unity 编辑器", &["exe"])
        .pick_file()
        .map(|value| value.to_string_lossy().to_string());
    Ok(json!({ "path": path }))
}

#[tauri::command]
pub(crate) fn save_unity_editor(
    path: String,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let settings = save_local_unity_editor_path(&path).map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        if path.trim().is_empty() {
            "Unity 编辑器已恢复为工作流默认值"
        } else {
            "Unity 编辑器本机覆盖已更新"
        },
    );
    Ok(settings)
}

#[tauri::command]
pub(crate) fn pick_engine_editor(engine: String) -> Result<serde_json::Value, String> {
    let unreal = engine.trim().eq_ignore_ascii_case("unreal");
    let (title, filter) = if unreal {
        ("选择 Unreal 编辑器", "UnrealEditor.exe")
    } else {
        ("选择 Unity 编辑器", "Unity.exe")
    };
    let path = rfd::FileDialog::new()
        .set_title(title)
        .add_filter(filter, &["exe"])
        .pick_file()
        .map(|value| value.to_string_lossy().to_string());
    Ok(json!({ "path": path }))
}

#[tauri::command]
pub(crate) fn save_engine_editor(
    engine: String,
    path: String,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let label = if engine.trim().eq_ignore_ascii_case("unreal") {
        "Unreal 编辑器"
    } else {
        "Unity 编辑器"
    };
    let settings = crate::store::credentials::save_local_engine_editor_path(&engine, &path)
        .map_err(|error| error.to_string())?;
    let message = if path.trim().is_empty() {
        format!("{label}已恢复为自动发现")
    } else {
        format!("{label}本机覆盖已更新")
    };
    state.approval_manager.add_log("info", &message);
    Ok(settings)
}

#[tauri::command]
pub(crate) fn list_engine_installations() -> serde_json::Value {
    crate::store::credentials::engine_installations_value()
}

#[tauri::command]
pub(crate) fn get_agent_logs(
    state: State<'_, AgentState>,
) -> Result<Vec<serde_json::Value>, String> {
    let logs = state.approval_manager.get_logs();
    Ok(logs
        .iter()
        .map(|l| {
            json!({
                "time": l.time,
                "level": l.level,
                "message": l.message,
            })
        })
        .collect())
}

#[tauri::command]
pub(crate) fn export_agent_diagnostics(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let file_name = format!("himind-agent-diagnostics-{}.zip", diagnostics_unix_now());
    let Some(destination) = rfd::FileDialog::new()
        .set_title("导出 HiMind Agent 诊断包")
        .set_file_name(&file_name)
        .add_filter("ZIP 诊断包", &["zip"])
        .save_file()
    else {
        return Ok(json!({ "canceled": true }));
    };
    let worker = state
        .worker_status
        .lock()
        .map_err(|_| "Agent Worker 状态不可用".to_string())?;
    let path = crate::app::diagnostics::export_bundle(&destination, &state.options, &worker)
        .map_err(|error| error.to_string())?;
    drop(worker);
    state
        .approval_manager
        .add_log("info", "已导出脱敏 Agent 诊断包");
    Ok(json!({ "canceled": false, "path": path.to_string_lossy() }))
}

fn diagnostics_unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[tauri::command]
pub(crate) fn get_agent_backup_scope() -> Result<serde_json::Value, String> {
    Ok(json!({
        "entries": crate::app::backup::scope_entries(),
        "minPassphraseChars": crate::app::backup::min_passphrase_chars(),
        "format": crate::app::backup::FORMAT_ID,
        "formatVersion": crate::app::backup::FORMAT_VERSION,
    }))
}

#[tauri::command]
pub(crate) fn export_agent_backup(
    state: State<'_, AgentState>,
    passphrase: Option<String>,
    include_device_identity: Option<bool>,
) -> Result<serde_json::Value, String> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let file_name = format!("himind-agent-backup-{stamp}.zip");
    let Some(destination) = rfd::FileDialog::new()
        .set_title("导出 HiMind Agent 备份包")
        .set_file_name(&file_name)
        .add_filter("HiMind Agent 备份包", &["zip"])
        .save_file()
    else {
        return Ok(json!({ "canceled": true }));
    };

    let passphrase = passphrase.filter(|value| !value.trim().is_empty());
    let request = crate::app::backup::ExportRequest {
        destination,
        passphrase,
        include_device_identity: include_device_identity.unwrap_or(false),
    };
    let report = crate::app::backup::export(&request).map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!(
            "已导出 Agent 备份包（{} 个文件，{} 项凭据）",
            report.file_count, report.credentials
        ),
    );
    Ok(json!({ "canceled": false, "report": report }))
}

#[tauri::command]
pub(crate) fn inspect_agent_backup(path: Option<String>) -> Result<serde_json::Value, String> {
    let path = match path.filter(|value| !value.trim().is_empty()) {
        Some(path) => PathBuf::from(path),
        None => {
            let Some(picked) = rfd::FileDialog::new()
                .set_title("选择 HiMind Agent 备份包")
                .add_filter("HiMind Agent 备份包", &["zip"])
                .pick_file()
            else {
                return Ok(json!({ "canceled": true }));
            };
            picked
        }
    };
    let report = crate::app::backup::inspect(&path).map_err(|error| error.to_string())?;
    Ok(json!({ "canceled": false, "report": report }))
}

#[tauri::command]
pub(crate) fn import_agent_backup(
    state: State<'_, AgentState>,
    path: Option<String>,
    passphrase: Option<String>,
) -> Result<serde_json::Value, String> {
    let path = match path.filter(|value| !value.trim().is_empty()) {
        Some(path) => PathBuf::from(path),
        None => {
            let Some(picked) = rfd::FileDialog::new()
                .set_title("选择要恢复的 HiMind Agent 备份包")
                .add_filter("HiMind Agent 备份包", &["zip"])
                .pick_file()
            else {
                return Ok(json!({ "canceled": true }));
            };
            picked
        }
    };
    let passphrase = passphrase.filter(|value| !value.trim().is_empty());
    let report = crate::app::backup::restore(&path, passphrase.as_deref())
        .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "warn",
        &format!(
            "已从备份包恢复 {} 个文件，恢复前快照：{}",
            report.restored.len(),
            report.snapshot
        ),
    );
    Ok(json!({ "canceled": false, "report": report }))
}

#[tauri::command]
pub(crate) async fn get_agent_storage_report(
    keep: Option<u32>,
) -> Result<serde_json::Value, String> {
    let keep = keep
        .map(|value| value as usize)
        .unwrap_or(crate::app::storage::DRAFT_KEEP_DEFAULT);
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::storage::report(keep)
            .map(|report| json!({ "report": report }))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_environment_status() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        crate::environment::status(&json!({})).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn install_environment(
    plugin_id: String,
    environment_id: String,
    path: Option<String>,
    dry_run: Option<bool>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut input = json!({
            "plugin_id": plugin_id,
            "environment_id": environment_id,
            "dry_run": dry_run.unwrap_or(false),
        });
        if let Some(path) = path.filter(|value| !value.trim().is_empty()) {
            input["path"] = json!(path);
        }
        crate::environment::install(&input).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn verify_environment(id: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::environment::verify(&json!({ "id": id })).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn remove_environment(
    id: String,
    version: String,
    force: Option<bool>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::environment::remove(&json!({
            "id": id,
            "version": version,
            "force": force.unwrap_or(false),
        }))
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn set_environment_root(root: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::environment::set_location(&json!({ "root": root }))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn migrate_environment_root(
    root: String,
    dry_run: Option<bool>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::environment::migrate_location(&json!({
            "root": root,
            "dry_run": dry_run.unwrap_or(false),
        }))
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn cleanup_agent_drafts(
    state: State<'_, AgentState>,
    keep: Option<u32>,
) -> Result<serde_json::Value, String> {
    let keep = keep.unwrap_or(crate::app::storage::DRAFT_KEEP_DEFAULT as u32) as usize;
    let report = tauri::async_runtime::spawn_blocking(move || {
        crate::app::storage::cleanup_drafts(keep).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())??;
    log_storage_cleanup(&state, "拓展开发草稿", &report);
    Ok(
        json!({ "report": report.report, "removed": report.removed, "freed_bytes": report.freed_bytes, "failures": report.failures }),
    )
}

#[tauri::command]
pub(crate) async fn cleanup_agent_versions(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let report = tauri::async_runtime::spawn_blocking(|| {
        crate::app::storage::cleanup_versions().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())??;
    log_storage_cleanup(&state, "程序旧版本", &report);
    Ok(
        json!({ "report": report.report, "removed": report.removed, "freed_bytes": report.freed_bytes, "failures": report.failures }),
    )
}

#[tauri::command]
pub(crate) async fn cleanup_agent_development_versions(
    state: State<'_, AgentState>,
    keep: Option<u32>,
) -> Result<serde_json::Value, String> {
    let keep =
        keep.unwrap_or(crate::app::storage::DEVELOPMENT_VERSION_KEEP_DEFAULT as u32) as usize;
    let report = tauri::async_runtime::spawn_blocking(move || {
        crate::app::storage::cleanup_development_versions(keep).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())??;
    log_storage_cleanup(&state, "拓展开发版本槽", &report);
    Ok(
        json!({ "report": report.report, "removed": report.removed, "freed_bytes": report.freed_bytes, "failures": report.failures }),
    )
}

#[tauri::command]
pub(crate) async fn cleanup_agent_cache(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let report = tauri::async_runtime::spawn_blocking(|| {
        crate::app::storage::cleanup_cache().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())??;
    log_storage_cleanup(&state, "缓存与临时文件", &report);
    Ok(
        json!({ "report": report.report, "removed": report.removed, "freed_bytes": report.freed_bytes, "failures": report.failures }),
    )
}

/// 清理结果只写进日志：这一屏的结论由界面展示，日志留给排查「空间为什么没变」。
fn log_storage_cleanup(
    state: &State<'_, AgentState>,
    label: &str,
    outcome: &crate::app::storage::CleanupOutcome,
) {
    state.approval_manager.add_log(
        if outcome.failures.is_empty() {
            "info"
        } else {
            "warn"
        },
        &format!(
            "已清理{label}：{} 项，释放 {} 字节{}",
            outcome.removed,
            outcome.freed_bytes,
            if outcome.failures.is_empty() {
                String::new()
            } else {
                format!("，{} 项失败", outcome.failures.len())
            }
        ),
    );
}

#[tauri::command]
pub(crate) fn pick_storage_location() -> Result<serde_json::Value, String> {
    let Some(picked) = rfd::FileDialog::new()
        .set_title("选择 HiMind Agent 数据位置")
        .pick_folder()
    else {
        return Ok(json!({ "canceled": true }));
    };
    Ok(json!({ "canceled": false, "path": picked.to_string_lossy() }))
}

#[tauri::command]
pub(crate) fn plan_storage_migration(target: String) -> Result<serde_json::Value, String> {
    let plan =
        crate::app::data_location::plan(Path::new(&target)).map_err(|error| error.to_string())?;
    Ok(json!({ "plan": plan }))
}

#[tauri::command]
pub(crate) fn queue_storage_migration(
    state: State<'_, AgentState>,
    target: String,
) -> Result<serde_json::Value, String> {
    let plan =
        crate::app::data_location::queue(Path::new(&target)).map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!(
            "已排队数据位置迁移：{} → {}（{} 项，{} 字节）",
            plan.source, plan.target, plan.entries, plan.bytes
        ),
    );
    Ok(json!({ "queued": true, "plan": plan }))
}

#[tauri::command]
pub(crate) fn cancel_storage_migration() -> Result<bool, String> {
    Ok(crate::app::data_location::cancel())
}

#[tauri::command]
pub(crate) fn dismiss_storage_migration_result() -> Result<bool, String> {
    Ok(crate::app::data_location::dismiss_result())
}

/// 重启当前进程。数据迁移的复制阶段只在启动早期做，队列落盘后必须重启才生效。
#[tauri::command]
pub(crate) fn restart_agent(app: AppHandle) -> Result<(), String> {
    app.restart()
}

#[tauri::command]
pub(crate) fn get_svn_connections() -> Result<serde_json::Value, String> {
    let items = crate::svn::service::list_connections().map_err(|error| error.to_string())?;
    Ok(json!({ "items": items }))
}

#[tauri::command]
pub(crate) fn save_svn_connection(
    request: crate::svn::types::SaveSvnConnectionRequest,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let connection =
        crate::svn::service::save_connection(request).map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!("已保存公司 SVN 凭据: {}", connection.username),
    );
    Ok(json!({ "connection": connection }))
}

#[tauri::command]
pub(crate) fn remove_svn_connection(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let removed = crate::svn::service::remove_connection().map_err(|error| error.to_string())?;
    if removed {
        state
            .approval_manager
            .add_log("info", "已删除公司 SVN 凭据");
    }
    Ok(json!({ "removed": removed }))
}

#[tauri::command]
pub(crate) fn test_svn_connection(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let result = crate::svn::service::test_connection().map_err(|error| error.to_string())?;
    state
        .approval_manager
        .add_log("info", "公司 SVN 连接验证成功");
    Ok(result)
}

#[tauri::command]
pub(crate) async fn get_plugin_registry(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let control_plane_enabled = control_plane_provider::available(&state.options);
    tauri::async_runtime::spawn_blocking(move || {
        registry_json_for_control_plane(control_plane_enabled).map_err(|e| e.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_extension_sources(
) -> Result<crate::app::extension_source::ExtensionSourceSettings, String> {
    crate::app::extension_source::settings().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn add_extension_source(
    name: String,
    repository: String,
    reference: String,
    catalog_path: Option<String>,
    verification: Option<String>,
) -> Result<crate::app::extension_source::ExtensionSourceSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let settings = crate::app::extension_source::add_github_source(
            &name,
            &repository,
            &reference,
            catalog_path.as_deref(),
            verification.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        Ok(settings)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn add_local_extension_source(
    name: String,
    root: String,
    catalog_path: Option<String>,
) -> Result<crate::app::extension_source::ExtensionSourceSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let settings =
            crate::app::extension_source::add_local_source(&name, &root, catalog_path.as_deref())
                .map_err(|error| error.to_string())?;
        Ok(settings)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn pick_local_extension_source_dir() -> Result<Option<String>, String> {
    let path = rfd::FileDialog::new()
        .set_title("选择本地扩展源聚合目录")
        .pick_folder()
        .ok_or("已取消选择本地扩展源目录")?;
    let root = path.canonicalize().map_err(|error| error.to_string())?;
    Ok(Some(crate::extension_workspace::display_path(&root)))
}

#[tauri::command]
pub(crate) async fn update_extension_source(
    source_id: String,
    enabled: bool,
    auto_update: bool,
    verification: Option<String>,
) -> Result<crate::app::extension_source::ExtensionSourceSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let settings = crate::app::extension_source::update_source(
            &source_id,
            enabled,
            auto_update,
            verification.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        Ok(settings)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn remove_extension_source(
    source_id: String,
) -> Result<crate::app::extension_source::ExtensionSourceSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let settings = crate::app::extension_source::remove_source(&source_id)
            .map_err(|error| error.to_string())?;
        Ok(settings)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_extension_source_snapshot(
) -> Result<crate::app::extension_source::ExtensionSourceSnapshot, String> {
    tauri::async_runtime::spawn_blocking(|| {
        crate::app::extension_source::refresh_snapshot().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn set_extension_unit_acquisition(
    unit_key: String,
    acquisition: String,
) -> Result<crate::app::extension_source::ExtensionSourceSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let acquisition = match acquisition.as_str() {
            "remote" => crate::app::extension_source::ExtensionSourceAcquisition::Remote,
            "local" => crate::app::extension_source::ExtensionSourceAcquisition::Local,
            other => return Err(format!("取用模式无效: {other}")),
        };
        crate::app::extension_source::set_unit_acquisition(&unit_key, acquisition)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn install_extension_unit(
    state: State<'_, AgentState>,
    unit_key: String,
    source_id: String,
) -> Result<crate::app::extension_source::ExtensionUnitInstallReport, String> {
    let report = tauri::async_runtime::spawn_blocking(move || {
        crate::app::extension_source::install_unit_bound(&unit_key, Some(&source_id))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())??;
    let capability_facts = skill_capability_facts(&state)?;
    for skill in &report.skills {
        if let Ok(Some(record)) = crate::skill::store::SkillStore::new().get_record(&skill.asset_id)
        {
            let _ =
                crate::skill::sync_record_to_supported_clients(&record, VERSION, &capability_facts);
        }
    }
    Ok(report)
}

#[tauri::command]
pub(crate) async fn get_extension_provenance(
) -> Result<Vec<crate::app::extension_source::ExtensionProvenance>, String> {
    // 读本机扩展台账要遍历来源目录，放到阻塞线程池，别占着 WebView 的
    // 主线程把同一时刻的其它请求一起堵住。
    tauri::async_runtime::spawn_blocking(|| {
        crate::app::extension_source::list_provenance().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 列出可更新的扩展并给出批量更新分组。分组依赖本机安装台账，
/// 放在后端算，避免前端再实现一份来源核对逻辑而与安装层不一致。
#[tauri::command]
pub(crate) async fn plan_extension_updates(
) -> Result<Vec<crate::app::extension_source::ExtensionUpdateCandidate>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        crate::app::extension_source::plan_extension_updates().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 一键批量更新。逐项独立成败，并把每一项的进度推给窗口，
/// 让「正在更新第 N/M 项」在长任务里可见。
#[tauri::command]
pub(crate) async fn apply_extension_updates(
    app: AppHandle,
    state: State<'_, AgentState>,
    targets: Vec<crate::app::extension_source::ExtensionUpdateTarget>,
) -> Result<crate::app::extension_source::ExtensionBatchUpdateReport, String> {
    crate::app::extension_source::reset_extension_update_cancel();
    let report = tauri::async_runtime::spawn_blocking(move || {
        crate::app::extension_source::apply_extension_updates(
            &targets,
            crate::app::extension_source::extension_update_cancel_flag(),
            |progress| {
                let _ = app.emit("himind:extension-update-progress", progress);
            },
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())??;
    // 技能更新后必须重新投射到本机 AI 客户端（全局目录 / 已投放的项目目录），
    // 否则本机客户端读到的还是旧版本。
    let capability_facts = skill_capability_facts(&state)?;
    for outcome in &report.outcomes {
        if outcome.asset_kind != "skill" || outcome.status != "updated" {
            continue;
        }
        if let Ok(Some(record)) =
            crate::skill::store::SkillStore::new().get_record(&outcome.asset_id)
        {
            let _ =
                crate::skill::sync_record_to_supported_clients(&record, VERSION, &capability_facts);
        }
    }
    Ok(report)
}

/// 批量更新只取消「还没开始安装」的项，不打断正在写入的单个扩展。
#[tauri::command]
pub(crate) fn cancel_extension_updates() {
    crate::app::extension_source::cancel_extension_updates();
}

#[tauri::command]
pub(crate) fn get_extension_lock() -> Result<crate::app::extension_lock::ExtensionLockFile, String>
{
    crate::app::extension_lock::load().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn import_local_plugin(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = rfd::FileDialog::new()
            .set_title("导入本地 HiMind 插件")
            .add_filter("HiMind 插件", &["hmpkg"])
            .pick_file()
            .or_else(|| {
                rfd::FileDialog::new()
                    .set_title("选择 HiMind 插件目录")
                    .pick_folder()
            })
        else {
            return Err("已取消导入插件".to_string());
        };
        crate::app::plugin_manager::install_local_package_from_source(&path, ADHOC_SOURCE)
            .map_err(|error| error.to_string())?;
        registry_json_for_control_plane(control_plane_provider::available(&state.options))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn import_github_plugin(
    repository: String,
    reference: String,
    subpath: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::github_source::import_plugin(
            &repository,
            &reference,
            subpath.as_deref().unwrap_or(""),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn import_github_plugin_url(
    source_url: String,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::github_source::import_plugin(&source_url, "", "")
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_extension_desired_state(
    state: State<'_, AgentState>,
) -> Result<ExtensionDesiredState, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        require_dashboard(&state)?;
        let agent_id = local_worker_snapshot(&state.worker_status)
            .get("dashboard_agent_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        let credential = state.options.agent_credential();
        if agent_id.is_empty() || credential.trim().is_empty() {
            return Err("HiMind 账号尚未授权".to_string());
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|error| error.to_string())?;
        crate::api::distribution::extension_desired_state(
            &client,
            &state.options.api_base(),
            &agent_id,
            &credential,
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_agent_task_history(
    state: State<'_, AgentState>,
    limit: Option<usize>,
) -> Result<Vec<AgentTaskHistoryItem>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        require_dashboard(&state)?;
        let agent_id = local_worker_snapshot(&state.worker_status)
            .get("dashboard_agent_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        let credential = state.options.agent_credential();
        if agent_id.is_empty() || credential.trim().is_empty() {
            return Err("HiMind 账号尚未授权".to_string());
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|error| error.to_string())?;
        crate::api::client::list_task_history(
            &client,
            &state.options.api_base(),
            &agent_id,
            &credential,
            limit.unwrap_or(50).clamp(1, 100),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 本机活动列表：工作流运行与技能运行统一成一份只读视图。
/// 工作台下发任务仍走工作台历史接口，两种模式都能读到本机这部分。
#[tauri::command]
pub(crate) async fn list_local_activity(
    limit: Option<usize>,
) -> Result<Vec<serde_json::Value>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::local_activity::list(limit).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_agent_capabilities(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::capability::types::CapabilityDescriptor>, String> {
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        gateway
            .list_capabilities(&InvocationContext::tauri())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 本机推理网关的用量（ADR 0113）。来源是网关台账，与平台口径完全分开：
/// 这里只有 Token 与调用次数，没有金额。
#[tauri::command]
pub(crate) async fn get_local_usage_overview(
    range: Option<String>,
) -> Result<serde_json::Value, String> {
    let days = match range.as_deref().unwrap_or("7d") {
        "today" => 1,
        "30d" => 30,
        _ => 7,
    };
    tauri::async_runtime::spawn_blocking(move || Ok(crate::store::local_usage::overview(days)))
        .await
        .map_err(|error| error.to_string())?
}

/// 网关状态与注入矩阵的只读快照。
#[tauri::command]
pub(crate) fn get_inference_gateway_status(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    inference_gateway_status_value(&state.options)
}

fn inference_gateway_status_value(options: &Options) -> Result<serde_json::Value, String> {
    let (running, url, port, last_error, notice) = crate::app::inference_gateway::status();
    let _registry =
        crate::store::ai_registry::lock().map_err(|_| "AI 服务注册锁不可用，网关状态未知。")?;
    let legacy_compatibility =
        crate::app::ai_provider_import::gateway_legacy_compatibility_status(options);
    // Preserve listener identity even when the binding directory is unavailable.
    // Null means unknown; an empty array would incorrectly claim no clients.
    let unavailable = |error: String| {
        Ok(json!({
            "running": running, "url": url, "port": port,
            "preferred_port": crate::app::inference_gateway::configured_port(&options.state_path),
            "last_error": last_error, "notice": notice,
            "bindings_available": false, "binding_store_error": error,
            "legacy_compatibility": legacy_compatibility,
            "gateway_clients": null, "direct_clients": null,
            "capability_observations": [],
        }))
    };
    let bindings = match crate::app::ai_provider_import::gateway_bindings(options) {
        Ok(bindings) => bindings,
        Err(error) => return unavailable(error),
    };
    let direct_clients = match crate::app::ai_provider_import::direct_bound_clients(options) {
        Ok(clients) => clients,
        Err(error) => return unavailable(error.to_string()),
    };
    let mut seen = HashSet::new();
    let mut gateway_clients = Vec::new();
    for binding in &bindings {
        if !seen.insert(binding.client.clone()) {
            continue;
        }
        let scoped = bindings
            .iter()
            .filter(|candidate| candidate.client == binding.client)
            .collect::<Vec<_>>();
        let mut models = scoped
            .iter()
            .map(|candidate| {
                if candidate.exposed_model.is_empty() {
                    candidate.default_model.clone()
                } else {
                    candidate.exposed_model.clone()
                }
            })
            .collect::<Vec<_>>();
        models.sort();
        models.dedup();
        let mut upstream_protocols = scoped
            .iter()
            .map(|candidate| candidate.protocol.clone())
            .collect::<Vec<_>>();
        upstream_protocols.sort();
        upstream_protocols.dedup();
        let profile_name = if binding.profile_id.is_empty() {
            String::new()
        } else {
            crate::store::gateway_profiles::get(&binding.profile_id)
                .map(|profile| profile.name)
                .unwrap_or_default()
        };
        gateway_clients.push(json!({
            "client": binding.client,
            "profile_id": binding.profile_id,
            "profile_name": profile_name,
            "service": if binding.profile_id.is_empty() { binding.service.clone() } else { String::new() },
            "protocol": binding.entry_protocol,
            "upstream_protocols": upstream_protocols,
            "models": models,
        }));
    }
    Ok(json!({
        "running": running,
        "url": url,
        "port": port,
        "preferred_port": crate::app::inference_gateway::configured_port(&options.state_path),
        "last_error": last_error,
        "notice": notice,
        "bindings_available": true,
        "legacy_compatibility": legacy_compatibility,
        "gateway_clients": gateway_clients,
        "direct_clients": direct_clients,
        "capability_observations": crate::store::ai_capability_observations::list().unwrap_or_default(),
        "persistence": crate::app::inference_gateway::persistence_diagnostics(),
    }))
}

#[tauri::command]
pub(crate) async fn set_gateway_legacy_compatibility(
    app: AppHandle,
    state: State<'_, AgentState>,
    input: crate::app::ai_provider_import::GatewayLegacyCompatibilityInput,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    let target = input.target.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        crate::app::ai_provider_import::set_gateway_legacy_compatibility(&options, &input)?;
        inference_gateway_status_value(&options)
    })
    .await
    .map_err(|error| error.to_string())??;
    let _ = app.emit(
        "himind:ai-client-sync-changed",
        json!({"reason":"gateway_security_changed", "clients":[target]}),
    );
    Ok(result)
}

/// 清理本机网关自动外置的图片缓存；只动 `media-inbox` 与对应登记记录。
#[tauri::command]
pub(crate) fn cleanup_inference_media_cache() -> Result<serde_json::Value, String> {
    let stats = crate::app::responses_media::cleanup_cache(30, 2000)?;
    Ok(serde_json::json!({
        "removed_files": stats.removed_files,
        "removed_records": stats.removed_records,
    }))
}

#[tauri::command]
pub(crate) fn list_gateway_profiles(
) -> Result<Vec<crate::store::gateway_profiles::GatewayProfile>, String> {
    crate::store::gateway_profiles::list().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn save_gateway_profile(
    app: AppHandle,
    state: State<'_, AgentState>,
    input: crate::store::gateway_profiles::GatewayProfileInput,
) -> Result<crate::store::gateway_profiles::GatewayProfile, String> {
    let _registry = crate::store::ai_registry::lock().map_err(|error| error.to_string())?;
    crate::app::ai_provider_import::validate_profile_update_for_bound_clients(
        &state.options,
        &input,
    )
    .map_err(|error| error.to_string())?;
    let profile = crate::store::gateway_profiles::save(input).map_err(|error| error.to_string())?;
    let affected = crate::app::ai_provider_import::refresh_all_binding_sync_states(&state.options)
        .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "himind:ai-client-sync-changed",
        json!({
            "reason": "gateway_profile_changed",
            "profile_id": profile.id.clone(),
            "clients": affected,
        }),
    );
    Ok(profile)
}

#[tauri::command]
pub(crate) fn remove_gateway_profile(
    state: State<'_, AgentState>,
    id: String,
) -> Result<bool, String> {
    let _registry = crate::store::ai_registry::lock().map_err(|error| error.to_string())?;
    let clients = crate::app::ai_provider_import::clients_bound_to_profile(&state.options, &id)
        .map_err(|error| error.to_string())?;
    if !clients.is_empty() {
        return Err(format!(
            "聚合入口仍被这些 AI 工具使用：{}。请先切回直连或改用其它入口。",
            clients.join("、")
        ));
    }
    crate::store::gateway_profiles::remove(&id).map_err(|error| error.to_string())
}
/// 重启本机网关：端口被释放、或异常退出后用它恢复。
#[tauri::command]
pub(crate) async fn restart_inference_gateway(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::ai_provider_import::start_registered_gateway(&options, true)?;
        inference_gateway_status_value(&options)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 停用网关：先把所有走网关的客户端切回直连，全部成功后才停监听。
///
/// 顺序不能反——先停监听会留下一批指向空端口、连不上上游的客户端，
/// 而用户看不出这两件事的因果关系。
#[tauri::command]
pub(crate) async fn stop_inference_gateway_and_unbind(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let user_id = crate::app::identity::identity_status(&options).user_id;
        let mut clients = crate::app::ai_provider_import::clients_bound_to_gateway(&options)
            .map_err(|error| error.to_string())?;
        clients.sort();
        clients.dedup();
        let mut switched = Vec::new();
        let mut failures = Vec::new();
        for client in &clients {
            // 「停网关并全部解绑」是用户显式发起的整体动作；这里记录直连风险，
            // 但不再逐客户端二次确认，否则会导致网关永远停不下来。
            match crate::app::ai_provider_import::disable_gateway_binding(
                &options, &user_id, client, true,
            ) {
                Ok(_) => switched.push(client.clone()),
                Err(error) => {
                    failures.push(json!({ "client": client, "error": error.to_string() }))
                }
            }
        }
        let stopped = if failures.is_empty() {
            match crate::app::ai_provider_import::stop_registered_gateway_if_unbound(&options) {
                Ok(stopped) => stopped,
                Err(error) => {
                    failures.push(json!({ "client": "gateway", "error": error }));
                    false
                }
            }
        } else {
            false
        };
        Ok(json!({
            "stopped": stopped,
            "switched": switched,
            "failures": failures,
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 改本机网关端口。
///
/// 端口是写进各客户端配置的地址，改它会连带让所有引用它的客户端失效，
/// 所以只在**没有网关绑定**时允许；有绑定时先要求切回直连，避免留下
/// 指向死端口的配置（这正是界面上不让随手改端口的原因）。
#[tauri::command]
pub(crate) async fn set_inference_gateway_port(
    state: State<'_, AgentState>,
    port: u16,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::ai_provider_import::set_registered_gateway_port(&options, port)?;
        inference_gateway_status_value(&options)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 切换某个客户端的模型注入模式：`gateway` 走本机网关（用量计入本机口径），
/// `direct` 写真实凭据（用量不计入）。P1 只支持 Codex。
#[tauri::command]
pub(crate) async fn set_provider_binding_mode(
    state: State<'_, AgentState>,
    target: String,
    mode: String,
    service: Option<String>,
    profile_id: Option<String>,
    allow_direct_risk: Option<bool>,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let user_id = crate::app::identity::identity_status(&options).user_id;
        let result = match mode.trim() {
            "gateway" => {
                if let Some(profile_id) = profile_id.filter(|value| !value.trim().is_empty()) {
                    crate::app::ai_provider_import::enable_gateway_profile_binding(
                        &options,
                        &user_id,
                        &target,
                        &profile_id,
                        service.as_deref(),
                    )
                } else {
                    let service = service
                        .filter(|value| !value.trim().is_empty())
                        .or(
                            crate::app::ai_provider_import::binding_service(&options, &target)
                                .map_err(|error| error.to_string())?,
                        )
                        .unwrap_or_else(|| "managed".to_string());
                    crate::app::ai_provider_import::enable_gateway_binding(
                        &options, &user_id, &target, &service,
                    )
                }
            }
            "direct" => crate::app::ai_provider_import::disable_gateway_binding(
                &options,
                &user_id,
                &target,
                allow_direct_risk.unwrap_or(false),
            ),
            other => return Err(format!("注入模式只支持 gateway 或 direct，收到：{other}")),
        }
        .map_err(|error| error.to_string())?;
        serde_json::to_value(result).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn list_ai_services(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let custom = crate::store::ai_services::public_snapshot().map_err(|e| e.to_string())?;
        let clients = crate::app::ai_provider_import::status(&options);
        let provider = control_plane_provider::status(&options);
        let managed = if provider.available {
            // This summary may require OAuth refresh and network I/O. It runs
            // off the desktop event loop and degrades to an unavailable state.
            let user_id = crate::app::identity::identity_status(&options).user_id;
            crate::api::ai::managed_ai_service_summary(&options, &user_id)
        } else {
            serde_json::json!({
                "available": false,
                "reason": provider.reason,
                "message": provider.message,
            })
        };
        Ok(json!({
            "custom": custom,
            "managed": managed,
            "clients": serde_json::to_value(clients).map_err(|e| e.to_string())?,
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_media_provider_catalog() -> Result<serde_json::Value, String> {
    crate::store::ai_services::media_provider_catalog().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn plan_ai_capability_route(
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    crate::app::ai_capability_bus::route_plan(&input).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn test_ai_capability(
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::ai_capability_bus::test(&input).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 覆盖写入某能力的完整路由表：下标 0 是主选，其余按序是备用。
/// 每项是 `{service_id, model}`，`model` 为空表示跟随服务默认绑定。
#[tauri::command]
pub(crate) fn set_capability_routes(
    app: AppHandle,
    state: State<'_, AgentState>,
    capability: String,
    routes: Vec<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let entries = routes
        .into_iter()
        .map(|route| {
            let service_id = route
                .get("service_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let model = route
                .get("model")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            crate::store::ai_services::CapabilityRouteEntry::new(service_id, model)
        })
        .collect::<Vec<_>>();
    // Notify source configuration changes without touching active conversations.
    let previous_chat = current_chat_selection();
    crate::store::ai_services::set_capability_routes(&capability, entries)
        .map_err(|error| error.to_string())?;
    if capability.trim() == crate::store::ai_services::CAP_CHAT {
        sync_chat_route(&app, &state, previous_chat);
    }
    Ok(json!({
        "capability_routes": crate::store::ai_services::public_snapshot()
            .map_err(|error| error.to_string())?["capability_routes"].clone(),
        "routes": crate::store::ai_services::media_provider_catalog()
            .map_err(|error| error.to_string())?["routes"].clone(),
    }))
}

/// 当前对话主选解析出的（服务, 模型）；没有主选或模型不可用时为 `None`。
/// 解析失败也当作 `None`：这里只用来判断「有没有变化」，真正的错误由同步路径报告。
fn current_chat_selection() -> Option<(String, String)> {
    let service = crate::store::ai_services::active_service().ok().flatten()?;
    let entry = crate::store::ai_services::capability_routes(crate::store::ai_services::CAP_CHAT)
        .ok()?
        .into_iter()
        .next()?;
    let (model, _) = crate::store::ai_services::route_entry_model(
        &service,
        crate::store::ai_services::CAP_CHAT,
        &entry,
    );
    Some((service.id, model?))
}

/// Publish route changes. External conversations keep their explicit provider
/// and model binding; changing a gateway route never restarts a client.
fn sync_chat_route(
    app: &AppHandle,
    state: &State<'_, AgentState>,
    previous: Option<(String, String)>,
) {
    let current = current_chat_selection();
    if current == previous {
        return;
    }
    state.approval_manager.add_log(
        "info",
        "对话服务路由已更新；客户端模型来源需在 AI 服务中显式注册。",
    );
    let _ = app.emit(
        "himind:ai-service-changed",
        json!({
            "reason": "active_service_changed",
            "service_id": current.as_ref().map(|(id, _)| id.clone()).unwrap_or_default(),
            "model": current.as_ref().map(|(_, model)| model.clone()).unwrap_or_default(),
            "restart_required": false,
        }),
    );
}

#[tauri::command]
pub(crate) async fn list_ai_service_templates(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        serde_json::to_value(crate::app::ai_service_templates::list(&options))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn list_conversation_executors(
    window: WebviewWindow,
) -> Result<Vec<serde_json::Value>, String> {
    require_executor_desktop(&window)?;
    tauri::async_runtime::spawn_blocking(crate::runtime::executor_directory::list)
        .await
        .map_err(|_| "EXECUTOR_DIRECTORY_UNAVAILABLE".into())
}

#[tauri::command]
pub(crate) async fn setup_conversation_executor(
    window: WebviewWindow,
    app: AppHandle,
    action: String,
) -> Result<serde_json::Value, String> {
    require_executor_desktop(&window)?;
    let result = tauri::async_runtime::spawn_blocking(move || {
        crate::runtime::acp::managed::workbuddy::setup(&action)
    })
    .await
    .map_err(|_| "EXECUTOR_SETUP_UNAVAILABLE".to_string())?;
    let _ = app.emit("himind:executor-directory-changed", ());
    result
}

fn require_executor_desktop(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == "main"
        && window
            .url()
            .is_ok_and(|url| super::personal_im::is_settings_document(&url))
    {
        Ok(())
    } else {
        Err("EXECUTOR_DESKTOP_REQUIRED".into())
    }
}

#[tauri::command]
pub(crate) async fn list_acp_runtime_profiles() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        Ok(json!({
            "profiles": crate::store::acp_profiles::list().map_err(|error| error.to_string())?,
            "providers": crate::runtime::probe_installations(),
            // 桌面端要先知道 npx / node / opencode 在不在，才能把「一键接入」
            // 做成一步，而不是让用户接入完再自己排查为什么不可用。
            "executables": crate::runtime::probe_acp_executables(),
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn probe_acp_runtime_profile(
    provider_id: String,
) -> Result<serde_json::Value, String> {
    // Explicit desktop action only; listing profiles remains passive. The
    // existing probe freezes this exact profile and owns/reaps its process.
    if !provider_id.starts_with("acp.") || provider_id.len() > 68 {
        return Err("ACP_PROFILE_UNAVAILABLE".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        crate::runtime::acp::probe_installation(&provider_id)
    })
    .await
    .map_err(|_| "ACP_INSTALLATION_PROBE_UNAVAILABLE".to_string())?
}

#[tauri::command]
pub(crate) async fn get_projection_sync_status(
    state: State<'_, AgentState>,
) -> Result<crate::agent_core_projection::ProjectionSyncStatus, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::agent_core_projection::projection_sync_status(&options)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 手工重投同步失败记录。`reason` 为空表示全部死信，否则只重投命中的错误片段。
#[tauri::command]
pub(crate) async fn requeue_projection_dead_letters(
    reason: Option<String>,
) -> Result<crate::agent_core_projection::ProjectionRequeueReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let fragment = reason
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        crate::agent_core_projection::requeue_dead_letter_projections(fragment)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn save_acp_runtime_profile(
    app: AppHandle,
    state: State<'_, AgentState>,
    provider_id: String,
    display_name: String,
    executable: String,
    args: Vec<String>,
    version: String,
    permission_policy: String,
    enabled: bool,
    follow_desktop_updates: Option<bool>,
) -> Result<serde_json::Value, String> {
    // 桌面端表单当前不编辑环境变量，保存时保留既有配置，避免 UI 一次编辑把
    // 通过 CLI / 分发写入的 env 抹掉。
    let target = crate::store::acp_profiles::normalize_provider_id(&provider_id);
    let previous = crate::store::acp_profiles::list()
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|profile| profile.provider_id == target);
    let follow_desktop_updates = follow_desktop_updates.or_else(|| {
        previous
            .as_ref()
            .and_then(|profile| profile.follow_desktop_updates)
    });
    let profile =
        crate::store::acp_profiles::upsert(crate::store::acp_profiles::AcpRuntimeProfileRecord {
            provider_id,
            display_name,
            executable,
            args,
            env: previous.map(|profile| profile.env).unwrap_or_default(),
            version,
            permission_policy,
            follow_desktop_updates,
            enabled,
        })
        .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!("已保存 ACP Runtime Profile: {}", profile.provider_id),
    );
    let _ = app.emit("himind:executor-directory-changed", ());
    serde_json::to_value(profile).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn set_acp_runtime_profile_enabled(
    app: AppHandle,
    state: State<'_, AgentState>,
    provider_id: String,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    let profile = crate::store::acp_profiles::set_enabled(&provider_id, enabled)
        .map_err(|error| error.to_string())?;
    state.approval_manager.add_log(
        "info",
        &format!(
            "{} ACP Runtime Profile: {}",
            if enabled { "已启用" } else { "已停用" },
            profile.provider_id
        ),
    );
    let _ = app.emit("himind:executor-directory-changed", ());
    serde_json::to_value(profile).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn remove_acp_runtime_profile(
    app: AppHandle,
    state: State<'_, AgentState>,
    provider_id: String,
) -> Result<serde_json::Value, String> {
    let removed =
        crate::store::acp_profiles::remove(&provider_id).map_err(|error| error.to_string())?;
    if removed {
        let _ = app.emit("himind:executor-directory-changed", ());
        state.approval_manager.add_log(
            "info",
            &format!(
                "已删除 ACP Runtime Profile: {}",
                crate::store::acp_profiles::normalize_provider_id(&provider_id)
            ),
        );
    }
    Ok(json!({
        "provider_id": crate::store::acp_profiles::normalize_provider_id(&provider_id),
        "removed": removed,
    }))
}

/// 表单里的一行接入端点。前端按「协议 + 地址」成对提交。
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct EndpointInput {
    pub protocol: String,
    pub base_url: String,
}

#[tauri::command]
pub(crate) fn save_ai_service(
    app: AppHandle,
    state: State<'_, AgentState>,
    id: String,
    display_name: String,
    base_url: String,
    protocol: String,
    model: String,
    models: Vec<String>,
    model_metadata: Option<std::collections::BTreeMap<String, crate::api::ai::AIModelMetadata>>,
    #[allow(clippy::too_many_arguments)] image_model: Option<String>,
    image_adapter: Option<String>,
    image_edit_model: Option<String>,
    image_edit_adapter: Option<String>,
    video_model: Option<String>,
    video_adapter: Option<String>,
    speech_model: Option<String>,
    speech_adapter: Option<String>,
    transcribe_model: Option<String>,
    transcribe_adapter: Option<String>,
    // 视觉理解专用模型。留空不写槽位；旧配置跟随对话模型，显式配置受 enabled_capabilities 限制。
    vision_model: Option<String>,
    // 媒体能力的额外可选模型：能力 → 模型列表（不含默认模型）。
    // 与对话的 `models` 同义，供能力路由按模型选择。
    media_models: Option<std::collections::BTreeMap<String, Vec<String>>>,
    enabled_capabilities: Option<Vec<String>>,
    balance_profile_id: Option<String>,
    balance_access_token: Option<String>,
    balance_user_id: Option<String>,
    api_key: String,
    // 可选端点：同一服务可以同时提供 OpenAI 兼容与 Anthropic 两个地址。
    // 留空时由 `protocol` + `base_url` 合成单端点，旧前端无需改动。
    endpoints: Option<Vec<EndpointInput>>,
    // 新增时目标 ID 已存在：必须显式确认覆盖。编辑已有服务由前端传 true。
    allow_overwrite: Option<bool>,
) -> Result<serde_json::Value, String> {
    let requested_id = id.trim().to_string();
    if !allow_overwrite.unwrap_or(false)
        && crate::store::ai_services::exists(&requested_id).map_err(|error| error.to_string())?
    {
        return Err(format!(
            "服务 ID「{requested_id}」已存在；如要覆盖，请显式确认后重试。"
        ));
    }
    let protocol = crate::store::ai_services::AIServiceProtocol::parse(&protocol)?;
    let endpoints_from_form = endpoints
        .unwrap_or_default()
        .into_iter()
        .filter(|item| !item.base_url.trim().is_empty())
        .map(|item| {
            let protocol = crate::store::ai_services::AIServiceProtocol::parse(&item.protocol)
                .map_err(|error| error.to_string())?;
            Ok(crate::store::ai_services::AIServiceEndpoint::new(
                protocol,
                item.base_url.trim(),
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    // 媒体能力槽位：表单里的每一行映射到一个稳定的媒体原语。
    let mut media = std::collections::BTreeMap::new();
    let image_model = image_model.unwrap_or_default();
    let image_adapter = image_adapter.unwrap_or_default();
    let image_edit_model = image_edit_model.unwrap_or_default();
    let image_edit_adapter = image_edit_adapter.unwrap_or_default();
    let video_model = video_model.unwrap_or_default();
    let video_adapter = video_adapter.unwrap_or_default();
    let speech_model = speech_model.unwrap_or_default();
    let speech_adapter = speech_adapter.unwrap_or_default();
    let transcribe_model = transcribe_model.unwrap_or_default();
    let transcribe_adapter = transcribe_adapter.unwrap_or_default();
    let vision_model = vision_model.unwrap_or_default();
    // 媒体能力的额外可选模型（不含默认模型）。空列表等价于「只有默认模型一个」。
    let media_models = media_models.unwrap_or_default();
    let extra_models = |capability: &str| {
        media_models
            .get(capability)
            .map(|models| {
                models
                    .iter()
                    .map(|model| model.trim().to_string())
                    .filter(|model| !model.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    if !speech_model.trim().is_empty() {
        media.insert(
            crate::store::ai_services::CAP_AUDIO_SPEECH.to_string(),
            crate::store::ai_services::MediaModelBinding {
                adapter: speech_adapter.trim().to_string(),
                model: speech_model.trim().to_string(),
                models: extra_models(crate::store::ai_services::CAP_AUDIO_SPEECH),
                execution_mode: None,
            },
        );
    }
    if !transcribe_model.trim().is_empty() {
        media.insert(
            crate::store::ai_services::CAP_AUDIO_TRANSCRIBE.to_string(),
            crate::store::ai_services::MediaModelBinding {
                adapter: transcribe_adapter.trim().to_string(),
                model: transcribe_model.trim().to_string(),
                models: extra_models(crate::store::ai_services::CAP_AUDIO_TRANSCRIBE),
                execution_mode: None,
            },
        );
    }
    if !video_model.trim().is_empty() {
        media.insert(
            crate::store::ai_services::CAP_VIDEO_GENERATE.to_string(),
            crate::store::ai_services::MediaModelBinding {
                adapter: video_adapter.trim().to_string(),
                model: video_model.trim().to_string(),
                models: extra_models(crate::store::ai_services::CAP_VIDEO_GENERATE),
                execution_mode: None,
            },
        );
    }
    if !image_edit_model.trim().is_empty() {
        media.insert(
            crate::store::ai_services::CAP_IMAGE_EDIT.to_string(),
            crate::store::ai_services::MediaModelBinding {
                adapter: image_edit_adapter.trim().to_string(),
                model: image_edit_model.trim().to_string(),
                models: extra_models(crate::store::ai_services::CAP_IMAGE_EDIT),
                execution_mode: None,
            },
        );
    }
    // 生图走 `image_model` 这个旧投影字段，额外模型必须在这里一并带上：
    // `upsert_internal` 会用 `image_model` 覆盖整个 `image.generate` 槽位。
    let image_extra = extra_models(crate::store::ai_services::CAP_IMAGE_GENERATE);
    if !image_extra.is_empty() && !image_model.trim().is_empty() {
        media.insert(
            crate::store::ai_services::CAP_IMAGE_GENERATE.to_string(),
            crate::store::ai_services::MediaModelBinding {
                adapter: image_adapter.trim().to_string(),
                model: image_model.trim().to_string(),
                models: image_extra,
                execution_mode: None,
            },
        );
    }
    // 视觉理解：只有显式填了模型才写槽位。空串表示「没有绑定」，
    // 运行时按 ADR 0023 第七条回落到服务的对话模型。
    if !vision_model.trim().is_empty() {
        media.insert(
            crate::store::ai_services::CAP_VISION.to_string(),
            crate::store::ai_services::MediaModelBinding {
                // 视觉理解走服务自身协议，没有媒体适配器。
                adapter: String::new(),
                model: vision_model.trim().to_string(),
                models: extra_models(crate::store::ai_services::CAP_VISION),
                execution_mode: None,
            },
        );
    }
    let input = crate::store::ai_services::CustomAIServiceInput {
        id,
        display_name,
        base_url,
        protocol,
        model,
        models,
        endpoints: endpoints_from_form,
        image_model,
        image_adapter,
        media,
        api_key,
    };
    crate::app::ai_provider_import::ensure_binding_store_available(&state.options)
        .map_err(|error| error.to_string())?;
    let service = crate::store::ai_services::upsert_with_model_metadata(
        input,
        balance_profile_id.as_deref(),
        balance_access_token.as_deref(),
        balance_user_id.as_deref(),
        enabled_capabilities,
        model_metadata,
    )
    .map_err(|e| e.to_string())?;
    let affected_clients =
        crate::app::ai_provider_import::refresh_all_binding_sync_states(&state.options)
            .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "himind:ai-client-sync-changed",
        json!({
            "reason": "ai_service_changed",
            "service_id": service.id.clone(),
            "clients": affected_clients,
        }),
    );
    let _ = app.emit("himind:ai-service-directory-changed", ());
    let active_service_id = crate::store::ai_services::active_id().map_err(|e| e.to_string())?;
    if active_service_id.as_deref() == Some(service.id.as_str()) {
        let _ = app.emit(
            "himind:ai-service-changed",
            json!({
                "reason": "active_service_edited",
                "service_id": service.id.clone(),
                "restart_required": false,
            }),
        );
    }
    state.approval_manager.add_log(
        "info",
        &format!("已保存自定义 AI 服务: {}", service.display_name),
    );
    Ok(service.public_json())
}

#[tauri::command]
pub(crate) fn clone_ai_service(
    app: AppHandle,
    state: State<'_, AgentState>,
    id: String,
) -> Result<serde_json::Value, String> {
    crate::app::ai_provider_import::ensure_binding_store_available(&state.options)
        .map_err(|error| error.to_string())?;
    let service = crate::store::ai_services::duplicate(&id).map_err(|e| e.to_string())?;
    let _ = app.emit("himind:ai-service-directory-changed", ());
    let affected_clients =
        crate::app::ai_provider_import::refresh_all_binding_sync_states(&state.options)
            .map_err(|error| error.to_string())?;
    let _ = app.emit(
        "himind:ai-client-sync-changed",
        json!({
            "reason": "ai_service_cloned",
            "service_id": service.id.clone(),
            "source_service_id": id.trim(),
            "clients": affected_clients,
        }),
    );
    state.approval_manager.add_log(
        "info",
        &format!("已克隆自定义 AI 服务: {}", service.display_name),
    );
    Ok(service.public_json())
}

#[tauri::command]
pub(crate) fn remove_ai_service(
    app: AppHandle,
    state: State<'_, AgentState>,
    id: String,
) -> Result<bool, String> {
    let removal = crate::app::ai_service_registry::remove(&state.options, &id)
        .map_err(|error| error.to_string())?;
    let removed = removal.removed;
    let was_active = removal.was_active;
    if removed {
        let _ = app.emit("himind:ai-service-directory-changed", ());
        if was_active {
            let _ = app.emit(
                "himind:ai-service-changed",
                json!({
                    "reason": "active_service_removed",
                    "service_id": id.clone(),
                    "restart_required": false,
                }),
            );
        }
        state
            .approval_manager
            .add_log("info", &format!("已删除自定义 AI 服务: {id}"));
    }
    Ok(removed)
}

#[tauri::command]
pub(crate) async fn preview_codex_reasoning(
    models: Vec<String>,
    configured: std::collections::BTreeMap<String, crate::api::ai::AIModelMetadata>,
    discovered: std::collections::BTreeMap<String, crate::api::ai::AIModelMetadata>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::ai_provider_import::codex_reasoning_preview(models, configured, discovered)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn fetch_ai_service_models(
    base_url: String,
    api_key: String,
    protocol: Option<String>,
) -> Result<serde_json::Value, String> {
    let protocol = match protocol.as_deref() {
        Some(value) => crate::store::ai_services::AIServiceProtocol::parse(value)?,
        // 历史调用方不带 protocol，保持既有 OpenAI Responses 行为。
        None => crate::store::ai_services::AIServiceProtocol::OpenaiResponses,
    };
    let catalog = crate::store::ai_services::fetch_model_catalog(&base_url, &api_key, protocol)
        .map_err(|error| error.to_string())?;
    serde_json::to_value(catalog).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn fetch_saved_ai_service_models(
    id: String,
    base_url: String,
) -> Result<serde_json::Value, String> {
    // 保留 baseUrl 参数以兼容既有前端调用；已保存服务始终以磁盘里的 Base URL 为准，
    // 避免编辑中的临时地址把连接检查指向错误端点。
    let _ = base_url;
    let catalog =
        crate::store::ai_services::list_model_catalog(&id).map_err(|error| error.to_string())?;
    serde_json::to_value(catalog).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn fetch_saved_ai_service_balance(
    id: String,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let snapshot = crate::app::ai_service_balance::refresh_saved_balance(&id)?;
        serde_json::to_value(snapshot).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn import_ai_client(
    state: State<'_, AgentState>,
    target: String,
    service: Option<String>,
    replace: Option<bool>,
    expected_revision: Option<String>,
) -> Result<serde_json::Value, String> {
    let gateway = state.capability_gateway.clone();
    let mut request = serde_json::json!({
        "target": target,
        "service": service.unwrap_or_else(|| "managed".to_string()),
        "replace": replace.unwrap_or(false),
    });
    if target == crate::runtime::acp::deepseek_harness::TARGET {
        request["expected_revision"] = expected_revision
            .ok_or("请先预览 Harness 的登记变更")?
            .into();
    }
    let result = gateway
        .invoke(&InvocationContext::tauri(), "ai.client.import", request)
        .map_err(|e| e.to_string())?;
    state
        .approval_manager
        .add_log("info", &format!("已注册 AI 客户端: {target}"));
    Ok(result)
}

#[tauri::command]
pub(crate) fn remove_ai_client(
    state: State<'_, AgentState>,
    target: String,
    expected_revision: Option<String>,
) -> Result<serde_json::Value, String> {
    let gateway = state.capability_gateway.clone();
    let mut request = serde_json::json!({ "target": target });
    if target == crate::runtime::acp::deepseek_harness::TARGET {
        request["expected_revision"] = expected_revision
            .ok_or("请先预览 Harness 的移除变更")?
            .into();
    }
    let result = gateway
        .invoke(&InvocationContext::tauri(), "ai.client.remove", request)
        .map_err(|e| e.to_string())?;
    state
        .approval_manager
        .add_log("info", "已取消 AI 客户端注册");
    Ok(result)
}

#[tauri::command]
pub(crate) fn plan_ai_client_registration(
    state: State<'_, AgentState>,
    target: String,
    action: String,
    service: Option<String>,
) -> Result<serde_json::Value, String> {
    let capability = match action.as_str() {
        "import" => "ai.client.import.plan",
        "remove" => "ai.client.remove.plan",
        _ => return Err("不支持的 AI 客户端登记操作".into()),
    };
    let mut input = serde_json::json!({ "target": target });
    if let Some(service) = service {
        input["service"] = service.into();
    }
    state
        .capability_gateway
        .invoke(&InvocationContext::tauri(), capability, input)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn plan_ai_client_source(
    state: State<'_, AgentState>,
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    state
        .capability_gateway
        .invoke(&InvocationContext::tauri(), "ai.client.source.plan", input)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn apply_ai_client_source(
    state: State<'_, AgentState>,
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    state
        .capability_gateway
        .invoke(&InvocationContext::tauri(), "ai.client.source.apply", input)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn plan_ai_client_sync(
    state: State<'_, AgentState>,
    target: String,
) -> Result<serde_json::Value, String> {
    crate::app::ai_provider_import::sync_plan(&state.options, &target)
        .and_then(|plan| serde_json::to_value(plan).map_err(|error| error.into()))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn sync_ai_client(
    state: State<'_, AgentState>,
    target: String,
    expected_revision: Option<String>,
    accept_drift: Option<bool>,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let user_id = crate::app::identity::identity_status(&options).user_id;
        let result = crate::app::ai_provider_import::sync_binding_with_drift_consent(
            &options,
            &user_id,
            &target,
            expected_revision.as_deref(),
            accept_drift.unwrap_or(false),
        )
        .map_err(|error| error.to_string())?;
        serde_json::to_value(result).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn sync_ai_clients(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let user_id = crate::app::identity::identity_status(&options).user_id;
        serde_json::to_value(crate::app::ai_provider_import::sync_all(&options, &user_id))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

fn skill_capability_facts(
    state: &AgentState,
) -> Result<Vec<crate::skill::resolver::CapabilityFact>, String> {
    capability_facts_for(&state.capability_gateway)
}

/// 与 [`skill_capability_facts`] 同源，只依赖网关句柄，方便在
/// `spawn_blocking` 里跑重活。
fn capability_facts_for(
    gateway: &CapabilityGateway,
) -> Result<Vec<crate::skill::resolver::CapabilityFact>, String> {
    gateway
        .list_capabilities(&InvocationContext::tauri())
        .map(|items| {
            items
                .into_iter()
                .map(|descriptor| crate::skill::resolver::CapabilityFact {
                    id: descriptor.id,
                    version: descriptor.version,
                    source: descriptor.source,
                })
                .collect()
        })
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn get_skill_catalog(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let descriptors = gateway
            .list_capabilities(&InvocationContext::tauri())
            .map_err(|e| e.to_string())?;
        let capability_facts = descriptors
            .into_iter()
            .map(|descriptor| crate::skill::resolver::CapabilityFact {
                id: descriptor.id,
                version: descriptor.version,
                source: descriptor.source,
            })
            .collect::<Vec<_>>();
        catalog_json(VERSION, "codex", &capability_facts).map_err(|e| e.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 读取技能库里某个技能的 SKILL.md 原文，供「我的能力 → 技能」预览。
///
/// 只读技能包根部的 SKILL.md，不接受任意路径；开发直挂记录同样可读。
#[tauri::command]
pub(crate) fn read_skill_document(skill_id: String) -> Result<serde_json::Value, String> {
    crate::skill::manifest::validate_skill_id(&skill_id).map_err(|error| error.to_string())?;
    let store = crate::skill::store::SkillStore::new();
    store
        .bootstrap_builtin_skills()
        .map_err(|error| error.to_string())?;
    let record = store
        .get_record(&skill_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("技能不存在：{skill_id}"))?;
    let path = record.version_root.join("SKILL.md");
    let metadata =
        std::fs::metadata(&path).map_err(|_| format!("技能包中没有 SKILL.md：{skill_id}"))?;
    if !metadata.is_file() {
        return Err(format!("技能包中没有 SKILL.md：{skill_id}"));
    }
    // 技能包本身有校验和与体积约束；这里再加一道上限，避免异常包把单次预览拖成整页卡死。
    const MAX_DOCUMENT_BYTES: u64 = 1_000_000;
    if metadata.len() > MAX_DOCUMENT_BYTES {
        return Err("SKILL.md 超过 1 MB，暂不支持在应用内预览".to_string());
    }
    let content =
        std::fs::read_to_string(&path).map_err(|error| format!("读取 SKILL.md 失败：{error}"))?;
    Ok(json!({
        "skill_id": record.manifest.id,
        "name": record.manifest.name,
        "version": record.manifest.version,
        "path": crate::skill::target::display_path(&path),
        "size": metadata.len(),
        "content": content,
    }))
}

#[tauri::command]
pub(crate) async fn import_local_skill(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = rfd::FileDialog::new()
            .set_title("导入本地 HiMind Skill")
            .add_filter("HiMind Skill", &["hmskill", "zip"])
            .pick_file()
            .or_else(|| {
                rfd::FileDialog::new()
                    .set_title("选择 HiMind Skill 目录")
                    .pick_folder()
            })
        else {
            return Err("已取消导入 Skill".to_string());
        };
        let record =
            crate::app::skill_manager::install_local_package_from_source(&path, ADHOC_SOURCE)
                .map_err(|error| error.to_string())?;
        imported_skill_result(&state, record)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_skill_workspace() -> crate::skill::target::SkillWorkspaceStatus {
    crate::skill::target::workspace_status()
}

#[tauri::command]
pub(crate) fn set_skill_workspace(
    path: Option<String>,
) -> Result<crate::skill::target::SkillWorkspaceStatus, String> {
    crate::skill::target::set_workspace(path.as_deref()).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn set_skill_workspace_enabled(
    skill_id: String,
    enabled: bool,
    state: State<'_, AgentState>,
) -> Result<bool, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let capability_facts = skill_capability_facts(&state)?;
        let value = crate::skill::set_workspace_skill_enabled_json(
            &skill_id,
            enabled,
            VERSION,
            &capability_facts,
        )
        .map_err(|error| error.to_string())?;
        Ok(value
            .get("updated")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn pick_skill_workspace() -> Result<crate::skill::target::SkillWorkspaceStatus, String> {
    let Some(path) = rfd::FileDialog::new()
        .set_title("选择项目 Skill 工作区")
        .pick_folder()
    else {
        return Err("已取消选择项目 Skill 工作区".to_string());
    };
    crate::skill::target::set_workspace(Some(&path.to_string_lossy()))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn import_github_skill(
    repository: String,
    reference: String,
    subpath: Option<String>,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let value = crate::app::github_source::import_skill(
            &repository,
            &reference,
            subpath.as_deref().unwrap_or(""),
        )
        .map_err(|error| error.to_string())?;
        let record = serde_json::from_value(value).map_err(|error| error.to_string())?;
        imported_skill_result(&state, record)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn import_github_skill_url(
    source_url: String,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let value = crate::app::github_source::import_skill(&source_url, "", "")
            .map_err(|error| error.to_string())?;
        let record = serde_json::from_value(value).map_err(|error| error.to_string())?;
        imported_skill_result(&state, record)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn imported_skill_result(
    state: &AgentState,
    record: crate::skill::types::SkillRecord,
) -> Result<serde_json::Value, String> {
    let capability_facts = skill_capability_facts(state)?;
    let clients =
        crate::skill::sync_record_to_supported_clients(&record, VERSION, &capability_facts)
            .map_err(|error| error.to_string())?;
    Ok(serde_json::json!({
        "record": record,
        "clients": clients,
        "deployment": "current-target",
    }))
}

#[tauri::command]
pub(crate) async fn get_organization_skill_catalog(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::SkillCatalogItem>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || merged_skill_catalog(&state))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_instruction_pack_catalog(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::InstructionPackCatalogItem>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        require_dashboard(&state)?;
        let snapshot = local_worker_snapshot(&state.worker_status);
        let agent_id = snapshot
            .get("dashboard_agent_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if agent_id.is_empty() || state.options.agent_credential().is_empty() {
            return Err("HiMind 账号尚未授权".to_string());
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|error| error.to_string())?;
        crate::api::distribution::instruction_pack_catalog(
            &client,
            &state.options.api_base(),
            agent_id,
            &state.options.agent_credential(),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_expert_catalog(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::ExpertCatalogItem>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        require_dashboard(&state)?;
        let snapshot = local_worker_snapshot(&state.worker_status);
        let agent_id = snapshot
            .get("dashboard_agent_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if agent_id.is_empty() || state.options.agent_credential().is_empty() {
            return Err("HiMind 账号尚未授权".to_string());
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|error| error.to_string())?;
        crate::api::distribution::expert_catalog(
            &client,
            &state.options.api_base(),
            agent_id,
            &state.options.agent_credential(),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_instruction_pack_versions(
    instruction_pack_id: String,
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::InstructionPackCatalogItem>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        require_dashboard(&state)?;
        let snapshot = local_worker_snapshot(&state.worker_status);
        let agent_id = snapshot
            .get("dashboard_agent_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if agent_id.is_empty() || state.options.agent_credential().is_empty() {
            return Err("HiMind 账号尚未授权".to_string());
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|error| error.to_string())?;
        crate::api::distribution::instruction_pack_versions(
            &client,
            &state.options.api_base(),
            agent_id,
            &state.options.agent_credential(),
            &instruction_pack_id,
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn install_instruction_pack_market(
    instruction_pack_id: String,
    version: Option<String>,
    artifact_id: Option<String>,
    sha256: Option<String>,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let options = gateway.options().clone();
        let state = crate::api::client::load_agent_state(&options.state_path).map_err(|error| error.to_string())?;
        options.set_agent_credential(&state.credential);
        let input = serde_json::json!({"kind":"instruction_pack","id":instruction_pack_id,"version":version,"artifact_id":artifact_id,"sha256":sha256});
        crate::app::market::install(&options, &state.agent_id, &input, crate::capability::types::InvocationSource::Tauri)
            .map_err(|error| error.to_string())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn install_expert_market(
    expert_id: String,
    version: Option<String>,
    artifact_id: Option<String>,
    sha256: Option<String>,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let options = gateway.options().clone();
        if let Ok(snapshot) = crate::app::extension_source::snapshot() {
            if let Some(item) = snapshot.experts.iter().find(|item| {
                item.expert_id == expert_id
                    && version.as_deref().map(|value| value == item.version).unwrap_or(true)
                    && item.source.starts_with("local:")
            }) {
                let source_id = item.source.strip_prefix("local:").unwrap_or_default();
                let summary = crate::app::extension_source::install_expert_bound(
                    &item.expert_id,
                    &item.version,
                    source_id,
                )
                .map_err(|error| error.to_string())?;
                return Ok(serde_json::json!({"expert": summary, "projection_required": false, "activated": false}));
            }
        }
        let state = crate::api::client::load_agent_state(&options.state_path).map_err(|error| error.to_string())?;
        options.set_agent_credential(&state.credential);
        let input = serde_json::json!({"kind":"expert","id":expert_id,"version":version,"artifact_id":artifact_id,"sha256":sha256});
        crate::app::market::install(&options, &state.agent_id, &input, crate::capability::types::InvocationSource::Tauri).map_err(|error| error.to_string())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn query_organization_skill_catalog(
    q: String,
    category: String,
    page: usize,
    page_size: usize,
    state: State<'_, AgentState>,
) -> Result<crate::api::distribution::SkillCatalogPage, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let items = filter_skill_catalog(merged_skill_catalog(&state)?, &q, &category);
        Ok(catalog_page(items, page, page_size))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn list_skill_drafts() -> Result<Vec<crate::skill::authoring::AuthoringDraft>, String> {
    crate::skill::authoring::list().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn list_instruction_pack_drafts(
) -> Result<Vec<crate::instruction_pack::InstructionPackDraft>, String> {
    crate::instruction_pack::list().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn save_instruction_pack_draft(
    input: crate::instruction_pack::InstructionPackDraftInput,
) -> Result<crate::instruction_pack::InstructionPackDraft, String> {
    crate::instruction_pack::save(input).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn import_instruction_file(
    path: String,
) -> Result<crate::instruction_pack::InstructionPackDraft, String> {
    crate::instruction_pack::import_file(std::path::Path::new(path.trim()))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn import_instruction_package(
    path: String,
) -> Result<crate::instruction_pack::InstructionPackDraft, String> {
    crate::instruction_pack::import_package(crate::instruction_pack::InstructionPackImportInput {
        package_path: std::path::PathBuf::from(path.trim()),
        source: "local_package".to_string(),
    })
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn test_instruction_pack_draft(
    window: tauri::Webview,
    id: String,
    version: String,
    candidate_sha256: String,
) -> Result<crate::instruction_pack::InstructionPackTestResult, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let before = crate::instruction_pack::read(&id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let tested = crate::instruction_pack::test(&id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &tested.draft.candidate_sha256)?;
    Ok(tested)
}

#[tauri::command]
pub(crate) fn confirm_instruction_pack_draft(
    window: tauri::Webview,
    id: String,
    version: String,
    candidate_sha256: String,
) -> Result<crate::instruction_pack::InstructionPackDraft, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let before = crate::instruction_pack::read(&id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let confirmed =
        crate::instruction_pack::confirm(&id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &confirmed.candidate_sha256)?;
    Ok(confirmed)
}

#[tauri::command]
pub(crate) fn publish_instruction_pack_locally(
    id: String,
    version: String,
) -> Result<crate::instruction_pack::InstructionPackDraft, String> {
    crate::instruction_pack::publish_local(&id, &version).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn list_extension_projects(
    window: tauri::Webview,
) -> Result<Vec<crate::extension_projects::ExtensionProject>, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    // 开发项目列表要扫描各工作区目录，同样下沉到阻塞线程池，
    // 免得占用 WebView 主线程。
    tauri::async_runtime::spawn_blocking(|| {
        crate::extension_projects::list().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_extension_workspace(
    window: tauri::Webview,
) -> Result<crate::extension_workspace::ExtensionWorkspaceSettings, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    Ok(crate::extension_workspace::settings())
}

#[tauri::command]
pub(crate) fn set_extension_workspace(
    window: tauri::Webview,
    root: String,
) -> Result<crate::extension_workspace::ExtensionWorkspaceSettings, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    crate::extension_workspace::select(std::path::Path::new(root.trim()))
        .map_err(|error| error.to_string())
}

/// 界面里维护的开发目录清单。列表本身是权威数据，目录不可用时也要返回，
/// 否则用户没法把失效登记移除。
#[tauri::command]
pub(crate) fn list_extension_workspaces(
    window: tauri::Webview,
) -> Result<Vec<crate::extension_workspace::ExtensionWorkspaceEntry>, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    Ok(crate::extension_workspace::workspace_entries())
}

#[tauri::command]
pub(crate) fn pick_extension_workspace_dir(
    window: tauri::Webview,
) -> Result<Option<String>, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    Ok(rfd::FileDialog::new()
        .set_title("选择扩展开发目录")
        .pick_folder()
        .map(|path| crate::extension_workspace::display_path(&path)))
}

#[tauri::command]
pub(crate) fn pick_extension_icon_file(window: tauri::Webview) -> Result<Option<String>, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    Ok(rfd::FileDialog::new()
        .add_filter("扩展图标", &["png", "webp"])
        .pick_file()
        .map(|path| path.to_string_lossy().to_string()))
}

#[tauri::command]
pub(crate) fn set_extension_icon_override(
    window: tauri::Webview,
    kind: String,
    id: String,
    path: String,
) -> Result<crate::app::extension_icons::ExtensionIconInfo, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    crate::app::extension_icons::set_user_override(&kind, &id, std::path::Path::new(path.trim()))
}

#[tauri::command]
pub(crate) fn clear_extension_icon_override(
    window: tauri::Webview,
    kind: String,
    id: String,
) -> Result<bool, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    crate::app::extension_icons::clear_user_override(&kind, &id)
}

#[tauri::command]
pub(crate) fn pick_instruction_file() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("选择 AGENTS.md 或 CLAUDE.md")
        .add_filter("客户端指令", &["md"])
        .pick_file()
        .map(|path| crate::extension_workspace::display_path(&path))
}

#[tauri::command]
pub(crate) fn pick_instruction_package() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("选择 HiMind 指令包")
        .add_filter("HiMind 指令包", &["hminstruction", "zip"])
        .pick_file()
        .map(|path| crate::extension_workspace::display_path(&path))
}

/// 登记一个开发目录。任何真实目录都可以：目录里暂时没有 `extensions.json`
/// 只是"还没有可整体分发的扩展"，不影响开发。
#[tauri::command]
pub(crate) fn add_extension_workspace(
    window: tauri::Webview,
    root: String,
) -> Result<Vec<crate::extension_workspace::ExtensionWorkspaceEntry>, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let path =
        crate::extension_workspace::register_root(&root).map_err(|error| error.to_string())?;
    let display = crate::extension_workspace::display_path(&path);
    // 记成兜底工作区：AI 会话与 MCP 创作链路在没有显式按次指定时才有落点。
    let _ = crate::extension_workspace::bind(&path);
    // 目录自带聚合清单时同步一个本地来源，市场侧据此提供免安装预览。
    if path.join("extensions.json").is_file() {
        let name = path
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        let _ = crate::app::extension_source::add_local_source(&name, &display, None);
    } else if crate::extension_workspace::is_extension_project_dir(&path) {
        // 目录本身就是一个扩展（单项目工作区）：登记成项目，列表里才会出现它。
        let _ = crate::extension_projects::register(&path);
    }
    Ok(crate::extension_workspace::workspace_entries())
}

#[tauri::command]
pub(crate) fn remove_extension_workspace(
    window: tauri::Webview,
    root: String,
) -> Result<Vec<crate::extension_workspace::ExtensionWorkspaceEntry>, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    crate::extension_workspace::unregister_root(&root).map_err(|error| error.to_string())?;
    let _ = crate::extension_workspace::unbind(Some(std::path::Path::new(root.trim())));
    // 旧版"当前选中的聚合仓库"如果就是它，一并清掉，否则下次刷新会从配置里复活。
    let current = crate::extension_workspace::settings();
    if current.configured
        && !current.root.trim().is_empty()
        && crate::extension_workspace::same_root(&current.root, &root)
    {
        let _ = crate::extension_workspace::clear();
    }
    // 指向这个目录的本地来源一并移除，市场里不留空壳。
    if let Ok(sources) = crate::app::extension_source::settings() {
        let detached: Vec<String> = sources
            .sources
            .iter()
            .filter(|source| {
                source.kind == crate::app::extension_source::ExtensionSourceKind::Local
                    && crate::extension_workspace::same_root(&source.repository, &root)
            })
            .map(|source| source.id.clone())
            .collect();
        for source_id in detached {
            let _ = crate::app::extension_source::remove_source(&source_id);
        }
    }
    // 工作区下的项目登记也要一起消失：只删工作区会让项目以「未关联本地目录」
    // 重新出现，目录清单为空时还会被项目目录兜底，看起来像移除没有生效。
    crate::extension_projects::remove_for_workspace(std::path::Path::new(root.trim()))
        .map_err(|error| format!("清理工作区项目登记失败: {error}"))?;
    Ok(crate::extension_workspace::workspace_entries())
}

#[tauri::command]
pub(crate) fn open_extension_projects(
    window: tauri::Webview,
) -> Result<Vec<crate::extension_projects::ExtensionProject>, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let Some(path) = rfd::FileDialog::new()
        .set_title("选择 HiMind 项目或扩展聚合仓库")
        .pick_folder()
    else {
        return Err("已取消打开扩展项目".to_string());
    };
    if path.join("extensions.json").is_file() {
        crate::extension_workspace::select(&path).map_err(|error| error.to_string())?;
        return crate::extension_projects::list().map_err(|error| error.to_string());
    }
    crate::extension_projects::register(&path)
        .map(|project| vec![project])
        .map_err(|error| {
            format!("请选择包含 plugin.json、skill.json 或 extensions.json 的目录：{error}")
        })
}

#[tauri::command]
pub(crate) fn associate_extension_project(
    window: tauri::Webview,
    input: crate::extension_projects::AssociateExtensionProjectInput,
) -> Result<crate::extension_projects::ExtensionProject, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let Some(path) = rfd::FileDialog::new()
        .set_title("选择协作项目的本地目录")
        .pick_folder()
    else {
        return Err("已取消关联扩展项目".to_string());
    };
    crate::extension_projects::associate(&path, input).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn create_extension_project(
    window: tauri::Webview,
    input: crate::extension_projects::CreateExtensionProjectInput,
    parent_dir: Option<String>,
    state: State<'_, AgentState>,
) -> Result<crate::extension_projects::ExtensionProject, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let identity = crate::app::identity::authoring_identity(&state.options);
    // 指定了工作区就直接建进去：项目落在哪里是"这个扩展属于哪个仓库"的一部分，
    // 不该让用户在弹框里自己找路径。没指定才退回目录选择。
    let parent = match parent_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(directory) => crate::extension_workspace::validate_authoring_root(directory)?,
        None => {
            let Some(selected) = rfd::FileDialog::new()
                .set_title("选择项目保存位置")
                .pick_folder()
            else {
                return Err("已取消新建扩展项目".to_string());
            };
            selected
        }
    };
    crate::extension_projects::create(&parent, input, &identity.user_name)
        .map_err(|error| error.to_string())
}

/// 扩展开发工具链就绪度：界面据此说明「走插件执行器还是内核内置实现」、
/// Go 工具链是否可用，以及新建扩展是否仍需要扩展开发工具插件。
/// 插件声明的凭据 + 当前配置状态。只返回状态和公开账号元数据，不返回任何秘密值。
#[tauri::command]
pub(crate) fn plugin_credentials(plugin_id: String) -> Result<serde_json::Value, String> {
    let item = crate::capability::plugin::find_plugin(plugin_id.trim())
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("插件未安装: {}", plugin_id.trim()))?;
    if item.source == "builtin" {
        return Ok(serde_json::json!({
            "plugin_id": plugin_id.trim(),
            "credentials": [],
        }));
    }
    let fingerprint =
        crate::capability::plugin::credential_declaration_fingerprint(&item.credentials);
    let status_input = item
        .credentials
        .iter()
        .map(|request| (request.id.clone(), fingerprint.clone()))
        .collect::<Vec<_>>();
    let statuses = crate::store::plugin_credentials::statuses_with_fingerprints(
        plugin_id.trim(),
        &status_input,
    )
    .map_err(|error| error.to_string())?;
    let by_id: std::collections::BTreeMap<_, _> = statuses
        .into_iter()
        .map(|status| (status.id.clone(), status))
        .collect();
    let items: Vec<serde_json::Value> = item
        .credentials
        .iter()
        .map(|request| {
            let status = by_id.get(&request.id);
            let fields: Vec<serde_json::Value> = request
                .fields
                .iter()
                .map(|field| {
                    let configured = status.is_some_and(|value| {
                        if field.secret {
                            value.configured_fields.iter().any(|name| name == &field.key)
                        } else {
                            value.public_fields.contains_key(&field.key)
                        }
                    });
                    serde_json::json!({
                        "key": field.key,
                        "label": field.display_label(),
                        "type": field.field_type,
                        "secret": field.secret,
                        "required": field.required,
                        "placeholder": field.placeholder,
                        "help": field.help,
                        "configured": configured,
                        "value": if field.secret {
                            String::new()
                        } else {
                            status
                                .and_then(|value| value.public_fields.get(&field.key))
                                .cloned()
                                .unwrap_or_default()
                        },
                    })
                })
                .collect();
            serde_json::json!({
                "id": request.id,
                "label": if request.label.trim().is_empty() { request.id.clone() } else { request.label.clone() },
                "kind": request.kind,
                "fields": fields,
                "required": request.required,
                "description": request.description,
                "docs_url": request.docs_url,
                "verify_capability": request.verify_capability,
                "configured": status.is_some_and(|value| value.configured),
                "configured_fields": status.map(|value| value.configured_fields.clone()).unwrap_or_default(),
                "public_fields": status.map(|value| value.public_fields.clone()).unwrap_or_default(),
                "descriptor_current": status.map(|value| value.descriptor_current).unwrap_or(true),
                "updated_at": status.map(|value| value.updated_at.clone()).unwrap_or_default(),
            })
        })
        .collect();
    Ok(serde_json::json!({ "plugin_id": plugin_id.trim(), "credentials": items }))
}

fn plugin_credential_request(
    plugin_id: &str,
    credential_id: &str,
) -> Result<
    (
        crate::capability::plugin::PluginRegistryItem,
        crate::capability::plugin::PluginCredentialRequest,
        String,
    ),
    String,
> {
    let item = crate::capability::plugin::find_plugin(plugin_id.trim())
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("插件未安装: {}", plugin_id.trim()))?;
    if item.source == "builtin" {
        return Err("内置集成的凭据由 Agent 适配器管理".to_string());
    }
    let descriptor_id = credential_id.trim().split('@').next().unwrap_or_default();
    let request = item
        .credentials
        .iter()
        .find(|request| request.id == descriptor_id)
        .cloned()
        .ok_or_else(|| format!("插件未声明凭据: {plugin_id}/{credential_id}"))?;
    let fingerprint =
        crate::capability::plugin::credential_declaration_fingerprint(&item.credentials);
    Ok((item, request, fingerprint))
}

fn validate_credential_fields(
    request: &crate::capability::plugin::PluginCredentialRequest,
    public_fields: &std::collections::BTreeMap<String, String>,
    secret_fields: &std::collections::BTreeMap<String, String>,
    existing: &crate::store::plugin_credentials::PluginCredentialStatus,
) -> Result<(), String> {
    for key in public_fields.keys() {
        if !request
            .fields
            .iter()
            .any(|field| field.key == *key && !field.secret)
        {
            return Err(format!("字段 {key} 未在插件清单中声明为公开字段"));
        }
    }
    for key in secret_fields.keys() {
        if !request
            .fields
            .iter()
            .any(|field| field.key == *key && field.secret)
        {
            return Err(format!("字段 {key} 未在插件清单中声明为秘密字段"));
        }
    }
    for field in request.fields.iter().filter(|field| field.required) {
        let supplied = if field.secret {
            secret_fields
                .get(&field.key)
                .is_some_and(|value| !value.trim().is_empty())
                || existing
                    .configured_fields
                    .iter()
                    .any(|key| key == &field.key)
        } else {
            public_fields
                .get(&field.key)
                .is_some_and(|value| !value.trim().is_empty())
                || existing.public_fields.contains_key(&field.key)
        };
        if !supplied {
            return Err(format!("字段 {} 为必填项", field.display_label()));
        }
    }
    Ok(())
}

/// 保存插件凭据。公开字段用于账号元数据展示，秘密字段在落盘前由 DPAPI 封装。
#[tauri::command]
pub(crate) fn save_plugin_credential_profile(
    plugin_id: String,
    credential_id: String,
    public_fields: std::collections::BTreeMap<String, String>,
    secret_fields: std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    if credential_id.contains('@') {
        return Err("已导入凭证请通过安全导入通道重新验证身份及服务地址".into());
    }
    let (_item, request, fingerprint) = plugin_credential_request(&plugin_id, &credential_id)?;
    let existing = crate::store::plugin_credentials::statuses_with_fingerprints(
        plugin_id.trim(),
        &[(credential_id.trim().to_string(), fingerprint.clone())],
    )
    .map_err(|error| error.to_string())?
    .into_iter()
    .next()
    .ok_or_else(|| "无法读取凭据状态".to_string())?;
    validate_credential_fields(&request, &public_fields, &secret_fields, &existing)?;
    crate::store::plugin_credentials::save_profile(
        plugin_id.trim(),
        credential_id.trim(),
        &public_fields,
        &secret_fields,
        &fingerprint,
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

/// Legacy command: every supplied field is treated as secret. Kept so older
/// frontends cannot bypass manifest validation.
#[tauri::command]
pub(crate) fn save_plugin_credential(
    plugin_id: String,
    credential_id: String,
    fields: std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let (_item, request, fingerprint) = plugin_credential_request(&plugin_id, &credential_id)?;
    let existing = crate::store::plugin_credentials::statuses_with_fingerprints(
        plugin_id.trim(),
        &[(credential_id.trim().to_string(), fingerprint.clone())],
    )
    .map_err(|error| error.to_string())?
    .into_iter()
    .next()
    .ok_or_else(|| "无法读取凭据状态".to_string())?;
    validate_credential_fields(
        &request,
        &std::collections::BTreeMap::new(),
        &fields,
        &existing,
    )?;
    crate::store::plugin_credentials::save_profile(
        plugin_id.trim(),
        credential_id.trim(),
        &std::collections::BTreeMap::new(),
        &fields,
        &fingerprint,
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

/// 删除一条插件凭据；返回是否真的删掉了东西。
#[tauri::command]
pub(crate) fn delete_plugin_credential(
    plugin_id: String,
    credential_id: String,
) -> Result<bool, String> {
    let (_item, _request, _fingerprint) = plugin_credential_request(&plugin_id, &credential_id)?;
    crate::store::plugin_credentials::remove(plugin_id.trim(), credential_id.trim())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn extension_development_readiness() -> serde_json::Value {
    crate::extension_toolchain::readiness()
}

/// Shared appearance configuration for all native windows in this profile.
#[tauri::command]
pub(crate) fn get_appearance_preferences(
) -> Result<Option<crate::store::appearance::AppearancePreferences>, String> {
    crate::store::appearance::load().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn patch_appearance_preferences(
    app: AppHandle,
    patch: crate::store::appearance::AppearancePatch,
) -> Result<crate::store::appearance::AppearancePreferences, String> {
    let preferences = crate::store::appearance::save(patch).map_err(|error| error.to_string())?;
    let _ = app.emit("himind:appearance-changed", &preferences);
    Ok(preferences)
}

#[tauri::command]
pub(crate) async fn build_extension_project(
    window: tauri::Webview,
    project_id: String,
) -> Result<crate::extension_projects::ExtensionCandidate, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        crate::extension_projects::build(&project_id).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn plan_extension_build(
    window: tauri::Webview,
    project_ids: Vec<String>,
) -> Result<crate::extension_build::ExtensionBuildPlan, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        crate::extension_build::plan(&project_ids).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 设置扩展项目的分发目标覆盖；`targets = None` 表示回到分发单元默认。
#[tauri::command]
pub(crate) fn set_extension_project_distribution_targets(
    window: tauri::Webview,
    kind: String,
    extension_id: String,
    targets: Option<Vec<crate::extension_contracts::DistributionTarget>>,
) -> Result<crate::extension_projects::ExtensionProject, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let kind = crate::extension_projects::ExtensionProjectKind::parse(&kind)
        .map_err(|error| error.to_string())?;
    crate::extension_projects::set_distribution_targets(kind, &extension_id, targets.as_deref())
        .map_err(|error| error.to_string())
}

/// 设置分发单元级默认分发目标，供单元内全部扩展继承；`None` 表示回到继承。
#[tauri::command]
pub(crate) fn set_extension_unit_distribution_targets(
    window: tauri::Webview,
    unit_key: String,
    targets: Option<Vec<crate::extension_contracts::DistributionTarget>>,
) -> Result<crate::app::extension_source::ExtensionSourceSettings, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    crate::app::extension_source::set_unit_distribution_targets(&unit_key, targets.as_deref())
        .map_err(|error| error.to_string())
}

/// GitHub 分发账号：状态查询不返回 token，写入前先调用 GitHub 校验登录名。
#[tauri::command]
pub(crate) fn get_github_distribution_account(
) -> Result<crate::store::github_credentials::GithubAccountStatus, String> {
    crate::store::github_credentials::status().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn set_github_distribution_account(
    token: String,
    token_kind: Option<String>,
    repositories: Option<Vec<String>>,
) -> Result<crate::store::github_credentials::GithubAccountStatus, String> {
    let identity = crate::app::github_publisher::verify_token(token.trim())
        .map_err(|error| error.to_string())?;
    crate::store::github_credentials::set_account(
        &identity.login,
        token.trim(),
        token_kind.as_deref().unwrap_or(""),
        repositories.as_deref().unwrap_or(&[]),
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn remove_github_distribution_account() -> Result<bool, String> {
    crate::store::github_credentials::remove().map_err(|error| error.to_string())
}

/// GitHub App 设备流第一步：申请设备码。client_id 由注册 App 的组织提供，可从 UI 传入；
/// 没传时回退到环境变量或上次授权保存的值。
#[tauri::command]
pub(crate) fn start_github_app_authorization(
    client_id: Option<String>,
) -> Result<serde_json::Value, String> {
    let client_id = client_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(crate::app::github_app::configured_client_id);
    let authorization =
        crate::app::github_app::start_device_flow(&client_id).map_err(|error| error.to_string())?;
    Ok(serde_json::json!({ "client_id": client_id, "authorization": authorization }))
}

/// 轮询设备授权结果。授权成功后立刻保存授权事实并列出可绑定的安装，
/// 省掉「再调一次列安装」的往返，UI 拿到结果就能让用户选。
#[tauri::command]
pub(crate) fn poll_github_app_authorization(
    client_id: String,
    device_code: String,
) -> Result<serde_json::Value, String> {
    use crate::app::github_app::DevicePollOutcome;
    let outcome = crate::app::github_app::poll_device_flow(client_id.trim(), device_code.trim())
        .map_err(|error| error.to_string())?;
    let (state, installations) = match outcome {
        DevicePollOutcome::Authorized(token) => {
            // 登录名取自 GET /user，而不是用户输入；失败不阻断授权，只是暂时没有可展示的名字。
            let login = crate::app::github_publisher::verify_token(&token.access_token)
                .map(|identity| identity.login)
                .unwrap_or_default();
            let record = crate::store::github_credentials::GithubAppRecord {
                login,
                client_id: client_id.trim().to_string(),
                installation_id: String::new(),
                installation_account: String::new(),
                user_token: token.access_token.clone(),
                refresh_token: token.refresh_token.clone(),
                user_token_expires_at: (crate::app::github_app::now_epoch() + token.expires_in)
                    .to_string(),
            };
            crate::store::github_credentials::save_app_state(&record)
                .map_err(|error| error.to_string())?;
            let installations = crate::app::github_app::list_installations(&record.user_token)
                .map_err(|error| error.to_string())?;
            ("authorized", Some(installations))
        }
        DevicePollOutcome::Pending => ("pending", None),
        DevicePollOutcome::SlowDown => ("slow_down", None),
        DevicePollOutcome::Expired => ("expired", None),
        DevicePollOutcome::Denied => ("denied", None),
    };
    Ok(serde_json::json!({ "state": state, "installations": installations }))
}

#[tauri::command]
pub(crate) fn list_github_app_installations() -> Result<serde_json::Value, String> {
    let state = crate::store::github_credentials::app_state()
        .map_err(|error| error.to_string())?
        .ok_or("GitHub App 尚未授权，请先完成授权")?;
    let installations = crate::app::github_app::list_installations(&state.user_token)
        .map_err(|error| error.to_string())?;
    Ok(serde_json::json!({ "installations": installations }))
}

/// 绑定发布用的安装：之后发布走该安装的短期令牌。
#[tauri::command]
pub(crate) fn select_github_app_installation(
    installation_id: String,
) -> Result<crate::store::github_credentials::GithubAccountStatus, String> {
    let state = crate::store::github_credentials::app_state()
        .map_err(|error| error.to_string())?
        .ok_or("GitHub App 尚未授权，请先完成授权")?;
    let installations = crate::app::github_app::list_installations(&state.user_token)
        .map_err(|error| error.to_string())?;
    let selected = installations
        .into_iter()
        .find(|item| item.id == installation_id.trim())
        .ok_or_else(|| "未找到该安装，请刷新后重新选择".to_string())?;
    crate::app::github_app::select_installation(&selected).map_err(|error| error.to_string())?;
    crate::store::github_credentials::status().map_err(|error| error.to_string())
}

/// 导入 App 私钥（PKCS#1 / PKCS#8 PEM）。私钥只在签发安装令牌时读取，DPAPI 加密落盘。
#[tauri::command]
pub(crate) fn import_github_app_private_key(
) -> Result<crate::store::github_credentials::GithubAccountStatus, String> {
    let Some(path) = rfd::FileDialog::new()
        .set_title("选择 GitHub App 私钥（.pem）")
        .add_filter("PEM 私钥", &["pem", "key"])
        .pick_file()
    else {
        return Err("已取消选择私钥文件".to_string());
    };
    let pem = std::fs::read_to_string(&path).map_err(|error| format!("读取私钥失败：{error}"))?;
    crate::store::github_credentials::save_app_private_key(&pem)
        .map_err(|error| error.to_string())?;
    crate::store::github_credentials::status().map_err(|error| error.to_string())
}

/// 打开 GitHub 设备授权页。只放行 github.com，避免这个命令被当成任意 URL 的跳板。
#[tauri::command]
pub(crate) fn open_github_authorization_page(verification_uri: String) -> Result<(), String> {
    let target = verification_uri.trim();
    if !target.starts_with("https://github.com/") {
        return Err("只允许打开 github.com 的授权页面".to_string());
    }
    open_url(target).map_err(|error| error.to_string())
}

/// 发布预览：只读，用于 UI 展示这次会发到哪里、发什么。
#[tauri::command]
pub(crate) fn preview_extension_distribution(
    window: tauri::Webview,
    kind: String,
    extension_id: String,
    version: String,
) -> Result<serde_json::Value, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let kind = crate::extension_projects::ExtensionProjectKind::parse(&kind)
        .map_err(|error| error.to_string())?;
    let preview = crate::app::distribution_publish::preview(kind, &extension_id, &version)
        .map_err(|error| error.to_string())?;
    with_operation_plan(
        &preview,
        &crate::app::operation_plan::distribution_publish(&preview),
    )
}

/// 按生效目标发布。与 CLI 共用同一编排，失败也会写入分发台账。
#[tauri::command]
pub(crate) async fn publish_extension_distribution(
    window: tauri::Webview,
    kind: String,
    extension_id: String,
    version: String,
    expected: crate::app::distribution_publish::PublicationExpectation,
    scope: Option<crate::api::distribution::WorkbenchSubmissionScope>,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let kind = crate::extension_projects::ExtensionProjectKind::parse(&kind)
        .map_err(|error| error.to_string())?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::distribution_publish::publish_with_scope(
            &options,
            &agent_id,
            kind,
            &extension_id,
            &version,
            &expected,
            scope.as_ref(),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_extension_distribution_state(
    kind: Option<String>,
    extension_id: Option<String>,
) -> Result<Vec<crate::app::distribution_state::DistributionStateEntry>, String> {
    let view = crate::app::distribution_state::load().map_err(|error| error.to_string())?;
    match (kind, extension_id) {
        (Some(kind), Some(extension_id)) => Ok(view.for_asset(kind.trim(), extension_id.trim())),
        _ => Ok(view.all()),
    }
}

#[tauri::command]
pub(crate) async fn prepare_extension_authoring(window: tauri::Webview) -> Result<(), String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    tauri::async_runtime::spawn_blocking(|| {
        crate::app::extension_source::ensure_authoring_feature().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn remove_extension_project(
    window: tauri::Webview,
    project_id: String,
) -> Result<(), String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    crate::extension_projects::remove(&project_id).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn list_extension_collaboration_projects(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::AgentExtensionProject>, String> {
    require_dashboard(&state)?;
    let (agent_id, token, client) =
        dashboard_agent_user_client(&state, crate::api::oauth::PROFILE_SCOPE)?;
    crate::api::distribution::extension_projects(
        &client,
        &state.options.api_base(),
        &agent_id,
        &token,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn update_extension_project_source(
    project_id: String,
    input: crate::extension_projects::ExtensionProjectSourceInput,
    sync_remote: Option<bool>,
    state: State<'_, AgentState>,
) -> Result<crate::extension_projects::ExtensionProject, String> {
    if sync_remote.unwrap_or(true) {
        require_dashboard(&state)?;
    }
    let project = crate::extension_projects::get(&project_id).map_err(|error| error.to_string())?;
    if sync_remote.unwrap_or(true) {
        let (agent_id, token, client) =
            dashboard_agent_user_client(&state, crate::api::oauth::CREATIVE_SUBMIT_SCOPE)?;
        crate::api::distribution::upsert_extension_source(
            &client,
            &state.options.api_base(),
            &agent_id,
            &token,
            &project,
            &input,
        )
        .map_err(|error| error.to_string())?;
    }
    crate::extension_projects::update_source(&project_id, input).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn get_extension_collaboration(
    product_key: String,
    state: State<'_, AgentState>,
) -> Result<crate::api::distribution::ExtensionCollaboration, String> {
    require_dashboard(&state)?;
    let (agent_id, token, client) =
        dashboard_agent_user_client(&state, crate::api::oauth::PROFILE_SCOPE)?;
    crate::api::distribution::extension_collaboration(
        &client,
        &state.options.api_base(),
        &agent_id,
        &token,
        &product_key,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn list_extension_collaborator_options(
    product_key: String,
    query: Option<String>,
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::ExtensionCollaboratorOption>, String> {
    let (agent_id, token, client) =
        dashboard_agent_user_client(&state, crate::api::oauth::CREATIVE_SUBMIT_SCOPE)?;
    crate::api::distribution::extension_collaborator_options(
        &client,
        &state.options.api_base(),
        &agent_id,
        &token,
        &product_key,
        query.as_deref().unwrap_or_default(),
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn invite_extension_collaborator(
    product_key: String,
    user_id: String,
    role: String,
    state: State<'_, AgentState>,
) -> Result<crate::api::distribution::ExtensionCollaborationMember, String> {
    let (agent_id, token, client) =
        dashboard_agent_user_client(&state, crate::api::oauth::CREATIVE_SUBMIT_SCOPE)?;
    crate::api::distribution::invite_extension_collaborator(
        &client,
        &state.options.api_base(),
        &agent_id,
        &token,
        &product_key,
        &user_id,
        &role,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn update_extension_collaborator(
    product_key: String,
    user_id: String,
    role: String,
    state: State<'_, AgentState>,
) -> Result<(), String> {
    let (agent_id, token, client) =
        dashboard_agent_user_client(&state, crate::api::oauth::CREATIVE_SUBMIT_SCOPE)?;
    crate::api::distribution::update_extension_collaborator(
        &client,
        &state.options.api_base(),
        &agent_id,
        &token,
        &product_key,
        &user_id,
        &role,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn delete_extension_collaborator(
    product_key: String,
    user_id: String,
    state: State<'_, AgentState>,
) -> Result<(), String> {
    let (agent_id, token, client) =
        dashboard_agent_user_client(&state, crate::api::oauth::CREATIVE_SUBMIT_SCOPE)?;
    crate::api::distribution::delete_extension_collaborator(
        &client,
        &state.options.api_base(),
        &agent_id,
        &token,
        &product_key,
        &user_id,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn list_extension_collaboration_invitations(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::ExtensionCollaborationInvitation>, String> {
    let (agent_id, token, client) =
        dashboard_agent_user_client(&state, crate::api::oauth::PROFILE_SCOPE)?;
    crate::api::distribution::extension_collaboration_invitations(
        &client,
        &state.options.api_base(),
        &agent_id,
        &token,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn respond_extension_collaboration_invitation(
    invitation_id: String,
    action: String,
    state: State<'_, AgentState>,
) -> Result<(), String> {
    let (agent_id, token, client) =
        dashboard_agent_user_client(&state, crate::api::oauth::PROFILE_SCOPE)?;
    crate::api::distribution::respond_extension_collaboration_invitation(
        &client,
        &state.options.api_base(),
        &agent_id,
        &token,
        &invitation_id,
        &action,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn import_skill_candidate(
    revision_of_version: Option<String>,
    parent_submission_id: Option<String>,
) -> Result<crate::skill::authoring::AuthoringDraft, String> {
    let Some(path) = rfd::FileDialog::new()
        .set_title("选择 HiMind Skill 候选包")
        .add_filter("HiMind Skill 包", &["hmskill", "zip"])
        .pick_file()
    else {
        return Err("已取消选择 Skill 候选包".to_string());
    };
    crate::skill::authoring::import_package(crate::skill::authoring::SkillPackageInput {
        package_path: path,
        revision_of_version,
        parent_submission_id,
    })
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn list_plugin_drafts() -> Result<Vec<crate::plugin_authoring::PluginDraft>, String> {
    crate::plugin_authoring::list().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn import_plugin_candidate(
    revision_of_version: Option<String>,
    parent_submission_id: Option<String>,
) -> Result<crate::plugin_authoring::PluginDraft, String> {
    let Some(path) = rfd::FileDialog::new()
        .set_title("选择 HiMind 插件候选包")
        .add_filter("HiMind 插件包", &["hmpkg"])
        .pick_file()
    else {
        return Err("已取消选择插件候选包".to_string());
    };
    crate::plugin_authoring::save(crate::plugin_authoring::PluginDraftInput {
        package_path: path,
        revision_of_version,
        parent_submission_id,
    })
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn create_plugin_revision(
    plugin_id: String,
    version: String,
) -> Result<crate::plugin_authoring::PluginDraft, String> {
    crate::plugin_authoring::create_revision(&plugin_id, &version)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn test_plugin_draft(
    window: tauri::Webview,
    plugin_id: String,
    version: String,
    candidate_sha256: String,
) -> Result<crate::plugin_authoring::PluginDraft, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let _candidate = crate::app::extension_lifecycle::candidate_lock("plugin", &plugin_id)
        .map_err(|error| error.to_string())?;
    let before =
        crate::plugin_authoring::read(&plugin_id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let tested =
        crate::plugin_authoring::test(&plugin_id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &tested.candidate_sha256)?;
    Ok(tested)
}

#[tauri::command]
pub(crate) fn confirm_plugin_draft(
    window: tauri::Webview,
    plugin_id: String,
    version: String,
    candidate_sha256: String,
) -> Result<crate::plugin_authoring::PluginDraft, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let _candidate = crate::app::extension_lifecycle::candidate_lock("plugin", &plugin_id)
        .map_err(|error| error.to_string())?;
    let before =
        crate::plugin_authoring::read(&plugin_id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let confirmed = crate::plugin_authoring::confirm(&plugin_id, &version)
        .map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &confirmed.candidate_sha256)?;
    Ok(confirmed)
}

#[tauri::command]
pub(crate) fn list_extension_activations(
    window: tauri::Webview,
) -> Result<Vec<crate::app::extension_activation::ActivationReceipt>, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let store = crate::app::extension_activation::ActivationStore::new(
        crate::store::paths::agent_home()
            .join("data")
            .join("extension-activations.json"),
    );
    use crate::app::extension_activation::ActivationStatus;
    let mut receipts =
        extension_activation_receipts_for_profile(&store, &crate::store::paths::profile_name())
            .map_err(|error| error.to_string())?;
    for receipt in &mut receipts {
        if receipt.status == ActivationStatus::Active && !receipt.development_live() {
            receipt.status = ActivationStatus::Partial;
        }
    }
    Ok(receipts)
}

fn extension_activation_receipts_for_profile(
    store: &crate::app::extension_activation::ActivationStore,
    profile: &str,
) -> Result<Vec<crate::app::extension_activation::ActivationReceipt>, Box<dyn Error>> {
    let mut receipts = store
        .load()?
        .into_values()
        .filter(|receipt| {
            receipt.target.profile == profile
                && matches!(
                    receipt.status,
                    crate::app::extension_activation::ActivationStatus::Active
                        | crate::app::extension_activation::ActivationStatus::Partial
                )
        })
        .collect::<Vec<_>>();
    receipts.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
    Ok(receipts)
}

#[tauri::command]
pub(crate) async fn activate_extension_candidate(
    window: tauri::Webview,
    state: State<'_, AgentState>,
    kind: String,
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let capability = match kind.as_str() {
        "plugin" => "extension.plugin.candidate.activate",
        "skill" => "extension.skill.candidate.activate",
        "workflow" => "extension.workflow.candidate.activate",
        _ => return Err("此类型没有通用候选激活入口".into()),
    };
    let candidate: super::extension_lifecycle::ActivationInput =
        serde_json::from_value(input.clone()).map_err(|error| error.to_string())?;
    candidate.validate().map_err(|error| error.to_string())?;
    let mut context = InvocationContext::tauri();
    context.trusted_workspace_ref = candidate.workspace_root.to_string_lossy().into_owned();
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        gateway
            .invoke(&context, capability, input)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn rollback_extension_activation(
    window: tauri::Webview,
    kind: String,
    extension_id: String,
    workspace_root: String,
    state: State<'_, AgentState>,
) -> Result<crate::app::extension_activation::ActivationRollbackResult, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let workspace = crate::extension_workspace::validate_authoring_root(workspace_root.trim())?;
    match kind.trim() {
        "plugin" => crate::plugin_authoring::rollback(&extension_id, &workspace)
            .map_err(|error| error.to_string()),
        "skill" => {
            let location = workspace.to_string_lossy().to_string();
            with_skill_location(Some(&location), || {
                let facts = skill_capability_facts(&state)?;
                crate::skill::authoring::rollback(&extension_id, &workspace, &facts)
                    .map_err(|error| error.to_string())
            })
        }
        "expert" => crate::expert::rollback_authoring_draft(&extension_id, &workspace)
            .map_err(|error| error.to_string()),
        "instruction" => crate::instruction_pack::rollback(&extension_id, &workspace)
            .map_err(|error| error.to_string()),
        "workflow" => crate::workflow::rollback_authoring_activation(&extension_id, &workspace)
            .map_err(|error| error.to_string()),
        other => Err(format!("{other} 的显式回滚尚未实现")),
    }
}

#[tauri::command]
pub(crate) fn list_workflow_drafts() -> Result<Vec<crate::workflow::WorkflowDraft>, String> {
    crate::workflow::list_authoring_drafts().map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn test_workflow_draft(
    window: tauri::Webview,
    workflow_id: String,
    version: String,
    candidate_sha256: String,
    state: State<'_, AgentState>,
) -> Result<crate::workflow::WorkflowDraft, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let _candidate = crate::app::extension_lifecycle::candidate_lock("workflow", &workflow_id)
        .map_err(|error| error.to_string())?;
    let before = crate::workflow::read_authoring_draft(&workflow_id, &version)
        .map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let capabilities = state
        .capability_gateway
        .list_capabilities(&InvocationContext::tauri())
        .map_err(|error| error.to_string())?;
    let tested = crate::workflow::test_authoring_candidate_with_capabilities(
        &workflow_id,
        &version,
        &capabilities,
    )
    .map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &tested.candidate_sha256)?;
    Ok(tested)
}

#[tauri::command]
pub(crate) fn confirm_workflow_draft(
    window: tauri::Webview,
    workflow_id: String,
    version: String,
    candidate_sha256: String,
    state: State<'_, AgentState>,
) -> Result<crate::workflow::WorkflowDraft, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let _candidate = crate::app::extension_lifecycle::candidate_lock("workflow", &workflow_id)
        .map_err(|error| error.to_string())?;
    let before = crate::workflow::read_authoring_draft(&workflow_id, &version)
        .map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let capabilities = state
        .capability_gateway
        .list_capabilities(&InvocationContext::tauri())
        .map_err(|error| error.to_string())?;
    let draft = crate::workflow::confirm_authoring_candidate_with_capabilities(
        &workflow_id,
        &version,
        &capabilities,
    )
    .map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &draft.candidate_sha256)?;
    Ok(draft)
}

#[tauri::command]
pub(crate) async fn submit_workflow_draft(
    workflow_id: String,
    version: String,
    scope: Option<crate::api::distribution::WorkbenchSubmissionScope>,
    state: State<'_, AgentState>,
) -> Result<crate::workflow::WorkflowDraft, String> {
    require_dashboard(&state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if agent_id.is_empty() {
        return Err("HiMind 账号尚未授权".to_string());
    }
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::workflow::submit_authoring_candidate_with_scope(
            &options,
            &agent_id,
            &workflow_id,
            &version,
            scope.as_ref(),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn list_workflow_submissions(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    require_dashboard(&state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if agent_id.is_empty() {
        return Err("HiMind 账号尚未授权".to_string());
    }
    let access = crate::api::oauth::platform_access_token(
        &state.options,
        crate::api::oauth::CREATIVE_SUBMIT_SCOPE,
    )
    .map_err(|error| error.to_string())?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    crate::api::distribution::workflow_submissions(
        &client,
        &state.options.api_base(),
        &agent_id,
        &access.token,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn list_plugin_submissions(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::PluginSubmissionStatus>, String> {
    require_dashboard(&state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if agent_id.is_empty() {
        return Err("HiMind 账号尚未授权".to_string());
    }
    let access =
        crate::api::oauth::platform_access_token(&state.options, crate::api::oauth::PROFILE_SCOPE)
            .map_err(|error| error.to_string())?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    crate::api::distribution::plugin_submissions(
        &client,
        &state.options.api_base(),
        &agent_id,
        &access.token,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn submit_plugin_draft(
    plugin_id: String,
    version: String,
    scope: Option<crate::api::distribution::WorkbenchSubmissionScope>,
    state: State<'_, AgentState>,
) -> Result<crate::plugin_authoring::PluginDraft, String> {
    require_dashboard(&state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let draft = crate::plugin_authoring::read(&plugin_id, &version)
            .map_err(|error| error.to_string())?;
        if !confirm_authoring_submission(
            "插件",
            &draft.manifest.name,
            &version,
            &draft.candidate_sha256,
        ) {
            return Err("用户取消了插件提审".to_string());
        }
        crate::plugin_authoring::submit_with_scope(
            &options,
            &agent_id,
            &plugin_id,
            &version,
            scope.as_ref(),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn list_skill_submissions(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::SkillSubmissionStatus>, String> {
    require_dashboard(&state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if agent_id.is_empty() {
        return Err("HiMind 账号尚未授权".to_string());
    }
    let access =
        crate::api::oauth::platform_access_token(&state.options, crate::api::oauth::PROFILE_SCOPE)
            .map_err(|error| error.to_string())?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    crate::api::distribution::skill_submissions(
        &client,
        &state.options.api_base(),
        &agent_id,
        &access.token,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn save_skill_draft(
    mut input: crate::skill::authoring::SkillDraftInput,
    state: State<'_, AgentState>,
) -> Result<crate::skill::authoring::AuthoringDraft, String> {
    require_dashboard(&state)?;
    let identity = crate::app::identity::identity_status(&state.options);
    if !identity.authorized || identity.user_name.trim().is_empty() {
        return Err("请先授权 HiMind 工作台账号，再保存 Skill 候选".to_string());
    }
    input.author = identity.user_name;
    crate::skill::authoring::save(input).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn create_skill_revision(
    skill_id: String,
    version: String,
) -> Result<crate::skill::authoring::AuthoringDraft, String> {
    crate::skill::authoring::create_revision(&skill_id, &version).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn test_skill_draft(
    window: tauri::Webview,
    skill_id: String,
    version: String,
    candidate_sha256: String,
    state: State<'_, AgentState>,
) -> Result<crate::skill::authoring::AuthoringTestResult, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let _candidate = crate::app::extension_lifecycle::candidate_lock("skill", &skill_id)
        .map_err(|error| error.to_string())?;
    let before =
        crate::skill::authoring::read(&skill_id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let location = before
        .workspace_path
        .as_deref()
        .map(|path| path.to_string_lossy().to_string());
    with_skill_location(location.as_deref(), || {
        let capability_facts = skill_capability_facts(&state)?;
        let tested = crate::skill::authoring::test(&skill_id, &version, &capability_facts)
            .map_err(|error| error.to_string())?;
        require_candidate_sha256(&candidate_sha256, &tested.draft.candidate_sha256)?;
        Ok(tested)
    })
}

#[tauri::command]
pub(crate) fn confirm_skill_draft(
    window: tauri::Webview,
    skill_id: String,
    version: String,
    candidate_sha256: String,
) -> Result<crate::skill::authoring::AuthoringDraft, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    let _candidate = crate::app::extension_lifecycle::candidate_lock("skill", &skill_id)
        .map_err(|error| error.to_string())?;
    let before =
        crate::skill::authoring::read(&skill_id, &version).map_err(|error| error.to_string())?;
    require_candidate_sha256(&candidate_sha256, &before.candidate_sha256)?;
    let location = before
        .workspace_path
        .as_deref()
        .map(|path| path.to_string_lossy().to_string());
    with_skill_location(location.as_deref(), || {
        let confirmed = crate::skill::authoring::confirm(&skill_id, &version)
            .map_err(|error| error.to_string())?;
        require_candidate_sha256(&candidate_sha256, &confirmed.candidate_sha256)?;
        Ok(confirmed)
    })
}

#[tauri::command]
pub(crate) async fn submit_skill_draft(
    skill_id: String,
    version: String,
    scope: Option<crate::api::distribution::WorkbenchSubmissionScope>,
    state: State<'_, AgentState>,
) -> Result<crate::skill::authoring::AuthoringDraft, String> {
    require_dashboard(&state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let draft = crate::skill::authoring::read(&skill_id, &version)
            .map_err(|error| error.to_string())?;
        if !confirm_authoring_submission(
            "Skill",
            &draft.manifest.name,
            &version,
            &draft.candidate_sha256,
        ) {
            return Err("用户取消了 Skill 提审".to_string());
        }
        crate::skill::authoring::submit_with_scope(
            &options,
            &agent_id,
            &skill_id,
            &version,
            scope.as_ref(),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

// Call on a blocking worker. On Windows the native dialog runs a modal message
// loop and opening it in a synchronous Tauri command stalls main-window IPC.
fn confirm_authoring_submission(kind: &str, name: &str, version: &str, sha256: &str) -> bool {
    matches!(
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(format!("确认提交{kind}审核"))
            .set_description(format!(
                "名称：{name}\n版本：{version}\nSHA-256：{sha256}\n\n提交后候选制品不可变，是否继续？"
            ))
            .set_buttons(rfd::MessageButtons::YesNo)
            .show(),
        rfd::MessageDialogResult::Yes
    )
}

/// 选择技能安装位置（不产生任何持久化副作用，只返回所选目录）。
#[tauri::command]
pub(crate) fn pick_skill_location() -> Result<String, String> {
    let Some(path) = rfd::FileDialog::new()
        .set_title("选择技能安装位置")
        .pick_folder()
    else {
        return Err("已取消选择安装位置".to_string());
    };
    Ok(path.to_string_lossy().to_string())
}

/// 只从指定目录移除某个技能的副本（全局投放与其他目录不受影响）。
///
/// 会一并清掉该目录 `.himind/skills.lock.json` 里的对应条目，不留"半管理"残留。
#[tauri::command]
pub(crate) fn remove_skill_from_location(
    skill_id: String,
    location: String,
) -> Result<serde_json::Value, String> {
    // 目录还在：按正常流程移除副本（清文件 + 收据 + 台账 + 该目录的锁条目）。
    if std::path::Path::new(&location).is_dir() {
        return with_skill_location(Some(&location), || {
            crate::skill::unregister_skill_clients_json(&skill_id)
                .map_err(|error| error.to_string())
        });
    }
    // 目录已被删除（用户删了或移走了）：只清理安装台账，让界面不再显示这条幽灵记录。
    let removed = crate::skill::target::purge_deployments_at(&skill_id, &location)
        .map_err(|error| error.to_string())?;
    Ok(serde_json::json!({
        "skill_id": skill_id,
        "location": location,
        "removed_count": removed,
        "purged": true,
    }))
}

/// 把技能库里已有的一份技能写到指定目录（不经过"重新安装"，也不改动任何持久设置）。
///
/// 与安装的区别：安装解决"库里有没有这份技能"，这里解决"把它落到哪个目录"。
/// 目标目录只对本次调用生效，"当前项目"之类的全局状态不再参与。
#[tauri::command]
pub(crate) fn deploy_skill_to_location(
    skill_id: String,
    location: String,
    clients: Option<Vec<String>>,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    with_skill_location(Some(&location), || {
        let capability_facts = skill_capability_facts(&state)?;
        let store = crate::skill::store::SkillStore::new();
        store
            .bootstrap_builtin_skills()
            .map_err(|error| error.to_string())?;
        let record = store
            .get_record(&skill_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("技能库里没有这份技能: {skill_id}"))?;
        let rendered = crate::skill::sync_record_to_clients(
            &record,
            VERSION,
            &capability_facts,
            clients.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        Ok(serde_json::json!({
            "record": record,
            "clients": rendered,
            "location": location,
        }))
    })
}

/// 在指定安装位置（或全局）下执行一次技能操作。
///
/// 位置只对本次调用生效：通过进程环境告诉渲染层"这次写到哪儿"，调用结束后原样恢复，
/// 既不写任何持久配置，也不会被"上次选过的项目"改道。这与 CLI 的
/// `--workspace` / `--global` 语义一致。
pub(crate) fn with_skill_location<T>(
    location: Option<&str>,
    action: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let previous_target = std::env::var_os("HIMIND_SKILL_TARGET");
    let previous_workspace = std::env::var_os("HIMIND_SKILL_WORKSPACE");
    let canonical = match location.map(str::trim).filter(|value| !value.is_empty()) {
        Some(path) => Some(
            crate::skill::target::canonical_workspace_root(std::path::Path::new(path))
                .map_err(|error| error.to_string())?,
        ),
        None => None,
    };
    std::env::remove_var("HIMIND_SKILL_TARGET");
    match canonical.as_ref() {
        Some(root) => std::env::set_var("HIMIND_SKILL_WORKSPACE", root),
        None => {
            std::env::set_var(
                "HIMIND_SKILL_TARGET",
                crate::skill::target::TARGET_KIND_GLOBAL,
            );
            std::env::remove_var("HIMIND_SKILL_WORKSPACE");
        }
    }
    let result = action();
    match previous_target {
        Some(value) => std::env::set_var("HIMIND_SKILL_TARGET", value),
        None => std::env::remove_var("HIMIND_SKILL_TARGET"),
    }
    match previous_workspace {
        Some(value) => std::env::set_var("HIMIND_SKILL_WORKSPACE", value),
        None => std::env::remove_var("HIMIND_SKILL_WORKSPACE"),
    }
    result
}

#[tauri::command]
pub(crate) async fn install_organization_skill(
    skill_id: String,
    version: Option<String>,
    optional_plugin_ids: Option<Vec<String>>,
    source: Option<String>,
    artifact_id: Option<String>,
    sha256: Option<String>,
    clients: Option<Vec<String>>,
    location: Option<String>,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        // 安装位置只对本次调用生效：不改动任何持久设置，也不受"上次选过的项目"影响。
        // 不指定位置时就是全局安装，这一点与 CLI 的行为一致。
        with_skill_location(location.as_deref(), || {
            install_organization_skill_at(
                skill_id,
                version,
                optional_plugin_ids,
                source,
                artifact_id,
                sha256,
                clients,
                &state,
            )
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn install_organization_skill_at(
    skill_id: String,
    version: Option<String>,
    optional_plugin_ids: Option<Vec<String>>,
    source: Option<String>,
    artifact_id: Option<String>,
    sha256: Option<String>,
    clients: Option<Vec<String>>,
    state: &AgentState,
) -> Result<serde_json::Value, String> {
    let public_source_id = public_extension_source_id(source.as_deref());
    let use_public_source = public_source_id.is_some()
        || (source.is_none()
            && merged_skill_catalog(&state)?.into_iter().any(|item| {
                item.skill_id == skill_id
                    && (item.source.starts_with("local:") || item.source.starts_with("github:"))
            }));
    if use_public_source {
        let (catalog_item, record) = crate::app::extension_source::install_skill_bound(
            &skill_id,
            version.as_deref(),
            public_source_id,
            sha256.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        let capability_facts = skill_capability_facts(&state)?;
        let rendered = crate::skill::sync_record_to_clients(
            &record,
            VERSION,
            &capability_facts,
            clients.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        return Ok(serde_json::json!({
            "catalog_item": catalog_item,
            "record": record,
            "codex": rendered.get("codex"),
            "github_copilot": rendered.get("github-copilot"),
            "workbuddy": rendered.get("workbuddy"),
            "clients": rendered,
        }));
    }
    require_dashboard(&state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let (catalog_item, record) = crate::app::skill_manager::install_with_dependencies_bound(
        &state.options,
        &agent_id,
        &skill_id,
        version.as_deref(),
        optional_plugin_ids.as_deref().unwrap_or_default(),
        artifact_id.as_deref(),
        sha256.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    let capability_facts = skill_capability_facts(&state)?;
    let rendered = crate::skill::sync_record_to_clients(
        &record,
        VERSION,
        &capability_facts,
        clients.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    Ok(serde_json::json!({
        "catalog_item": catalog_item,
        "record": record,
        "codex": rendered.get("codex"),
        "github_copilot": rendered.get("github-copilot"),
        "workbuddy": rendered.get("workbuddy"),
        "clients": rendered,
    }))
}

#[tauri::command]
pub(crate) fn plan_organization_skill_install(
    skill_id: String,
    version: Option<String>,
    source: Option<String>,
    artifact_id: Option<String>,
    sha256: Option<String>,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let public_source_id = public_extension_source_id(source.as_deref());
    if public_source_id.is_some()
        || (source.is_none()
            && merged_skill_catalog(&state)?.into_iter().any(|item| {
                item.skill_id == skill_id
                    && (item.source.starts_with("local:") || item.source.starts_with("github:"))
            }))
    {
        let plan = crate::app::extension_source::plan_skill_bound(
            &skill_id,
            version.as_deref(),
            public_source_id,
            sha256.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        return skill_plan_payload(&plan);
    }
    require_dashboard(&state)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let plan = crate::app::skill_manager::plan_install_bound(
        &state.options,
        &agent_id,
        &skill_id,
        version.as_deref(),
        artifact_id.as_deref(),
        sha256.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    skill_plan_payload(&plan)
}

/// 技能安装计划：保留原有的 `skill` / `plugin_actions` 字段（既有界面照旧读），
/// 同时附上统一的 [`crate::app::operation_plan::OperationPlan`]，让"会发生什么"
/// 只有一套解释。
fn skill_plan_payload(
    plan: &crate::app::skill_manager::SkillInstallPlan,
) -> Result<serde_json::Value, String> {
    let dependencies = plan
        .plugin_actions
        .iter()
        .map(|action| crate::app::operation_plan::PlanDependency {
            kind: "plugin".to_string(),
            id: action.plugin_id.clone(),
            name: action.plugin_name.clone(),
            required: action.required,
            current_version: action.current_version.clone(),
            target_version: action.target_version.clone(),
            action: action.action.clone(),
            reason: action.reason.clone(),
        })
        .collect();
    let unified = crate::app::operation_plan::skill_install(
        &plan.skill,
        plan.blocked_reasons.clone(),
        dependencies,
    );
    with_operation_plan(plan, &unified)
}

fn plugin_plan_payload(
    plan: &crate::app::plugin_manager::PluginInstallPlan,
) -> Result<serde_json::Value, String> {
    let dependencies = plan
        .dependency_actions
        .iter()
        .map(|action| crate::app::operation_plan::PlanDependency {
            kind: "plugin".to_string(),
            id: action.plugin_id.clone(),
            name: action.plugin_name.clone(),
            required: action.required,
            current_version: action.current_version.clone(),
            target_version: action.target_version.clone(),
            action: action.action.clone(),
            reason: action.reason.clone(),
        })
        .collect();
    let unified = crate::app::operation_plan::plugin_install(
        &plan.plugin,
        plan.blocked_reasons.clone(),
        dependencies,
    );
    with_operation_plan(plan, &unified)
}

fn with_operation_plan<T: serde::Serialize>(
    original: &T,
    unified: &crate::app::operation_plan::OperationPlan,
) -> Result<serde_json::Value, String> {
    let mut payload = serde_json::to_value(original).map_err(|error| error.to_string())?;
    let plan = serde_json::to_value(unified).map_err(|error| error.to_string())?;
    if let Some(object) = payload.as_object_mut() {
        object.insert("plan".to_string(), plan);
    }
    Ok(payload)
}

#[tauri::command]
pub(crate) fn get_skill_versions(
    skill_id: String,
    source: Option<String>,
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::SkillCatalogItem>, String> {
    if public_extension_source_id(source.as_deref()).is_some()
        || (source.is_none()
            && merged_skill_catalog(&state)?.into_iter().any(|item| {
                item.skill_id == skill_id
                    && (item.source.starts_with("local:") || item.source.starts_with("github:"))
            }))
    {
        let mut versions = crate::app::extension_source::skill_versions(&skill_id)
            .map_err(|error| error.to_string())?;
        if let Some(source) = source.as_deref() {
            versions.retain(|item| item.source == source);
        }
        return Ok(versions);
    }
    require_dashboard(&state)?;
    let snapshot = local_worker_snapshot(&state.worker_status);
    let agent_id = snapshot
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let credential = state.options.agent_credential();
    if agent_id.is_empty() || credential.is_empty() {
        return Err("HiMind 账号尚未授权".to_string());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    crate::api::distribution::skill_versions(
        &client,
        &state.options.api_base(),
        agent_id,
        &credential,
        &skill_id,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn get_codex_skill_status(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    // 这份快照要给 20 个客户端 × 全部技能逐个核对渲染收据（含文件校验和），
    // 单次十秒量级。放在主线程上会把同一时刻的插件、技能、工作台请求全部
    // 拖到超时，因此整体下沉到阻塞线程池。
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let capability_facts = capability_facts_for(&gateway)?;
        let clients = crate::skill::client_status_json(VERSION, &capability_facts)
            .map_err(|error| error.to_string())?;
        codex_compatible_client_result(clients)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 客户端 × 作用域 × 能力矩阵：静态能力 + 本机可用性。
///
/// 这是"某个 AI 工具能不能用某类能力"的唯一答案来源，替代各页面各自维护的
/// 客户端清单。
#[tauri::command]
pub(crate) async fn get_client_capability_matrix(
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let options = state.options.clone();
    tauri::async_runtime::spawn_blocking(move || {
        Ok(crate::app::client_matrix::matrix_json(&options))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_skill_sync_settings() -> Result<crate::skill::store::SkillSyncSettings, String> {
    crate::skill::store::SkillStore::new()
        .sync_settings()
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn set_skill_sync_mode(
    mode: String,
) -> Result<crate::skill::store::SkillSyncSettings, String> {
    crate::skill::store::SkillStore::new()
        .set_sync_mode(&mode)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn sync_codex_skills(state: State<'_, AgentState>) -> Result<serde_json::Value, String> {
    let capability_facts = skill_capability_facts(&state)?;
    let clients = crate::skill::client_sync_json(VERSION, &capability_facts)
        .map_err(|error| error.to_string())?;
    codex_compatible_client_result(clients)
}

#[tauri::command]
pub(crate) fn sync_codex_skill(
    skill_id: String,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let capability_facts = skill_capability_facts(&state)?;
    let store = crate::skill::store::SkillStore::new();
    store
        .bootstrap_builtin_skills()
        .map_err(|error| error.to_string())?;
    let record = store
        .get_record(&skill_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Skill not found: {skill_id}"))?;
    crate::skill::ensure_workspace_record_is_current(&record).map_err(|error| error.to_string())?;
    let clients =
        crate::skill::sync_record_to_supported_clients(&record, VERSION, &capability_facts)
            .map_err(|error| error.to_string())?;
    let mut primary = primary_skill_client(&clients)
        .ok_or_else(|| "该 Skill 未声明任何 Agent 支持的 AI 客户端".to_string())?;
    if let Some(object) = primary.as_object_mut() {
        object.insert("clients".to_string(), serde_json::json!(clients));
    }
    Ok(primary)
}

/// Explicitly advance the selected project to the Store's current Skill
/// version.  Ordinary sync/repair operations remain pinned to the workspace
/// lock; this command is the only per-Skill action that changes that lock.
#[tauri::command]
pub(crate) fn update_skill_workspace(
    skill_id: String,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let capability_facts = skill_capability_facts(&state)?;
    let value = crate::skill::update_workspace_skill_json(&skill_id, VERSION, &capability_facts)
        .map_err(|error| error.to_string())?;
    let clients: std::collections::BTreeMap<String, serde_json::Value> = value
        .get("clients")
        .and_then(serde_json::Value::as_object)
        .map(|items| {
            items
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut primary = primary_skill_client(&clients)
        .ok_or_else(|| "该 Skill 未声明任何 Agent 支持的 AI 客户端".to_string())?;
    if let Some(object) = primary.as_object_mut() {
        object.insert("clients".to_string(), serde_json::json!(clients));
        object.insert("lock_updated".to_string(), serde_json::Value::Bool(true));
        for key in ["previous_version", "workspace_root", "lock_path"] {
            if let Some(entry) = value.get(key) {
                object.insert(key.to_string(), entry.clone());
            }
        }
    }
    Ok(primary)
}

#[tauri::command]
pub(crate) fn sync_skill_client(
    skill_id: String,
    client_id: String,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let capability_facts = skill_capability_facts(&state)?;
    crate::skill::sync_skill_client_json(&skill_id, &client_id, VERSION, &capability_facts)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn repair_codex_skill(
    skill_id: String,
    preserve_modified: Option<bool>,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    let capability_facts = skill_capability_facts(&state)?;
    let store = crate::skill::store::SkillStore::new();
    store
        .bootstrap_builtin_skills()
        .map_err(|error| error.to_string())?;
    let record = store
        .get_record(&skill_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Skill not found: {skill_id}"))?;
    let clients = crate::skill::repair_record_for_supported_clients(
        &record,
        preserve_modified.unwrap_or(true),
        VERSION,
        &capability_facts,
    )
    .map_err(|error| error.to_string())?;
    let mut primary = primary_skill_client(&clients)
        .ok_or_else(|| "该 Skill 未声明任何 Agent 支持的 AI 客户端".to_string())?;
    let backup_root = clients.values().find_map(|client| {
        client
            .get("backup_root")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    });
    if let Some(object) = primary.as_object_mut() {
        object.insert("clients".to_string(), serde_json::json!(clients));
        object.insert("backup_root".to_string(), serde_json::json!(backup_root));
    }
    Ok(primary)
}

#[tauri::command]
pub(crate) fn uninstall_codex_skill(skill_id: String) -> Result<serde_json::Value, String> {
    let clients = crate::skill::uninstall_supported_clients_json(&skill_id)
        .map_err(|error| error.to_string())?;
    if let Some(workspace_root) =
        crate::skill::target::resolve_workspace_root(None).map_err(|error| error.to_string())?
    {
        // A full uninstall also forgets the project assignment, including a
        // disabled entry the user left behind.
        if let Ok(target) = crate::skill::target::SkillTarget::workspace(
            &workspace_root,
            ".agents/skills",
            "workspace",
        ) {
            let _ = crate::skill::target::remove_workspace_skill_entry(&target, &skill_id);
        }
        let target_root = clients
            .get("clients")
            .and_then(serde_json::Value::as_object)
            .and_then(|items| items.get("codex").or_else(|| items.values().next()))
            .and_then(|client| client.get("target_root"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| workspace_root.to_string_lossy().to_string());
        let removed = clients
            .get("clients")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|items| {
                items.values().any(|client| {
                    client
                        .get("removed")
                        .and_then(|value| value.get("removed"))
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false)
                })
            });
        return Ok(serde_json::json!({
            "client_id": "agent",
            "target_root": target_root,
            "target_source": "workspace",
            "target_configured": true,
            "target_kind": crate::skill::target::TARGET_KIND_WORKSPACE,
            "workspace_root": workspace_root.to_string_lossy().to_string(),
            "workspace_id": crate::skill::target::workspace_id(&workspace_root),
            "package_removed": false,
            "removed": {
                "skill_id": skill_id,
                "removed": removed,
            },
            "clients": clients.get("clients").cloned().unwrap_or_default(),
        }));
    }
    let store = crate::skill::store::SkillStore::new();
    let global_target = crate::skill::target::SkillTarget::global(
        store.root().to_path_buf(),
        "agent-skill-store",
        true,
    );
    let remaining_deployments =
        crate::skill::target::other_deployments_for_skill(&skill_id, &global_target)
            .map_err(|error| error.to_string())?;
    let removed = if remaining_deployments.is_empty() {
        let removed = store
            .remove_installed_skill(&skill_id)
            .map_err(|error| error.to_string())?;
        if removed {
            crate::app::plugin_manager::remove_owner_references(&format!("skill:{skill_id}"));
        }
        removed
    } else {
        false
    };
    Ok(serde_json::json!({
        "client_id": "agent",
        "target_root": store.root().to_string_lossy().to_string(),
        "target_source": "agent-skill-store",
        "target_configured": true,
        "target_kind": crate::skill::target::TARGET_KIND_GLOBAL,
        "workspace_root": serde_json::Value::Null,
        "workspace_id": serde_json::Value::Null,
        "package_removed": removed,
        "package_retained": !remaining_deployments.is_empty(),
        "remaining_deployments": remaining_deployments,
        "removed": {
            "skill_id": skill_id,
            "removed": removed,
        },
        "clients": clients.get("clients").cloned().unwrap_or_default(),
    }))
}

#[tauri::command]
pub(crate) fn unregister_skill_client(
    skill_id: String,
    client_id: String,
) -> Result<serde_json::Value, String> {
    crate::skill::unregister_skill_client_json(&skill_id, &client_id)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn unregister_skill_clients(skill_id: String) -> Result<serde_json::Value, String> {
    crate::skill::unregister_skill_clients_json(&skill_id).map_err(|error| error.to_string())
}

/// 每个技能"文件写到过哪些位置"（全局 / 指定目录），来自部署台账而不是当前目标。
///
/// 技能可以同时装在全局和若干目录里，状态查询本身只反映"当前目标"，所以这里单独聚合一
/// 份位置清单，前端据此展示与管理（更新 / 移除）。
fn skill_locations_payload(clients: &serde_json::Value) -> serde_json::Value {
    let mut skill_ids: Vec<String> = Vec::new();
    if let Some(client_map) = clients.as_object() {
        for client in client_map.values() {
            let Some(items) = client.get("items").and_then(serde_json::Value::as_array) else {
                continue;
            };
            for item in items {
                let Some(skill_id) = item
                    .get("record")
                    .and_then(|record| record.get("manifest"))
                    .and_then(|manifest| manifest.get("id"))
                    .and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                if !skill_ids.iter().any(|known| known == skill_id) {
                    skill_ids.push(skill_id.to_string());
                }
            }
        }
    }
    let mut payload = serde_json::Map::new();
    // 台账整份读一次后再按技能分组。此前是每个技能各读一次同一份文件，
    // 技能数一多这段纯读盘就成了这个接口的主要耗时。
    let deployments = crate::skill::target::all_deployments().unwrap_or_default();
    for skill_id in skill_ids {
        let mut groups: Vec<(String, bool, String, Vec<String>, String, bool, Vec<String>)> =
            Vec::new();
        for deployment in deployments.iter().filter(|item| item.skill_id == skill_id) {
            let (root, is_directory) = match deployment.workspace_root.as_deref() {
                Some(root) if !root.trim().is_empty() => (root.to_string(), true),
                _ => (String::new(), false),
            };
            let key = if is_directory {
                root.clone()
            } else {
                String::new()
            };
            let present = std::path::Path::new(&deployment.rendered_root).exists();
            // 落盘策略（复制 / 软链接）来自台账本身：界面能如实说明"这一份是怎么装上去的"。
            let strategies: Vec<String> = if deployment.strategy.trim().is_empty() {
                Vec::new()
            } else {
                vec![deployment.strategy.trim().to_string()]
            };
            match groups.iter_mut().find(|entry| entry.0 == key) {
                Some(entry) => {
                    if !entry.3.contains(&deployment.client_id) {
                        entry.3.push(deployment.client_id.clone());
                    }
                    if entry.4.is_empty() {
                        entry.4 = deployment.version.clone();
                    }
                    entry.5 = entry.5 || present;
                    for strategy in strategies {
                        if !entry.6.contains(&strategy) {
                            entry.6.push(strategy);
                        }
                    }
                }
                None => groups.push((
                    key,
                    is_directory,
                    root,
                    vec![deployment.client_id.clone()],
                    deployment.version.clone(),
                    present,
                    strategies,
                )),
            }
        }
        let rows: Vec<serde_json::Value> = groups
            .into_iter()
            .map(
                |(_, is_directory, root, clients, version, present, strategies)| {
                    // 目录还在但副本已被删掉也算"记录已失效"：如实标出来，前端只提供"清理记录"。
                    let missing = is_directory && !present;
                    let root = if is_directory {
                        crate::skill::target::display_path(std::path::Path::new(&root))
                    } else {
                        root
                    };
                    serde_json::json!({
                        "scope": if is_directory { "directory" } else { "global" },
                        "root": root,
                        "missing": missing,
                        "clients": clients,
                        "version": version,
                        "strategies": strategies,
                    })
                },
            )
            .collect();
        payload.insert(skill_id, serde_json::Value::Array(rows));
    }
    serde_json::Value::Object(payload)
}

fn codex_compatible_client_result(clients: serde_json::Value) -> Result<serde_json::Value, String> {
    let mut codex = clients
        .get("codex")
        .cloned()
        .ok_or_else(|| "Agent 未返回 Codex 客户端状态".to_string())?;
    let mut project_skills = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    if let Some(client_map) = clients.as_object() {
        for client in client_map.values() {
            let Some(items) = client
                .get("project_skills")
                .and_then(serde_json::Value::as_array)
            else {
                continue;
            };
            for item in items {
                let path = item
                    .get("path")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if seen_paths.insert(path.to_string()) {
                    project_skills.push(item.clone());
                }
            }
        }
    }
    project_skills.sort_by(|left, right| {
        left.get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .cmp(
                right
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
            )
    });
    let skill_locations = skill_locations_payload(&clients);
    if let Some(object) = codex.as_object_mut() {
        object.insert(
            "project_skills".to_string(),
            serde_json::Value::Array(project_skills),
        );
        object.insert("clients".to_string(), clients);
        object.insert("skill_locations".to_string(), skill_locations);
    }
    Ok(codex)
}

fn primary_skill_client(
    clients: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Option<serde_json::Value> {
    ["codex", "himind-ai"]
        .into_iter()
        .find_map(|client_id| clients.get(client_id).cloned())
        .or_else(|| clients.values().next().cloned())
}

fn public_extension_source_id(source: Option<&str>) -> Option<&str> {
    source.and_then(|value| {
        value
            .strip_prefix("local:")
            .or_else(|| value.strip_prefix("github:"))
    })
}

fn merged_plugin_catalog(
    state: &AgentState,
) -> Result<Vec<crate::api::distribution::PluginCatalogItem>, String> {
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let (items, errors) = merged_plugin_catalog_for(&state.options, &agent_id);
    if items.is_empty() {
        if let Some(error) = errors.into_iter().next() {
            return Err(error);
        }
    }
    Ok(items)
}

/// 与 [`merged_plugin_catalog`] 同一份解析规则，但不依赖 Tauri 层的
/// `AgentState`：能力面（市场搜索 / 计划 / 安装）只能拿到 [`Options`]。
///
/// 返回 `(目录项, 错误)`：任何一个来源不可达都不该让整个市场变成空的，调用方
/// 用错误列表给出"结果可能不完整"的提示。
pub(crate) fn merged_plugin_catalog_for(
    options: &Options,
    agent_id: &str,
) -> (
    Vec<crate::api::distribution::PluginCatalogItem>,
    Vec<String>,
) {
    let mut errors = Vec::new();
    let mut items = match crate::app::extension_source::snapshot() {
        Ok(snapshot) => snapshot.plugins,
        Err(error) => {
            errors.push(error.to_string());
            Vec::new()
        }
    };
    if control_plane_provider::available(options) {
        let credential = options.agent_credential();
        if !agent_id.trim().is_empty() && !credential.trim().is_empty() {
            let dashboard = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .map_err(|error| error.to_string())
                .and_then(|client| {
                    crate::api::distribution::plugin_catalog(
                        &client,
                        &options.api_base(),
                        agent_id,
                        &credential,
                    )
                    .map_err(|error| error.to_string())
                });
            match dashboard {
                Ok(catalog) => items.extend(catalog),
                Err(error) => errors.push(error),
            }
        } else if items.is_empty() {
            errors.push("HiMind 账号尚未授权".to_string());
        }
    }
    let mut seen = HashSet::new();
    items.retain(|item| {
        seen.insert((
            item.plugin_id.clone(),
            item.source.clone(),
            item.version.clone(),
            item.artifact_id.clone(),
            item.sha256.clone(),
        ))
    });
    let mut result = items;
    result.sort_by(|left, right| {
        left.plugin_id
            .cmp(&right.plugin_id)
            .then_with(|| left.source.cmp(&right.source))
    });
    // 发布元数据可能缺少分类（旧制品或未声明 categories 的清单），按
    // Capability 命名空间兜底，与工作流保持同一套规则。
    for item in result.iter_mut() {
        crate::extension_category::fill_missing_categories(
            &item.capability_ids,
            &mut item.categories,
        );
    }
    (result, errors)
}

fn merged_skill_catalog(
    state: &AgentState,
) -> Result<Vec<crate::api::distribution::SkillCatalogItem>, String> {
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let (items, errors) = merged_skill_catalog_for(&state.options, &agent_id);
    if items.is_empty() {
        if let Some(error) = errors.into_iter().next() {
            return Err(error);
        }
    }
    Ok(items)
}

/// 技能目录的共享解析规则，见 [`merged_plugin_catalog_for`]。
pub(crate) fn merged_skill_catalog_for(
    options: &Options,
    agent_id: &str,
) -> (Vec<crate::api::distribution::SkillCatalogItem>, Vec<String>) {
    let mut errors = Vec::new();
    let mut items = match crate::app::extension_source::snapshot() {
        Ok(snapshot) => snapshot.skills,
        Err(error) => {
            errors.push(error.to_string());
            Vec::new()
        }
    };
    if control_plane_provider::available(options) {
        let credential = options.agent_credential();
        if !agent_id.trim().is_empty() && !credential.trim().is_empty() {
            match crate::app::skill_manager::catalog(options, agent_id) {
                Ok(catalog) => items.extend(catalog),
                Err(error) => errors.push(error.to_string()),
            }
        } else if items.is_empty() {
            errors.push("HiMind 账号尚未授权".to_string());
        }
    }
    let mut seen = HashSet::new();
    items.retain(|item| {
        seen.insert((
            item.skill_id.clone(),
            item.source.clone(),
            item.version.clone(),
            item.artifact_id.clone(),
            item.sha256.clone(),
        ))
    });
    let mut result = items;
    result.sort_by(|left, right| {
        left.skill_id
            .cmp(&right.skill_id)
            .then_with(|| left.source.cmp(&right.source))
    });
    for item in result.iter_mut() {
        crate::extension_category::fill_missing_categories(
            &item.capability_ids,
            &mut item.categories,
        );
    }
    (result, errors)
}

fn filter_plugin_catalog(
    items: Vec<crate::api::distribution::PluginCatalogItem>,
    query: &str,
    category: &str,
) -> Vec<crate::api::distribution::PluginCatalogItem> {
    let query = query.trim().to_ascii_lowercase();
    items
        .into_iter()
        .filter(|item| {
            (query.is_empty()
                || format!("{} {} {}", item.plugin_id, item.name, item.description)
                    .to_ascii_lowercase()
                    .contains(&query))
                && (category.is_empty()
                    || category == "all"
                    || item.categories.iter().any(|value| value == category))
        })
        .collect()
}

fn filter_skill_catalog(
    items: Vec<crate::api::distribution::SkillCatalogItem>,
    query: &str,
    category: &str,
) -> Vec<crate::api::distribution::SkillCatalogItem> {
    let query = query.trim().to_ascii_lowercase();
    items
        .into_iter()
        .filter(|item| {
            (query.is_empty()
                || format!("{} {} {}", item.skill_id, item.name, item.description)
                    .to_ascii_lowercase()
                    .contains(&query))
                && (category.is_empty()
                    || category == "all"
                    || item.categories.iter().any(|value| value == category))
        })
        .collect()
}

/// Resolve the Workflow catalog the same way `get_workflow_center` always has:
/// local/GitHub extension sources first, then the organization catalog.
///
/// The error string is only meaningful when nothing could be resolved at all.
/// A partially reachable catalog must not present itself as an empty one, so a
/// non-empty result always reports an empty error.
pub(crate) fn merged_workflow_catalog(
    options: &crate::Options,
) -> Result<(Vec<crate::api::distribution::WorkflowCatalogItem>, String), String> {
    let mut catalog = Vec::new();
    let mut errors = Vec::new();
    match crate::app::extension_source::snapshot() {
        Ok(snapshot) => catalog.extend(snapshot.workflows),
        Err(error) => errors.push(error.to_string()),
    }
    if control_plane_provider::available(options) {
        match crate::api::client::load_agent_state(&options.state_path) {
            Ok(state) => match reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
            {
                Ok(client) => match crate::api::distribution::workflow_catalog(
                    &client,
                    &options.api_base(),
                    &state.agent_id,
                    &state.credential,
                ) {
                    Ok(items) => catalog.extend(items),
                    Err(error) => errors.push(error.to_string()),
                },
                Err(error) => errors.push(error.to_string()),
            },
            Err(error) => errors.push(error.to_string()),
        }
    }
    dedupe_workflow_catalog(&mut catalog);
    // Dashboard 发布的工作流同样不带分类，这里统一按 Capability 命名空间补齐；
    // 显式声明的分类不会被覆盖。与扩展源走同一条规则，避免两个来源分叉。
    for item in catalog.iter_mut() {
        crate::extension_category::fill_missing_categories(
            &item.capability_ids,
            &mut item.categories,
        );
    }
    let error = if catalog.is_empty() {
        errors.join("; ")
    } else {
        String::new()
    };
    Ok((catalog, error))
}

fn dedupe_workflow_catalog(items: &mut Vec<crate::api::distribution::WorkflowCatalogItem>) {
    let mut seen = HashSet::new();
    items.retain(|item| {
        seen.insert((
            item.workflow_id.clone(),
            item.source.clone(),
            item.version.clone(),
            item.artifact_id.clone(),
            item.sha256.clone(),
        ))
    });
}

fn filter_workflow_catalog(
    items: Vec<crate::api::distribution::WorkflowCatalogItem>,
    query: &str,
    category: &str,
) -> Vec<crate::api::distribution::WorkflowCatalogItem> {
    let query = query.trim().to_ascii_lowercase();
    items
        .into_iter()
        .filter(|item| {
            (query.is_empty()
                || format!(
                    "{} {} {} {} {}",
                    item.workflow_id,
                    item.name,
                    item.description,
                    item.author_name,
                    item.capability_ids.join(" ")
                )
                .to_ascii_lowercase()
                .contains(&query))
                && (category.is_empty()
                    || category == "all"
                    || item.categories.iter().any(|value| value == category))
        })
        .collect()
}

fn catalog_page<T>(
    items: Vec<T>,
    page: usize,
    page_size: usize,
) -> crate::api::distribution::CatalogPage<T> {
    let page = page.clamp(1, 10_000);
    let page_size = page_size.clamp(1, 100);
    let total = items.len();
    let offset = (page - 1).saturating_mul(page_size);
    let items = items.into_iter().skip(offset).take(page_size).collect();
    crate::api::distribution::CatalogPage {
        items,
        total,
        page,
        page_size,
    }
}

#[tauri::command]
pub(crate) fn open_folder(state: State<'_, AgentState>, path: String) -> Result<(), String> {
    state
        .capability_gateway
        .invoke(
            &InvocationContext::tauri(),
            "system.folder.open",
            json!({ "path": path }),
        )
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn get_plugin_catalog(
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::PluginCatalogItem>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || merged_plugin_catalog(&state))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn query_plugin_catalog(
    q: String,
    category: String,
    page: usize,
    page_size: usize,
    state: State<'_, AgentState>,
) -> Result<crate::api::distribution::PluginCatalogPage, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let items = filter_plugin_catalog(merged_plugin_catalog(&state)?, &q, &category);
        Ok(catalog_page(items, page, page_size))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_plugin_versions(
    plugin_id: String,
    source: Option<String>,
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::PluginCatalogItem>, String> {
    let public_source_id = public_extension_source_id(source.as_deref());
    if public_source_id.is_some()
        || (source.is_none()
            && merged_plugin_catalog(&state)?.into_iter().any(|item| {
                item.plugin_id == plugin_id
                    && (item.source.starts_with("local:") || item.source.starts_with("github:"))
            }))
    {
        let mut versions = crate::app::extension_source::plugin_versions(&plugin_id)
            .map_err(|error| error.to_string())?;
        if let Some(source) = source.as_deref() {
            versions.retain(|item| item.source == source);
        }
        return Ok(versions);
    }
    require_dashboard(&state)?;
    let snapshot = local_worker_snapshot(&state.worker_status);
    let agent_id = snapshot
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let credential = state.options.agent_credential();
    if agent_id.is_empty() || credential.is_empty() {
        return Err("HiMind 账号尚未授权".to_string());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    crate::api::distribution::plugin_versions(
        &client,
        &state.options.api_base(),
        agent_id,
        &credential,
        &plugin_id,
    )
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn plan_plugin_install(
    state: State<'_, AgentState>,
    plugin_id: String,
    version: Option<String>,
    source: Option<String>,
    artifact_id: Option<String>,
    sha256: Option<String>,
) -> Result<serde_json::Value, String> {
    let public_source_id = public_extension_source_id(source.as_deref());
    if public_source_id.is_some()
        || (source.is_none()
            && merged_plugin_catalog(&state)?.iter().any(|item| {
                item.plugin_id == plugin_id
                    && (item.source.starts_with("local:") || item.source.starts_with("github:"))
            }))
    {
        let plan = crate::app::extension_source::plan_plugin_bound(
            &plugin_id,
            version.as_deref(),
            public_source_id,
            sha256.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        return plugin_plan_payload(&plan);
    }
    require_dashboard(&state)?;
    let snapshot = local_worker_snapshot(&state.worker_status);
    let agent_id = snapshot
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let plan = crate::app::plugin_manager::plan_install_bound(
        &state.options,
        agent_id,
        &plugin_id,
        version.as_deref(),
        artifact_id.as_deref(),
        sha256.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    plugin_plan_payload(&plan)
}

#[tauri::command]
pub(crate) async fn install_plugin(
    state: State<'_, AgentState>,
    plugin_id: String,
    version: Option<String>,
    source: Option<String>,
    artifact_id: Option<String>,
    sha256: Option<String>,
) -> Result<(), String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let public_source_id = public_extension_source_id(source.as_deref());
        if public_source_id.is_some()
            || (source.is_none()
                && merged_plugin_catalog(&state)?.iter().any(|item| {
                    item.plugin_id == plugin_id
                        && (item.source.starts_with("local:") || item.source.starts_with("github:"))
                }))
        {
            return crate::app::extension_source::install_plugin_bound(
                &plugin_id,
                version.as_deref(),
                public_source_id,
                sha256.as_deref(),
            )
            .map(|_| ())
            .map_err(|error| error.to_string());
        }
        require_dashboard(&state)?;
        let agent_id = local_worker_snapshot(&state.worker_status)
            .get("dashboard_agent_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        let previous = crate::app::plugin_manager::local_status(&plugin_id).current_version;
        let result = crate::app::plugin_manager::install_bound(
            &state.options,
            &agent_id,
            &plugin_id,
            version.as_deref(),
            artifact_id.as_deref(),
            sha256.as_deref(),
        );
        let report_error = result
            .as_ref()
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        let _ = crate::app::plugin_manager::report_status(
            &state.options,
            &agent_id,
            &plugin_id,
            if previous.is_empty() {
                "install"
            } else {
                "upgrade"
            },
            &previous,
            &report_error,
        );
        result.map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn uninstall_plugin(
    app: AppHandle,
    state: State<'_, AgentState>,
    plugin_id: String,
) -> Result<(), String> {
    super::plugin_view_host::guard_plugin_change(&plugin_id)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let previous = crate::app::plugin_manager::local_status(&plugin_id).current_version;
    let result = crate::app::plugin_manager::uninstall(&plugin_id);
    if result.is_ok() {
        super::plugin_view_host::retire_plugin(app, plugin_id.clone());
    }
    let report_error = result
        .as_ref()
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    let _ = crate::app::plugin_manager::report_status(
        &state.options,
        &agent_id,
        &plugin_id,
        "uninstall",
        &previous,
        &report_error,
    );
    result.map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn rollback_plugin(
    app: AppHandle,
    state: State<'_, AgentState>,
    plugin_id: String,
) -> Result<(), String> {
    super::plugin_view_host::guard_plugin_change(&plugin_id)?;
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let previous = crate::app::plugin_manager::local_status(&plugin_id).current_version;
    let result = crate::app::plugin_manager::rollback(&plugin_id);
    if result.is_ok() {
        super::plugin_view_host::retire_plugin(app, plugin_id.clone());
    }
    let report_error = result
        .as_ref()
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    let _ = crate::app::plugin_manager::report_status(
        &state.options,
        &agent_id,
        &plugin_id,
        "rollback",
        &previous,
        &report_error,
    );
    result.map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn set_plugin_enabled(
    app: AppHandle,
    state: State<'_, AgentState>,
    plugin_id: String,
    enabled: bool,
) -> Result<(), String> {
    let state = state.inner().clone();
    let retired_id = plugin_id.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        if !enabled {
            super::plugin_view_host::guard_plugin_change(&plugin_id)?;
        }
        let agent_id = local_worker_snapshot(&state.worker_status)
            .get("dashboard_agent_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        let result = crate::app::plugin_manager::set_enabled(&plugin_id, enabled);
        let report_error = result
            .as_ref()
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        let _ = crate::app::plugin_manager::report_status(
            &state.options,
            &agent_id,
            &plugin_id,
            if enabled { "enable" } else { "disable" },
            "",
            &report_error,
        );
        result.map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?;
    if result.is_ok() && !enabled {
        super::plugin_view_host::retire_plugin(app, retired_id);
    }
    result
}

/// 清除插件失败/熔断记录，让它立刻重新参与能力发现。
///
/// 只影响本机的运行健康记录，不改变安装版本与启停状态，因此不进 Dashboard 上报队列
/// （没有需要同步的事实变化）。
#[tauri::command]
pub(crate) fn repair_plugin(plugin_id: String) -> Result<(), String> {
    crate::app::plugin_manager::repair(&plugin_id).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn open_plugin_directory() -> Result<(), String> {
    let registry = registry_json().map_err(|e| e.to_string())?;
    let path = registry
        .get("registry_dir")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "plugin registry directory is unavailable".to_string())?;
    open_system_folder(path).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn register_development_plugin() -> Result<String, String> {
    let Some(path) = rfd::FileDialog::new()
        .set_title("选择 HiMind 插件工程目录")
        .pick_folder()
    else {
        return Err("已取消选择插件工程".to_string());
    };
    crate::capability::plugin::register_development_plugin(&path).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn unregister_development_plugin(plugin_id: String) -> Result<(), String> {
    crate::capability::plugin::unregister_development_plugin(&plugin_id)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn invoke_development_plugin(
    state: State<'_, AgentState>,
    plugin_id: String,
    capability_id: String,
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let started = Instant::now();
    let plugin = crate::capability::plugin::find_plugin(&plugin_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "开发插件不存在".to_string())?;
    if !plugin.development {
        return Err("仅开发插件可使用调试调用".to_string());
    }
    if !plugin
        .capabilities
        .iter()
        .any(|item| item.id == capability_id)
    {
        return Err("Capability 未在插件 Manifest 中声明".to_string());
    }
    let capability = plugin
        .capabilities
        .iter()
        .find(|item| item.id == capability_id)
        .expect("capability existence checked above");
    let control_plane_capability = matches!(
        capability.availability.trim().to_ascii_lowercase().as_str(),
        "control_plane" | "dashboard"
    );
    let control_plane_available = control_plane_provider::available(&state.options);
    if control_plane_capability && !control_plane_available {
        return Err(control_plane_provider::unavailable_error(&state.options));
    }
    let api_base = state.options.api_base();
    let trusted_dashboard_url = control_plane_available.then_some(api_base.as_str());
    let result = crate::capability::plugin::invoke_plugin_capability_for_plugin(
        &plugin_id,
        &capability_id,
        input,
        trusted_dashboard_url,
        &[],
    );
    let duration_ms = started.elapsed().as_millis() as u64;
    Ok(match result {
        Ok(value) => json!({
            "ok": true,
            "duration_ms": duration_ms,
            "result": value,
            "error": null,
        }),
        Err(error) => json!({
            "ok": false,
            "duration_ms": duration_ms,
            "result": null,
            "error": error.to_string(),
        }),
    })
}

#[tauri::command]
pub(crate) async fn open_plugin_view(
    view: tauri::Webview,
    app: AppHandle,
    plugin_id: String,
    view_id: String,
) -> Result<(), String> {
    if !super::plugin_view_host::trusted_shell(&view) {
        return Err("PLUGIN_VIEW_IDENTITY".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        super::ui::open_plugin_view(&app, &plugin_id, &view_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Return the context supplied to a plugin view without coupling the Agent to
/// any particular plugin.  Plugin UIs can use this to resolve the currently
/// bound authoring/project workspace and keep their own recent-path fallback.
#[tauri::command]
pub(crate) fn get_plugin_view_context(window: tauri::Webview) -> Result<serde_json::Value, String> {
    let label = window.label().to_string();
    if !label.starts_with("plugin-view-") {
        return Err("only plugin windows can use this command".to_string());
    }
    let (plugin, definition) = super::plugin_view_host::identity(&window)?;
    let workspace =
        crate::extension_projects::current_workspace(None).map_err(|error| error.to_string())?;
    let workspace_root = workspace
        .get("workspace_root")
        .and_then(|value| value.as_str())
        .filter(|path| !path.trim().is_empty())
        .filter(|path| {
            !crate::extension_workspace::is_agent_managed_path(std::path::Path::new(path))
        })
        .map(str::to_string);
    let directories = crate::capability::plugin::storage::grants::private_directories(
        &crate::store::paths::agent_home(),
        &plugin.id,
        workspace_root.as_deref().map(std::path::Path::new),
    )
    .map_err(|error| error.to_string())?;
    let (plugin_id, view_id) = (plugin.id, definition.id);
    Ok(serde_json::json!({
        "plugin_id": plugin_id,
        "view_id": view_id,
        // The private data directory belongs to this extension only; the Agent
        // derives it from the plugin id so a view cannot ask for another one.
        "data_root": directories.root.to_string_lossy(),
        "data_dir": directories.data.to_string_lossy(),
        "settings_file": directories.root.join(crate::capability::plugin::storage::SETTINGS_FILE).to_string_lossy(),
        "cache_root": directories.cache.to_string_lossy(),
        "workspace_data_dir": directories.workspace.as_deref().map(|path| path.to_string_lossy()),
        "workspace_root": workspace_root,
        "workspace_source": workspace.get("source").cloned().unwrap_or(serde_json::Value::Null),
        "workspace_bound": workspace.get("bound").cloned().unwrap_or(serde_json::Value::Bool(false)),
        "workspace_kind": workspace.get("kind").cloned().unwrap_or(serde_json::Value::String("directory".to_string())),
    }))
}

#[tauri::command]
pub(crate) fn pick_workspace_directory() -> Result<serde_json::Value, String> {
    let path = rfd::FileDialog::new()
        .set_title("选择本机目录")
        .pick_folder()
        .map(|value| value.to_string_lossy().to_string());
    Ok(json!({ "path": path }))
}

#[tauri::command]
pub(crate) async fn configure_plugin_storage_directory(
    window: tauri::Webview,
    area: crate::capability::plugin::storage::grants::Area,
    workspace_root: Option<String>,
    reset: bool,
) -> Result<serde_json::Value, String> {
    let (plugin, _) = super::plugin_view_host::identity(&window)?;
    let workspace = workspace_root.map(PathBuf::from);
    tauri::async_runtime::spawn_blocking(move || {
        use crate::capability::plugin::storage::grants::Change;
        let picked = if reset {
            None
        } else {
            let Some(path) = rfd::FileDialog::new()
                .set_title(format!("为“{}”选择{}目录", plugin.name, area.label()))
                .pick_folder()
            else {
                return Ok(json!({ "canceled": true }));
            };
            Some(path)
        };
        let change = Change::new(&plugin.id, area, workspace.as_deref(), picked.as_deref())
            .map_err(|error| error.to_string())?;
        change.save().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn resolve_plugin_output_directory(
    window: tauri::Webview,
    workspace_root: String,
    selection: Option<String>,
    default_directory: String,
) -> Result<serde_json::Value, String> {
    let (plugin, _) = super::plugin_view_host::identity(&window)?;
    let path = crate::capability::plugin::storage::grants::output_directory(
        &plugin.id,
        Path::new(&workspace_root),
        selection.as_deref().map(Path::new),
        Path::new(&default_directory),
    )
    .map_err(|error| error.to_string())?;
    Ok(json!({ "path": crate::skill::target::display_path(&path) }))
}

/// Plugin views need deletion guards for their own saved references, but must
/// not receive the full local schedule list. Return only category-id counts.
#[tauri::command]
pub(crate) fn get_plugin_view_schedule_reference_counts(
    window: tauri::Webview,
) -> Result<serde_json::Value, String> {
    if !window.label().starts_with("plugin-view-") {
        return Err("only plugin windows can use this command".to_string());
    }
    super::plugin_view_host::identity(&window)?;
    let result =
        crate::scheduler::list(crate::scheduler::now_epoch()).map_err(|error| error.to_string())?;
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for schedule in result
        .get("schedules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let input = schedule.get("input").and_then(Value::as_object);
        let ids = input
            .and_then(|value| value.get("category_ids"))
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty())
            .or_else(|| {
                input
                    .and_then(|value| value.get("domains"))
                    .and_then(Value::as_array)
            });
        for id in ids.into_iter().flatten().filter_map(Value::as_str) {
            let id = id.trim();
            if id.is_empty() {
                continue;
            }
            *counts.entry(id.to_string()).or_default() += 1;
        }
    }
    Ok(serde_json::to_value(counts).map_err(|error| error.to_string())?)
}

#[tauri::command]
pub(crate) fn create_plugin_view_shortcut(
    plugin_id: String,
    view_id: String,
    title: String,
) -> Result<(), String> {
    let Some((_plugin, view, _entry)) =
        crate::capability::plugin::plugin_view_entry(&plugin_id, &view_id)
            .map_err(|error| error.to_string())?
    else {
        return Err(format!("plugin view not found: {plugin_id}/{view_id}"));
    };
    let shortcut_title = if title.trim().is_empty() {
        view.title
    } else {
        title
    };
    crate::app::system::create_plugin_view_shortcut(&plugin_id, &view_id, &shortcut_title)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn close_plugin_view(
    window: tauri::Webview,
    app: AppHandle,
) -> Result<(), String> {
    if !super::plugin_view_host::is_managed(window.label()) {
        super::plugin_view_host::identity(&window)?;
        thread::spawn(move || {
            let parent = window.window();
            let _ = window.close();
            let _ = parent.destroy();
        });
        return Ok(());
    }
    super::plugin_view_host::plugin_view_self(
        window,
        app,
        super::plugin_view_host::SelfRequest::Close {},
    )
    .await
    .map(|_| ())
}
#[tauri::command]
pub(crate) async fn invoke_plugin_view_capability(
    window: tauri::Webview,
    app: AppHandle,
    state: State<'_, AgentState>,
    capability_id: String,
    input: serde_json::Value,
    request_id: Option<String>,
) -> Result<serde_json::Value, String> {
    let received = std::time::Instant::now();
    let label = window.label().to_string();
    let url = window.url().map_err(|error| error.to_string())?;
    let gateway = state.capability_gateway.clone();
    let request = request_id
        .as_deref()
        .map(|id| crate::capability::plugin::scheduler::ViewRequest::register(&label, id))
        .transpose()?;
    let control = request.as_ref().map(|request| request.control.clone());
    let wait_for_change =
        capability_id == super::plugin_conversation::ENTRY && input["operation"] == "wait_change";
    static CHANGE_WAITS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
    let change_wait = if wait_for_change {
        let permit = CHANGE_WAITS
            .try_acquire()
            .map_err(|_| "PLUGIN_CONVERSATION_OBSERVATION_BUSY")?;
        Some((permit, crate::session_service::changes::subscribe()))
    } else {
        None
    };
    let queued = std::time::Instant::now();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let mut trace =
            crate::capability::plugin::performance::Trace::new("plugin.view.dispatch", "", "");
        trace.value(
            "command_setup_us",
            queued.duration_since(received).as_micros() as u64,
        );
        trace.value("blocking_queue_us", queued.elapsed().as_micros() as u64);
        if let Some(control) = &control {
            control.check()?;
        }
        let (plugin, view) = super::plugin_view_host::identity_from_document(&label, &url)?;
        trace.mark("document_identity");
        if let Some(control) = &control {
            control.check()?;
        }
        let mut context = InvocationContext::new(
            crate::capability::types::InvocationSource::Tauri,
            format!("plugin-view:{}", plugin.id),
        );
        context.plugin_control = control;
        if capability_id == crate::channels::stream::supervisor::ENTRY {
            if !view
                .external_capabilities
                .iter()
                .any(|id| id == &capability_id)
            {
                return Err("插件视图未声明实时消息管理入口".into());
            }
            let mark_read = input["operation"] == "read_message" && input["mark_read"] == true;
            let result =
                crate::channels::stream::supervisor::invoke(&gateway, &plugin.id, &view.id, input)
                    .map_err(|error| error.to_string());
            if mark_read && result.is_ok() {
                let _ = app.emit_to(
                    tauri::EventTarget::webview("main"),
                    crate::channels::stream::supervisor::desktop_inbox::UI_REFRESH_EVENT,
                    (),
                );
            }
            return result;
        }
        if capability_id == super::personal_workbench::ENTRY {
            if !view
                .external_capabilities
                .iter()
                .any(|id| id == super::personal_workbench::ENTRY)
            {
                return Err("插件视图未声明工作项交接入口".into());
            }
            if input.get("operation").is_some() && plugin.id != "com.himind.work-log" {
                return Err("只能从来源工作台查看关联 Mission".into());
            }
            return super::personal_workbench::invoke(&app, &gateway, &context, input);
        }
        if capability_id == super::plugin_conversation::ENTRY {
            if !super::plugin_view_shell::matches_view(&label, &url, &plugin.id, &view.id) {
                return Err("plugin window identity does not match its document".into());
            }
            let result =
                super::plugin_conversation::invoke(&gateway, &context, &plugin, &view.id, input);
            trace.mark("conversation_dispatch");
            trace.outcome(if result.is_ok() { "ok" } else { "failed" });
            return result;
        }
        let owns_capability = plugin
            .capabilities
            .iter()
            .any(|capability| capability.id == capability_id);
        let external_capability =
            crate::capability::plugin::view_can_invoke_external(&view, &capability_id);
        if !owns_capability && !external_capability {
            return Err(format!(
                "capability is not declared by plugin view {}/{}: {}",
                plugin.id, view.id, capability_id
            ));
        }
        let result = gateway
            .invoke(&context, &capability_id, input)
            .map_err(|error| error.to_string());
        trace.mark("gateway");
        trace.outcome(if result.is_ok() { "ok" } else { "failed" });
        result
    })
    .await
    .map_err(|error| error.to_string())??;
    let Some((_permit, changes)) = change_wait else {
        return Ok(result);
    };
    let session = result
        .as_str()
        .ok_or("PLUGIN_CONVERSATION_CREATE_UNCONFIRMED")?;
    let changed = crate::session_service::changes::wait_for_session(
        changes,
        session,
        std::time::Duration::from_secs(3),
    )
    .await;
    Ok(serde_json::json!({"changed":changed}))
}

/// Invoke one operation from a plugin's declared conversation-preview
/// contribution. The main conversation UI supplies an already registered
/// workspace root; the plugin capability remains the only execution boundary.
#[tauri::command]
pub(crate) async fn invoke_conversation_preview_capability(
    window: tauri::Webview,
    state: State<'_, AgentState>,
    plugin_id: String,
    view_id: String,
    operation: String,
    workspace_root: String,
    session_id: Option<String>,
    project_root: String,
    tool_path: Option<String>,
) -> Result<Value, String> {
    if !super::plugin_view_host::trusted_shell(&window) {
        return Err("PLUGIN_VIEW_IDENTITY".into());
    }
    let workspace = std::path::PathBuf::from(&workspace_root)
        .canonicalize()
        .map_err(|_| "CONVERSATION_PREVIEW_WORKSPACE")?;
    if !workspace.is_dir() {
        return Err("CONVERSATION_PREVIEW_WORKSPACE".into());
    }
    let registry =
        crate::workspace_registry::Registry::load().map_err(|_| "CONVERSATION_PREVIEW_REGISTRY")?;
    let normalized_workspace =
        crate::workspace_registry::normalize_path(&workspace.to_string_lossy())
            .map_err(|_| "CONVERSATION_PREVIEW_WORKSPACE")?;
    if !registry
        .workspaces
        .iter()
        .any(|binding| crate::workspace_registry::paths_equal(&binding.path, &normalized_workspace))
    {
        return Err("CONVERSATION_PREVIEW_WORKSPACE_UNREGISTERED".into());
    }
    let plugin = crate::capability::plugin::find_plugin(&plugin_id)
        .map_err(|_| "CONVERSATION_PREVIEW_PLUGIN")?
        .filter(|plugin| plugin.enabled && plugin.kind == "plugin")
        .ok_or("CONVERSATION_PREVIEW_PLUGIN")?;
    let view = plugin
        .views
        .iter()
        .find(|view| view.id == view_id)
        .ok_or("CONVERSATION_PREVIEW_VIEW")?;
    let declaration = view
        .conversation_preview
        .as_ref()
        .cloned()
        .ok_or("CONVERSATION_PREVIEW_UNDECLARED")?;
    let project = std::path::PathBuf::from(&project_root)
        .canonicalize()
        .map_err(|_| "CONVERSATION_PREVIEW_PROJECT_ROOT")?;
    if !project.is_dir() || !project.starts_with(&workspace) {
        return Err("CONVERSATION_PREVIEW_PROJECT_SCOPE".into());
    }
    let project_root = project.to_string_lossy().into_owned();
    let (capability_id, expected_session_id) = match operation.as_str() {
        "start" => (&declaration.start_capability, None),
        "status" => (&declaration.status_capability, session_id.as_deref()),
        "stop" => (
            declaration
                .stop_capability
                .as_ref()
                .ok_or("CONVERSATION_PREVIEW_OPERATION")?,
            session_id.as_deref(),
        ),
        "build" => (
            declaration
                .build_capability
                .as_ref()
                .ok_or("CONVERSATION_PREVIEW_OPERATION")?,
            session_id.as_deref(),
        ),
        "verify" => (
            declaration
                .verify_capability
                .as_ref()
                .ok_or("CONVERSATION_PREVIEW_OPERATION")?,
            session_id.as_deref(),
        ),
        _ => return Err("CONVERSATION_PREVIEW_OPERATION".into()),
    };
    if !plugin
        .capabilities
        .iter()
        .any(|capability| capability.id == *capability_id)
    {
        return Err("CONVERSATION_PREVIEW_CAPABILITY".into());
    }
    if operation != "start" && expected_session_id.map_or(true, str::is_empty) {
        return Err("CONVERSATION_PREVIEW_SESSION".into());
    }
    let mut shared_input = serde_json::Map::new();
    shared_input.insert(declaration.project_root_field.clone(), json!(project_root));
    if let Some(tool) = &declaration.tool_path {
        let path = tool_path
            .filter(|value| !value.trim().is_empty())
            .ok_or("CONVERSATION_PREVIEW_TOOL_PATH")?;
        shared_input.insert(tool.field.clone(), json!(path));
    }
    let gateway = state.capability_gateway.clone();
    let capability_id = capability_id.clone();
    let expected_session_id = expected_session_id.map(str::to_owned);
    let plugin_id = plugin_id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let invoke = |capability: &str, input: Value| {
            let mut context = InvocationContext::new(
                crate::capability::types::InvocationSource::Tauri,
                format!("conversation-preview:{plugin_id}"),
            );
            context.workspace_ref = workspace.to_string_lossy().into_owned();
            context.trusted_workspace_ref = context.workspace_ref.clone();
            gateway
                .invoke(&context, capability, input)
                .map_err(|error| error.to_string())
        };
        if operation == "start" {
            let receipt = invoke(&capability_id, Value::Object(shared_input))?;
            conversation_preview_runtime(&receipt, "start")?;
            return Ok(receipt);
        }
        let status = invoke(
            &declaration.status_capability,
            Value::Object(shared_input.clone()),
        )?;
        let live_id = conversation_preview_runtime(&status, "status")?;
        if operation == "status" && status.get("ok") == Some(&Value::Bool(false)) {
            return Ok(status);
        }
        if expected_session_id.as_deref() != live_id {
            return Err("CONVERSATION_PREVIEW_SESSION_CHANGED".into());
        }
        if operation == "status" {
            return Ok(status);
        }
        let mut input = shared_input;
        if operation == "stop" {
            input.insert("runtime_id".to_owned(), json!(live_id));
        }
        let mut receipt = invoke(&capability_id, Value::Object(input))?;
        validate_conversation_preview_receipt(&receipt, &operation)?;
        receipt["runtime_id"] = json!(live_id);
        Ok(receipt)
    })
    .await
    .map_err(|_| "CONVERSATION_PREVIEW_UNAVAILABLE".to_string())?
}

fn validate_conversation_preview_receipt(receipt: &Value, operation: &str) -> Result<(), String> {
    if receipt["schema"] != crate::capability::plugin::CONVERSATION_PREVIEW_SCHEMA
        || receipt["operation"] != operation
        || !receipt["ok"].is_boolean()
    {
        return Err("CONVERSATION_PREVIEW_RECEIPT".into());
    }
    Ok(())
}

fn conversation_preview_runtime<'a>(
    receipt: &'a Value,
    operation: &str,
) -> Result<Option<&'a str>, String> {
    validate_conversation_preview_receipt(receipt, operation)?;
    if receipt["ok"] == false {
        return Ok(None);
    }
    let runtime = &receipt["runtime"];
    let session_id = runtime["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .ok_or("CONVERSATION_PREVIEW_SESSION")?;
    if runtime["state"] != "running" || runtime["preview"]["kind"] != "web" {
        return Err("CONVERSATION_PREVIEW_KIND".into());
    }
    runtime["preview"]["url"]
        .as_str()
        .and_then(|value| url::Url::parse(value).ok())
        .filter(|url| {
            url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or("CONVERSATION_PREVIEW_ORIGIN")?;
    Ok(Some(session_id))
}

#[cfg(test)]
mod conversation_preview_tests {
    use super::*;

    #[test]
    fn accepts_a_document_preview_provider_without_cli_fields() {
        let mut receipt = json!({
            "schema": crate::capability::plugin::CONVERSATION_PREVIEW_SCHEMA,
            "operation": "status",
            "ok": true,
            "source": "Documentation server",
            "project_root": "docs",
            "runtime": {"id": "docs-run-7", "state": "running",
                "preview": {"kind": "web", "url": "http://127.0.0.1:12345/site/"}}
        });
        assert_eq!(
            conversation_preview_runtime(&receipt, "status"),
            Ok(Some("docs-run-7"))
        );
        receipt["runtime"]["preview"]["url"] = json!("http://127.0.0.1:12345/?token=secret");
        assert_eq!(
            conversation_preview_runtime(&receipt, "status"),
            Err("CONVERSATION_PREVIEW_ORIGIN".into())
        );
        receipt["runtime"]["preview"]["kind"] = json!("device");
        assert_eq!(
            conversation_preview_runtime(&receipt, "status"),
            Err("CONVERSATION_PREVIEW_KIND".into())
        );
    }
}

#[tauri::command]
pub(crate) fn cancel_plugin_view_capability(
    window: tauri::Webview,
    request_id: String,
) -> Result<bool, String> {
    let url = window.url().map_err(|error| error.to_string())?;
    let mut path = url.path_segments().ok_or("plugin document path missing")?;
    let plugin = path.next().ok_or("plugin identity missing")?;
    let view = path.next().ok_or("plugin view missing")?;
    if !super::plugin_view_shell::matches_view(window.label(), &url, plugin, view) {
        return Err("plugin view identity mismatch".into());
    }
    Ok(crate::capability::plugin::scheduler::cancel_view_request(
        window.label(),
        &request_id,
    ))
}

#[tauri::command]
/// 定时任务的读/写入口。
///
/// UI 只做展示与编辑，调度语义完全落在 `crate::scheduler`：到点由 Agent
/// 调度线程按 `kind` 派发目标，UI 不参与执行。
pub(crate) fn list_schedules() -> Result<serde_json::Value, String> {
    crate::scheduler::list(crate::scheduler::now_epoch()).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn set_schedule(input: serde_json::Value) -> Result<serde_json::Value, String> {
    crate::scheduler::set(&input, crate::scheduler::now_epoch()).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn delete_schedule(id: String) -> Result<serde_json::Value, String> {
    crate::scheduler::delete(&id).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn list_mission_schedule_occurrences(
    id: String,
    before: Option<i64>,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::scheduler::mission_occurrences(&id, before).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn trigger_mission_schedule(
    state: State<'_, AgentState>,
    id: String,
    request_id: String,
) -> Result<Value, String> {
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let context = InvocationContext::new(
            crate::capability::types::InvocationSource::Tauri,
            "schedule-ui",
        );
        gateway
            .invoke(
                &context,
                "schedule.trigger",
                json!({"id": id, "request_id": request_id}),
            )
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// This surface can request/revoke a contract, but never decide its approval.
#[tauri::command]
pub(crate) async fn invoke_mission_schedule_authorization(
    state: State<'_, AgentState>,
    operation: String,
    input: Value,
) -> Result<Value, String> {
    let capability_id = match operation.as_str() {
        "request" => "schedule.mission.authorization.request",
        "get" => "schedule.mission.authorization.get",
        "enable" => "schedule.mission.authorization.enable",
        "revoke" => "schedule.mission.authorization.revoke",
        _ => return Err("不支持的定时协作授权操作".into()),
    };
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let context = InvocationContext::new(
            crate::capability::types::InvocationSource::Tauri,
            "schedule-authorization-ui",
        );
        gateway
            .invoke(&context, capability_id, input)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// 启动预设：把一套启动参数存下来，跨工作区复用时只改工作区。
#[tauri::command]
pub(crate) fn list_workflow_presets(
    workflow_id: Option<String>,
) -> Result<serde_json::Value, String> {
    crate::workflow::list_run_presets(workflow_id.as_deref().unwrap_or_default())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn set_workflow_preset(input: serde_json::Value) -> Result<serde_json::Value, String> {
    crate::workflow::set_run_preset(&input, crate::scheduler::now_epoch())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn delete_workflow_preset(id: String) -> Result<serde_json::Value, String> {
    crate::workflow::delete_run_preset(&id).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn list_skill_runs(limit: Option<usize>) -> Result<serde_json::Value, String> {
    crate::skill_run::list(limit.unwrap_or(20)).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn run_skill(
    state: State<'_, AgentState>,
    skillId: String,
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let options = state.capability_gateway.options().clone();
    crate::skill_run::start(&options, "", &skillId, &input).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn reveal_skill_run(run_id: String) -> Result<(), String> {
    let record = crate::skill_run::get(&run_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("技能运行不存在：{run_id}"))?;
    // 结果文件可能还没生成（运行中/失败），此时退回到运行目录，保证“定位”始终有落点。
    let target = if record.output_path.is_empty() {
        crate::skill_run::runs_root().join(&record.run_id)
    } else {
        std::path::PathBuf::from(&record.output_path)
    };
    open_system_folder(&target.to_string_lossy()).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn get_workflow_center(
    state: State<'_, AgentState>,
    light: Option<bool>,
) -> Result<serde_json::Value, String> {
    workflow_center_snapshot(state.capability_gateway.options(), light.unwrap_or(false))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn resolve_workflow_option_source(
    state: State<'_, AgentState>,
    workflow_id: String,
    field_id: String,
) -> Result<serde_json::Value, String> {
    let store =
        crate::workflow::WorkflowStore::open_default().map_err(|error| error.to_string())?;
    let installed = store
        .list()
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|item| item.package.id == workflow_id && item.enabled)
        .ok_or_else(|| format!("workflow package not found or disabled: {workflow_id}"))?;
    let source = crate::workflow::view_option_source(&installed.package, &field_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("workflow field has no option_source: {workflow_id}/{field_id}"))?;
    if !matches!(
        source.kind.as_str(),
        "" | "plugin_capability" | "capability"
    ) {
        return Err(format!(
            "unsupported workflow option_source kind: {}",
            source.kind
        ));
    }
    let input = if source.input.is_null() {
        json!({})
    } else {
        source.input
    };
    let context = InvocationContext::new(
        crate::capability::types::InvocationSource::Tauri,
        format!("workflow-option-source:{workflow_id}:{field_id}"),
    );
    let result = state
        .capability_gateway
        .invoke(&context, &source.capability_id, input)
        .map_err(|error| error.to_string())?;
    let options = normalize_workflow_option_items(result, &source.items_path)?;
    Ok(json!({
        "capability_id": source.capability_id,
        "options": options,
    }))
}

fn normalize_workflow_option_items(value: Value, items_path: &str) -> Result<Vec<Value>, String> {
    let items = if let Some(items) = value.as_array() {
        items.clone()
    } else if !items_path.trim().is_empty() {
        value
            .get(items_path.trim())
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "option_source result does not contain {}",
                    items_path.trim()
                )
            })?
    } else {
        value
            .get("themes")
            .and_then(Value::as_array)
            .cloned()
            .or_else(|| value.get("options").and_then(Value::as_array).cloned())
            .ok_or_else(|| {
                "option_source result must be an array or contain themes/options".to_string()
            })?
    };
    let mut options = Vec::with_capacity(items.len());
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let option_value = object
            .get("value")
            .or_else(|| object.get("id"))
            .or_else(|| object.get("slug"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let Some(option_value) = option_value else {
            continue;
        };
        let label = object
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(option_value);
        let topics = object
            .get("topics")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        options.push(json!({
            "value": option_value,
            "label": label,
            "topics": topics,
            "source": object.get("source").and_then(Value::as_str).unwrap_or("system"),
            "description": object.get("description").and_then(Value::as_str).unwrap_or(""),
            "query_count": object.get("query_count").cloned().unwrap_or_else(|| json!(topics.len() * 2)),
        }));
    }
    Ok(options)
}
#[tauri::command]
pub(crate) async fn query_workflow_catalog(
    q: String,
    category: String,
    page: usize,
    page_size: usize,
    state: State<'_, AgentState>,
) -> Result<crate::api::distribution::WorkflowCatalogPage, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (items, error) = merged_workflow_catalog(&state.options)?;
        if items.is_empty() && !error.is_empty() {
            return Err(error);
        }
        let items = filter_workflow_catalog(items, &q, &category);
        Ok(catalog_page(items, page, page_size))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// List the versions a user can choose for one Workflow.
///
/// `source` is part of each item on purpose: the install command routes
/// local/GitHub items through the extension source and everything else through
/// the organization catalog, so the version picker has to keep that identity.
#[tauri::command]
pub(crate) fn get_workflow_versions(
    workflow_id: String,
    source: Option<String>,
    state: State<'_, AgentState>,
) -> Result<Vec<crate::api::distribution::WorkflowCatalogItem>, String> {
    let mut versions = Vec::new();
    let mut errors = Vec::new();
    if source
        .as_deref()
        .is_none_or(|value| value.starts_with("local:") || value.starts_with("github:"))
    {
        match crate::app::extension_source::workflow_versions(&workflow_id) {
            Ok(mut items) => {
                if let Some(source) = source.as_deref() {
                    items.retain(|item| item.source == source);
                }
                versions.extend(items)
            }
            Err(error) => errors.push(error.to_string()),
        }
    }
    if control_plane_provider::available(&state.options)
        && source
            .as_deref()
            .is_none_or(|value| !value.starts_with("local:") && !value.starts_with("github:"))
    {
        let snapshot = local_worker_snapshot(&state.worker_status);
        let agent_id = snapshot
            .get("dashboard_agent_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        let credential = state.options.agent_credential();
        if !agent_id.is_empty() && !credential.is_empty() {
            match reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
            {
                Ok(client) => match crate::api::distribution::workflow_versions(
                    &client,
                    &state.options.api_base(),
                    agent_id,
                    &credential,
                    &workflow_id,
                ) {
                    Ok(items) => versions.extend(items),
                    Err(error) => errors.push(error.to_string()),
                },
                Err(error) => errors.push(error.to_string()),
            }
        }
    }
    dedupe_workflow_catalog(&mut versions);
    versions.sort_by(|left, right| {
        crate::skill::resolver::compare_versions(&right.version, &left.version)
    });
    if versions.is_empty() && !errors.is_empty() {
        return Err(errors.join("; "));
    }
    Ok(versions)
}

#[derive(Debug, Serialize)]
pub(crate) struct ConnectorStateItem {
    id: String,
    name: String,
    version: String,
    availability: String,
    credential_ownership: String,
    enabled: bool,
    revoked: bool,
    source: String,
    remote_revision: u64,
    reason: String,
    updated_at: String,
    credential_count: usize,
}

fn connector_state_snapshot() -> Result<Vec<ConnectorStateItem>, Box<dyn Error>> {
    let store = crate::workflow::WorkflowStore::open_default()?;
    let mut connectors = std::collections::BTreeMap::new();
    for installed in store.list()? {
        for connector in installed.package.connectors {
            connectors.entry(connector.id.clone()).or_insert(connector);
        }
    }
    let states = crate::store::connector_state::list()?
        .into_iter()
        .map(|state| (state.connector_id.clone(), state))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut credential_counts = std::collections::BTreeMap::<String, usize>::new();
    for credential in crate::store::connector_credentials::list()? {
        *credential_counts
            .entry(credential.connector_id)
            .or_default() += 1;
    }
    for connector_id in states.keys() {
        connectors.entry(connector_id.clone()).or_insert_with(|| {
            crate::workflow::WorkflowConnectorManifest {
                schema_version: "connector_manifest.v1".to_string(),
                id: connector_id.clone(),
                version: "0.0.0".to_string(),
                name: connector_id.clone(),
                description: String::new(),
                availability: "local".to_string(),
                credential_ownership: "agent".to_string(),
                auth: vec!["none".to_string()],
                capabilities: Vec::new(),
                scopes: Vec::new(),
                supported_platforms: Vec::new(),
                health_check: Value::Null,
                credentials: Vec::new(),
            }
        });
    }
    Ok(connectors
        .into_values()
        .map(|connector| {
            let state = states.get(&connector.id).cloned().unwrap_or_else(|| {
                crate::store::connector_state::ConnectorState {
                    connector_id: connector.id.clone(),
                    enabled: true,
                    revoked: false,
                    source: "local".to_string(),
                    remote_revision: 0,
                    reason: String::new(),
                    updated_at: String::new(),
                }
            });
            ConnectorStateItem {
                id: connector.id,
                name: connector.name,
                version: connector.version,
                availability: connector.availability,
                credential_ownership: connector.credential_ownership,
                enabled: state.enabled,
                revoked: state.revoked,
                source: state.source,
                remote_revision: state.remote_revision,
                reason: state.reason,
                updated_at: state.updated_at,
                credential_count: credential_counts
                    .get(&state.connector_id)
                    .copied()
                    .unwrap_or_default(),
            }
        })
        .collect())
}

#[tauri::command]
pub(crate) async fn get_connector_states() -> Result<Vec<ConnectorStateItem>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        connector_state_snapshot().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn set_connector_enabled(
    connector_id: String,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = crate::store::connector_state::set_enabled(&connector_id, enabled)
            .map_err(|error| error.to_string())?;
        serde_json::to_value(state).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn revoke_connector(
    connector_id: String,
    reason: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = crate::store::connector_state::revoke(
            &connector_id,
            reason.as_deref().unwrap_or_default(),
        )
        .map_err(|error| error.to_string())?;
        serde_json::to_value(state).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn restore_connector(connector_id: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = crate::store::connector_state::restore(&connector_id)
            .map_err(|error| error.to_string())?;
        serde_json::to_value(state).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn set_connector_file_credential(
    connector_id: String,
    handle: String,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let credential_spec = declared_connector_credential(&connector_id, &handle)?;
        if credential_spec.kind != "file_path" {
            return Err(format!(
                "connector credential {handle} is not a file_path credential"
            ));
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("选择 Connector 凭据文件")
            .pick_file()
        else {
            return Ok(json!({
                "cancelled": true,
                "credential": null,
            }));
        };
        let credential =
            crate::store::connector_credentials::set_file_path(&handle, &connector_id, &path)
                .map_err(|error| error.to_string())?;
        Ok(json!({
            "cancelled": false,
            "credential": credential,
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn set_connector_secret_credential(
    connector_id: String,
    handle: String,
    secret: String,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let credential_spec = declared_connector_credential(&connector_id, &handle)?;
        if credential_spec.kind != "secret" {
            return Err(format!(
                "connector credential {handle} is not a secret credential"
            ));
        }
        let credential =
            crate::store::connector_credentials::set_secret(&handle, &connector_id, &secret)
                .map_err(|error| error.to_string())?;
        serde_json::to_value(credential).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

fn declared_connector_credential(
    connector_id: &str,
    handle: &str,
) -> Result<crate::workflow::WorkflowConnectorCredential, String> {
    let store =
        crate::workflow::WorkflowStore::open_default().map_err(|error| error.to_string())?;
    for installed in store.list().map_err(|error| error.to_string())? {
        for connector in installed.package.connectors {
            if connector.id != connector_id {
                continue;
            }
            if let Some(credential) = connector
                .credentials
                .into_iter()
                .find(|credential| credential.handle == handle)
            {
                return Ok(credential);
            }
        }
    }
    Err(format!(
        "connector credential {handle} is not declared by connector {connector_id}"
    ))
}

#[tauri::command]
pub(crate) async fn remove_connector_credential(handle: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::store::connector_credentials::remove(&handle).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn get_workflow_run(run_id: String) -> Result<serde_json::Value, String> {
    workflow_run_snapshot(&run_id).map_err(|error| error.to_string())
}

fn workflow_canvas_package_summary(
    package: &crate::workflow::WorkflowPackage,
    enabled: bool,
    package_digest: &str,
) -> serde_json::Value {
    let steps = package
        .steps
        .iter()
        .map(|step| {
            json!({
                "id": step.id,
                "title": step.title,
                "kind": step.kind,
                "capability_id": step.capability_id,
                "depends_on": step.depends_on,
                "risk_level": step.risk_level,
                "approval_required": step.approval_required,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "workflow_id": package.id,
        "version": package.version,
        "name": package.name,
        "description": package.description,
        "enabled": enabled,
        "package_digest": package_digest,
        "capabilities": package.capabilities,
        "steps": steps,
    })
}

#[tauri::command]
pub(crate) fn list_installed_workflow_packages(
    window: tauri::Webview,
) -> Result<serde_json::Value, String> {
    const MEDIA_WORKBENCH_PLUGIN_ID: &str = "com.himind.media-workbench";
    super::plugin_view_host::identity(&window)?;
    let label = window.label();
    let is_media_workbench_view = crate::capability::plugin::scan_plugins()
        .map_err(|error| error.to_string())?
        .into_iter()
        .any(|plugin| {
            plugin.id == MEDIA_WORKBENCH_PLUGIN_ID
                && plugin.enabled
                && plugin.views.iter().any(|view| {
                    crate::app::ui::plugin_view_window_label(&plugin.id, &view.id) == label
                })
        });
    if !is_media_workbench_view {
        return Err("only the media workbench view can read installed workflow summaries".into());
    }

    let store = crate::workflow::WorkflowStore::open_default_read_only()
        .map_err(|error| error.to_string())?;
    let (installed, issues) = store
        .list_with_issues()
        .map_err(|error| error.to_string())?;
    let items = installed
        .iter()
        .map(|item| {
            workflow_canvas_package_summary(&item.package, item.enabled, &item.package_digest)
        })
        .collect::<Vec<_>>();
    let issues = issues
        .into_iter()
        .map(|issue| {
            json!({
                "workflow_id": issue.package_id,
                "version": issue.version,
                "message": issue.message,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "source": "agent_workflow_store",
        "items": items,
        "issues": issues,
    }))
}

#[tauri::command]
pub(crate) fn verify_workflow_run(run_id: String) -> Result<serde_json::Value, String> {
    workflow_run_verification(&run_id)
        .and_then(|verification| Ok(serde_json::to_value(verification)?))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn preview_workflow_artifact(
    window: WebviewWindow,
    run_id: String,
    artifact_id: String,
    sha256: String,
) -> Result<serde_json::Value, String> {
    if window.label() != "main"
        || !window
            .url()
            .is_ok_and(|url| super::personal_im::is_settings_document(&url))
    {
        return Err("WORKFLOW_ARTIFACT_DESKTOP_REQUIRED".to_string());
    }
    if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("SESSION_ARTIFACT_SOURCE_CHANGED".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let verification = workflow_run_verification(&run_id)
            .map_err(|_| "SESSION_ARTIFACT_VERIFICATION_FAILED".to_string())?;
        let artifact = verification
            .artifacts
            .iter()
            .find(|artifact| {
                artifact.artifact_id == artifact_id && artifact.sha256.eq_ignore_ascii_case(&sha256)
            })
            .ok_or_else(|| "SESSION_ARTIFACT_SOURCE_CHANGED".to_string())?;
        crate::session_service::workflow_artifacts::preview_verified_artifact(artifact)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|_| "SESSION_ARTIFACT_PREVIEW_UNAVAILABLE".to_string())?
}

#[tauri::command]
pub(crate) fn reveal_workflow_artifact(run_id: String, artifact_id: String) -> Result<(), String> {
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()
        .map_err(|error| error.to_string())?;
    let run = ledger
        .get_run(&run_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    let interaction = ledger
        .get_interaction(&run.interaction_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "workflow run interaction is missing".to_string())?;
    let verification = crate::app::workflow_manager::verify_historical_run(&interaction, &run)
        .map_err(|error| error.to_string())?;
    let artifact = verification
        .artifacts
        .iter()
        .find(|artifact| artifact.artifact_id == artifact_id)
        .ok_or_else(|| format!("workflow artifact not found: {artifact_id}"))?;
    let path = crate::workflow::artifact_path(&artifact.uri)
        .ok_or_else(|| "workflow artifact has no local file location".to_string())?
        .canonicalize()
        .map_err(|error| format!("workflow artifact file is unavailable: {error}"))?;
    if !path.is_file() {
        return Err("workflow artifact location is not a file".to_string());
    }
    open_system_folder(&super::system::command_path(&path).to_string_lossy())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn approve_workflow_step(
    run_id: String,
    step_id: String,
) -> Result<serde_json::Value, String> {
    decide_workflow_step(&run_id, &step_id, true).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn reject_workflow_step(
    run_id: String,
    step_id: String,
) -> Result<serde_json::Value, String> {
    decide_workflow_step(&run_id, &step_id, false).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn cancel_workflow_run(run_id: String) -> Result<serde_json::Value, String> {
    let runner =
        crate::workflow::WorkflowRunner::open_default().map_err(|error| error.to_string())?;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()
        .map_err(|error| error.to_string())?;
    let run = ledger
        .get_run(&run_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    let approval_id = if run.current_step_id.trim().is_empty() {
        String::new()
    } else {
        crate::workflow::workflow_approval_id(&run.run_id, &run.current_step_id)
    };
    let run = runner
        .cancel(run, "workflow canceled from Agent UI")
        .map_err(|error| error.to_string())?;
    if !approval_id.is_empty() {
        let _ = ApprovalManager::global().interrupt(&approval_id, "workflow_canceled");
    }
    serde_json::to_value(run).map_err(|error| error.to_string())
}

/// 重置指定步骤及其下游，让它们重新执行。
#[tauri::command]
pub(crate) fn retry_workflow_step(
    run_id: String,
    step_id: String,
) -> Result<serde_json::Value, String> {
    let runner =
        crate::workflow::WorkflowRunner::open_default().map_err(|error| error.to_string())?;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()
        .map_err(|error| error.to_string())?;
    let run = ledger
        .get_run(&run_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    let run = runner
        .retry_step(run, &step_id)
        .map_err(|error| error.to_string())?;
    serde_json::to_value(run).map_err(|error| error.to_string())
}

/// 读取通知通道配置（不含任何凭据）。
#[tauri::command]
pub(crate) fn list_notification_channels() -> Result<serde_json::Value, String> {
    let items = crate::notification_channels::load().map_err(|error| error.to_string())?;
    // 只回配置字段，不回 webhook 地址：地址在 credentials 里，界面不需要看到。
    let safe = items
        .into_iter()
        .map(|item| {
            serde_json::json!({
                "id": item.id,
                "kind": item.kind,
                "label": item.label,
                "enabled": item.enabled,
                "events": item.events,
                "min_risk": item.min_risk,
                "configured": !item.webhook_handle.trim().is_empty()
                    && crate::notification_channels::has_webhook(&item.webhook_handle),
            })
        })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({ "channels": safe }))
}

/// 保存通知通道配置；`webhook` 有值时一并写入 DPAPI 凭据。
#[tauri::command]
pub(crate) fn save_notification_channel(
    id: String,
    kind: String,
    label: Option<String>,
    enabled: bool,
    events: Vec<String>,
    min_risk: Option<String>,
    webhook: Option<String>,
) -> Result<serde_json::Value, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("通知通道需要 id".to_string());
    }
    let supported = [
        "dingtalk", "feishu", "lark", "wecom", "slack", "discord", "generic",
    ];
    let kind = kind.trim().to_ascii_lowercase();
    if !supported.contains(&kind.as_str()) {
        return Err(format!("不支持的通知通道类型：{kind}"));
    }
    let handle = format!("cred://notification/{id}");
    if let Some(webhook) = webhook
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        crate::notification_channels::set_webhook(&handle, webhook)
            .map_err(|error| error.to_string())?;
    }
    let mut items = crate::notification_channels::load().map_err(|error| error.to_string())?;
    let record = crate::notification_channels::NotificationChannelConfig {
        id: id.to_string(),
        kind,
        label: label.unwrap_or_default().trim().to_string(),
        enabled,
        webhook_handle: handle,
        events,
        min_risk: min_risk.unwrap_or_default().trim().to_string(),
    };
    items.retain(|item| item.id != record.id);
    items.push(record);
    crate::notification_channels::save(&items).map_err(|error| error.to_string())?;
    Ok(serde_json::json!({ "saved": true, "id": id }))
}

#[tauri::command]
pub(crate) fn delete_notification_channel(id: String) -> Result<serde_json::Value, String> {
    let id = id.trim();
    let mut items = crate::notification_channels::load().map_err(|error| error.to_string())?;
    let before = items.len();
    items.retain(|item| item.id != id);
    crate::notification_channels::save(&items).map_err(|error| error.to_string())?;
    // 顺手清掉凭据：删通道却留着 webhook 地址是没必要的暴露面。
    let _ = crate::notification_channels::forget_webhook(&format!("cred://notification/{id}"));
    Ok(serde_json::json!({ "removed": before != items.len(), "id": id }))
}

#[tauri::command]
pub(crate) fn pause_workflow_run(run_id: String) -> Result<serde_json::Value, String> {
    let runner =
        crate::workflow::WorkflowRunner::open_default().map_err(|error| error.to_string())?;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()
        .map_err(|error| error.to_string())?;
    let run = ledger
        .get_run(&run_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    let run = runner.pause(run).map_err(|error| error.to_string())?;
    serde_json::to_value(run).map_err(|error| error.to_string())
}

/// 恢复被用户暂停的运行。
///
/// 与 `resume_workflow_run` 分开：那个走「带反馈继续」，会重新进入调度；
/// 这个只是把 `pause_kind` 清掉并重新入队，等待调度器接手。
#[tauri::command]
pub(crate) fn resume_paused_workflow_run(run_id: String) -> Result<serde_json::Value, String> {
    let runner =
        crate::workflow::WorkflowRunner::open_default().map_err(|error| error.to_string())?;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()
        .map_err(|error| error.to_string())?;
    let run = ledger
        .get_run(&run_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    let run = runner
        .resume_from_pause(run)
        .map_err(|error| error.to_string())?;
    serde_json::to_value(run).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn resume_workflow_run(
    state: State<'_, AgentState>,
    run_id: String,
    feedback: Option<String>,
) -> Result<serde_json::Value, String> {
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        resume_workflow_with_gateway(gateway, &run_id, feedback.as_deref())
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn start_workflow_run(
    window: WebviewWindow,
    state: State<'_, AgentState>,
    package_id: String,
    input: serde_json::Value,
    expected_digest: Option<String>,
) -> Result<serde_json::Value, String> {
    if window.label() != "main" {
        return Err("Workflow launch requires the native user surface".into());
    }
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        start_workflow_with_gateway(gateway, &package_id, input, expected_digest.as_deref())
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn preflight_workflow_run(
    state: State<'_, AgentState>,
    package_id: String,
    input: serde_json::Value,
    expected_digest: Option<String>,
) -> Result<serde_json::Value, String> {
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        preflight_workflow_with_gateway(gateway, &package_id, input, expected_digest.as_deref())
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn install_workflow_catalog_item(
    state: State<'_, AgentState>,
    workflow_id: String,
    version: Option<String>,
    source: Option<String>,
    artifact_id: Option<String>,
    sha256: Option<String>,
) -> Result<serde_json::Value, String> {
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if source
            .as_deref()
            .is_some_and(|value| value.starts_with("local:") || value.starts_with("github:"))
        {
            let source_id = public_extension_source_id(source.as_deref());
            let (_, installed) = crate::app::extension_source::install_workflow_bound(
                &workflow_id,
                version.as_deref(),
                source_id,
                sha256.as_deref(),
            )
            .map_err(|error| error.to_string())?;
            return serde_json::to_value(installed).map_err(|error| error.to_string());
        }
        let options = gateway.options().clone();
        let installed = crate::app::workflow_manager::install_dashboard_catalog_workflow_bound(
            &options,
            &workflow_id,
            version.as_deref(),
            artifact_id.as_deref(),
            sha256.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        serde_json::to_value(installed).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn pick_workflow_archive() -> Result<serde_json::Value, String> {
    let path = rfd::FileDialog::new()
        .set_title("选择 Workflow Package")
        .add_filter("HiMind Workflow", &["hmwf", "zip"])
        .pick_file()
        .map(|value| value.to_string_lossy().to_string());
    Ok(json!({ "path": path }))
}

#[tauri::command]
pub(crate) async fn install_local_workflow_archive(
    archive_path: String,
    require_signature: bool,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let installed = crate::app::workflow_manager::install_local_archive(
            PathBuf::from(archive_path).as_path(),
            require_signature,
        )
        .map_err(|error| error.to_string())?;
        serde_json::to_value(installed).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn set_workflow_enabled(
    package_id: String,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let installed = crate::app::workflow_manager::set_enabled(&package_id, enabled)
            .map_err(|error| error.to_string())?;
        serde_json::to_value(installed).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn rollback_workflow(package_id: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store =
            crate::workflow::WorkflowStore::open_default().map_err(|error| error.to_string())?;
        let installed = store
            .rollback(&package_id)
            .map_err(|error| error.to_string())?;
        serde_json::to_value(installed).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn remove_workflow(package_id: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workflow::WorkflowStore::open_default()
            .and_then(|store| store.remove(&package_id))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn remove_workflow_development(
    package_id: String,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let restored = crate::workflow::WorkflowStore::open_default()
            .and_then(|store| store.remove_development(&package_id))
            .map_err(|error| error.to_string())?;
        serde_json::to_value(restored).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

fn decide_workflow_step(
    run_id: &str,
    step_id: &str,
    approved: bool,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let approval_id = crate::workflow::workflow_approval_id(run_id, step_id);
    let approval_manager = ApprovalManager::global();
    let mut decision_error = None;
    for attempt in 0..20 {
        match approval_manager.respond(&approval_id, approved) {
            Ok(()) => {
                decision_error = None;
                break;
            }
            Err(error) => {
                decision_error = Some(error);
                if attempt < 19 {
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    if let Some(error) = decision_error {
        return Err(error.into());
    }

    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let mut last_run = None;
    for _ in 0..40 {
        let run = ledger
            .get_run(run_id)?
            .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
        if run.status != crate::agent_core_contracts::LocalRunStatus::Waiting
            || run.current_step_id != step_id
        {
            return Ok(serde_json::to_value(run)?);
        }
        thread::sleep(Duration::from_millis(50));
        last_run = Some(run);
    }
    let run = last_run.ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    Ok(serde_json::to_value(run)?)
}

/// Generic Workflow clients never own Mission execution, including recovery.
/// Read the immutable interaction and exact persisted run bindings before any
/// package loading, feedback mutation, preflight or background acceptance.
fn workflow_resume_interaction(
    ledger: &crate::store::local_runs::LocalRunLedger,
    run: &crate::agent_core_contracts::LocalRun,
) -> Result<crate::agent_core_contracts::InteractionEnvelope, Box<dyn Error>> {
    use rusqlite::OptionalExtension;

    let interaction = ledger
        .get_interaction(&run.interaction_id)?
        .ok_or("workflow run interaction is missing")?;
    let workflow_id = interaction
        .business_context
        .pointer("/workflow/id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // Namespace identity also protects old/orphaned attempts after their claim
    // or current task binding is gone. Caller-supplied mission_id alone is not
    // ownership: ordinary workflows may carry similarly named business data.
    let host_mission_package = workflow_id.starts_with("com.himind.mission.");
    let binding = if host_mission_package {
        None
    } else {
        // No Store lookup-by-run API exists. Keep this fallback read-only and
        // unbounded so legacy bindings cannot escape through a paged UI list.
        let path = crate::store::paths::agent_home().join("mission-runs.sqlite3");
        if path.try_exists()? {
            let connection = rusqlite::Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            connection.busy_timeout(Duration::from_secs(30))?;
            connection
                .query_row(
                    "SELECT mission_id, task_id FROM mission_tasks
                 WHERE attempt_run_id=?1 OR verification_run_id=?1
                 UNION ALL SELECT mission_id, task_id FROM mission_workspace_claims
                 WHERE run_id=?1 LIMIT 1",
                    [&run.run_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?
        } else {
            None
        }
    };
    if host_mission_package || binding.is_some() {
        let (mission_id, task_id) = binding.unwrap_or_else(|| {
            (
                interaction
                    .business_context
                    .pointer("/input/mission_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                interaction
                    .business_context
                    .pointer("/input/task_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        });
        return Err(format!(
            "Mission-owned LocalRun {} ({mission_id}/{task_id}) cannot execute through generic Workflow resume or feedback. 请在 Mission 页面继续，由 Mission 调度器检查状态、占用和授权后执行；暂停的 Mission 使用 mission.control resume，审查意见使用 mission.feedback.submit。",
            run.run_id,
        ).into());
    }
    Ok(interaction)
}

pub(crate) fn resume_workflow_with_gateway(
    gateway: CapabilityGateway,
    run_id: &str,
    feedback: Option<&str>,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let run = ledger
        .get_run(run_id)?
        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    let interaction = workflow_resume_interaction(&ledger, &run)?;
    let mut input = interaction
        .business_context
        .get("input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let package =
        crate::workflow::WorkflowStore::open_default()?.load_for_run_interaction(&interaction)?;
    let context = InvocationContext::new(
        crate::capability::types::InvocationSource::Workflow,
        "workflow-ui",
    )
    .with_trusted_workspace(interaction.workspace_ref.clone());
    let capabilities = gateway.list_capabilities(&context)?;
    let probe_context = context.clone().without_agent_core_run();
    let report = crate::workflow::preflight_with_connector_probes(
        &package,
        VERSION,
        &capabilities,
        &input,
        |capability_id, input| {
            let mut context = probe_context.clone();
            context.request_id = format!("{}:health:{capability_id}", context.request_id);
            gateway.invoke(&context, capability_id, input)
        },
    );
    if !report.ready {
        return Err(format!("workflow preflight failed: {}", report.blockers.join("; ")).into());
    }
    if let Some(feedback) = feedback
        .map(str::trim)
        .filter(|feedback| !feedback.is_empty())
    {
        if let Some(object) = input.as_object_mut() {
            object.insert("feedback".to_string(), json!(feedback));
        }
    }
    let runner = crate::workflow::WorkflowRunner::open_default()?;
    let run = if let Some(feedback) = feedback
        .map(str::trim)
        .filter(|feedback| !feedback.is_empty())
    {
        runner.record_loop_feedback(&package, run, feedback)?
    } else {
        run
    };
    let executor = crate::workflow::WorkflowGatewayExecutor::new(
        gateway,
        context,
        ledger.clone(),
        run.run_id.clone(),
    );
    let outcome = runner.run_ready(&package, run, &input, &executor)?;
    Ok(serde_json::to_value(outcome)?)
}

/// 后台执行一个已经创建（Queued）的运行。
///
/// 「受理即返回」是这条链路的硬要求：界面必须立刻接手渲染实时过程，
/// 而不是等执行结束。启动、定时、恢复（含 `workflow.run.start` 能力）共用这一个
/// 实现，避免某条路径再退回同步执行——UI 启动此前正是这么退化的：
/// 点一次启动，弹窗要挂到整条工作流跑完，期间界面拿不到任何过程反馈。
fn dispatch_run_in_background(
    gateway: CapabilityGateway,
    context: InvocationContext,
    package: crate::workflow::WorkflowPackage,
    run_id: String,
    input: serde_json::Value,
    initial_launch_only: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    thread::Builder::new()
        .name(format!("workflow-run-{run_id}"))
        .spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                (|| -> Result<(), Box<dyn std::error::Error>> {
                    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
                    let executor = crate::workflow::WorkflowGatewayExecutor::new(
                        gateway,
                        context,
                        ledger,
                        run_id.clone(),
                    );
                    let queued = crate::store::local_runs::LocalRunLedger::open_default()?
                        .get_run(&run_id)?
                        .ok_or("workflow run disappeared before execution")?;
                    let runner = crate::workflow::WorkflowRunner::open_default()?;
                    if initial_launch_only {
                        runner.run_initial_launch(&package, queued, &input, &executor)?;
                    } else {
                        runner.run_ready(&package, queued, &input, &executor)?;
                    }
                    Ok(())
                })()
            }));
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) if error.is::<crate::workflow::WorkflowRunLeaseBusy>() => {}
                Ok(Err(error)) => {
                    eprintln!("workflow run {run_id} failed: {error}");
                    record_background_workflow_failure(&run_id, &error.to_string());
                }
                Err(payload) => {
                    let reason = panic_reason(payload);
                    eprintln!("workflow run {run_id} panicked: {reason}");
                    record_background_workflow_failure(&run_id, &reason);
                }
            }
        })?;
    Ok(())
}

fn record_background_workflow_failure(run_id: &str, reason: &str) {
    match crate::store::local_runs::LocalRunLedger::open_default()
        .and_then(|ledger| ledger.mark_run_failed(run_id, reason))
    {
        Ok(true) | Ok(false) => {}
        Err(error) => eprintln!("workflow run {run_id} failure could not be persisted: {error}"),
    }
}

fn panic_reason(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        return (*message).to_string();
    }
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    "workflow execution thread panicked".to_string()
}

fn start_workflow_with_gateway(
    gateway: CapabilityGateway,
    package_id: &str,
    input: serde_json::Value,
    expected_digest: Option<&str>,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let context = InvocationContext::new(
        crate::capability::types::InvocationSource::Workflow,
        "workflow-ui",
    )
    .with_trusted_workspace(
        input
            .get("workspace_root")
            .or_else(|| input.get("project_root"))
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    // This function is only reached from the native main-window launch form.
    // Model/API scheduling receives its session context in a separate function.
    let installed = load_reviewed_workflow(package_id, expected_digest)?;
    let request_id = format!("{}:{}", context.request_id, crate::workflow_request_id());
    let (package, run) =
        prepare_installed_workflow_run(&gateway, installed, &input, &context, &request_id)?;
    dispatch_run_in_background(gateway, context, package, run.run_id.clone(), input, false)?;
    Ok(json!({
        "accepted": true,
        "run": run,
        "blocked_step_id": "",
        "completed_steps": [],
    }))
}

pub(crate) fn schedule_workflow_with_gateway(
    gateway: CapabilityGateway,
    package_id: &str,
    mut input: serde_json::Value,
    context: InvocationContext,
    request_id: Option<&str>,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    // Per-invocation audit data can change when a client reconnects.
    if let Some(object) = input.as_object_mut() {
        object.remove("_origin");
    }
    if let Some(request_id) = request_id {
        let (identity, fingerprint) =
            workflow_launch_identity(&context, request_id, package_id, &input)?;
        let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
        let interaction_id = format!("workflow_int_{identity}");
        let run = match ledger.workflow_launch_receipt(&interaction_id, &fingerprint)? {
            Some(run) => run,
            None => {
                let installed = load_reviewed_workflow(package_id, None)?;
                prepare_workflow_launch(
                    &gateway,
                    installed,
                    &input,
                    &context,
                    &identity,
                    Some(&fingerprint),
                )?
                .1
            }
        };
        let dispatch_error = if run.has_unstarted_workflow_launch() {
            dispatch_recorded_workflow_launch(gateway, context, &ledger, &run)
                .err()
                .map(|error| error.to_string())
        } else {
            None
        };
        let mut receipt = json!({"accepted": true, "request_id": request_id, "run": run});
        if let Some(error) = dispatch_error {
            receipt["dispatch_error"] = json!(error);
        }
        return Ok(receipt);
    }

    if let Some(object) = input.as_object_mut() {
        object.insert(
            "_origin".to_string(),
            json!({
                "source": context.source.as_str(),
                "ai_client_id": &context.ai_client_id,
                "session_id_hash": &context.session_id_hash,
                "request_id": &context.request_id,
            }),
        );
    }
    let installed = load_reviewed_workflow(package_id, None)?;
    let request_id = format!("{}:{}", context.request_id, crate::workflow_request_id());
    let (package, run) =
        prepare_installed_workflow_run(&gateway, installed, &input, &context, &request_id)?;
    dispatch_run_in_background(gateway, context, package, run.run_id.clone(), input, false)?;
    Ok(json!({
        "accepted": true,
        "run": run,
    }))
}

fn workflow_launch_identity(
    context: &InvocationContext,
    request_id: &str,
    package_id: &str,
    input: &Value,
) -> Result<(String, String), serde_json::Error> {
    use crate::approval::policy::args_digest;

    let caller = json!([
        context.source.as_str(),
        context.principal,
        context.ai_client_id,
        context.delegated_user_id,
        request_id
    ]);
    let identity = format!("launch_{}", args_digest(&caller)?);
    let fingerprint = args_digest(&json!([package_id, context.trusted_workspace_ref, input]))?;
    Ok((identity, fingerprint))
}

fn dispatch_recorded_workflow_launch(
    gateway: CapabilityGateway,
    context: InvocationContext,
    ledger: &crate::store::local_runs::LocalRunLedger,
    run: &crate::agent_core_contracts::LocalRun,
) -> Result<(), Box<dyn Error>> {
    let interaction = workflow_resume_interaction(ledger, run)?;
    let workflow = &interaction.business_context["workflow"];
    let package_id = workflow["id"]
        .as_str()
        .ok_or("workflow package id is missing")?;
    let digest = workflow["package_digest"]
        .as_str()
        .ok_or("workflow package digest is missing")?;
    let installed = load_reviewed_workflow(package_id, Some(digest))?;
    let input = interaction.business_context["input"].clone();
    dispatch_run_in_background(
        gateway,
        context,
        installed.package,
        run.run_id.clone(),
        input,
        true,
    )
}

pub(crate) fn schedule_resume_workflow_with_gateway(
    gateway: CapabilityGateway,
    run_id: &str,
    feedback: Option<&str>,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let run = ledger
        .get_run(run_id)?
        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    workflow_resume_interaction(&ledger, &run)?;
    let thread_run_id = run_id.to_string();
    let thread_feedback = feedback.map(str::to_string);
    thread::Builder::new()
        .name(format!("workflow-resume-{run_id}"))
        .spawn(move || {
            if let Err(error) =
                resume_workflow_with_gateway(gateway, &thread_run_id, thread_feedback.as_deref())
            {
                eprintln!("workflow resume {thread_run_id} failed: {error}");
            }
        })?;
    Ok(json!({
        "accepted": true,
        "run": run,
    }))
}

pub(crate) fn prepare_installed_workflow_run(
    gateway: &CapabilityGateway,
    installed: crate::workflow::InstalledWorkflow,
    input: &Value,
    context: &InvocationContext,
    request_id: &str,
) -> Result<
    (
        crate::workflow::WorkflowPackage,
        crate::agent_core_contracts::LocalRun,
    ),
    Box<dyn std::error::Error>,
> {
    prepare_workflow_launch(gateway, installed, input, context, request_id, None)
}

fn prepare_workflow_launch(
    gateway: &CapabilityGateway,
    installed: crate::workflow::InstalledWorkflow,
    input: &Value,
    context: &InvocationContext,
    request_id: &str,
    launch_fingerprint: Option<&str>,
) -> Result<
    (
        crate::workflow::WorkflowPackage,
        crate::agent_core_contracts::LocalRun,
    ),
    Box<dyn std::error::Error>,
> {
    let package = installed.package.clone();
    let capabilities = gateway.list_capabilities(context)?;
    let probe_context = context.clone().without_agent_core_run();
    let report = crate::workflow::preflight_with_connector_probes(
        &package,
        VERSION,
        &capabilities,
        input,
        |capability_id, input| {
            let mut context = probe_context.clone();
            context.request_id = format!("{}:health:{capability_id}", context.request_id);
            gateway.invoke(&context, capability_id, input)
        },
    );
    let mut report = report;
    if let Some(lock) = installed.extension_lock.as_ref() {
        if let Err(error) = crate::workflow::validate_environment_lock(lock, &capabilities, &report)
        {
            report.push_blocker(
                "environment.lock_mismatch",
                "dependencies",
                error.to_string(),
                "恢复锁定的 Capability、Connector 和 Runtime 版本，或重新生成 Environment Lock。",
                true,
            );
        }
    }
    if !report.ready {
        return Err(format!("workflow preflight failed: {}", report.blockers.join("; ")).into());
    }
    let runner = crate::workflow::WorkflowRunner::open_default()?;
    let workspace = &context.trusted_workspace_ref;
    let run = match launch_fingerprint {
        Some(fingerprint) => runner.start_recorded(
            "local-agent",
            &package,
            request_id,
            input,
            workspace,
            fingerprint,
        )?,
        None => runner.start_in_workspace("local-agent", &package, request_id, input, workspace)?,
    };
    Ok((package, run))
}

fn load_reviewed_workflow(
    package_id: &str,
    expected_digest: Option<&str>,
) -> Result<crate::workflow::InstalledWorkflow, Box<dyn std::error::Error>> {
    let installed =
        crate::workflow::WorkflowStore::open_default()?.load_enabled_for_run(package_id)?;
    if expected_digest.is_some_and(|digest| digest != installed.package_digest) {
        return Err("工作流版本已变化，请返回对话重新选择。".into());
    }
    Ok(installed)
}

fn preflight_workflow_with_gateway(
    gateway: CapabilityGateway,
    package_id: &str,
    input: serde_json::Value,
    expected_digest: Option<&str>,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let installed = load_reviewed_workflow(package_id, expected_digest)?;
    let package = installed.package.clone();
    let context = InvocationContext::new(
        crate::capability::types::InvocationSource::Workflow,
        "workflow-ui-preflight",
    );
    let capabilities = gateway.list_capabilities(&context)?;
    let probe_context = context.clone().without_agent_core_run();
    let report = crate::workflow::preflight_with_connector_probes(
        &package,
        VERSION,
        &capabilities,
        &input,
        |capability_id, input| {
            let mut context = probe_context.clone();
            context.request_id = format!("{}:health:{capability_id}", context.request_id);
            gateway.invoke(&context, capability_id, input)
        },
    );
    let mut report = report;
    if let Some(lock) = installed.extension_lock.as_ref() {
        if let Err(error) = crate::workflow::validate_environment_lock(lock, &capabilities, &report)
        {
            report.push_blocker(
                "environment.lock_mismatch",
                "dependencies",
                error.to_string(),
                "恢复锁定的 Capability、Connector 和 Runtime 版本，或重新生成 Environment Lock。",
                true,
            );
        }
    }
    Ok(serde_json::to_value(report)?)
}

fn workflow_center_snapshot(
    options: &crate::Options,
    light: bool,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let mut workflows = Vec::new();
    let mut workflow_names = std::collections::HashMap::<String, String>::new();
    let library_issues = if light {
        Vec::new()
    } else {
        let store = crate::workflow::WorkflowStore::open_default()?;
        let metrics = crate::workflow::workflow_metrics_by_package(&ledger)?;
        // 坏包降级成一条 issue 输出给 UI，不再让单个读取失败的制品把整份「我的能力」打空。
        let (installed, issues) = store.list_with_issues()?;
        for item in installed {
            let view = store.view_json(&item.package)?;
            let icon = crate::app::extension_icons::resolve_effective_icon(
                "workflow",
                &item.package.id,
                &item.package.source_root,
                Some(&item.package.icon),
            )
            .ok()
            .flatten();
            workflow_names.insert(item.package.id.clone(), item.package.name.clone());
            workflows.push(json!({
                "package": item.package,
                "icon": icon,
                "enabled": item.enabled,
                "previous_version": item.previous_version,
                "package_digest": item.package_digest,
                "source": item.source,
                "development": item.development,
                "stable_version": item.stable_version,
                "installed_at": item.installed_at,
                "updated_at": item.updated_at,
                "view": view,
                "metrics": metrics.get(&item.package.id).cloned().unwrap_or_default(),
            }));
        }
        issues
    };
    let mut runs = Vec::new();
    for run in ledger
        .list_runs(100)?
        .into_iter()
        .filter(|run| run.source == crate::agent_core_contracts::InteractionSource::Workflow)
    {
        let interaction = ledger.get_interaction(&run.interaction_id)?;
        let workflow_ref = interaction
            .as_ref()
            .and_then(|interaction| interaction.business_context.get("workflow"));
        let input = interaction
            .as_ref()
            .and_then(|interaction| interaction.business_context.get("input"));
        let workflow_id = workflow_ref
            .and_then(|workflow| workflow.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let workflow_version = workflow_ref
            .and_then(|workflow| workflow.get("version"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let current_step = run
            .steps
            .iter()
            .find(|step| step.step_id == run.current_step_id);
        let interaction_request =
            if run.status == crate::agent_core_contracts::LocalRunStatus::Waiting {
                workflow_interaction_request(&run, &ledger.list_events(&run.run_id)?)
            } else {
                None
            };
        let waiting_kind = interaction_request
            .as_ref()
            .and_then(|request| request.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let waiting_reason = interaction_request
            .as_ref()
            .and_then(|request| request.get("description"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let required_action = interaction_request
            .as_ref()
            .and_then(|request| request.get("required_action"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let projections = if light {
            Vec::new()
        } else {
            ledger.projections_for_aggregate(&run.run_id, 100)?
        };
        let projection_status = projections
            .first()
            .map(|projection| projection.status.clone())
            .unwrap_or_else(|| "none".to_string());
        runs.push(json!({
            "workflow_id": workflow_id,
            "workflow_name": workflow_names.get(workflow_id).cloned().unwrap_or_default(),
            "workflow_version": workflow_version,
            "business_stage": workflow_business_stage(&run.current_step_id),
            "current_step_title": current_step.map(|step| step.title.clone()).unwrap_or_default(),
            "waiting_kind": waiting_kind,
            "waiting_reason": waiting_reason,
            "required_action": required_action,
            "interaction_request": interaction_request,
            "project_root": input.and_then(|input| input.get("project_root")).and_then(Value::as_str).unwrap_or_default(),
            "workspace_root": input.and_then(|input| input.get("workspace_root")).and_then(Value::as_str).unwrap_or_default(),
            "app_id": input.and_then(|input| input.get("app_id")).and_then(Value::as_str).unwrap_or_default(),
            "run": run,
            "projection_count": projections.len(),
            "projection_status": projection_status,
        }));
    }
    // 轮询走轻量快照：目录会去控制面拉取，不能每 10 秒（运行中每 2.5 秒）打一次网络。
    let (catalog, catalog_error) = if light {
        (Vec::new(), String::new())
    } else {
        merged_workflow_catalog(options)?
    };
    Ok(json!({
        "workflows": workflows,
        "library_issues": library_issues,
        "runs": runs,
        "catalog": catalog,
        "catalog_error": catalog_error,
    }))
}

fn workflow_business_stage(step_id: &str) -> &'static str {
    match step_id {
        "" => "",
        "WX-REQUIREMENTS" => "需求",
        "WX-PREPARE" => "准备",
        "DEV-LOOP" | "DEV-CODE" | "DEV-TEST" | "DEV-BUILD" | "DEV-REVIEW" => "开发",
        "WX-CONTEXT" => "工程校验",
        "WX-BUILD" => "构建",
        "WX-CANDIDATE" => "候选冻结",
        "WX-PREVIEW" => "预览",
        "WX-UPLOAD" => "体验版",
        "WX-ACCEPTANCE" => "验收",
        "WX-ORGANIZATION-APPROVAL" => "组织审批",
        "WX-REVIEW-PREPARE" | "WX-REVIEW-SUBMIT" => "微信审核",
        "WX-RELEASE" => "发布",
        "WX-ROLLBACK" => "回滚",
        value if value.starts_with("DEV-") => "开发",
        _ => "执行",
    }
}

/// 将 Runner 已经写入 Ledger 的等待事件投影为稳定的 UI 交互契约。
///
/// 这不是新的事实源：审批/反馈仍由 Runtime Event 决定，UI 只消费这个
/// 可解释的 View Model。后续新增 form/evidence/external_wait 时只需扩展
/// kind、schema 和 required_action，不再让每个页面猜 payload 字段。
fn workflow_interaction_request(
    run: &crate::agent_core_contracts::LocalRun,
    events: &[crate::agent_core_contracts::RuntimeEvent],
) -> Option<Value> {
    if run.status != crate::agent_core_contracts::LocalRunStatus::Waiting
        || run.current_step_id.trim().is_empty()
    {
        return None;
    }
    let step_title = run
        .steps
        .iter()
        .find(|step| step.step_id == run.current_step_id)
        .map(|step| step.title.as_str())
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(run.current_step_id.as_str());
    let mut pending_feedback: Option<&crate::agent_core_contracts::RuntimeEvent> = None;
    let mut pending_approval: Option<&crate::agent_core_contracts::RuntimeEvent> = None;
    for event in events
        .iter()
        .filter(|event| event.step_id == run.current_step_id)
    {
        match event.event_type {
            crate::agent_core_contracts::RuntimeEventType::QuestionRequested => {
                pending_feedback = Some(event);
            }
            crate::agent_core_contracts::RuntimeEventType::Progress
                if event
                    .payload
                    .get("waiting_for_feedback")
                    .and_then(Value::as_bool)
                    == Some(true) =>
            {
                pending_feedback = Some(event);
            }
            crate::agent_core_contracts::RuntimeEventType::QuestionResolved => {
                let question_event_id = event
                    .payload
                    .get("question_event_id")
                    .and_then(Value::as_str);
                if question_event_id.is_none()
                    || pending_feedback
                        .as_ref()
                        .is_some_and(|pending| Some(pending.event_id.as_str()) == question_event_id)
                {
                    pending_feedback = None;
                }
            }
            crate::agent_core_contracts::RuntimeEventType::ApprovalRequested => {
                pending_approval = Some(event);
            }
            crate::agent_core_contracts::RuntimeEventType::ApprovalResolved => {
                pending_approval = None;
            }
            _ => {}
        }
    }
    if let Some(event) = pending_feedback {
        let prompt = event
            .payload
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("请提供下一轮开发需要处理的反馈");
        return Some(json!({
            "schema_version": "interaction_request.v1",
            "id": event.event_id,
            "run_id": run.run_id,
            "step_id": run.current_step_id,
            "kind": "feedback",
            "title": format!("{}需要反馈", step_title),
            "description": prompt,
            "required_action": "submit_feedback",
            "status": "pending",
            "source_event_id": event.event_id,
            "created_at": event.occurred_at,
            "schema": {
                "type": "object",
                "required": ["feedback"],
                "properties": {
                    "feedback": {"type": "string", "minLength": 1, "maxLength": 8000}
                }
            },
            "metadata": {
                "iteration": event.payload.get("iteration").cloned().unwrap_or(Value::Null),
                "loop_id": event.payload.get("loop_id").cloned().unwrap_or(Value::Null)
            }
        }));
    }
    if let Some(event) = pending_approval {
        let risk_level = event
            .payload
            .get("risk_level")
            .and_then(Value::as_str)
            .unwrap_or("");
        return Some(json!({
            "schema_version": "interaction_request.v1",
            "id": format!("{}:{}:approval", run.run_id, run.current_step_id),
            "run_id": run.run_id,
            "step_id": run.current_step_id,
            "kind": "approval",
            "title": format!("{}等待审批", step_title),
            "description": if let Some(target) = event.payload.get("execution_target").filter(|v| !v.is_null()) { format!("风险等级 {}，执行目标：{}",risk_level,target) } else if risk_level.is_empty() { "确认后继续执行此步骤".to_string() } else { format!("风险等级 {}，确认后继续执行此步骤", risk_level) },
            "execution_target": event.payload.get("execution_target"),
            "required_action": "approve_or_reject",
            "status": "pending",
            "source_event_id": event.event_id,
            "created_at": event.occurred_at,
            "risk_level": risk_level,
            "schema": {
                "type": "object",
                "required": ["decision"],
                "properties": {
                    "decision": {"type": "string", "enum": ["approve", "reject"]}
                }
            }
        }));
    }
    Some(json!({
        "schema_version": "interaction_request.v1",
        "id": format!("{}:{}:waiting", run.run_id, run.current_step_id),
        "run_id": run.run_id,
        "step_id": run.current_step_id,
        "kind": "external_wait",
        "title": format!("{}等待处理", step_title),
        "description": "运行正在等待外部状态或人工操作",
        "required_action": "inspect_run",
        "status": "pending"
    }))
}

/// 按条件列出本机运行，供 `workflow.run.list` 与运行历史页共用。
///
/// 刻意返回**摘要**而不是完整快照：事件与证据可能几十 KB，
/// 让调用方先列表再按需取详情，是列表类接口的基本纪律。
pub(crate) fn list_workflow_runs(
    workflow_id: &str,
    status: &str,
    since: &str,
    limit: usize,
    include_children: bool,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let workflow_id = workflow_id.trim();
    let status = status.trim();
    // since 既接受 unix 秒，也接受 ISO 时间；两种写法在真实调用里都出现过。
    let since_epoch = parse_since(since);
    let mut items = Vec::new();
    for run in ledger.list_runs(500)? {
        if run.source != crate::agent_core_contracts::InteractionSource::Workflow {
            continue;
        }
        if !include_children && !run.parent_run_id.trim().is_empty() {
            continue;
        }
        if !status.is_empty() && run_status_key(&run.status) != status {
            continue;
        }
        let created = run.created_at.parse::<i64>().unwrap_or_default();
        if since_epoch > 0 && created > 0 && created < since_epoch {
            continue;
        }
        let interaction = ledger.get_interaction(&run.interaction_id)?;
        let workflow = interaction
            .as_ref()
            .and_then(|interaction| interaction.business_context.get("workflow"));
        let package_id = workflow
            .and_then(|workflow| workflow.get("id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if !workflow_id.is_empty() && package_id != workflow_id {
            continue;
        }
        let package_version = workflow
            .and_then(|workflow| workflow.get("version"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let current = run
            .steps
            .iter()
            .find(|step| step.step_id == run.current_step_id);
        let role_id = current
            .map(|step| step.role_id.trim().to_string())
            .unwrap_or_default();
        items.push(json!({
            "run_id": run.run_id,
            "workflow_id": package_id,
            "workflow_version": package_version,
            "status": run_status_key(&run.status),
            "parent_run_id": run.parent_run_id,
            "parent_kind": if run.parent_run_id.trim().is_empty() {
                ""
            } else if run.parent_kind.is_delegation() {
                "delegate"
            } else {
                "retry"
            },
            "current_step_id": run.current_step_id,
            "current_step_title": current.map(|step| step.title.clone()).unwrap_or_default(),
            "role_id": role_id,
            "error": run.error,
            "created_at": run.created_at,
            "updated_at": run.updated_at,
            "artifact_count": run.artifacts.len(),
        }));
        if items.len() >= limit {
            break;
        }
    }
    items.sort_by(|left, right| {
        let l = left
            .get("created_at")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let r = right
            .get("created_at")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        r.cmp(l)
    });
    let total = items.len();
    Ok(json!({
        "runs": items,
        "total": total,
        "include_children": include_children,
    }))
}

/// 与 `local_activity` 同一套状态词表，避免两个接口对同一个运行说两种状态。
fn run_status_key(status: &crate::agent_core_contracts::LocalRunStatus) -> &'static str {
    use crate::agent_core_contracts::LocalRunStatus as S;
    match status {
        S::Queued => "queued",
        S::Running => "running",
        S::Waiting => "waiting",
        S::Succeeded => "succeeded",
        S::Failed => "failed",
        S::Canceled => "canceled",
    }
}

fn parse_since(value: &str) -> i64 {
    let value = value.trim();
    if value.is_empty() {
        return 0;
    }
    if let Ok(seconds) = value.parse::<i64>() {
        return seconds;
    }
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|time| time.timestamp())
        .unwrap_or(0)
}

pub(crate) fn workflow_run_snapshot(
    run_id: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let run = ledger
        .get_run(run_id)?
        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    let interaction = ledger.get_interaction(&run.interaction_id)?;
    let events = ledger.list_events(run_id)?;
    let projections = ledger.projections_for_aggregate(run_id, 100)?;
    let package_id = interaction
        .as_ref()
        .and_then(|interaction| interaction.business_context.get("workflow"))
        .and_then(|workflow| workflow.get("id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let store = crate::workflow::WorkflowStore::open_default()?;
    let workflow = store
        .list()?
        .into_iter()
        .find(|item| item.package.id == package_id)
        .map(|item| {
            let view = store.view_json(&item.package)?;
            Ok::<_, Box<dyn std::error::Error>>(json!({
                "package": item.package,
                "enabled": item.enabled,
                "view": view,
            }))
        })
        .transpose()?;
    // 结构化证据按步骤归拢后一并给出：前端不必再从事件流里自己拼。
    let evidence = crate::workflow::collect_step_evidence(run_id, &ledger).unwrap_or_default();
    // Trusted ledger provenance is separate from executor-declared evidence.
    let executors = ledger.workflow_executor_records(&run);
    Ok(json!({
        "run": run,
        "interaction": interaction,
        "events": events,
        "projections": projections,
        "interaction_request": workflow_interaction_request(&run, &events),
        "workflow": workflow,
        "step_evidence": evidence,
        "step_executors": executors,
    }))
}

fn workflow_run_verification(
    run_id: &str,
) -> Result<crate::workflow::WorkflowRunVerification, Box<dyn std::error::Error>> {
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let run = ledger
        .get_run(run_id)?
        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
    if run.status != crate::agent_core_contracts::LocalRunStatus::Succeeded {
        return Err(format!(
            "workflow run is not succeeded: {} ({:?})",
            run.run_id, run.status
        )
        .into());
    }
    let interaction = ledger
        .get_interaction(&run.interaction_id)?
        .ok_or("workflow run interaction is missing")?;
    crate::app::workflow_manager::verify_historical_run(&interaction, &run)
}

// ---------------------------------------------------------------------------
// 工作区登记（内核页面用）
//
// 这些命令是能力网关之外的第二个入口：内核页面和插件视图一样，不该自己
// 读文件，而是走同一套 `workspace_registry` 实现。写操作与能力共用一套
// 校验和锁，不存在「界面能绕过校验」的情况。
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn get_workspace_registry() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let registry =
            crate::workspace_registry::Registry::load().map_err(|error| error.to_string())?;
        Ok(crate::workspace_registry::list_view(&registry))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn list_workspace_session_history(
    project_id: String,
    cursor: Option<String>,
    query: Option<String>,
    source: Option<String>,
    sort: Option<String>,
    include_children: Option<bool>,
) -> Result<crate::session_history::SessionHistorySnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || {
        workspace_history_snapshot_scoped(
            project_id,
            cursor,
            query,
            source,
            sort,
            50,
            include_children.unwrap_or(false),
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_workspace_session_transcript_page(
    project_id: String,
    session_id: String,
    cursor: Option<String>,
) -> Result<crate::session_history::SessionTranscriptPage, String> {
    tauri::async_runtime::spawn_blocking(move || {
        workspace_transcript_page(project_id, session_id, cursor)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_workspace_session_resume_plan(
    project_id: String,
    session_id: String,
) -> Result<crate::session_history_actions::ResumePlan, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::session_history_actions::resolve(&project_id, &session_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn resume_workspace_session(
    project_id: String,
    session_id: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let plan = crate::session_history_actions::resolve(&project_id, &session_id)?;
        crate::session_history_actions::launch(&plan)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn start_workspace_session_inspection(
    project_id: String,
    session_id: Option<String>,
    query: String,
    mode: String,
    source: Option<String>,
    include_children: Option<bool>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let revision = crate::workspace_registry::Registry::load()
            .map_err(|e| e.to_string())?
            .revision();
        let mut snapshot = workspace_history_snapshot_scoped(
            project_id.clone(),
            None,
            None,
            source.clone(),
            None,
            if session_id.is_some() || mode == "files" {
                usize::MAX
            } else {
                2000
            },
            include_children.unwrap_or(false),
        )?;
        snapshot.sources.retain(|status| {
            source.as_deref().is_none_or(|id| status.source.id() == id)
                && (mode != "files"
                    || matches!(
                        status.source,
                        crate::session_history::SessionSource::ClaudeCode
                            | crate::session_history::SessionSource::Codex
                    ))
        });
        if crate::workspace_registry::Registry::load()
            .map_err(|e| e.to_string())?
            .revision()
            != revision
        {
            return Err("WORKSPACE_REGISTRY_CHANGED".into());
        }
        crate::session_history_inspect::start_scoped(
            project_id,
            snapshot,
            session_id,
            query,
            mode,
            Some(revision),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn step_workspace_session_inspection(
    project_id: String,
    token: String,
) -> Result<crate::session_history_inspect::InspectBatch, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let registry = crate::workspace_registry::Registry::load().map_err(|e| e.to_string())?;
        crate::session_history_inspect::step_scoped(
            &project_id,
            &token,
            &registry.revision(),
            |session, cursor| {
                let owner = session.project_id.clone().ok_or("SESSION_NOT_FOUND")?;
                workspace_transcript_page(owner, session.id.clone(), cursor)
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn cancel_workspace_session_inspection(
    project_id: String,
    token: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::session_history_inspect::cancel(&project_id, &token)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn scratch_workspace(root: &std::path::Path) -> Result<(String, std::path::PathBuf), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let token = format!("{:032x}", rand::random::<u128>());
    let folder = root.join(&token);
    // Never reuse an existing folder, even if it looks like a scratch project.
    std::fs::create_dir(&folder).map_err(|error| error.to_string())?;
    Ok((format!("临时对话 {}", &token[..8]), folder))
}

#[tauri::command]
pub(crate) async fn create_scratch_conversation_workspace() -> Result<serde_json::Value, String> {
    let (name, folder) = tauri::async_runtime::spawn_blocking(|| {
        scratch_workspace(&crate::store::paths::agent_home().join("conversation-workspaces"))
    })
    .await
    .map_err(|error| error.to_string())??;
    let result = upsert_workspace_project(serde_json::json!({
        "name": name, "initial_path": folder, "create_only": true
    }))
    .await;
    if result.is_err() {
        // Only the fresh, still empty directory can be removed.
        let _ = std::fs::remove_dir(&folder);
    }
    result
}

#[test]
fn scratch_conversation_directories_are_fresh_and_isolated() {
    let root =
        std::env::temp_dir().join(format!("conversation-test-{:032x}", rand::random::<u128>()));
    let (name, first) = scratch_workspace(&root).unwrap();
    std::fs::write(first.join("keep"), b"original").unwrap();
    let (other, second) = scratch_workspace(&root).unwrap();
    assert_ne!(name, other);
    assert_eq!(first.parent(), Some(root.as_path()));
    assert_eq!(second.parent(), Some(root.as_path()));
    assert_eq!(second.read_dir().unwrap().count(), 0);
    assert_eq!(std::fs::read(first.join("keep")).unwrap(), b"original");
    std::fs::remove_file(first.join("keep")).unwrap();
    std::fs::remove_dir(first).unwrap();
    std::fs::remove_dir(second).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[tauri::command]
pub(crate) async fn upsert_workspace_project(
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let initial_path = input
            .get("initial_path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let create_only = input
            .get("create_only")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let project_input: crate::workspace_registry::ProjectInput =
            serde_json::from_value(input).map_err(|error| error.to_string())?;
        let mut saved = None;
        crate::workspace_registry::Registry::update(|registry| {
            if create_only
                && project_input.id.is_empty()
                && registry.find_project(&project_input.name).is_some()
            {
                return Err("ALIAS_CONFLICT: 项目名已存在，请更换名称".into());
            }
            let project = crate::workspace_registry::upsert_project(registry, project_input)?;
            if !initial_path.is_empty() {
                crate::workspace_registry::bind_path(
                    registry,
                    crate::workspace_registry::BindInput {
                        project_ref: project.id.clone(),
                        path: initial_path,
                        ..Default::default()
                    },
                )?;
            }
            saved = Some(project);
            Ok(())
        })
        .map_err(|error| error.to_string())?;
        serde_json::to_value(saved.ok_or("项目已保存但结果丢失")?).map_err(|e| e.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn plan_workspace_subprojects(
    input: crate::workspace_registry::hierarchy::SubprojectInput,
) -> Result<crate::workspace_registry::hierarchy::SubprojectPreview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let registry = crate::workspace_registry::Registry::load().map_err(|e| e.to_string())?;
        crate::workspace_registry::hierarchy::plan(&registry, &input)
            .map(|(_, preview)| preview)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn apply_workspace_subprojects(
    input: crate::workspace_registry::hierarchy::SubprojectInput,
) -> Result<crate::workspace_registry::hierarchy::SubprojectPreview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace_registry::hierarchy::apply_at(
            &crate::workspace_registry::registry_path(),
            &input,
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn restore_workspace_subprojects(
    before_revision: String,
    expected_revision: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace_registry::hierarchy::restore_at(
            &crate::workspace_registry::registry_path(),
            &before_revision,
            &expected_revision,
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn preview_workspace_project_removal(
    input: crate::workspace_registry::removal::RemovalInput,
) -> Result<crate::workspace_registry::removal::RemovalPreview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace_registry::removal::preview(&input).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn remove_workspace_project(
    input: crate::workspace_registry::removal::RemovalInput,
) -> Result<crate::workspace_registry::removal::RemovalPreview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace_registry::removal::apply(&input).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn delete_workspace_project(
    project_id: String,
    force: Option<bool>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace_registry::Registry::update(|registry| {
            crate::workspace_registry::delete_project(registry, &project_id, force.unwrap_or(false))
        })
        .map(|_| json!({ "deleted": project_id }))
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn bind_workspace_path(
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let bind_input: crate::workspace_registry::BindInput =
            serde_json::from_value(input).map_err(|error| error.to_string())?;
        let requested = bind_input.path.clone();
        let unbind = bind_input.unbind;
        let mut bound = None;
        crate::workspace_registry::Registry::update(|registry| {
            bound = Some(crate::workspace_registry::bind_path(registry, bind_input)?);
            Ok(())
        })
        .map_err(|error| error.to_string())?;
        if unbind {
            return Ok(json!({ "unbound": requested }));
        }
        serde_json::to_value(bound.ok_or("绑定已写入但结果丢失")?).map_err(|e| e.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn list_workspace_candidates(
    status: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let registry =
            crate::workspace_registry::Registry::load().map_err(|error| error.to_string())?;
        let status = status
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(crate::workspace_registry::CANDIDATE_PENDING);
        let items: Vec<_> = registry
            .candidates
            .iter()
            .filter(|candidate| status == "all" || candidate.status == status)
            .cloned()
            .collect();
        Ok(json!({ "candidates": items, "status": status }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn accept_workspace_candidate(
    path: String,
    mode: Option<String>,
    project_ref: Option<String>,
    parent_ref: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut accepted = None;
        crate::workspace_registry::Registry::update(|registry| {
            let (project, workspace) = crate::workspace_registry::accept_candidate(
                registry,
                &path,
                mode.as_deref().unwrap_or_default(),
                project_ref.as_deref().unwrap_or_default(),
                parent_ref.as_deref().unwrap_or_default(),
            )?;
            accepted = Some((project, workspace));
            Ok(())
        })
        .map_err(|error| error.to_string())?;
        let (project, workspace) = accepted.ok_or("候选已处理但结果丢失")?;
        Ok(json!({ "project": project, "workspace": workspace }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn dismiss_workspace_candidate(path: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace_registry::Registry::update(|registry| {
            crate::workspace_registry::dismiss_candidate(registry, &path)
        })
        .map(|_| json!({ "dismissed": path }))
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn validate_workspace_registry() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let registry =
            crate::workspace_registry::Registry::load().map_err(|error| error.to_string())?;
        serde_json::to_value(crate::workspace_registry::validate_registry(&registry))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_status_keeps_listener_identity_and_reports_unknown_bindings() {
        let _env = crate::store::paths::test_env_lock();
        let home = WorkflowResumeHome::new();
        use std::fs;
        let root = std::env::temp_dir().join(format!(
            "gateway-status-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir_all(&root).unwrap();
        let mut options = Options::from_env();
        options.state_path = root.join("state.json");
        let path = root.join("ai-provider-import-bindings.json");
        fs::write(&path, b"private-broken-fixture").unwrap();
        let (running, url, port, _, _) = crate::app::inference_gateway::status();
        let snapshot = inference_gateway_status_value(&options).unwrap();
        assert_eq!(snapshot["running"], running);
        assert_eq!(snapshot["url"], url);
        assert_eq!(snapshot["port"], port);
        assert_eq!(snapshot["bindings_available"], false);
        assert!(snapshot["gateway_clients"].is_null());
        assert!(snapshot["direct_clients"].is_null());
        assert_eq!(snapshot["legacy_compatibility"]["available"], false);
        assert!(snapshot["legacy_compatibility"]["clients"].is_null());
        assert!(snapshot["legacy_compatibility"]["policy_revision"].is_null());
        assert!(snapshot["legacy_compatibility"]["bindings_revision"].is_null());
        assert!(snapshot["binding_store_error"]
            .as_str()
            .unwrap()
            .contains("binding_store"));
        assert!(!snapshot.to_string().contains("private-broken-fixture"));
        assert_eq!(fs::read(&path).unwrap(), b"private-broken-fixture");
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(&home.root).unwrap();
    }

    #[test]
    fn gateway_status_distinguishes_valid_empty_security_from_unreadable_policy() {
        let _env = crate::store::paths::test_env_lock();
        let home = WorkflowResumeHome::new();
        let mut options = Options::from_env();
        options.state_path = home.root.join("state.json");
        let status = inference_gateway_status_value(&options).unwrap();
        assert_eq!(status["legacy_compatibility"]["available"], true);
        assert_eq!(status["legacy_compatibility"]["clients"], json!([]));
        assert_eq!(status["legacy_compatibility"]["policy_revision"], "missing");
        std::fs::write(
            home.root.join("gateway.json"),
            b"private-invalid-policy-fixture",
        )
        .unwrap();
        let status = inference_gateway_status_value(&options).unwrap();
        assert_eq!(status["legacy_compatibility"]["available"], false);
        assert!(status["legacy_compatibility"]["clients"].is_null());
        assert!(!status
            .to_string()
            .contains("private-invalid-policy-fixture"));
        std::fs::remove_dir_all(&home.root).unwrap();
    }

    #[test]
    fn workflow_snapshot_keeps_original_executor_observations_separate_from_event_evidence() {
        let _lock = crate::store::paths::test_env_lock();
        let _home = WorkflowResumeHome::new();
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        let run: crate::agent_core_contracts::LocalRun = serde_json::from_value(json!({
            "schema_version":crate::agent_core_contracts::LOCAL_RUN_SCHEMA_VERSION,
            "run_id":"observation-snapshot", "interaction_id":"missing-interaction", "source":"workflow", "transport":"local",
            "status":"succeeded", "runtime_provider":"acp.custom", "current_step_id":"STEP",
            "steps":[{"step_id":"STEP","title":"ACP","status":"succeeded","runtime_provider":"acp.custom","attempt":1}],
            "created_at":"2026-11-26T00:00:00Z","updated_at":"2026-11-26T00:00:00Z"
        })).unwrap();
        ledger.save_run(&run).unwrap();
        ledger.append_event(&crate::agent_core_contracts::RuntimeEvent {
            schema_version: crate::agent_core_contracts::RUNTIME_EVENT_SCHEMA_VERSION.into(),
            event_id: "synthetic-executor-claim".into(), run_id: run.run_id.clone(), step_id: "STEP".into(),
            capability_id: String::new(), sequence: 1, occurred_at: run.updated_at.clone(), provider: "acp.custom".into(),
            event_type: crate::agent_core_contracts::RuntimeEventType::ToolCompleted,
            payload: json!({"evidence":{"step_executors":{"STEP":{"state":"bound","claimed_instance":"untrusted-event"}}}}),
        }).unwrap();
        let snapshot = workflow_run_snapshot(&run.run_id).unwrap();
        assert_eq!(
            snapshot["step_executors"],
            json!({"STEP":{"state":"unbound"}})
        );
        assert!(snapshot["step_evidence"]["STEP"]
            .to_string()
            .contains("untrusted-event"));
        assert_eq!(snapshot["run"], serde_json::to_value(&run).unwrap());
        assert_eq!(ledger.list_events(&run.run_id).unwrap().len(), 1);
    }

    struct WorkflowResumeHome {
        root: PathBuf,
        previous: Option<std::ffi::OsString>,
    }

    impl WorkflowResumeHome {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("workflow-resume-owner-{}", rand::random::<u64>()));
            std::fs::create_dir_all(&root).unwrap();
            let previous = std::env::var_os("HIMIND_AGENT_HOME");
            std::env::set_var("HIMIND_AGENT_HOME", &root);
            Self { root, previous }
        }

        fn gateway(&self) -> CapabilityGateway {
            let mut options = Options::from_env();
            options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())))
        }
    }

    impl Drop for WorkflowResumeHome {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                None => std::env::remove_var("HIMIND_AGENT_HOME"),
            }
        }
    }

    fn workflow_resume_package(id: &str) -> crate::workflow::WorkflowPackage {
        serde_json::from_value(json!({
            "schema_version":"workflow_package.v1", "id":id, "version":"1.0.0",
            "name":"Resume owner fixture", "min_agent_version":"0.3.0",
            "capabilities":["system.health"],
            "steps":[{"id":"HEALTH", "title":"Health", "kind":"capability",
                "capability_id":"system.health", "execution_mode":"sync", "risk_level":"read_only"}],
            "ui":{"mode":"standard"}
        })).unwrap()
    }

    fn install_workflow_resume_package(
        root: &Path,
        package: &crate::workflow::WorkflowPackage,
    ) -> crate::workflow::WorkflowPackage {
        let source = root.join(&package.id);
        std::fs::create_dir(&source).unwrap();
        std::fs::write(
            source.join("workflow.json"),
            serde_json::to_vec(package).unwrap(),
        )
        .unwrap();
        crate::workflow::WorkflowStore::open_default()
            .unwrap()
            .install_from_directory(&source)
            .unwrap()
            .package
    }

    #[test]
    fn workflow_launch_recovers_lost_receipt_through_capability_gateway() {
        let _lock = crate::store::paths::test_env_lock();
        let env = WorkflowResumeHome::new();
        let mut fixture = workflow_resume_package("com.example.workflow-launch-test");
        fixture.steps[0].capability_id = "schedule.list".into();
        fixture.capabilities = vec!["schedule.list".into()];
        let package = install_workflow_resume_package(&env.root, &fixture);
        let gateway = env.gateway();
        let launch = json!({
            "workflow_id": package.id,
            "request_id": "launch-receipt-fixture",
            "input": {}
        });
        let caller = || {
            InvocationContext::new(
                crate::capability::types::InvocationSource::Mcp,
                "ai-client:fixture",
            )
        };
        // Emulate shutdown after committing the launch and before spawning its
        // worker. The first gateway request must pick up that existing record.
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        let (identity, fingerprint) = workflow_launch_identity(
            &caller(),
            "launch-receipt-fixture",
            &package.id,
            &launch["input"],
        )
        .unwrap();
        let admitted = crate::workflow::WorkflowRunner::with_ledger(ledger.clone())
            .start_recorded(
                "local-agent",
                &package,
                &identity,
                &launch["input"],
                "",
                &fingerprint,
            )
            .unwrap();
        assert!(admitted.has_unstarted_workflow_launch());

        let first = gateway
            .invoke(&caller(), "workflow.run.start", launch.clone())
            .unwrap();
        let run_id = first["run"]["run_id"].as_str().unwrap().to_owned();
        assert_eq!(run_id, admitted.run_id);
        assert!(first["dispatch_error"].is_null(), "{first}");
        drop(first);

        // The client reconnects with a new transport request and retries while
        // the original worker may still be running.
        let gateway = env.gateway();
        let replay = gateway
            .invoke(&caller(), "workflow.run.start", launch.clone())
            .unwrap();
        assert_eq!(replay["request_id"], launch["request_id"]);
        assert_eq!(replay["run"]["run_id"], run_id);
        assert!(replay["dispatch_error"].is_null(), "{replay}");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let run = ledger.get_run(&run_id).unwrap().unwrap();
            if run.status.is_terminal() {
                assert_eq!(
                    run.status,
                    crate::agent_core_contracts::LocalRunStatus::Succeeded,
                    "{run:?}"
                );
                break;
            }
            assert!(Instant::now() < deadline, "{run:?}");
            thread::sleep(Duration::from_millis(10));
        }
        let terminal = gateway
            .invoke(&caller(), "workflow.run.start", launch.clone())
            .unwrap();
        assert_eq!(terminal["run"]["status"], "succeeded");
        let snapshot = gateway
            .invoke(&caller(), "workflow.run.get", json!({"run_id":run_id}))
            .unwrap();
        assert_eq!(snapshot["run"]["run_id"], run_id);
        let summary = gateway
            .invoke(
                &caller(),
                "workflow.run.get",
                json!({"run_id":run_id, "summary_only":true}),
            )
            .unwrap();
        assert_eq!(summary, json!({"run":snapshot["run"]}));
        assert_eq!(
            snapshot["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["event_type"] == "tool_started")
                .count(),
            1
        );
        let mut changed = launch;
        changed["input"] = json!({"workspace_root": "unreviewed"});
        let failure = gateway
            .invoke(&caller(), "workflow.run.start", changed)
            .unwrap_err();
        assert!(
            failure
                .to_string()
                .contains("WORKFLOW_LAUNCH_REQUEST_CONFLICT"),
            "{failure}"
        );
        assert_eq!(
            ledger
                .list_runs(20)
                .unwrap()
                .iter()
                .filter(|run| {
                    run.source == crate::agent_core_contracts::InteractionSource::Workflow
                })
                .count(),
            1
        );

        let fresh_launch = json!({
            "workflow_id": package.id,
            "request_id": "launch-fresh-fixture",
            "input": {}
        });
        let fresh = gateway
            .invoke(&caller(), "workflow.run.start", fresh_launch)
            .unwrap();
        assert_eq!(fresh["accepted"], true);
        assert!(fresh["dispatch_error"].is_null(), "{fresh}");
        let fresh_id = fresh["run"]["run_id"].as_str().unwrap();
        assert_ne!(fresh_id, run_id);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let run = ledger.get_run(fresh_id).unwrap().unwrap();
            if run.status.is_terminal() {
                assert_eq!(
                    run.status,
                    crate::agent_core_contracts::LocalRunStatus::Succeeded
                );
                break;
            }
            assert!(Instant::now() < deadline, "{run:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn assert_workflow_resume_rejected(
        gateway: &CapabilityGateway,
        ledger: &crate::store::local_runs::LocalRunLedger,
        run: &crate::agent_core_contracts::LocalRun,
    ) {
        let before_run = serde_json::to_value(ledger.get_run(&run.run_id).unwrap()).unwrap();
        let before_events = serde_json::to_value(ledger.list_events(&run.run_id).unwrap()).unwrap();
        let before_interaction =
            serde_json::to_value(ledger.get_interaction(&run.interaction_id).unwrap()).unwrap();
        for feedback in [None, Some("change scope and continue")] {
            for scheduled in [false, true] {
                let result = if scheduled {
                    schedule_resume_workflow_with_gateway(gateway.clone(), &run.run_id, feedback)
                } else {
                    resume_workflow_with_gateway(gateway.clone(), &run.run_id, feedback)
                };
                let error = result.unwrap_err().to_string();
                assert!(error.contains("Mission-owned LocalRun"), "{error}");
                assert!(
                    error.contains("mission.control") && error.contains("mission.feedback.submit"),
                    "{error}"
                );
            }
        }
        assert_eq!(
            serde_json::to_value(ledger.get_run(&run.run_id).unwrap()).unwrap(),
            before_run
        );
        assert_eq!(
            serde_json::to_value(ledger.list_events(&run.run_id).unwrap()).unwrap(),
            before_events
        );
        assert_eq!(
            serde_json::to_value(ledger.get_interaction(&run.interaction_id).unwrap()).unwrap(),
            before_interaction
        );
    }

    #[test]
    fn workflow_resume_rejects_mission_packages_even_without_current_claims() {
        let _lock = crate::store::paths::test_env_lock();
        let env = WorkflowResumeHome::new();
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        let runner = crate::workflow::WorkflowRunner::with_ledger(ledger.clone());
        let gateway = env.gateway();
        // Opaque request ids and missing business input cannot turn a host
        // implementation or saved verifier into an ordinary Workflow run.
        for (index, id) in [
            "com.himind.mission.fixture",
            "com.himind.mission.verify.fixture",
        ]
        .iter()
        .enumerate()
        {
            // Install an executable package: rejection cannot be attributed to
            // missing package metadata or an unavailable Runtime provider.
            let package = install_workflow_resume_package(&env.root, &workflow_resume_package(id));
            let input = if index == 0 {
                json!({"mission_id":"fixture", "task_id":"work"})
            } else {
                json!({})
            };
            let run = runner
                .start("local-agent", &package, &format!("opaque-{index}"), &input)
                .unwrap();
            let paused = runner.pause(run).unwrap();
            assert_workflow_resume_rejected(&gateway, &ledger, &paused);
            // The safe user-pause operation only requeues. Generic execution
            // must still be rejected afterwards, which reproduces the bypass.
            let queued = resume_paused_workflow_run(paused.run_id.clone()).unwrap();
            assert_eq!(queued["status"], "queued");
            let run = ledger.get_run(&paused.run_id).unwrap().unwrap();
            assert_workflow_resume_rejected(&gateway, &ledger, &run);
            let canceled = runner.cancel(run, "fixture canceled").unwrap();
            assert_workflow_resume_rejected(&gateway, &ledger, &canceled);
        }
        assert!(!env.root.join("mission-runs.sqlite3").exists());
    }

    #[test]
    fn workflow_resume_rejects_exact_mission_bindings_with_legacy_package_identity() {
        let _lock = crate::store::paths::test_env_lock();
        let env = WorkflowResumeHome::new();
        let store = crate::mission::MissionStore::open_default().unwrap();
        let created = store
            .create(
                &serde_json::from_value(json!({"title":"Resume owner",
            "workspace":{"root":env.root, "read_scope":["."], "write_scope":[]}}))
                .unwrap(),
            )
            .unwrap();
        let proposal = serde_json::from_value(json!({"summary":"Read-only task", "tasks":[{
            "id":"work", "title":"Inspect", "read_paths":["."], "write_paths":[],
            "acceptance_criteria":["evidence"], "required_checks":["node --test"],
            "execution":{"executor":"himind.builtin", "role_id":"reviewer"}}],
            "required_acceptance":[], "budget":{"max_rounds":8, "max_minutes":10, "max_repair_attempts":2}})).unwrap();
        let planned = store.propose_plan(&created.mission_id, &proposal).unwrap();
        let mission = store
            .confirm_plan(
                &created.mission_id,
                &planned.plan_sha256,
                &["work".into()],
                &[],
                &[],
                &[],
                "fixture",
            )
            .unwrap();
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        let runner = crate::workflow::WorkflowRunner::with_ledger(ledger.clone());
        let package = workflow_resume_package("com.example.legacy-worker");
        let gateway = env.gateway();
        let implementation = runner
            .start("local-agent", &package, "opaque-implementation", &json!({}))
            .unwrap();
        store
            .begin_task_attempt(&mission.mission_id, "work", &implementation.run_id)
            .unwrap();
        let before = store.snapshot(&mission.mission_id, 0).unwrap();
        assert_workflow_resume_rejected(&gateway, &ledger, &implementation);
        assert_eq!(store.snapshot(&mission.mission_id, 0).unwrap(), before);
        assert_eq!(
            store.attempt_workspace(&implementation.run_id).unwrap(),
            Some(mission.workspace.root.clone())
        );
        store
            .await_task_verification(
                &mission.mission_id,
                "work",
                &implementation.run_id,
                "fixture",
            )
            .unwrap();
        let verifier = runner
            .start("local-agent", &package, "opaque-verifier", &json!({}))
            .unwrap();
        store
            .begin_verification_attempt(&mission.mission_id, "work", &verifier.run_id)
            .unwrap();
        let before = store.snapshot(&mission.mission_id, 0).unwrap();
        assert_workflow_resume_rejected(&gateway, &ledger, &verifier);
        assert_eq!(store.snapshot(&mission.mission_id, 0).unwrap(), before);
        assert_eq!(
            store.attempt_workspace(&implementation.run_id).unwrap(),
            Some(mission.workspace.root.clone())
        );

        // A real Mission id in unrelated business data is insufficient to
        // reserve this run. Preserve ordinary Workflow recovery semantics.
        let ordinary = runner
            .start(
                "local-agent",
                &package,
                "unrelated",
                &json!({
            "mission_id":mission.mission_id, "task_id":"work"}),
            )
            .unwrap();
        assert!(workflow_resume_interaction(&ledger, &ordinary).is_ok());
    }

    #[test]
    fn workflow_resume_preserves_ordinary_execution_and_loop_feedback() {
        let _lock = crate::store::paths::test_env_lock();
        let env = WorkflowResumeHome::new();
        let mut package = workflow_resume_package("com.example.resume-test");
        // Its explicit empty properties also filter the workflow_context that
        // preflight/runner inject even when the business input is empty.
        let mut body = package.steps[0].clone();
        body.capability_id = "schedule.list".into();
        package.capabilities = vec![body.capability_id.clone()];
        package.steps = serde_json::from_value(json!([{
            "id":"REVIEW", "title":"Review loop", "kind":"loop", "risk_level":"read_only",
            "execution_mode":"long_running", "loop":{"max_iterations":2, "pause_for_feedback":true,
                "exit_when":{"operator":"equals", "path":"loops.REVIEW.iteration", "value":2},
                "steps":[body]}
        }]))
        .unwrap();
        let package = install_workflow_resume_package(&env.root, &package);
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().unwrap();
        let runner = crate::workflow::WorkflowRunner::with_ledger(ledger.clone());
        let input = json!({});
        let run = runner
            .start("local-agent", &package, "ordinary-loop", &input)
            .unwrap();
        let gateway = env.gateway();
        let waiting = resume_workflow_with_gateway(gateway.clone(), &run.run_id, None).unwrap();
        assert_eq!(waiting["run"]["status"], "waiting");
        let result =
            resume_workflow_with_gateway(gateway, &run.run_id, Some("continue ordinary loop"))
                .unwrap();
        assert_eq!(result["run"]["status"], "succeeded");
        assert!(ledger
            .list_events(&run.run_id)
            .unwrap()
            .iter()
            .any(|event| event.event_type
                == crate::agent_core_contracts::RuntimeEventType::QuestionResolved
                && event.payload["feedback"] == "continue ordinary loop"));
        assert!(!env.root.join("mission-runs.sqlite3").exists());
    }

    #[test]
    fn run_status_keys_stay_in_one_vocabulary() {
        use crate::agent_core_contracts::LocalRunStatus as S;
        // 与 local_activity 的词表一致：两个接口对同一条运行不能各说一套。
        assert_eq!(run_status_key(&S::Queued), "queued");
        assert_eq!(run_status_key(&S::Running), "running");
        assert_eq!(run_status_key(&S::Waiting), "waiting");
        assert_eq!(run_status_key(&S::Succeeded), "succeeded");
        assert_eq!(run_status_key(&S::Failed), "failed");
        assert_eq!(run_status_key(&S::Canceled), "canceled");
    }

    #[test]
    fn since_accepts_unix_seconds_and_iso_time() {
        // 两种写法在真实调用里都出现过：CLI 传秒，客户端传 ISO。
        assert_eq!(parse_since("1794000000"), 1_794_000_000);
        assert_eq!(parse_since(""), 0);
        assert!(parse_since("2026-11-07T00:00:00Z") > 1_700_000_000);
        // 无法解析时退回 0（不过滤），而不是把整个列表清空。
        assert_eq!(parse_since("not-a-time"), 0);
    }

    use super::{
        dedupe_workflow_catalog, extension_activation_receipts_for_profile,
        validate_credential_fields, workflow_canvas_package_summary,
    };
    use crate::api::distribution::WorkflowCatalogItem;
    use serde_json::json;

    #[test]
    fn workflow_canvas_projection_exposes_only_read_only_package_metadata() {
        let package: crate::workflow::WorkflowPackage = serde_json::from_value(json!({
            "schema_version": "workflow_package.v1",
            "id": "com.himind.workflow.video-test",
            "version": "1.2.3",
            "name": "视频制作",
            "description": "测试工作流",
            "min_agent_version": "0.3.0",
            "capabilities": ["media.workbench.creative.get", "media.workbench.render"],
            "steps": [{
                "id": "assemble",
                "title": "合成成片",
                "kind": "capability",
                "capability_id": "media.workbench.render",
                "execution_mode": "automatic",
                "risk_level": "local_write",
                "approval_required": true,
                "depends_on": ["storyboard"]
            }],
            "ui": {"mode": "compact"}
        }))
        .expect("workflow package fixture should deserialize");

        let summary = workflow_canvas_package_summary(&package, true, "sha256-test");
        assert_eq!(summary["workflow_id"], "com.himind.workflow.video-test");
        assert_eq!(summary["version"], "1.2.3");
        assert_eq!(summary["enabled"], true);
        assert_eq!(summary["package_digest"], "sha256-test");
        assert_eq!(summary["capabilities"][1], "media.workbench.render");
        assert_eq!(summary["steps"][0]["depends_on"][0], "storyboard");
        assert!(summary["steps"][0].get("input").is_none());
        assert!(summary["steps"][0].get("runtime").is_none());
    }

    fn activation_receipt(
        profile: &str,
        status: crate::app::extension_activation::ActivationStatus,
        updated_at: &str,
    ) -> crate::app::extension_activation::ActivationReceipt {
        crate::app::extension_activation::ActivationReceipt {
            schema_version: crate::app::extension_activation::EXTENSION_ACTIVATION_SCHEMA_VERSION
                .to_string(),
            kind: crate::app::extension_activation::ActivationKind::Plugin,
            extension_id: format!("com.example.{profile}.{updated_at}"),
            version: "1.0.0".to_string(),
            candidate_sha256: "a".repeat(64),
            project_id: format!("plugin:{profile}"),
            workspace_key: "f:/work/project".to_string(),
            target: crate::app::extension_activation::ActivationTarget::workspace(
                profile,
                "f:/work/project",
                &[],
            )
            .unwrap(),
            status,
            previous_sha256: None,
            surfaces: vec![crate::app::extension_activation::ActivationSurface::visible("runtime")],
            activated_at: updated_at.to_string(),
            updated_at: updated_at.to_string(),
        }
    }

    #[test]
    fn activation_list_is_limited_to_the_current_profile() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("himind-activation-list-{nonce}"));
        let store =
            crate::app::extension_activation::ActivationStore::new(root.join("activations.json"));
        use crate::app::extension_activation::ActivationStatus;
        for item in [
            activation_receipt("development", ActivationStatus::Active, "3"),
            activation_receipt("development", ActivationStatus::Partial, "2"),
            activation_receipt("production", ActivationStatus::Active, "1"),
            activation_receipt("development", ActivationStatus::Failed, "4"),
        ] {
            store.record(&item).unwrap();
        }
        let receipts = extension_activation_receipts_for_profile(&store, "development").unwrap();
        assert_eq!(receipts.len(), 2);
        assert!(receipts
            .iter()
            .all(|item| item.target.profile == "development"));
        assert_eq!(receipts[0].updated_at, "3");
        assert_eq!(receipts[1].updated_at, "2");
        let _ = std::fs::remove_dir_all(root);
    }

    fn catalog_item(
        workflow_id: &str,
        name: &str,
        description: &str,
        author_name: &str,
        categories: &[&str],
        capability_ids: &[&str],
    ) -> WorkflowCatalogItem {
        WorkflowCatalogItem {
            icon: None,
            workflow_id: workflow_id.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            author_name: author_name.to_string(),
            categories: categories.iter().map(|value| value.to_string()).collect(),
            version: "1.0.0".to_string(),
            release_notes: String::new(),
            published_at: String::new(),
            min_agent_version: "0.3.0".to_string(),
            capability_ids: capability_ids
                .iter()
                .map(|value| value.to_string())
                .collect(),
            channel: "stable".to_string(),
            artifact_id: String::new(),
            file_name: "test.hmwf".to_string(),
            file_size: 0,
            sha256: String::new(),
            signature: String::new(),
            signature_key_id: String::new(),
            signature_algorithm: String::new(),
            download_url: String::new(),
            source: "organization".to_string(),
            assignment: "optional".to_string(),
            management: "user_managed".to_string(),
            install_mode: "prompt".to_string(),
            organization_reason: String::new(),
            managed: false,
            allow_disable: true,
            allow_uninstall: true,
            extension_lock: None,
        }
    }

    #[test]
    fn workflow_catalog_search_matches_name_author_and_capability() {
        let items = vec![
            catalog_item(
                "com.himind.workflow.wechat",
                "微信小程序开发闭环",
                "从需求到体验版",
                "马宝全",
                &["engineering"],
                &["wechat.miniprogram.build"],
            ),
            catalog_item(
                "com.himind.workflow.contract",
                "合同评审",
                "法务流程",
                "李四",
                &["legal"],
                &["document.inspect"],
            ),
        ];
        assert_eq!(
            super::filter_workflow_catalog(items.clone(), "wechat.miniprogram.build", "").len(),
            1
        );
        assert_eq!(
            super::filter_workflow_catalog(items.clone(), "马宝全", "").len(),
            1
        );
        assert_eq!(
            super::filter_workflow_catalog(items.clone(), "", "legal").len(),
            1
        );
        assert_eq!(
            super::filter_workflow_catalog(items.clone(), "体验版", "").len(),
            1
        );
        assert_eq!(
            super::filter_workflow_catalog(items.clone(), "", "all").len(),
            2
        );
        assert_eq!(
            super::filter_workflow_catalog(items, "missing", "").len(),
            0
        );
    }

    #[test]
    fn workflow_catalog_keeps_distinct_source_and_artifact_candidates() {
        let mut local = catalog_item("com.himind.workflow.same", "同一工作流", "", "", &[], &[]);
        local.source = "local:workspace-a".to_string();
        local.sha256 = "a".repeat(64);
        let mut github = local.clone();
        github.source = "github:release-a".to_string();
        let mut dashboard = local.clone();
        dashboard.source = "organization".to_string();
        dashboard.artifact_id = "artifact-1".to_string();
        let duplicate = dashboard.clone();
        let mut candidates = vec![local, github, dashboard, duplicate];

        dedupe_workflow_catalog(&mut candidates);

        assert_eq!(candidates.len(), 3);
        assert!(candidates
            .iter()
            .any(|item| item.source.starts_with("local:")));
        assert!(candidates
            .iter()
            .any(|item| item.source.starts_with("github:")));
        assert!(candidates
            .iter()
            .any(|item| item.artifact_id == "artifact-1"));
    }

    /// 计划面是"加法"：老界面依赖的原字段必须原样保留，计划只能作为附加字段出现，
    /// 否则加了统一计划就会把既有页面读的字段挤掉。
    #[test]
    fn operation_plan_is_attached_without_dropping_legacy_fields() {
        #[derive(serde::Serialize)]
        struct LegacyPreview {
            ready: bool,
            targets: Vec<String>,
        }

        let preview = serde_json::json!({
            "kind": "plugin",
            "id": "com.example.tools",
            "name": "示例插件",
            "version": "1.2.0",
            "targets": ["github", "workbench"],
            "github": {
                "repository": "example/tools",
                "tag": "v1.2.0",
                "asset_name": "tools.hmpkg",
                "manifest_name": "tools.json",
                "size_bytes": 1024,
                "sha256": "a".repeat(64),
                "authorized": true,
                "can_push": true
            },
            "workbench": {
                "catalog_id": "catalog-1",
                "channel": "stable",
                "distribution_id": ""
            }
        });
        let plan = crate::app::operation_plan::distribution_publish(&preview);
        let legacy = LegacyPreview {
            ready: true,
            targets: vec!["github".to_string()],
        };

        let payload = super::with_operation_plan(&legacy, &plan).expect("统一计划载荷");
        assert_eq!(payload["ready"], serde_json::Value::Bool(true));
        assert_eq!(payload["targets"][0], "github");

        let attached = &payload["plan"];
        assert_eq!(
            attached["schema_version"],
            crate::app::operation_plan::PLAN_SCHEMA_VERSION
        );
        assert_eq!(attached["operation"], "publish");
        assert_eq!(attached["capability"], "plugin");
        assert_eq!(attached["item"]["name"], "示例插件");
        // 落点是执行面的同一份规则：GitHub 是发布制品，工作台是提交审核。
        assert_eq!(attached["targets"][0]["strategy"], "release");
        assert_eq!(attached["targets"][1]["strategy"], "submit");
        assert_eq!(attached["ready"], serde_json::Value::Bool(true));
    }
    #[test]
    fn plugin_credential_save_rejects_fields_not_declared_by_manifest() {
        use crate::capability::plugin::{PluginCredentialField, PluginCredentialRequest};
        use std::collections::BTreeMap;
        let request = PluginCredentialRequest {
            id: "demo.account".to_string(),
            label: "Demo".to_string(),
            kind: "userpass".to_string(),
            fields: vec![
                PluginCredentialField {
                    key: "username".to_string(),
                    label: "账号".to_string(),
                    field_type: "text".to_string(),
                    secret: false,
                    required: true,
                    placeholder: String::new(),
                    help: String::new(),
                },
                PluginCredentialField {
                    key: "password".to_string(),
                    label: "密码".to_string(),
                    field_type: "password".to_string(),
                    secret: true,
                    required: true,
                    placeholder: String::new(),
                    help: String::new(),
                },
            ],
            required: true,
            description: String::new(),
            docs_url: String::new(),
            verify_capability: String::new(),
            broker_capabilities: Vec::new(),
            secure_import: None,
            workspace_binding: None,
        };
        let existing = crate::store::plugin_credentials::PluginCredentialStatus {
            id: request.id.clone(),
            configured: false,
            configured_fields: Vec::new(),
            public_fields: BTreeMap::new(),
            descriptor_current: true,
            updated_at: String::new(),
        };
        let mut public = BTreeMap::new();
        public.insert("username".to_string(), "alice".to_string());
        let mut secret = BTreeMap::new();
        secret.insert("password".to_string(), "secret".to_string());
        assert!(validate_credential_fields(&request, &public, &secret, &existing).is_ok());

        let mut undeclared = secret.clone();
        undeclared.insert("other".to_string(), "value".to_string());
        assert!(validate_credential_fields(&request, &public, &undeclared, &existing).is_err());

        let mut missing = public.clone();
        missing.remove("username");
        assert!(validate_credential_fields(&request, &missing, &secret, &existing).is_err());
    }
}

#[tauri::command]
pub(crate) async fn workbench_submission_request(
    operation: String,
    params: Vec<(String, String)>,
    payload: Option<serde_json::Value>,
    submission_id: Option<String>,
    state: State<'_, AgentState>,
) -> Result<serde_json::Value, String> {
    require_dashboard(&state)?;
    let options = state.options.clone();
    let agent_id = local_worker_snapshot(&state.worker_status)
        .get("dashboard_agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    tauri::async_runtime::spawn_blocking(move || {
        crate::api::distribution::workbench_submission_request(
            &options,
            &agent_id,
            &operation,
            &params,
            payload.as_ref(),
            submission_id.as_deref(),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}
