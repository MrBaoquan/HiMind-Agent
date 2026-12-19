use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::Duration,
};
use tauri::http::{Request, Response, StatusCode};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, PhysicalPosition, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};

use crate::app::builtin_ai_proxy::BuiltinAiProxyControl;
use crate::app::commands::AgentState;
use crate::approval::manager::ApprovalManager;
use crate::store::types::LocalWorkerStatus;
use crate::Options;

#[path = "git_workspaces.rs"]
mod git_workspaces;
#[path = "managed_sessions.rs"]
mod managed_sessions;
#[path = "work_catalog.rs"]
mod work_catalog;
#[cfg(windows)]
pub(crate) mod workspace_browser_native;
#[cfg(windows)]
mod workspace_terminal;

/// WebView2 页面加载阶段。静态配置窗口由 Tauri 在 setup 之前创建，创建失败时
/// 旧版本只有一个永远存在的 `WebviewWindow` 句柄，既没有错误也没有页面事件。
/// 显式创建主窗口后用这个状态驱动启动看门狗，才能把「窗口对象存在」和「页面
/// 真的开始渲染」区分开，并在没有页面事件时切换到隔离的数据目录重试。
static MAIN_PAGE_STATE: OnceLock<Arc<AtomicU8>> = OnceLock::new();

/// TrayIcon 本身是 Tauri resource，但显式持有一个 clone 可以避免资源生命周期
/// 依赖局部变量和运行时 resource table 的实现细节；同时让诊断能够记录“托盘已
/// 创建”这个启动阶段事实。
static TRAY_ICON_HANDLE: OnceLock<Mutex<Option<tauri::tray::TrayIcon<tauri::Wry>>>> =
    OnceLock::new();

const MAIN_WINDOW_MIN_WIDTH: f64 = 360.0;
const MAIN_WINDOW_MIN_HEIGHT: f64 = 680.0;
const APPROVAL_POPUP_SIZE: tauri::LogicalSize<f64> = tauri::LogicalSize::new(390.0, 280.0);
const APPROVAL_POPUP_MARGIN: f64 = 18.0;

pub(crate) fn run_tauri_app(options: Options) -> Result<(), Box<dyn std::error::Error>> {
    let port = options.local_port;
    // Repair legacy Low-integrity data before Tauri asks WebView2 to open its
    // profile. The repair is targeted and best-effort; a user must still get
    // the normal local service and an actionable diagnostics log if it fails.
    for message in crate::app::diagnostics::repair_startup_storage(port) {
        crate::app::crash::record_event("warn", &message);
    }
    // WebView2 的用户数据目录是进程级独占的：开发实例（或并行实例）跟正在
    // 运行的生产实例共用一个目录时，后启动的进程会静默建不出主窗口，只剩
    // 托盘图标。必须在 Tauri 创建任何 WebView 之前把目录按 profile 定下来。
    let webview_data_dir = crate::store::paths::apply_webview_user_data_dir(port);
    println!("webview user data dir: {}", webview_data_dir.display());
    let main_page_state = Arc::new(AtomicU8::new(0));
    let _ = MAIN_PAGE_STATE.set(Arc::clone(&main_page_state));
    let provider = crate::app::control_plane_provider::status(&options);
    // Record the launch context before anything can fail to build. A blank or
    // missing main window has no other trace - WebView2 creation failure is
    // silent on Windows - so this line is what lets a support case tell "never
    // started" apart from "started but rendered nothing".
    crate::app::crash::record_event(
        "info",
        &format!(
            "界面启动：version={} profile={} port={} mode={} provider={} webview_user_data_dir={}",
            crate::VERSION,
            crate::store::paths::profile_name(),
            port,
            if options.mode().dashboard_enabled() {
                "connected"
            } else {
                "independent"
            },
            provider.state,
            webview_data_dir.display()
        ),
    );
    let initial_plugin_view = options.plugin_view_launch();
    let initial_open_target = options.protocol_open_target();

    let worker_status = Arc::new(Mutex::new(LocalWorkerStatus {
        dashboard_worker_online: false,
        dashboard_agent_id: String::new(),
        dashboard_worker_error: if provider.available {
            "正在连接 Dashboard 任务 Worker".to_string()
        } else {
            String::new()
        },
        dashboard_worker_state: if provider.available {
            "connecting".to_string()
        } else {
            "not_applicable".to_string()
        },
        dashboard_worker_reason_code: if provider.available {
            "connected_agent_app_starting".to_string()
        } else {
            provider.reason.clone()
        },
        worker_transport: "local_http".to_string(),
        local_service_online: false,
        local_service_error: String::new(),
        distribution_update_available: false,
        distribution_update_version: String::new(),
        distribution_update_url: String::new(),
        distribution_update_sha256: String::new(),
        distribution_update_signature: String::new(),
        distribution_update_signature_key_id: String::new(),
        distribution_update_signature_algorithm: String::new(),
    }));
    let approval_manager = ApprovalManager::global();
    let capability_gateway =
        crate::capability::service::CapabilityGateway::new_with_approval_manager(
            options.clone(),
            Arc::clone(&worker_status),
            Arc::clone(&approval_manager),
        );
    let service_options = options.clone();
    let service_worker_status = Arc::clone(&worker_status);
    let service_approval_manager = Arc::clone(&approval_manager);

    let state = AgentState {
        worker_status,
        approval_manager,
        capability_gateway,
        port,
        state_path: options.state_path.clone(),
        options: options.clone(),
        dashboard_authorization: Arc::new(Mutex::new(
            crate::app::identity::DashboardAuthorizationFlow::default(),
        )),
    };
    let popup_approval_manager = Arc::clone(&state.approval_manager);

    // 本机推理网关（ADR 0113）：进程级单例，绑定在每次请求时解析，
    // 因此客户端切换注入模式后无需重启网关。
    match crate::app::ai_provider_import::start_registered_gateway(&options, false) {
        Ok(()) => println!(
            "inference gateway listening on {}",
            crate::app::inference_gateway::url().unwrap_or_default()
        ),
        Err(error) => eprintln!("本机推理网关未启动：{error}"),
    }

    // ADR 0122 §5：启动时做一次只读漂移检查——只刷新簿记状态，不改任何客户端文件。
    // 放在网关启动之后：漂移判定要读绑定簿记，而绑定簿记与网关是否在跑无关，但
    // 让「网关先就绪」保证用户打开界面时看到的状态与网关事实一致。
    if let Ok(result) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::app::ai_provider_import::refresh_all_binding_sync_states(&options)
    })) {
        match result {
            Ok(refreshed) if !refreshed.is_empty() => {
                println!("AI 客户端状态已刷新：{}", refreshed.join(", "))
            }
            Err(error) => eprintln!("AI 客户端状态刷新失败：{error}"),
            _ => {}
        }
    }

    let builder = tauri::Builder::default()
        .plugin(super::conversation_worker::plugin(
            state.capability_gateway.clone(),
        ))
        .plugin(super::personal_im::plugin(state.capability_gateway.clone()));
    // 单实例键 = identifier + profile（见 app::single_instance）：生产 profile 与
    // 历史键逐字一致，其它 profile 各占一个键，开发实例与已安装产品互不顶替。
    // HIMIND_AGENT_ALLOW_PARALLEL_INSTANCE=1 只留给并行验证脚本，跳过守卫。
    let builder = if std::env::var("HIMIND_AGENT_ALLOW_PARALLEL_INSTANCE").as_deref() == Ok("1") {
        builder
    } else {
        builder.plugin(crate::app::single_instance::init(|app, args, _cwd| {
            if let Some(launch) = crate::parse_plugin_view_launch(&args) {
                let app = app.clone();
                let _ = thread::Builder::new()
                    .name("himind-plugin-view-open".to_string())
                    .spawn(move || {
                        let result = open_plugin_view(&app, &launch.plugin_id, &launch.view_id);
                        if let Some(state) = app.try_state::<AgentState>() {
                            match result {
                                Ok(()) => state.approval_manager.add_log(
                                    "info",
                                    &format!(
                                        "已打开插件窗口: {}/{}",
                                        launch.plugin_id, launch.view_id
                                    ),
                                ),
                                Err(error) => state.approval_manager.add_log(
                                    "error",
                                    &format!(
                                        "打开插件窗口失败: {}/{}: {error}",
                                        launch.plugin_id, launch.view_id
                                    ),
                                ),
                            }
                        }
                    });
            } else if let Some(target) = crate::parse_protocol_open(&args) {
                open_agent_open_target(app, target);
            } else if !args.iter().any(|argument| argument == "--protocol-url") {
                crate::app::crash::record_event("info", "单实例唤起请求：显示主窗口");
                show_main_window(app);
            }
        }))
    };
    let builder = builder
        .register_uri_scheme_protocol("extension-icon", |_ctx, request| {
            extension_icon_response(request)
        })
        .register_uri_scheme_protocol("plugin-ui", |_ctx, request| plugin_ui_response(request))
        // The embedded UI is served from the binary, so a bundle that did not
        // make it in, or an asset the page cannot resolve, shows up as a blank
        // window with nothing in any log. Recording Started/Finished per webview
        // separates "the page never began loading" (WebView creation failed)
        // from "it began and never finished" (asset resolution failed).
        .on_page_load(|webview, payload| {
            let event_name = format!("{:?}", payload.event());
            if webview.label() == "main" {
                if event_name == "Started" {
                    if let Some(state) = MAIN_PAGE_STATE.get() {
                        state.store(1, Ordering::Release);
                    }
                } else if event_name == "Finished" {
                    if let Some(state) = MAIN_PAGE_STATE.get() {
                        state.store(2, Ordering::Release);
                    }
                }
            }
            crate::app::crash::record_event(
                "info",
                &format!(
                    "界面页面加载：window={} event={:?} url={}",
                    webview.label(),
                    payload.event(),
                    payload.url()
                ),
            );
        })
        .manage(state)
        .on_window_event(|window, event| match (window.label(), event) {
            ("main", WindowEvent::CloseRequested { api, .. }) => {
                api.prevent_close();
                let _ = window.hide();
            }
            #[cfg(windows)]
            ("main", WindowEvent::Destroyed) => {
                workspace_browser_native::close_all();
                workspace_terminal::stop_all();
            }
            ("approval-popup", WindowEvent::CloseRequested { api, .. }) => {
                api.prevent_close();
                let _ = window.hide();
            }
            (label, WindowEvent::CloseRequested { api, .. })
                if label.starts_with("plugin-view-") =>
            {
                api.prevent_close();
                if super::plugin_view_host::close_container(window.app_handle().clone(), label.to_string()) {
                    return;
                }
                let plugin_window = window.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(20));
                    let _ = plugin_window.destroy();
                });
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            managed_sessions::invoke_managed_session,
            super::commands::get_agent_status,
            super::commands::get_agent_mode,
            super::commands::set_agent_mode,
            super::commands::get_agent_update_status,
            super::commands::check_agent_update,
            super::commands::download_agent_update,
            super::commands::cancel_agent_update_download,
            super::commands::set_agent_update_preferences,
            super::commands::install_agent_update,
            super::commands::get_dashboard_identity_status,
            super::workbench_connections::list_workbench_connections,
            super::workbench_connections::add_workbench_connection,
            super::workbench_connections::rename_workbench_connection,
            super::workbench_connections::remove_workbench_connection,
            super::workbench_connections::probe_workbench_connection,
            super::workbench_connections::switch_workbench_connection,
            super::workbench_connections::enroll_workbench_connection,
            super::commands::get_builtin_ai_activity,
            super::commands::get_local_usage_overview,
            super::commands::get_inference_gateway_status,
            super::commands::set_gateway_legacy_compatibility,
            super::commands::list_gateway_profiles,
            super::commands::save_gateway_profile,
            super::commands::remove_gateway_profile,
            super::commands::restart_inference_gateway,
            super::commands::stop_inference_gateway_and_unbind,
            super::commands::set_inference_gateway_port,
            super::commands::set_provider_binding_mode,
            super::commands::start_dashboard_authorization,
            super::commands::get_dashboard_authorization_progress,
            super::commands::cancel_dashboard_authorization,
            super::commands::open_dashboard_authorization_page,
            super::commands::revoke_dashboard_authorization,
            super::commands::test_mcp_connection,
            super::commands::get_mcp_registry_snapshot,
            super::commands::list_experts,
            super::commands::active_expert,
            super::commands::activate_expert,
            super::commands::save_expert,
            super::commands::pick_expert_package,
            super::commands::asset_pack_request,
            super::commands::pick_asset_pack_package,
            super::commands::import_expert_package,
            super::commands::export_expert_package,
            super::commands::project_expert_to_client,
            super::commands::materialize_expert_project,
            super::commands::list_expert_drafts,
            super::commands::materialize_instruction_project,
            super::commands::test_expert_draft,
            super::commands::confirm_expert_draft,
            super::commands::submit_expert_draft,
            super::commands::get_mcp_targets,
            super::commands::get_instruction_targets,
            super::commands::get_workspace_instruction_context,
            super::commands::save_workspace_instruction_selection,
            super::commands::inspect_ecc_repository,
            super::commands::plan_instruction_projection,
            super::commands::apply_instruction_projection,
            super::commands::rollback_instruction_projection,
            super::commands::list_instruction_pack_drafts,
            super::commands::save_instruction_pack_draft,
            super::commands::import_instruction_file,
            super::commands::import_instruction_package,
            super::commands::test_instruction_pack_draft,
            super::commands::confirm_instruction_pack_draft,
            super::commands::publish_instruction_pack_locally,
            super::commands::pick_instruction_package,
            super::commands::inspect_mcp_target,
            super::commands::plan_mcp_registration,
            super::commands::apply_mcp_registration,
            super::commands::apply_all_mcp_registrations,
            super::commands::remove_mcp_registration,
            super::commands::remove_all_mcp_registrations,
            super::commands::test_mcp_server,
            super::commands::get_pending_approvals,
            super::commands::get_approval_history,
            super::commands::get_mission_follow_up_review,
            super::commands::respond_approval,
            super::commands::get_approval_settings,
            super::commands::get_remote_execution_settings,
            super::commands::save_remote_execution_settings,
            super::commands::get_remote_clients,
            super::commands::detect_remote_clients,
            super::commands::configure_remote_client,
            super::commands::pick_remote_client,
            super::commands::get_builtin_ai_runtime_status,
            super::commands::get_builtin_ai_tool_context_summary,
            super::commands::get_builtin_ai_mcp_servers,
            super::commands::save_builtin_ai_mcp_server,
            super::commands::delete_builtin_ai_mcp_server,
            super::commands::validate_builtin_ai_mcp_server,
            super::commands::get_mcp_runtime_requirements,
            super::commands::get_mcp_catalog,
            super::commands::refresh_mcp_catalog,
            super::commands::install_mcp_catalog_entry,
            super::commands::reload_builtin_ai_tool_context,
            super::commands::start_builtin_ai_session,
            super::commands::get_builtin_ai_session_notice,
            super::commands::list_builtin_ai_sessions,
            super::commands::list_workspace_session_history,
            super::commands::get_workspace_session_transcript_page,
            super::commands::get_workspace_session_resume_plan,
            super::commands::resume_workspace_session,
            super::commands::start_workspace_session_inspection,
            super::commands::step_workspace_session_inspection,
            super::commands::cancel_workspace_session_inspection,
            super::commands::stop_builtin_ai_session,
            super::commands::open_builtin_ai_web,
            super::commands::open_builtin_ai_window,
            super::commands::sync_builtin_ai_models,
            super::commands::set_approval_profile,
            super::commands::set_approval_notification_mode,
            super::commands::set_approval_timeout,
            super::commands::get_local_login_status,
            super::commands::save_local_login,
            super::commands::logout_local_login,
            super::commands::open_dashboard_page,
            super::commands::open_external_url,
            super::workbench_connections::open_workbench_agent_binding_page,
            super::commands::open_inner_admin_page,
            super::commands::open_agent_directory,
            super::commands::show_main_window,
            super::commands::open_settings_window,
            super::commands::get_appearance_preferences,
            super::commands::patch_appearance_preferences,
            work_catalog::get_work_actions_snapshot,
            work_catalog::get_work_conversations_page,
            work_catalog::get_work_result_links_snapshot,
            super::commands::window_start_dragging,
            super::commands::window_minimize,
            super::commands::window_toggle_maximize,
            super::commands::window_close,
            super::commands::quit_agent,
            super::commands::set_auto_start,
            super::commands::pick_unity_editor,
            super::commands::save_unity_editor,
            super::commands::pick_engine_editor,
            super::commands::save_engine_editor,
            super::commands::list_engine_installations,
            super::commands::get_agent_logs,
            super::commands::export_agent_diagnostics,
            super::commands::get_agent_backup_scope,
            super::commands::export_agent_backup,
            super::commands::inspect_agent_backup,
            super::commands::import_agent_backup,
            super::commands::get_agent_storage_report,
            super::commands::get_environment_status,
            super::commands::install_environment,
            super::commands::verify_environment,
            super::commands::remove_environment,
            super::commands::set_environment_root,
            super::commands::migrate_environment_root,
            super::commands::cleanup_agent_drafts,
            super::commands::cleanup_agent_development_versions,
            super::commands::cleanup_agent_versions,
            super::commands::cleanup_agent_cache,
            super::commands::pick_storage_location,
            super::commands::plan_storage_migration,
            super::commands::queue_storage_migration,
            super::commands::cancel_storage_migration,
            // 工作区登记：内核页面与插件视图共用同一套实现。
            super::commands::get_workspace_registry,
            super::commands::plan_workspace_subprojects,
            super::commands::apply_workspace_subprojects,
            super::commands::restore_workspace_subprojects,
            super::commands::create_scratch_conversation_workspace,
            super::commands::upsert_workspace_project,
            super::commands::delete_workspace_project,
            super::commands::preview_workspace_project_removal,
            super::commands::remove_workspace_project,
            super::commands::bind_workspace_path,
            super::commands::list_workspace_candidates,
            super::commands::accept_workspace_candidate,
            super::commands::dismiss_workspace_candidate,
            super::commands::validate_workspace_registry,
            super::commands::dismiss_storage_migration_result,
            super::commands::restart_agent,
            super::commands::get_svn_connections,
            super::commands::save_svn_connection,
            super::commands::remove_svn_connection,
            super::commands::test_svn_connection,
            super::commands::get_plugin_registry,
            super::commands::get_workflow_center,
            super::commands::resolve_workflow_option_source,
            super::commands::list_schedules,
            super::commands::set_schedule,
            super::commands::delete_schedule,
            super::commands::list_mission_schedule_occurrences,
            super::commands::trigger_mission_schedule,
            super::commands::invoke_mission_schedule_authorization,
            super::commands::list_skill_runs,
            super::commands::list_workflow_presets,
            super::commands::set_workflow_preset,
            super::commands::delete_workflow_preset,
            super::commands::run_skill,
            super::commands::reveal_skill_run,
            super::commands::query_workflow_catalog,
            super::commands::get_workflow_versions,
            super::commands::get_connector_states,
            super::commands::set_connector_enabled,
            super::commands::revoke_connector,
            super::commands::restore_connector,
            super::commands::set_connector_file_credential,
            super::commands::set_connector_secret_credential,
            super::commands::remove_connector_credential,
            super::commands::get_workflow_run,
            super::commands::list_installed_workflow_packages,
            super::commands::verify_workflow_run,
            super::commands::preview_workflow_artifact,
            super::commands::reveal_workflow_artifact,
            super::commands::approve_workflow_step,
            super::commands::reject_workflow_step,
            super::commands::cancel_workflow_run,
            super::commands::pause_workflow_run,
            super::commands::list_notification_channels,
            super::commands::save_notification_channel,
            super::commands::delete_notification_channel,
            super::commands::retry_workflow_step,
            super::commands::resume_paused_workflow_run,
            super::commands::resume_workflow_run,
            super::commands::start_workflow_run,
            super::commands::preflight_workflow_run,
            super::commands::install_workflow_catalog_item,
            super::commands::pick_workflow_archive,
            super::commands::install_local_workflow_archive,
            super::commands::set_workflow_enabled,
            super::commands::rollback_workflow,
            super::commands::remove_workflow,
            super::commands::remove_workflow_development,
            super::commands::get_extension_sources,
            super::commands::add_extension_source,
            super::commands::add_local_extension_source,
            super::commands::pick_local_extension_source_dir,
            super::commands::update_extension_source,
            super::commands::remove_extension_source,
            super::commands::get_extension_source_snapshot,
            super::commands::set_extension_unit_acquisition,
            super::commands::install_extension_unit,
            super::commands::get_extension_provenance,
            super::commands::get_extension_lock,
            super::commands::plan_extension_updates,
            super::commands::apply_extension_updates,
            super::commands::cancel_extension_updates,
            super::commands::import_local_plugin,
            super::commands::import_github_plugin,
            super::commands::import_github_plugin_url,
            super::commands::get_extension_desired_state,
            super::commands::get_agent_task_history,
            super::commands::list_local_activity,
            super::mission_commands::create_mission,
            super::runtime_workspace::check_runtime_workspace,
            super::runtime_workspace::set_mission_permission_mode,
            super::runtime_workspace::resolve_runtime_workspace,
            super::mission_commands::control_mission,
            super::mission_native_attempt::read_mission_executor_events,
            super::mission_native_attempt::get_mission_attempt_disposition,
            super::mission_native_attempt::abandon_mission_attempt,
            super::mission_native_attempt::takeover_mission_attempt,
            super::mission_commands::increase_mission_budget,
            super::mission_commands::request_scheduled_mission_continuation,
            super::mission_commands::enable_scheduled_mission_continuation,
            super::mission_commands::list_missions,
            super::mission_commands::get_mission,
            super::mission_commands::propose_mission_plan,
            super::mission_commands::confirm_mission_plan,
            super::mission_commands::add_mission_follow_up_tasks,
            super::mission_commands::get_mission_snapshot,
            super::mission_commands::get_mission_scheduled_delivery,
            super::mission_commands::read_mission_scheduled_delivery_artifact,
            super::mission_commands::submit_mission_message_ui,
            super::mission_commands::apply_mission_plan_change_ui,
            super::mission_commands::withdraw_mission_instruction_ui,
            super::mission_commands::list_mission_execution_options,
            super::mission_commands::create_mission_handoff,
            super::mission_commands::create_mission_intent,
            super::mission_commands::conversation_missions,
            super::mission_commands::revise_desktop_mission_draft,
            super::mission_commands::list_mission_assignment_options,
            super::mission_commands::assign_mission_roles,
            super::mission_commands::export_mission_workflow,
            super::mission_commands::save_mission_workflow,
            super::mission_commands::update_mission_task_execution,
            super::mission_dispatch::dispatch_next_mission_task,
            super::mission_dispatch::retry_mission_verification,
            super::mission_commands::generate_mission_plan,
            super::mission_commands::prepare_mission_workspace,
            super::mission_commands::generate_mission_follow_up,
            super::commands::get_plugin_catalog,
            super::commands::query_plugin_catalog,
            super::commands::get_plugin_versions,
            super::commands::plan_plugin_install,
            super::commands::install_plugin,
            super::commands::uninstall_plugin,
            super::commands::rollback_plugin,
            super::commands::set_plugin_enabled,
            super::commands::repair_plugin,
            super::commands::get_agent_capabilities,
            crate::help::help_request,
            super::commands::get_projection_sync_status,
            super::commands::requeue_projection_dead_letters,
            super::commands::list_ai_services,
            super::commands::get_media_provider_catalog,
            super::commands::plan_ai_capability_route,
            super::commands::test_ai_capability,
            super::commands::set_capability_routes,
            super::commands::list_ai_service_templates,
            super::commands::list_acp_runtime_profiles,
            super::commands::list_conversation_executors,
            super::commands::setup_conversation_executor,
            super::commands::probe_acp_runtime_profile,
            super::commands::save_acp_runtime_profile,
            super::commands::set_acp_runtime_profile_enabled,
            super::commands::remove_acp_runtime_profile,
            super::commands::save_ai_service,
            super::commands::clone_ai_service,
            super::commands::remove_ai_service,
            super::commands::import_ai_client,
            super::commands::remove_ai_client,
            super::commands::plan_ai_client_registration,
            super::commands::plan_ai_client_source,
            super::commands::apply_ai_client_source,
            super::commands::plan_ai_client_sync,
            super::commands::sync_ai_client,
            super::commands::sync_ai_clients,
            super::commands::fetch_ai_service_models,
            super::commands::preview_codex_reasoning,
            super::commands::fetch_saved_ai_service_models,
            super::commands::fetch_saved_ai_service_balance,
            super::commands::get_skill_catalog,
            super::commands::read_skill_document,
            super::commands::import_local_skill,
            super::commands::import_github_skill,
            super::commands::import_github_skill_url,
            super::commands::get_organization_skill_catalog,
            super::commands::get_instruction_pack_catalog,
            super::commands::get_expert_catalog,
            super::commands::get_instruction_pack_versions,
            super::commands::install_instruction_pack_market,
            super::commands::install_expert_market,
            super::commands::query_organization_skill_catalog,
            super::commands::get_skill_versions,
            super::commands::install_organization_skill,
            super::commands::plan_organization_skill_install,
            super::commands::list_extension_projects,
            super::commands::get_extension_workspace,
            super::commands::set_extension_workspace,
            super::commands::list_extension_workspaces,
            super::commands::pick_extension_workspace_dir,
            super::commands::pick_instruction_file,
            super::commands::pick_extension_icon_file,
            super::commands::set_extension_icon_override,
            super::commands::clear_extension_icon_override,
            super::commands::add_extension_workspace,
            super::commands::remove_extension_workspace,
            super::commands::open_extension_projects,
            super::commands::associate_extension_project,
            super::commands::create_extension_project,
            super::commands::build_extension_project,
            super::commands::plan_extension_build,
            super::commands::extension_development_readiness,
            super::credential_center::get_credential_catalog,
            super::credential_center::open_credential_center,
            super::credential_center::get_credential_audit,
            super::commands::plugin_credentials,
            super::commands::save_plugin_credential_profile,
            super::commands::save_plugin_credential,
            super::commands::delete_plugin_credential,
            super::commands::set_extension_project_distribution_targets,
            super::commands::set_extension_unit_distribution_targets,
            super::commands::get_github_distribution_account,
            super::commands::set_github_distribution_account,
            super::commands::remove_github_distribution_account,
            super::commands::start_github_app_authorization,
            super::commands::poll_github_app_authorization,
            super::commands::list_github_app_installations,
            super::commands::select_github_app_installation,
            super::commands::import_github_app_private_key,
            super::commands::open_github_authorization_page,
            super::commands::preview_extension_distribution,
            super::commands::publish_extension_distribution,
            super::commands::workbench_submission_request,
            super::commands::get_extension_distribution_state,
            super::commands::prepare_extension_authoring,
            super::commands::remove_extension_project,
            super::commands::list_extension_collaboration_projects,
            super::commands::update_extension_project_source,
            super::commands::get_extension_collaboration,
            super::commands::list_extension_collaborator_options,
            super::commands::invite_extension_collaborator,
            super::commands::update_extension_collaborator,
            super::commands::delete_extension_collaborator,
            super::commands::list_extension_collaboration_invitations,
            super::commands::respond_extension_collaboration_invitation,
            super::commands::list_skill_drafts,
            super::commands::import_skill_candidate,
            super::commands::list_plugin_drafts,
            super::commands::import_plugin_candidate,
            super::commands::create_plugin_revision,
            super::commands::test_plugin_draft,
            super::commands::confirm_plugin_draft,
            super::commands::list_extension_activations,
            super::commands::activate_extension_candidate,
            super::commands::rollback_extension_activation,
            super::commands::list_workflow_drafts,
            super::commands::test_workflow_draft,
            super::commands::confirm_workflow_draft,
            super::commands::submit_workflow_draft,
            super::commands::list_workflow_submissions,
            super::commands::list_plugin_submissions,
            super::commands::submit_plugin_draft,
            super::commands::list_skill_submissions,
            super::commands::save_skill_draft,
            super::commands::create_skill_revision,
            super::commands::test_skill_draft,
            super::commands::confirm_skill_draft,
            super::commands::submit_skill_draft,
            super::commands::get_codex_skill_status,
            super::commands::get_client_capability_matrix,
            super::commands::get_skill_workspace,
            super::commands::set_skill_workspace,
            super::commands::set_skill_workspace_enabled,
            super::commands::pick_skill_workspace,
            super::commands::pick_skill_location,
            super::commands::deploy_skill_to_location,
            super::commands::remove_skill_from_location,
            super::commands::get_skill_sync_settings,
            super::commands::set_skill_sync_mode,
            super::commands::sync_codex_skills,
            super::commands::sync_codex_skill,
            super::commands::update_skill_workspace,
            super::commands::sync_skill_client,
            super::commands::repair_codex_skill,
            super::commands::uninstall_codex_skill,
            super::commands::unregister_skill_client,
            super::commands::unregister_skill_clients,
            super::commands::open_folder,
            super::commands::open_plugin_directory,
            super::commands::register_development_plugin,
            super::commands::unregister_development_plugin,
            super::commands::invoke_development_plugin,
            super::commands::open_plugin_view,
            super::commands::create_plugin_view_shortcut,
            super::commands::close_plugin_view,
            super::plugin_view_shell::plugin_view_window_action,
            super::plugin_view_host::plugin_view_host,
            super::plugin_view_host::plugin_view_self,
            super::plugin_view_host::desktop_im_inbox,
            super::plugin_view_host::take_desktop_im_location,
            super::commands::get_plugin_view_context,
            super::commands::get_plugin_view_schedule_reference_counts,
            super::commands::pick_workspace_directory,
            super::commands::configure_plugin_storage_directory,
            super::commands::resolve_plugin_output_directory,
            super::commands::invoke_plugin_view_capability,
            super::commands::invoke_conversation_preview_capability,
            super::commands::cancel_plugin_view_capability,
        ])
        .setup(move |app| {
            let setup_started = std::time::Instant::now();
            let mut last_stage = setup_started;
            let mut record_stage = |stage: &str| {
                let now = std::time::Instant::now();
                crate::app::crash::record_event(
                    "info",
                    &format!(
                        "桌面启动阶段 {stage}：本阶段 {}ms，累计 {}ms",
                        (now - last_stage).as_millis(),
                        (now - setup_started).as_millis()
                    ),
                );
                last_stage = now;
            };
            crate::app::crash::record_event(
                "info",
                &format!(
                    "主窗口创建开始：data_directory={}",
                    webview_data_dir.display()
                ),
            );
            let main_window = match create_main_window(app.handle(), &webview_data_dir, initial_open_target.as_ref()) {
                Ok(window) => {
                    crate::app::crash::record_event("info", "主窗口对象创建成功");
                    window
                }
                Err(primary_error) => {
                    crate::app::crash::record_event(
                        "error",
                        &format!("主窗口首次创建失败：{primary_error}"),
                    );
                    // Tauri can leave a partially-created label behind when
                    // WebView2 creation fails. Wait for the asynchronous
                    // destroy to finish before retrying; otherwise the retry
                    // reports the misleading "label main already exists".
                    if !destroy_main_window_and_wait(app.handle(), None) {
                        crate::app::crash::record_event(
                            "error",
                            "主窗口首次创建失败后，旧窗口标签在重试前未释放",
                        );
                    }
                    let recovery_dir = fresh_webview_recovery_dir();
                    match create_main_window(app.handle(), &recovery_dir, initial_open_target.as_ref()) {
                        Ok(window) => {
                            crate::app::crash::record_event(
                                "warn",
                                &format!(
                                    "主窗口已使用隔离 WebView2 数据目录恢复：{}",
                                    recovery_dir.display()
                                ),
                            );
                            window
                        }
                        Err(recovery_error) => {
                            let message = format!(
                                "主窗口创建失败（默认目录：{primary_error}；隔离目录：{recovery_error}）"
                            );
                            crate::app::crash::record_event("error", &message);
                            crate::app::crash::show_startup_notice(
                                "HiMind Agent 无法打开窗口",
                                &format!(
                                    "{message}\n\n请运行 diagnostics export，将诊断包发送给支持人员。"
                                ),
                            );
                            return Err(message.into());
                        }
                    }
                }
            };
            record_stage("主窗口创建");
            super::service::start_background_services(
                &service_options,
                service_worker_status,
                Some(Arc::clone(&service_approval_manager)),
                app.state::<AgentState>().capability_gateway.clone(),
            )?;
            record_stage("宿主服务启动");
            let migration_approval_manager = Arc::clone(&service_approval_manager);
            let _ = thread::Builder::new()
                .name("himind-ai-client-migration".to_string())
                .spawn(
                    move || match super::ai_clients::migrate_legacy_agent_commands() {
                        Ok(count) if count > 0 => migration_approval_manager.add_log(
                            "info",
                            &format!("已将 {count} 个 AI 客户端连接迁移到稳定 Agent 入口"),
                        ),
                        Ok(_) => {}
                        Err(error) => migration_approval_manager
                            .add_log("warn", &format!("AI 客户端连接迁移未完成：{error}")),
                    },
                );
            start_pending_updater_repair(Arc::clone(&service_approval_manager));
            service_approval_manager
                .add_log("info", &format!("Agent 已启动，本地服务: 127.0.0.1:{port}"));
            println!("local agent app service listening on http://127.0.0.1:{port}");
            setup_tray(app, port)?;
            record_stage("托盘创建");
            setup_approval_popup(app)?;
            record_stage("审批窗口创建");
            start_internal_window_filter();
            start_approval_popup_watcher(app.handle().clone(), Arc::clone(&popup_approval_manager));
            // 平台级定时任务由桌面 Agent 自己的调度线程驱动；到点后按目标类型
            // 派发（Workflow 目标走的仍是与手动启动完全相同的 Run 路径）。
            crate::scheduler::start_scheduler(app.state::<AgentState>().capability_gateway.clone());
            record_stage("调度器启动");
            start_client_skill_hygiene();
            start_extension_storage_hygiene();
            start_mcp_catalog_refresh(app.state::<AgentState>().state_path.clone());
            fit_main_window_to_monitor(app);
            record_stage("窗口与后台启动设置");
            start_main_window_watchdog(
                app.handle().clone(),
                main_window,
                Arc::clone(&main_page_state),
                service_options.show_window(),
            );
            if service_options.show_window() {
                show_main_window(app.handle());
            }
            record_stage("主窗口显示请求");
            if let Some(launch) = initial_plugin_view.as_ref() {
                let handle=app.handle().clone();
                let plugin=launch.plugin_id.clone(); let view=launch.view_id.clone();
                thread::spawn(move|| { let _=open_plugin_view(&handle,&plugin,&view); });
            } else if let Some(target) = initial_open_target {
                match target {
                    crate::AgentOpenTarget::SettingsAi | crate::AgentOpenTarget::SettingsAccounts => {
                        show_main_window(app.handle());
                    }
                    _ => open_agent_open_target(app.handle(), target),
                }
            }
            Ok(())
        });

    let run_result = builder.run(tauri::generate_context!());
    #[cfg(windows)]
    workspace_terminal::stop_all();
    match &run_result {
        Ok(()) => crate::app::crash::record_event("info", "界面已退出"),
        Err(error) => {
            crate::app::crash::record_event("error", &format!("界面启动或运行失败：{error}"))
        }
    }
    run_result?;

    Ok(())
}

/// Create the main window explicitly instead of relying on Tauri's static
/// window bootstrap. Static windows are constructed before `setup`, which
/// prevents the Agent from recording the WebView2 error or retrying with a
/// clean profile when the existing profile is locked/corrupt.
fn create_main_window(
    app: &tauri::AppHandle,
    data_directory: &Path,
    initial_open_target: Option<&crate::AgentOpenTarget>,
) -> Result<tauri::WebviewWindow<tauri::Wry>, tauri::Error> {
    if let Some(parent) = data_directory.parent() {
        std::fs::create_dir_all(parent).map_err(tauri::Error::from)?;
    }
    std::fs::create_dir_all(data_directory).map_err(tauri::Error::from)?;
    let mission_bootstrap = match initial_open_target {
        Some(crate::AgentOpenTarget::MissionAssignment(mission_id)) => {
            Some(serde_json::json!({ "mission_id": mission_id }).to_string())
        }
        _ => None,
    };
    let settings_bootstrap = match initial_open_target {
        Some(crate::AgentOpenTarget::SettingsAi) => {
            Some(serde_json::json!({ "panel": "ai", "aiTab": "mcp" }).to_string())
        }
        Some(crate::AgentOpenTarget::SettingsAccounts) => {
            Some(serde_json::json!({ "panel": "settings", "section": "accounts" }).to_string())
        }
        _ => None,
    };
    let window_builder =
        WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
            .initialization_script(crate::store::appearance::initialization_script())
            .title("HiMind Agent")
            .disable_drag_drop_handler()
            .inner_size(1280.0, 820.0)
            .min_inner_size(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT)
            .visible(false)
            .decorations(false)
            .resizable(true)
            .center()
            .data_directory(data_directory.to_path_buf());
    let window_builder = if let Some(bootstrap) = mission_bootstrap {
        window_builder
            .initialization_script(format!("window.__HIMIND_MISSION_OPEN__ = {bootstrap};"))
    } else if let Some(bootstrap) = settings_bootstrap {
        window_builder
            .initialization_script(format!("window.__HIMIND_SETTINGS_ROUTE__ = {bootstrap};"))
    } else {
        window_builder
    };
    window_builder
        // DSH renders links with target="_blank" inside its iframe. The injected
        // bridge and this native hook can both observe the same click, so both
        // go through one short-lived deduplicator before handing the URL to the
        // system browser. Embedded popups are always denied.
        .on_new_window(|url, _features| {
            if matches!(url.scheme(), "http" | "https") {
                let _ = crate::app::system::open_external_url_once(url.as_str());
            }
            tauri::webview::NewWindowResponse::Deny
        })
        .build()
}

/// A failed WebView2 environment must not poison every future launch. Keep
/// the user's original profile untouched and use a new directory for the
/// recovery attempt; the normal profile will be reused on the next launch if
/// the runtime has repaired itself.
fn fresh_webview_recovery_dir() -> PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = crate::store::paths::agent_home()
        .join("webview-recovery")
        .join(format!("{}-{}", now, std::process::id()));
    let _ = std::fs::create_dir_all(&path);
    path
}

/// If the WebView object exists but never emits a page event, the process used
/// to stay alive with a port and no window. After a short grace period destroy
/// that object and retry once in an isolated profile. Every branch is recorded
/// in `agent-events.jsonl`, so support can distinguish a slow page from a
/// WebView2 environment failure.
fn start_main_window_watchdog(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow<tauri::Wry>,
    page_state: Arc<AtomicU8>,
    show_on_recovery: bool,
) {
    thread::Builder::new()
        .name("himind-main-window-watchdog".to_string())
        .spawn(move || {
            thread::sleep(Duration::from_secs(15));
            let state = page_state.load(Ordering::Acquire);
            if state >= 2 {
                crate::app::crash::record_event("info", "主窗口页面在启动看门狗期限内完成加载");
                return;
            }

            let stage = if state == 1 {
                "页面已开始但在 15 秒内未完成"
            } else {
                "15 秒内未收到页面 Started 事件"
            };
            crate::app::crash::record_event("error", &format!("主窗口 WebView2 异常：{stage}"));

            // A page that is still loading may simply be slow on a cold
            // machine. Give it another short interval before replacing it;
            // this also avoids destroying a window while its first event is
            // queued behind the Windows message pump.
            thread::sleep(Duration::from_secs(10));
            let state = page_state.load(Ordering::Acquire);
            if state >= 2 {
                crate::app::crash::record_event("info", "主窗口页面延迟完成加载");
                return;
            }

            if !destroy_main_window_and_wait(&app, Some(&window)) {
                let message =
                    "主窗口 WebView2 异常，但旧窗口标签未释放，已停止重复重试。";
                crate::app::crash::record_event("error", message);
                crate::app::crash::show_startup_notice(
                    "HiMind Agent 无法打开窗口",
                    &format!(
                        "{message}\n\n请运行 diagnostics export，将诊断包发送给支持人员。"
                    ),
                );
                return;
            }
            let recovery_dir = fresh_webview_recovery_dir();
            match create_main_window(&app, &recovery_dir, None) {
                Ok(recovery_window) => {
                    page_state.store(0, Ordering::Release);
                    crate::app::crash::record_event(
                        "warn",
                        &format!(
                            "主窗口已销毁并切换到隔离 WebView2 数据目录：{}",
                            recovery_dir.display()
                        ),
                    );
                    if show_on_recovery {
                        let _ = recovery_window.show();
                        let _ = recovery_window.set_focus();
                    }
                }
                Err(error) => {
                    crate::app::crash::record_event(
                        "error",
                        &format!("隔离 WebView2 数据目录重试失败：{error}"),
                    );
                    crate::app::crash::show_startup_notice(
                        "HiMind Agent 无法打开窗口",
                        "WebView2 页面在默认目录和隔离目录中都没有启动。请运行 diagnostics export，将诊断包发送给支持人员。",
                    );
                }
            }
        })
        .ok();
}

/// Tauri's `destroy` schedules native window teardown. A same-label build in
/// the next statement can therefore race the teardown and fail with
/// `a webview with label main already exists`. Poll the app's resource table
/// for a bounded period before attempting a recovery window.
fn destroy_main_window_and_wait(
    app: &tauri::AppHandle,
    window: Option<&tauri::WebviewWindow<tauri::Wry>>,
) -> bool {
    if let Some(window) = window {
        let _ = window.destroy();
    } else if let Some(window) = app.get_webview_window("main") {
        let _ = window.destroy();
    }
    for _ in 0..40 {
        if app.get_webview_window("main").is_none() {
            return true;
        }
        thread::sleep(Duration::from_millis(250));
    }
    app.get_webview_window("main").is_none()
}

/// 启动后台把客户端技能目录扫一遍：清掉旧版 `<id>/current` 布局与渲染中断
/// 留下的 staging。客户端靠递归发现 `**/SKILL.md`，这些残留会让同一个技能
/// 在客户端里出现两次，所以每次启动都收尾一次。
fn start_client_skill_hygiene() {
    thread::spawn(crate::skill::sweep_client_skill_directories);
}

/// 启动后台把本机的扩展版本目录扫一遍：插件与技能的 `versions/` 只保留
/// `current` / `previous` 两版。安装完成时也会打扫，但那一次只覆盖刚装过的
/// 那一个扩展，装完就不再更新的扩展会一直带着历史版本，目录随版本累积。
fn start_extension_storage_hygiene() {
    thread::spawn(|| {
        let removed = crate::app::plugin_manager::sweep_plugin_versions()
            + crate::skill::store::sweep_skill_versions();
        if removed == 0 {
            return;
        }
        crate::approval::manager::ApprovalManager::global().add_log(
            "info",
            &format!("已清理 {removed} 个历史版本目录，仅保留可回退的两版"),
        );
    });
}

/// 目录快照过期时在后台补一次。失败只记 warn：目录扫不到不影响已经装好的工具，
/// 也不该在启动时把界面卡住。
fn start_mcp_catalog_refresh(state_path: std::path::PathBuf) {
    thread::spawn(move || {
        crate::app::mcp_catalog::refresh_if_stale(&state_path);
    });
}

fn start_pending_updater_repair(approval_manager: Arc<ApprovalManager>) {
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    thread::spawn(move || {
        for attempt in 0..30 {
            thread::sleep(Duration::from_secs(1));
            match crate::install_layout::repair_pending_updater(&executable) {
                Ok(true) => {
                    approval_manager.add_log("info", "Agent updater 已完成后台修复");
                    return;
                }
                Ok(false) => return,
                Err(error) if attempt < 29 => {
                    let _ = error;
                }
                Err(error) => {
                    approval_manager
                        .add_log("warn", &format!("Agent updater 后台修复未完成：{error}"));
                }
            }
        }
    });
}

fn setup_tray(app: &tauri::App, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle();

    let open_item = MenuItem::with_id(handle, "open", "打开主窗口", true, None::<&str>)?;
    // 托盘是"一眼看状态"的地方：先给运行模式，再给待办，最后才是动作与退出。
    // 端口、版本这类诊断信息放进浮动提示，不占用菜单行。
    let mode_label = app
        .try_state::<AgentState>()
        .map(|state| {
            if crate::app::control_plane_provider::available(&state.options) {
                "已连接工作台"
            } else {
                "本机运行"
            }
        })
        .unwrap_or("运行中");
    let status_item = MenuItem::with_id(
        handle,
        "status",
        format!("状态：{mode_label} · 本地服务 127.0.0.1:{port}"),
        false,
        None::<&str>,
    )?;
    let approval_item = MenuItem::with_id(handle, "approvals", "待审批：无", false, None::<&str>)?;
    let check_update_item =
        MenuItem::with_id(handle, "check-update", "检查更新", true, None::<&str>)?;
    let update_status = handle
        .try_state::<AgentState>()
        .and_then(|state| crate::app::update_manager::load(&state.state_path).ok());
    let install_update_item = MenuItem::with_id(
        handle,
        "install-update",
        update_status
            .as_ref()
            .filter(|status| status.status == "ready")
            .map(|status| format!("重启并更新到 v{}", status.available_version))
            .unwrap_or_else(|| "重启并更新".to_string()),
        update_status
            .as_ref()
            .map(|status| status.status == "ready")
            .unwrap_or(false),
        None::<&str>,
    )?;
    let quit_item = MenuItem::with_id(handle, "quit", "退出 Agent", true, None::<&str>)?;

    let state_separator = PredefinedMenuItem::separator(handle)?;
    let action_separator = PredefinedMenuItem::separator(handle)?;
    let quit_separator = PredefinedMenuItem::separator(handle)?;

    let menu = Menu::with_items(
        handle,
        &[
            &open_item,
            &status_item,
            &state_separator,
            &approval_item,
            &action_separator,
            &check_update_item,
            &install_update_item,
            &quit_separator,
            &quit_item,
        ],
    )?;

    let update_menu = install_update_item.clone();
    let appearance = tray_appearance();
    let icon = make_tray_icon(appearance)?;
    start_approval_tray_watcher(handle.clone(), approval_item.clone());

    let tray = TrayIconBuilder::new()
        .icon(icon)
        .menu(&menu)
        .tooltip(format!("HiMind Agent · {mode_label}"))
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open" => {
                show_main_window(app);
            }
            "approvals" => {
                if let Some(window) = app.get_webview_window("approval-popup") {
                    let _ = window.unminimize();
                    show_approval_popup(app, &window);
                    let _ = window.set_focus();
                } else {
                    show_main_window(app);
                }
            }
            "quit" => {
                if let Err(error) = super::plugin_view_host::guard_exit() {
                    thread::spawn(move || {
                        rfd::MessageDialog::new()
                            .set_title("有未保存的更改")
                            .set_description(&error)
                            .show();
                    });
                    return;
                }
                app.exit(0);
            }
            "check-update" => {
                let app = app.clone();
                let check_item = check_update_item.clone();
                let install_item = install_update_item.clone();
                let _ = check_item.set_enabled(false);
                let _ = check_item.set_text("正在检查更新...");
                thread::spawn(move || {
                    let result = app
                        .try_state::<AgentState>()
                        .map(|state| crate::app::update_manager::check_now(&state.options));
                    let _ = check_item.set_text("检查更新");
                    let _ = check_item.set_enabled(true);
                    if let Some(Ok(status)) = result {
                        let ready = status.status == "ready";
                        let _ = install_item.set_enabled(ready);
                        let _ = install_item.set_text(if ready {
                            format!("重启并更新到 v{}", status.available_version)
                        } else {
                            "重启并更新".to_string()
                        });
                        show_main_window(&app);
                    }
                });
            }
            "install-update" => {
                if let Some(state) = app.try_state::<AgentState>() {
                    let _ = crate::app::update_manager::install(&state.options);
                }
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        })
        .build(handle)?;

    start_update_tray_watcher(handle.clone(), update_menu, tray.clone(), appearance);
    TRAY_ICON_HANDLE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| "托盘句柄状态锁已损坏")?
        .replace(tray.clone());
    crate::app::crash::record_event(
        "info",
        &format!("托盘图标创建成功：mode={mode_label} port={port}"),
    );

    Ok(())
}

fn start_update_tray_watcher(
    app: tauri::AppHandle,
    install_item: MenuItem<tauri::Wry>,
    tray: tauri::tray::TrayIcon<tauri::Wry>,
    mut appearance: TrayAppearance,
) {
    thread::spawn(move || {
        let mut previous = String::new();
        loop {
            let Some(state) = app.try_state::<AgentState>() else {
                return;
            };
            let current = tray_appearance();
            if current != appearance {
                if let Ok(icon) = make_tray_icon(current) {
                    if tray.set_icon(Some(icon)).is_ok() {
                        appearance = current;
                    }
                }
            }
            let Ok(status) = crate::app::update_manager::load(&state.state_path) else {
                thread::sleep(Duration::from_secs(5));
                continue;
            };
            let signature = format!("{}:{}", status.status, status.available_version);
            if signature != previous {
                let ready = status.status == "ready";
                let _ = install_item.set_enabled(ready);
                let _ = install_item.set_text(if ready {
                    format!("重启并更新到 v{}", status.available_version)
                } else {
                    "重启并更新".to_string()
                });
                previous = signature;
            }
            thread::sleep(Duration::from_secs(5));
        }
    });
}

fn start_approval_tray_watcher(app: tauri::AppHandle, approval_item: MenuItem<tauri::Wry>) {
    thread::spawn(move || {
        let mut previous = usize::MAX;
        loop {
            let Some(state) = app.try_state::<AgentState>() else {
                return;
            };
            let count = state.approval_manager.list_pending().len();
            if count != previous {
                let text = if count == 0 {
                    "待审批：无".to_string()
                } else {
                    format!("待审批：{count}")
                };
                let _ = approval_item.set_text(text);
                // 没有待办时不给入口，避免点开空弹窗。
                let _ = approval_item.set_enabled(count > 0);
                previous = count;
            }
            thread::sleep(Duration::from_millis(700));
        }
    });
}

fn setup_approval_popup(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle();
    if handle.get_webview_window("approval-popup").is_some() {
        return Ok(());
    }

    WebviewWindowBuilder::new(
        handle,
        "approval-popup",
        WebviewUrl::App("approval-popup.html".into()),
    )
    .title("审批提醒")
    .visible(false)
    .decorations(false)
    .shadow(false)
    .resizable(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .inner_size(APPROVAL_POPUP_SIZE.width, APPROVAL_POPUP_SIZE.height)
    .build()?;
    Ok(())
}

fn start_approval_popup_watcher(app: tauri::AppHandle, approval_manager: Arc<ApprovalManager>) {
    thread::spawn(move || {
        let mut last_signature = String::new();
        let mut popup_visible = false;

        loop {
            let pending = approval_manager.list_pending();
            let Some(window) = app.get_webview_window("approval-popup") else {
                break;
            };

            if pending.is_empty() || !approval_manager.should_show_popup() {
                if popup_visible {
                    let _ = window.hide();
                    popup_visible = false;
                }
                last_signature.clear();
                thread::sleep(Duration::from_millis(700));
                continue;
            }

            let latest = pending
                .first()
                .map(|item| item.id.clone())
                .unwrap_or_default();
            let signature = format!("{}:{}", pending.len(), latest);
            if !popup_visible || signature != last_signature {
                // Keep the monitor move, DPI resize and show ordered on the UI thread.
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || show_approval_popup(&handle, &window));
                popup_visible = true;
                last_signature = signature;
            }

            thread::sleep(Duration::from_millis(700));
        }
    });
}

fn show_approval_popup(app: &tauri::AppHandle, window: &tauri::WebviewWindow) {
    let monitor = app
        .get_webview_window("main")
        .filter(|main| main.is_visible().unwrap_or(false) && !main.is_minimized().unwrap_or(true))
        .and_then(|main| main.current_monitor().ok().flatten())
        .or_else(|| {
            let cursor = app.cursor_position().ok()?;
            app.monitor_from_point(cursor.x, cursor.y).ok().flatten()
        })
        .or_else(|| app.primary_monitor().ok().flatten());
    if let Some(monitor) = monitor.filter(|monitor| {
        let size = monitor.work_area().size;
        size.width > 0 && size.height > 0
    }) {
        let work = *monitor.work_area();
        let scale = monitor.scale_factor();
        let desired = APPROVAL_POPUP_SIZE.to_physical::<u32>(scale);
        let margin = (APPROVAL_POPUP_MARGIN * scale).round() as u32;
        let (x, width) =
            fit_approval_popup_axis(work.position.x, work.size.width, desired.width, margin);
        let (y, height) =
            fit_approval_popup_axis(work.position.y, work.size.height, desired.height, margin);

        // Enter the target monitor before sizing: Windows can apply its own
        // rectangle on a DPI transition. The old rectangle might straddle
        // the old monitor if moved directly to the new bottom-right edge.
        if window
            .current_monitor()
            .ok()
            .flatten()
            .is_none_or(|current| current.position() != monitor.position())
        {
            let _ = window.set_position(work.position);
        }
        let _ = window.set_size(tauri::PhysicalSize::new(width, height));
        let _ = window.set_position(PhysicalPosition::new(x, y));
    }
    let _ = window.show();
}

/// Anchor at the trailing edge of one physical work-area axis. On very
/// small displays, give the window the full usable span before clipping it.
fn fit_approval_popup_axis(origin: i32, available: u32, desired: u32, margin: u32) -> (i32, u32) {
    let inset = margin.min(available.saturating_sub(desired) / 2);
    let size = desired.min(available).max(1);
    let offset = available.saturating_sub(size).saturating_sub(inset);
    ((i64::from(origin) + i64::from(offset)) as i32, size)
}

#[cfg(test)]
mod approval_popup_geometry_tests {
    use super::fit_approval_popup_axis;

    fn assert_fits(
        origin: i32,
        available: u32,
        desired: u32,
        margin: u32,
        expected_position: i32,
        expected_size: u32,
    ) {
        let (position, size) = fit_approval_popup_axis(origin, available, desired, margin);
        assert_eq!((position, size), (expected_position, expected_size));

        let start = i64::from(position);
        let end = start + i64::from(size);
        let work_start = i64::from(origin);
        let work_end = work_start + i64::from(available);
        assert!(start >= work_start, "window starts before the work area");
        assert!(end <= work_end, "window extends past the work area");
    }

    #[test]
    fn anchors_200_percent_window_to_work_area_instead_of_display_bounds() {
        // 390 logical pixels at 200% is 780 physical pixels; the 96 physical
        // taskbar makes the work area's bottom edge 1824 rather than 1920.
        assert_fits(0, 3072, 780, 36, 2256, 780);
    }

    #[test]
    fn preserves_negative_monitor_origins_and_centers_an_unavailable_inset() {
        assert_fits(-1920, 2560, 780, 36, -176, 780);
        assert_fits(1000, 844, 780, 36, 1032, 780);
    }

    #[test]
    fn small_work_area_clips_window_without_crossing_its_origin() {
        assert_fits(-1280, 600, 780, 36, -1280, 600);
    }
}

pub(super) fn show_main_window(app: &tauri::AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        // The main window comes from tauri.conf.json, so its absence means
        // creation failed (typically a WebView2 environment that could not be
        // created). That is a distinguishable failure only if it is written
        // down; the user just sees a tray icon with nothing behind it.
        crate::app::crash::record_event("error", "主窗口不存在，无法显示（界面创建可能失败）");
        return;
    };
    let _ = window.unminimize();
    if let Err(error) = window.show() {
        crate::app::crash::record_event("error", &format!("显示主窗口失败：{error}"));
        return;
    }
    if let Err(error) = window.set_focus() {
        crate::app::crash::record_event("warn", &format!("主窗口置前失败：{error}"));
    }
}

/// 深链唤起落点（ADR 0118 写通道②）：`Main` 只把主窗口带到前台；`SettingsAi`
/// 和 `SettingsAccounts` 在主窗口内导航到对应设置工作区。
pub(super) fn open_agent_open_target(app: &tauri::AppHandle, target: crate::AgentOpenTarget) {
    match target {
        crate::AgentOpenTarget::Main => show_main_window(app),
        crate::AgentOpenTarget::MissionAssignment(mission_id) => {
            show_main_window(app);
            if let Err(error) = app.emit(
                "himind:mission-navigate",
                serde_json::json!({ "mission_id": mission_id }),
            ) {
                eprintln!("deep link open mission failed: {error}");
            }
        }
        crate::AgentOpenTarget::SettingsAi => {
            if let Err(error) = open_settings_window(app, Some("ai"), None, None, None) {
                eprintln!("deep link open ai failed: {error}");
            }
        }
        crate::AgentOpenTarget::SettingsAccounts => {
            if let Err(error) =
                open_settings_window(app, Some("settings"), Some("accounts"), None, None)
            {
                eprintln!("deep link open accounts failed: {error}");
            }
        }
    }
}

/// 默认窗口按 1280×820 打开，在小屏幕上按主窗口的尺寸限制收进可用区域。
fn fit_main_window_to_monitor(app: &tauri::App) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let Ok(Some(monitor)) = window.primary_monitor() else {
        return;
    };
    let scale = monitor.scale_factor();
    let available_width = monitor.size().width as f64 / scale;
    let available_height = monitor.size().height as f64 / scale;
    // 预留任务栏与窗口边缘，避免默认尺寸刚好压在屏幕边界上。
    let width = (available_width - 120.0).clamp(MAIN_WINDOW_MIN_WIDTH, 1280.0);
    let height = (available_height - 120.0).clamp(MAIN_WINDOW_MIN_HEIGHT, 820.0);
    let _ = window.set_size(tauri::LogicalSize::new(width, height));
    let _ = window.center();
}

pub(crate) fn open_settings_window(
    app: &tauri::AppHandle,
    panel: Option<&str>,
    section: Option<&str>,
    tab: Option<&str>,
    ai_tab: Option<&str>,
) -> Result<(), String> {
    open_settings_window_at_field(app, panel, section, tab, ai_tab, None)
}

fn settings_field_id(value: Option<&str>) -> Result<Option<&str>, String> {
    match value {
        None | Some("") => Ok(None),
        Some(value)
            if value.len() <= 80
                && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                }) =>
        {
            Ok(Some(value))
        }
        Some(value)
            if value
                .strip_prefix("executor-opencode-instance-")
                .is_some_and(|id| {
                    (1..=64).contains(&id.len())
                        && id.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                        })
                }) =>
        {
            Ok(Some(value))
        }
        _ => Err("SETTINGS_FIELD_INVALID".into()),
    }
}

#[cfg(test)]
mod settings_field_tests {
    use super::settings_field_id;
    #[test]
    fn field_target_is_bounded_data_for_both_bootstrap_and_existing_window() {
        assert_eq!(
            settings_field_id(Some("visual-style")).unwrap(),
            Some("visual-style")
        );
        assert_eq!(
            settings_field_id(Some("executor-opencode-instance-acp.ABC_custom")).unwrap(),
            Some("executor-opencode-instance-acp.ABC_custom")
        );
        assert_eq!(settings_field_id(None).unwrap(), None);
        assert_eq!(settings_field_id(Some("")).unwrap(), None);
        for invalid in [
            "../secret",
            "executor-opencode-instance-../secret",
            "a\nfield",
            "<script>",
            "UpperCase",
            &"a".repeat(81),
        ] {
            assert!(settings_field_id(Some(invalid)).is_err());
        }
    }
}

pub(crate) fn open_settings_window_at_field(
    app: &tauri::AppHandle,
    panel: Option<&str>,
    section: Option<&str>,
    tab: Option<&str>,
    ai_tab: Option<&str>,
    field: Option<&str>,
) -> Result<(), String> {
    let field = settings_field_id(field)?;
    let panel = match panel.unwrap_or("settings") {
        "settings" | "ai" | "logs" => panel.unwrap_or("settings"),
        _ => "settings",
    };
    // Legacy section keys are forwarded verbatim so the renderer can remap
    // old deep links (remote/connectors/tools/skills/backup/logs) onto the
    // consolidated rail without a silent fall back to "general".
    let section = section
        .filter(|value| {
            matches!(
                *value,
                "accounts"
                    | "appearance"
                    | "ai"
                    | "services"
                    | "automation"
                    | "approval"
                    | "general"
                    | "tooling"
                    | "diagnostics"
                    | "environment"
                    | "notifications"
                    | "channels"
                    | "data"
                    | "remote"
                    | "remote-tools"
                    | "connectors"
                    | "tools"
                    | "skills"
                    | "backup"
                    | "logs"
            )
        })
        .unwrap_or("general");
    let tab = tab
        .filter(|value| {
            matches!(
                *value,
                "connectors"
                    | "outbound"
                    | "remote-clients"
                    | "personal-im"
                    | "tools"
                    | "skills"
                    | "backup"
                    | "logs"
                    | "storage"
                    | "status"
                    | "environment"
            )
        })
        .unwrap_or("");
    let ai_tab = ai_tab
        .filter(|value| matches!(*value, "mcp" | "services" | "gateway" | "routes" | "acp"))
        .unwrap_or("mcp");
    let payload = serde_json::json!({ "panel": panel, "section": section, "tab": tab, "aiTab": ai_tab, "field":field });

    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "主窗口不存在，无法打开设置".to_string())?;
    let _ = window.unminimize();
    window.show().map_err(|error| error.to_string())?;
    if let Err(error) = window.set_focus() {
        crate::app::crash::record_event("warn", &format!("设置已打开，但主窗口置前失败：{error}"));
    }
    window
        .emit("himind:settings-navigate", payload)
        .map_err(|error| error.to_string())
}

#[cfg(any(target_os = "windows", test))]
fn should_hide_internal_window(class_name: &str) -> bool {
    // Tauri delivers AppHandle::exit through the Tao event target window.
    class_name.ends_with("-sic")
}

#[cfg(target_os = "windows")]
fn start_internal_window_filter() {
    use std::ffi::c_void;

    type Hwnd = *mut c_void;

    unsafe extern "system" {
        fn EnumWindows(
            callback: unsafe extern "system" fn(Hwnd, isize) -> i32,
            lparam: isize,
        ) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn GetWindowThreadProcessId(window: Hwnd, process_id: *mut u32) -> u32;
        fn GetClassNameW(window: Hwnd, class_name: *mut u16, max_count: i32) -> i32;
        fn ShowWindow(window: Hwnd, command: i32) -> i32;
    }

    unsafe extern "system" fn hide_helper(window: Hwnd, process_id: isize) -> i32 {
        let mut owner_process_id = 0;
        unsafe { GetWindowThreadProcessId(window, &mut owner_process_id) };
        if owner_process_id != process_id as u32 {
            return 1;
        }

        let mut class_name = [0_u16; 256];
        let length =
            unsafe { GetClassNameW(window, class_name.as_mut_ptr(), class_name.len() as i32) };
        let class_name = String::from_utf16_lossy(&class_name[..length.max(0) as usize]);
        if should_hide_internal_window(&class_name) {
            unsafe { ShowWindow(window, 0) };
        }
        1
    }

    thread::spawn(|| {
        let process_id = unsafe { GetCurrentProcessId() as isize };
        for _ in 0..50 {
            unsafe { EnumWindows(hide_helper, process_id) };
            thread::sleep(Duration::from_millis(100));
        }
    });
}

#[cfg(not(target_os = "windows"))]
fn start_internal_window_filter() {}

pub(crate) fn open_plugin_view(
    app: &tauri::AppHandle,
    plugin_id: &str,
    view_id: &str,
) -> Result<(), String> {
    super::plugin_view_host::open_standalone(app, plugin_id, view_id)
}

pub(crate) fn create_plugin_view(
    app: &tauri::AppHandle,
    plugin_id: &str,
    view_id: &str,
) -> Result<(), String> {
    let Some((plugin, view, entry)) =
        crate::capability::plugin::plugin_view_entry(plugin_id, view_id)
            .map_err(|error| error.to_string())?
    else {
        return Err(format!("plugin view not found: {plugin_id}/{view_id}"));
    };
    let label = plugin_view_window_label(plugin_id, view_id);
    if let Some(view) = app.get_webview(&label) {
        let window = view.window();
        let _ = window.unminimize();
        // 页面里 window.close() 关掉窗口后，Tauri 有时仍留有窗口对象且 is_visible()
        // 仍返回 true；此时 show/reload 都是空操作，再点导航看起来像“打不开”。
        // 用一次 eval 确认 webview 还活着，不活就销毁重建。
        let alive = view.eval("void 0").is_ok();
        if alive {
            let _ = window.show();
            let _ = window.set_focus();
            let _ = view.set_focus();
            return Ok(());
        }
        let _ = window.destroy();
    }
    let root = crate::capability::plugin::plugin_execution_dir(&plugin)
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let relative_entry = entry
        .strip_prefix(&root)
        .map_err(|_| "plugin view entry is outside plugin directory")?
        .to_string_lossy()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string();
    let resource = format!(
        "plugin-ui://localhost/{}/{}/{}",
        plugin.id, view.id, relative_entry
    );
    let plugin_log_name = format!("{}/{}", plugin.id, view.id);
    let builder = WebviewWindowBuilder::new(
        app,
        &label,
        WebviewUrl::CustomProtocol(resource.parse().map_err(|_| "plugin view URL is invalid")?),
    );
    // Reuse the main window's Wry context key as well as WebView2's profile.
    // A second context with the same environment override can fail native
    // creation asynchronously while leaving a phantom Tauri resource behind.
    let builder = if let Some(directory) = crate::store::paths::explicit_webview_user_data_dir() {
        builder.data_directory(directory)
    } else {
        builder
    };
    builder
        .title(&view.title)
        .inner_size(1100.0, 760.0)
        .min_inner_size(480.0, 360.0)
        .decorations(false)
        .background_color(tauri::window::Color(245, 246, 244, 255))
        .initialization_script(super::plugin_view_shell::initialization_script(
            &plugin, &view,
        ))
        .resizable(true)
        .visible(view.presentation.is_none())
        .focused(view.presentation.is_none())
        .on_navigation(crate::capability::plugin::is_plugin_ui_navigation)
        .on_page_load(move |window, payload| {
            if let Some(state) = window.app_handle().try_state::<AgentState>() {
                state.approval_manager.add_log(
                    "info",
                    &format!(
                        "插件窗口页面 {:?}: {} ({plugin_log_name})",
                        payload.event(),
                        payload.url()
                    ),
                );
            }
        })
        .build()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Compatibility for host paths that used to stop the embedded runtime.
pub(crate) fn stop_builtin_ai_process() {}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct BuiltinAiSessionSnapshot {
    pub workspace_root: String,
    pub url: String,
    pub focus_workspace: bool,
    pub notice: Option<String>,
}

pub(crate) fn builtin_ai_history_controls() -> Result<Vec<(String, BuiltinAiProxyControl)>, String>
{
    Ok(Vec::new())
}

pub(crate) fn plugin_view_window_label(plugin_id: &str, view_id: &str) -> String {
    format!(
        "plugin-view-{}-{}",
        sanitize_window_label(plugin_id),
        sanitize_window_label(view_id)
    )
}

fn sanitize_window_label(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn extension_icon_response(request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let result = (|| -> Result<Response<Vec<u8>>, String> {
        let url = url::Url::parse(&request.uri().to_string())
            .map_err(|error| format!("图标 URL 无效: {error}"))?;
        if url.host_str() != Some("localhost") {
            return Err("图标 URL 主机无效".into());
        }
        let name = url
            .path()
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or_default();
        let (bytes, content_type) = crate::app::extension_icons::read_cached_icon(name)?;
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", content_type)
            .header(
                "Content-Security-Policy",
                "default-src 'none'; img-src data:; style-src 'unsafe-inline'",
            )
            .header("X-Content-Type-Options", "nosniff")
            .header("Cache-Control", "public, max-age=31536000, immutable")
            .body(bytes)
            .map_err(|error| error.to_string())
    })();
    result.unwrap_or_else(|error| {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header("Content-Type", "text/plain; charset=utf-8")
            .header("X-Content-Type-Options", "nosniff")
            .body(error.into_bytes())
            .unwrap_or_else(|_| Response::new(Vec::new()))
    })
}

fn plugin_ui_response(request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    const MAX_PLUGIN_UI_RESOURCE_BYTES: u64 = 64 * 1024 * 1024;
    let result = (|| -> Result<Response<Vec<u8>>, Box<dyn std::error::Error>> {
        let url = url::Url::parse(&request.uri().to_string())?;
        let (body, content_type) = if let Some(bytes) =
            crate::capability::plugin::embedded_plugin_sdk_resource(&url)?
        {
            (bytes.to_vec(), "text/javascript; charset=utf-8")
        } else {
            let (path, content_type) = crate::capability::plugin::resolve_plugin_ui_resource(&url)?;
            if std::fs::metadata(&path)?.len() > MAX_PLUGIN_UI_RESOURCE_BYTES {
                return Err(format!(
                    "plugin UI resource exceeds {MAX_PLUGIN_UI_RESOURCE_BYTES} bytes"
                )
                .into());
            }
            let bytes = std::fs::read(path)?;
            let bytes = if content_type.starts_with("text/css") {
                super::plugin_view_shell::adapt_stylesheet(bytes)
            } else {
                bytes
            };
            (bytes, content_type)
        };
        Ok(Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", content_type)
            .header("Content-Security-Policy", "default-src 'self' data: blob: https: http:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; script-src 'self' 'unsafe-inline' https: http:; style-src 'self' 'unsafe-inline' https: http:; connect-src *; img-src 'self' data: blob: https: http:; media-src 'self' data: blob: https: http:")
            .header("X-Content-Type-Options", "nosniff")
            // 插件视图直接从源码或已安装目录读取。WebView2 默认可能缓存
            // 自定义协议响应，源码更新后页面仍显示旧 HTML/CSS/JS。
            .header("Cache-Control", "no-store")
            .body(body)?)
    })();
    result.unwrap_or_else(|error| {
        let status = if error.to_string().contains("exceeds") {
            StatusCode::from_u16(413).unwrap_or(StatusCode::NOT_FOUND)
        } else {
            StatusCode::NOT_FOUND
        };
        Response::builder()
            .status(status)
            .header("Content-Type", "text/html; charset=utf-8")
            .header("X-Content-Type-Options", "nosniff")
            .body(format!(
                "<!doctype html><meta charset=\"utf-8\"><title>插件页面加载失败</title><body style=\"font-family:Segoe UI,Microsoft YaHei,sans-serif;padding:32px;color:#172033\"><h1>插件页面加载失败</h1><pre style=\"white-space:pre-wrap\">{}</pre></body>",
                escape_html(&error.to_string())
            ).into_bytes())
            .unwrap_or_else(|_| Response::new(Vec::new()))
    })
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TrayAppearance {
    size: i32,
    light_taskbar: Option<bool>,
}

#[cfg(windows)]
fn tray_appearance() -> TrayAppearance {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};

    // Windows allows different themes for the taskbar and application windows.
    let light_taskbar = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|key| key.get_value::<u32, _>("SystemUsesLightTheme"))
        .ok()
        .map(|value| value != 0);
    TrayAppearance {
        // SAFETY: GetSystemMetrics only reads a system setting, no pointers.
        size: unsafe { GetSystemMetrics(SM_CXSMICON) },
        light_taskbar,
    }
}

#[cfg(not(windows))]
fn tray_appearance() -> TrayAppearance {
    TrayAppearance {
        size: 64,
        light_taskbar: None,
    }
}

fn make_tray_icon(appearance: TrayAppearance) -> tauri::Result<tauri::image::Image<'static>> {
    use tauri::image::Image;
    let Some(light) = appearance.light_taskbar else {
        return Image::from_bytes(include_bytes!("../../icons/himind-tray.png"));
    };
    let bytes: &[u8] = match appearance.size {
        ..=18 => include_bytes!("../../icons/tray-16.png"),
        19..=22 => include_bytes!("../../icons/tray-20.png"),
        23..=27 => include_bytes!("../../icons/tray-24.png"),
        28..=36 => include_bytes!("../../icons/tray-32.png"),
        _ => include_bytes!("../../icons/tray-48.png"),
    };
    let image = Image::from_bytes(bytes)?;
    if light {
        return Ok(image);
    }
    let mut pixels = image.rgba().to_vec();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel[..3].fill(255);
    }
    Ok(Image::new_owned(pixels, image.width(), image.height()))
}

#[cfg(test)]
mod tray_icon_tests {
    use super::{make_tray_icon, TrayAppearance};

    #[test]
    fn embedded_tray_icon_is_valid_rgba() {
        let icon = make_tray_icon(TrayAppearance {
            size: 64,
            light_taskbar: None,
        })
        .unwrap();
        assert_eq!((icon.width(), icon.height()), (64, 64));
        assert_eq!(icon.rgba().len(), 64 * 64 * 4);
        assert!(icon.rgba().chunks_exact(4).any(|p| p == [52, 74, 212, 255]));
    }

    #[test]
    fn taskbar_theme_preserves_the_transparent_mark_at_each_scale() {
        for size in [16, 20, 24, 32, 48] {
            let render = |light| {
                make_tray_icon(TrayAppearance {
                    size,
                    light_taskbar: Some(light),
                })
                .unwrap()
            };
            let ink = render(true);
            let white = render(false);
            assert_eq!(ink.width(), size as u32);
            assert_eq!(white.height(), size as u32);
            let pixels = ink.rgba().chunks_exact(4);
            assert!(pixels.clone().any(|p| p[3] == 0));
            assert!(pixels.clone().any(|p| p == [24, 35, 55, 255]));
            for (a, b) in pixels.zip(white.rgba().chunks_exact(4)) {
                assert_eq!(a[3], b[3]);
                assert_eq!(b[..3], [255; 3]);
            }
        }
    }
}

#[cfg(test)]
mod internal_window_filter_tests {
    use super::should_hide_internal_window;

    #[test]
    fn preserves_tao_event_target_used_by_app_exit() {
        assert!(!should_hide_internal_window("Tao Thread Event Target"));
        assert!(should_hide_internal_window("internal-sic"));
    }
}
