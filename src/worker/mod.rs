use reqwest::{blocking::Client, StatusCode};
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::api::client::{
    heartbeat_with_runtime_installations, load_or_register, poll_tasks, register_agent,
};
use crate::api::distribution::load_or_register as load_distribution;
use crate::app::control_plane_provider;
use crate::approval::manager::ApprovalManager;
use crate::store::types::LocalWorkerStatus;
use crate::{execute_task, flush_report_outbox, Options, VERSION};

struct HeartbeatLoop {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

struct ExtensionReconcileLoop {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

struct UpdateCheckLoop {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for HeartbeatLoop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ExtensionReconcileLoop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for UpdateCheckLoop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn run_loop(
    options: Options,
    worker_status: Option<Arc<Mutex<LocalWorkerStatus>>>,
    approval_mgr: Option<Arc<ApprovalManager>>,
) -> Result<(), Box<dyn Error>> {
    if !control_plane_provider::available(&options) {
        set_status(&worker_status, "not_applicable", false, "", "");
        return Ok(());
    }
    let connect_started = Instant::now();
    if let Some(logs) = approval_mgr.as_ref() {
        logs.add_log("info", "Dashboard Worker 开始连接");
    }
    let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
    set_status(
        &worker_status,
        "connecting",
        false,
        "",
        "正在连接 Dashboard 任务 Worker",
    );
    let mut state = if options.reenroll {
        register_agent(
            &client,
            &options.api_base(),
            &options.state_path,
            VERSION,
            &options.enrollment_token,
        )
    } else {
        load_or_register(
            &client,
            &options.api_base(),
            &options.state_path,
            VERSION,
            &options.enrollment_token,
        )
    }?;
    if crate::api::client::agent_credential_rotation_due(&state) {
        state = match crate::api::client::rotate_agent_credential(
            &client,
            &options.api_base(),
            &options.state_path,
            &state,
        ) {
            Ok(rotated) => rotated,
            Err(error) => {
                eprintln!("Agent credential rotation deferred: {error}");
                load_or_register(
                    &client,
                    &options.api_base(),
                    &options.state_path,
                    VERSION,
                    &options.enrollment_token,
                )?
            }
        };
    }
    options.set_agent_credential(&state.credential);
    let identity_generation = options.identity_generation();
    let distribution_state =
        match load_distribution_client(&client, &options, &state.device_id, &state.agent_id) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("Distribution client registration deferred: {error}");
                None
            }
        };
    crate::api::oauth::cache_registration_access(&options, &state);
    set_status(&worker_status, "online", true, &state.agent_id, "");
    if let Some(logs) = approval_mgr.as_ref() {
        logs.add_log(
            "info",
            &format!(
                "Dashboard Worker 已连接，耗时 {} ms，Agent {}",
                connect_started.elapsed().as_millis(),
                state.agent_id
            ),
        );
    }
    flush_report_outbox(&client, &options, &state.agent_id);
    match crate::approval::remote::flush_approval_decision_outbox(&options) {
        Ok(count) if count > 0 => {
            if let Some(logs) = approval_mgr.as_ref() {
                logs.add_log("info", &format!("已重放 {count} 条本地审批决定"));
            }
        }
        Ok(_) => {}
        Err(error) => eprintln!("approval decision outbox replay failed: {error}"),
    }
    crate::app::plugin_manager::flush_status_outbox(&options, &state.agent_id);

    println!(
        "agent {} connected to {}",
        state.agent_id,
        options.api_base()
    );
    let restart_requested = Arc::new(AtomicBool::new(false));
    let heartbeat_stop = Arc::new(AtomicBool::new(false));
    let heartbeat_stop_for_thread = Arc::clone(&heartbeat_stop);
    let heartbeat_status = worker_status.clone();
    let heartbeat_client = client.clone();
    let heartbeat_options = options.clone();
    let heartbeat_logs = approval_mgr.clone();
    let heartbeat_agent_id = state.agent_id.clone();
    let mut heartbeat_agent_state = state.clone();
    let heartbeat_interval = options.interval_seconds.max(1);
    let heartbeat_restart_requested = Arc::clone(&restart_requested);
    let heartbeat_thread = thread::spawn(move || {
        const HEARTBEAT_FAILURE_OFFLINE_THRESHOLD: u32 = 3;
        let mut runtime_installations = crate::runtime::probe_installations();
        let mut last_runtime_probe = Instant::now();
        let mut last_identity_error = String::new();
        let mut last_heartbeat_error = String::new();
        let mut heartbeat_failures: u32 = 0;
        while !heartbeat_stop_for_thread.load(Ordering::Relaxed) {
            if !control_plane_provider::available(&heartbeat_options) {
                set_status(&heartbeat_status, "not_applicable", false, "", "");
                break;
            }
            if heartbeat_options.identity_generation() != identity_generation {
                heartbeat_restart_requested.store(true, Ordering::SeqCst);
                break;
            }
            if crate::api::client::agent_credential_rotation_due(&heartbeat_agent_state) {
                heartbeat_agent_state = match crate::api::client::rotate_agent_credential(
                    &heartbeat_client,
                    &heartbeat_options.api_base(),
                    &heartbeat_options.state_path,
                    &heartbeat_agent_state,
                ) {
                    Ok(rotated) => rotated,
                    Err(error) => {
                        eprintln!("Agent credential rotation deferred: {error}");
                        match load_or_register(
                            &heartbeat_client,
                            &heartbeat_options.api_base(),
                            &heartbeat_options.state_path,
                            VERSION,
                            &heartbeat_options.enrollment_token,
                        ) {
                            Ok(recovered) => recovered,
                            Err(recovery_error) => {
                                if let Some(logs) = heartbeat_logs.as_ref() {
                                    logs.add_log(
                                        "error",
                                        &format!("Agent 凭据轮换恢复失败: {recovery_error}"),
                                    );
                                }
                                set_status(
                                    &heartbeat_status,
                                    "offline",
                                    false,
                                    &heartbeat_agent_id,
                                    &format!("Dashboard Agent 凭据轮换恢复失败：{recovery_error}"),
                                );
                                break;
                            }
                        }
                    }
                };
                heartbeat_options.set_agent_credential(&heartbeat_agent_state.credential);
                heartbeat_restart_requested.store(true, Ordering::SeqCst);
                break;
            }
            let heartbeat_credential = heartbeat_options.agent_credential();
            let remote_execution =
                crate::app::remote_execution::load(&heartbeat_options.state_path)
                    .unwrap_or_default()
                    .into();
            if last_runtime_probe.elapsed() >= Duration::from_secs(5 * 60) {
                runtime_installations = crate::runtime::probe_installations();
                last_runtime_probe = Instant::now();
            }
            // ADR 0118：每次心跳带上本机客户端注册事实（读簿记，不含凭据）。
            let ai_client_bindings =
                crate::app::ai_provider_import::heartbeat_ai_client_bindings(&heartbeat_options);
            match heartbeat_with_runtime_installations(
                &heartbeat_client,
                &heartbeat_options.api_base(),
                &heartbeat_agent_id,
                &heartbeat_credential,
                Some(&runtime_installations),
                Some(&remote_execution),
                crate::svn::service::local_svn_username().as_deref(),
                (!ai_client_bindings.is_null()).then_some(&ai_client_bindings),
            ) {
                Ok(true) => {
                    heartbeat_failures = 0;
                    if !last_heartbeat_error.is_empty() {
                        if let Some(logs) = heartbeat_logs.as_ref() {
                            logs.add_log("info", "Dashboard 心跳已恢复");
                        }
                        last_heartbeat_error.clear();
                    }
                    set_status(&heartbeat_status, "online", true, &heartbeat_agent_id, "");
                    // The SVN account is chosen locally by the user and is
                    // deliberately unrelated to the Dashboard session user, so
                    // the worker only reports whether one is configured. Nothing
                    // is derived from the Dashboard identity any more.
                    match crate::svn::service::local_svn_username() {
                        Some(username) => {
                            if !last_identity_error.is_empty() {
                                if let Some(logs) = heartbeat_logs.as_ref() {
                                    logs.add_log(
                                        "info",
                                        &format!("本机 SVN 账号已配置：{username}"),
                                    );
                                }
                                last_identity_error.clear();
                            }
                        }
                        None => {
                            let message =
                                "本机尚未配置 SVN 账号，展项仓库相关任务无法执行".to_string();
                            if message != last_identity_error {
                                if let Some(logs) = heartbeat_logs.as_ref() {
                                    logs.add_log("warn", &message);
                                }
                                last_identity_error = message.clone();
                            }
                        }
                    }
                    crate::app::plugin_manager::flush_status_outbox(
                        &heartbeat_options,
                        &heartbeat_agent_id,
                    );
                    match crate::approval::remote::flush_approval_decision_outbox(
                        &heartbeat_options,
                    ) {
                        Ok(count) if count > 0 => {
                            if let Some(logs) = heartbeat_logs.as_ref() {
                                logs.add_log("info", &format!("已重放 {count} 条本地审批决定"));
                            }
                        }
                        Ok(_) => {}
                        Err(error) => eprintln!("approval decision outbox replay failed: {error}"),
                    }
                }
                Ok(false) => {
                    if let Some(logs) = heartbeat_logs.as_ref() {
                        logs.add_log("error", "Dashboard Agent 凭据已失效，Worker 将自动重连");
                    }
                    set_status(
                        &heartbeat_status,
                        "offline",
                        false,
                        "",
                        "HiMind 账号凭据已失效，需要管理员重新授权",
                    );
                    heartbeat_restart_requested.store(true, Ordering::SeqCst);
                    break;
                }
                Err(error) => {
                    heartbeat_failures = heartbeat_failures.saturating_add(1);
                    let message = error.to_string();
                    if message != last_heartbeat_error {
                        if let Some(logs) = heartbeat_logs.as_ref() {
                            logs.add_log("warn", &format!("Dashboard Agent 心跳失败: {message}"));
                        }
                        last_heartbeat_error = message.clone();
                    }
                    set_status(
                        &heartbeat_status,
                        if heartbeat_failures >= HEARTBEAT_FAILURE_OFFLINE_THRESHOLD {
                            "offline"
                        } else {
                            "connecting"
                        },
                        false,
                        &heartbeat_agent_id,
                        &format!("Dashboard Agent 心跳失败：{message}"),
                    )
                }
            }
            for _ in 0..heartbeat_interval {
                if heartbeat_stop_for_thread.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
    });
    let _heartbeat_loop = HeartbeatLoop {
        stop: heartbeat_stop,
        handle: Some(heartbeat_thread),
    };

    let update_stop = Arc::new(AtomicBool::new(false));
    let update_stop_for_thread = Arc::clone(&update_stop);
    let update_client = client.clone();
    let update_options = options.clone();
    let update_device_id = state.device_id.clone();
    let update_agent_id = state.agent_id.clone();
    let update_thread = thread::spawn(move || {
        let mut distribution_state = distribution_state;
        while !update_stop_for_thread.load(Ordering::Relaxed) {
            if !control_plane_provider::available(&update_options) {
                break;
            }
            if distribution_state.is_none() {
                distribution_state = match load_distribution_client(
                    &update_client,
                    &update_options,
                    &update_device_id,
                    &update_agent_id,
                ) {
                    Ok(value) => value,
                    Err(error) => {
                        eprintln!("Distribution client registration deferred: {error}");
                        None
                    }
                };
            }
            if let Some(state) = distribution_state.as_ref() {
                if let Err(error) = crate::app::update_manager::background_check(
                    &update_client,
                    &update_options,
                    state,
                ) {
                    eprintln!("background Agent update check failed: {error}");
                }
            }
            for _ in 0..60 {
                if update_stop_for_thread.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
    });
    let _update_check_loop = UpdateCheckLoop {
        stop: update_stop,
        handle: Some(update_thread),
    };

    // Dashboard policy reconciliation stays on the Dashboard Worker. Local
    // GitHub source and DSH preset reconciliation runs in the Agent service so
    // a Worker credential outage cannot block it.
    let reconcile_stop = Arc::new(AtomicBool::new(false));
    let reconcile_stop_for_thread = Arc::clone(&reconcile_stop);
    let reconcile_options = options.clone();
    let reconcile_agent_id = state.agent_id.clone();
    let reconcile_thread = thread::spawn(move || {
        let mut generation = String::new();
        while !reconcile_stop_for_thread.load(Ordering::Relaxed) {
            if !control_plane_provider::available(&reconcile_options) {
                break;
            }
            if let Err(error) = crate::app::extension_orchestrator::reconcile(
                &reconcile_options,
                &reconcile_agent_id,
                &mut generation,
            ) {
                eprintln!("extension policy reconcile failed: {error}");
            }
            for _ in 0..30 {
                if reconcile_stop_for_thread.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
    });
    let _extension_reconcile_loop = ExtensionReconcileLoop {
        stop: reconcile_stop,
        handle: Some(reconcile_thread),
    };

    let mut poll_retry_delay = Duration::from_secs(2);
    let mut last_poll_error = String::new();
    loop {
        if !control_plane_provider::available(&options) {
            return Ok(());
        }
        if restart_requested.load(Ordering::SeqCst)
            || options.identity_generation() != identity_generation
        {
            return Err("Dashboard Agent 身份已更新，正在重新连接任务 Worker".into());
        }
        let tasks = match poll_tasks(
            &client,
            &options.api_base(),
            &state.agent_id,
            &state.credential,
        ) {
            Ok(tasks) => {
                poll_retry_delay = Duration::from_secs(2);
                if !last_poll_error.is_empty() {
                    if let Some(logs) = approval_mgr.as_ref() {
                        logs.add_log("info", "Dashboard 任务轮询已恢复");
                    }
                    last_poll_error.clear();
                }
                tasks
            }
            Err(error) if is_transient_dashboard_error(error.as_ref()) => {
                let message = error.to_string();
                if message != last_poll_error {
                    if let Some(logs) = approval_mgr.as_ref() {
                        logs.add_log(
                            "warn",
                            &format!("Dashboard 任务轮询暂时不可用，将自动重试: {message}"),
                        );
                    }
                    last_poll_error = message.clone();
                }
                set_status(
                    &worker_status,
                    "connecting",
                    false,
                    &state.agent_id,
                    &format!("Dashboard 任务轮询暂时不可用，正在自动重试：{message}"),
                );
                thread::sleep(poll_retry_delay);
                poll_retry_delay = poll_retry_delay
                    .saturating_mul(2)
                    .min(Duration::from_secs(30));
                continue;
            }
            Err(error) => return Err(error),
        };
        for task in tasks {
            // 一个任务失败不能拖垮整个 Worker。任务级失败（例如后台任务缺少已批准的
            // Dashboard Grant、载荷解析失败）只是这个任务的条件不成立，旧实现在这里用
            // `?` 直接结束 run_loop，Worker 断开重连，同一批次里排在后面的任务被丢弃，
            // Dashboard 侧只能等到租约过期。只有连接本身不可用时才重连。
            let task_id = task.id.clone();
            let task_type = task.task_type.clone();
            if let Err(error) = execute_task(
                &client,
                &options,
                &state.agent_id,
                task,
                approval_mgr.as_deref(),
            ) {
                if is_transient_dashboard_error(error.as_ref()) {
                    return Err(error);
                }
                let message = error.to_string();
                if let Some(logs) = approval_mgr.as_ref() {
                    logs.add_log(
                        "error",
                        &format!(
                            "任务未完成，继续处理后续任务: {task_id} ({task_type}) - {message}"
                        ),
                    );
                }
                eprintln!("task {task_id} ({task_type}) did not finish: {message}");
            }
        }
        if options.once {
            break;
        }
    }

    Ok(())
}

fn load_distribution_client(
    client: &Client,
    options: &Options,
    device_id: &str,
    agent_id: &str,
) -> Result<Option<crate::api::distribution::DistributionState>, Box<dyn Error>> {
    load_distribution(
        client,
        &options.api_base(),
        &crate::api::distribution::distribution_state_path(&options.state_path),
        &std::env::var("HIMIND_DISTRIBUTION_PRODUCT_KEY")
            .unwrap_or_else(|_| "himind-agent".to_string()),
        &std::env::var("HIMIND_DISTRIBUTION_CLIENT_KEY")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| device_id.to_string()),
        VERSION,
        &std::env::var("HIMIND_DISTRIBUTION_CHANNEL").unwrap_or_else(|_| "stable".to_string()),
        agent_id,
        &options.agent_credential(),
    )
}

pub(crate) fn run_supervisor(
    options: Options,
    worker_status: Arc<Mutex<LocalWorkerStatus>>,
    approval_mgr: Option<Arc<ApprovalManager>>,
) {
    let mut retry_delay = Duration::from_secs(2);
    loop {
        match run_loop(
            options.clone(),
            Some(Arc::clone(&worker_status)),
            approval_mgr.clone(),
        ) {
            Ok(()) => {
                let independent = !control_plane_provider::available(&options);
                set_status(
                    &Some(Arc::clone(&worker_status)),
                    if independent {
                        "not_applicable"
                    } else {
                        "offline"
                    },
                    false,
                    "",
                    if independent {
                        ""
                    } else {
                        "Dashboard 任务 Worker 已停止"
                    },
                );
                if !independent {
                    break;
                }
                // 关闭「AI 工作台」后保持待命：开关重新打开时自动重新对接，
                // 不需要重启 Agent。
                retry_delay = Duration::from_secs(2);
                while !control_plane_provider::available(&options) {
                    thread::sleep(Duration::from_secs(2));
                }
            }
            Err(error) => {
                let message = error.to_string();
                if let Some(logs) = approval_mgr.as_ref() {
                    logs.add_log(
                        "error",
                        &format!("Dashboard Worker 已停止并准备重连: {message}"),
                    );
                }
                let was_online = worker_status
                    .lock()
                    .map(|state| state.dashboard_worker_online)
                    .unwrap_or(false);
                let current_agent_id = worker_status
                    .lock()
                    .map(|state| state.dashboard_agent_id.clone())
                    .unwrap_or_default();
                if was_online {
                    retry_delay = Duration::from_secs(2);
                }
                set_status(
                    &Some(Arc::clone(&worker_status)),
                    if is_transient_dashboard_error(error.as_ref()) {
                        "connecting"
                    } else {
                        "offline"
                    },
                    false,
                    if is_transient_dashboard_error(error.as_ref()) {
                        &current_agent_id
                    } else {
                        ""
                    },
                    &message,
                );
                eprintln!("agent worker stopped: {}", message);
                thread::sleep(retry_delay);
                retry_delay = retry_delay.saturating_mul(2).min(Duration::from_secs(60));
            }
        }
    }
}

fn set_status(
    status: &Option<Arc<Mutex<LocalWorkerStatus>>>,
    worker_state: &str,
    online: bool,
    agent_id: &str,
    error: &str,
) {
    if let Some(shared) = status {
        if let Ok(mut state) = shared.lock() {
            state.dashboard_worker_online = online;
            state.dashboard_agent_id = agent_id.to_string();
            state.dashboard_worker_error = error.to_string();
            state.dashboard_worker_state = worker_state.to_string();
            state.dashboard_worker_reason_code = match worker_state {
                "online" => "connected_agent_app_worker",
                "connecting" if !error.trim().is_empty() => "connected_agent_app_reconnecting",
                "connecting" => "connected_agent_app_starting",
                "offline" => "connected_agent_app_worker_error",
                "not_applicable" if state.worker_transport == "stdio" => {
                    "stdio_companion_gateway_only"
                }
                "not_applicable" => "independent_mode_no_control_plane",
                _ => "worker_status_unknown",
            }
            .to_string();
        }
    }
}

fn is_transient_dashboard_error(error: &(dyn Error + 'static)) -> bool {
    if let Some(error) = error.downcast_ref::<reqwest::Error>() {
        if error.is_timeout() || error.is_connect() || error.is_request() {
            return true;
        }
        if matches!(
            error.status(),
            Some(
                StatusCode::REQUEST_TIMEOUT
                    | StatusCode::TOO_MANY_REQUESTS
                    | StatusCode::INTERNAL_SERVER_ERROR
                    | StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            )
        ) {
            return true;
        }
    }
    is_transient_dashboard_message(&error.to_string())
}

fn is_transient_dashboard_message(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "408",
        "429",
        "500",
        "502",
        "503",
        "504",
        "timed out",
        "timeout",
        "connection refused",
        "connection reset",
        "connection closed",
        "broken pipe",
        "dns",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::is_transient_dashboard_message;

    #[test]
    fn transient_dashboard_failures_are_retryable() {
        for message in [
            "HTTP status client error (502 Bad Gateway)",
            "connection refused",
            "operation timed out",
            "connection reset by peer",
        ] {
            assert!(is_transient_dashboard_message(message), "{message}");
        }
    }

    #[test]
    fn authentication_failures_are_not_treated_as_transient() {
        assert!(!is_transient_dashboard_message("401 Unauthorized"));
        assert!(!is_transient_dashboard_message(
            "stored Agent credential is no longer valid"
        ));
    }
}
