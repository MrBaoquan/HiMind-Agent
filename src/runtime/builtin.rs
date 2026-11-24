use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::error::Error;
use std::path::{Path, PathBuf};

use crate::api::types::{RuntimeInstallationReport, Task};
use crate::runtime::{deepseek_harness, AgentRunEnvelope, PROVIDER_BUILTIN};
use crate::Options;

pub(crate) const ENGINE_ID: &str = "deepseek-harness";
pub(crate) const CONTRACT_VERSION: u32 = 1;

/// Product-facing runtime boundary. The active implementation can change
/// without leaking its process, profile, or event details into the app layer.
trait AIRuntimeAdapter: Sync {
    fn probe(&self) -> RuntimeInstallationReport;
    fn status(&self) -> BuiltinAIRuntimeStatus;
    fn check_update(
        &self,
        options: &Options,
        client_instance_id: &str,
    ) -> Result<BuiltinAIRuntimeUpdateStatus, String>;
    fn install(
        &self,
        options: &Options,
        client_instance_id: &str,
        report_progress: &mut dyn FnMut(&str, u8, &str),
    ) -> Result<BuiltinAIRuntimeStatus, String>;
    fn update(
        &self,
        options: &Options,
        client_instance_id: &str,
        report_progress: &mut dyn FnMut(&str, u8, &str),
    ) -> Result<BuiltinAIRuntimeStatus, String>;
    fn uninstall(
        &self,
        report_progress: &mut dyn FnMut(&str, u8, &str),
    ) -> Result<BuiltinAIRuntimeStatus, String>;
    fn prepare_interactive_launch(
        &self,
        options: &Options,
        workspace: Option<&Path>,
    ) -> Result<BuiltinAIInteractiveLaunch, String>;
    fn prepare_interactive_launch_allow_degraded(
        &self,
        options: &Options,
        workspace: Option<&Path>,
    ) -> Result<BuiltinAIInteractiveLaunch, String>;
    fn interactive_tool_context_summary(
        &self,
        options: &Options,
    ) -> Result<BuiltinAIToolContextSummary, String>;
    fn interactive_event_projector(&self) -> BuiltinAIEventProjector;
    fn execute(
        &self,
        client: &Client,
        options: &Options,
        agent_id: &str,
        task: &Task,
        envelope: &AgentRunEnvelope,
    ) -> Result<Value, Box<dyn Error>>;
}

struct DeepSeekHarnessAdapter;

static ACTIVE_RUNTIME_ADAPTER: DeepSeekHarnessAdapter = DeepSeekHarnessAdapter;

fn active_adapter() -> &'static dyn AIRuntimeAdapter {
    &ACTIVE_RUNTIME_ADAPTER
}

/// Runtime 引擎的启动描述 → 产品边界描述。这里是唯一一处字段映射，
/// 避免两条入口（严格 / 可降级）各写一份而漏掉新增字段。
fn from_engine_launch(
    launch: Result<deepseek_harness::InteractiveLaunch, String>,
) -> Result<BuiltinAIInteractiveLaunch, String> {
    launch.map(|launch| BuiltinAIInteractiveLaunch {
        executable: launch.executable,
        home: launch.home,
        workspace: launch.workspace,
        user_id: launch.user_id,
        api_key: launch.api_key,
        api_key_env: launch.api_key_env,
        base_url: launch.base_url,
        agent_patch: launch.agent_patch,
        default_model: launch.default_model,
        models: launch.models,
        credential_fingerprint: launch.credential_fingerprint,
        catalog_fingerprint: launch.catalog_fingerprint,
        permission_mode: launch.permission_mode,
        service_source: launch.service_source,
        control_plane_notice: launch.control_plane_notice,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct BuiltinAIRuntimeEvent {
    pub schema_version: u32,
    pub session_id: String,
    pub event_id: String,
    pub sequence: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub turn_id: String,
    pub event_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    /// Provider-native activity identity used only to pair a tool start with
    /// its completion. It is never interpreted as a command or tool payload.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub activity_id: String,
    /// The original DSH server-request correlation. It is only present for
    /// approval/question waits and is echoed verbatim by a later response.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub request_rpc_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub approval_id: String,
    /// Sanitized question metadata (question text/options only; no tool
    /// arguments or internal runtime payloads).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question_payload: Option<Value>,
    pub occurred_at_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct BuiltinAIRuntimeStatus {
    pub provider: String,
    pub status: String,
    pub version: String,
    pub compatible: bool,
    pub compatible_with_agent: bool,
    pub min_agent_version: String,
    pub max_agent_version: String,
    pub capabilities: Vec<String>,
    pub message: String,
    pub diagnostics: BuiltinAIRuntimeDiagnostics,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct BuiltinAIRuntimeUpdateStatus {
    pub update_available: bool,
    pub current_version: String,
    pub available_version: String,
    pub release_notes: String,
    pub mandatory: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct BuiltinAIToolContextSummary {
    pub skills: usize,
    pub mcp_services: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct BuiltinAIInteractiveLaunch {
    pub executable: PathBuf,
    pub home: PathBuf,
    pub workspace: PathBuf,
    pub user_id: String,
    pub api_key: String,
    pub api_key_env: Option<String>,
    pub base_url: String,
    pub agent_patch: PathBuf,
    pub default_model: String,
    pub models: Vec<String>,
    pub credential_fingerprint: String,
    pub catalog_fingerprint: String,
    pub permission_mode: &'static str,
    /// `managed` / `custom` / `native`：本次会话模型凭据的真实来源。
    pub service_source: &'static str,
    /// 非空表示会话按本机配置降级启动，内容是需要向用户解释的真实原因。
    pub control_plane_notice: String,
}

pub(crate) struct BuiltinAIEventProjector {
    inner: deepseek_harness::InteractiveEventProjector,
}

impl BuiltinAIEventProjector {
    pub(crate) fn current_turn(&self, session_id: &str) -> String {
        self.inner.current_turn(session_id).to_string()
    }

    pub(crate) fn checkpoint(&self, session_id: &str) -> Result<Value, String> {
        self.inner.checkpoint(session_id)
    }

    pub(crate) fn restore(&mut self, session_id: &str, value: &Value) -> Result<(), String> {
        self.inner.restore(session_id, value)
    }

    pub(crate) fn project(&mut self, message: &Value) -> Option<BuiltinAIRuntimeEvent> {
        self.inner.project(message)
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct BuiltinAIRuntimeDiagnostics {
    pub engine_id: String,
    pub executable_path: String,
    pub contract_version: u32,
    pub update_mode: String,
}

pub(crate) fn probe() -> RuntimeInstallationReport {
    active_adapter().probe()
}

pub(crate) fn status() -> BuiltinAIRuntimeStatus {
    active_adapter().status()
}

/// Ensure the installed Runtime exactly matches the version embedded in this Agent.
pub(crate) fn ensure_installed_runtime_matches(options: &Options) -> Option<String> {
    deepseek_harness::ensure_installed_runtime_matches(options)
}

pub(crate) fn check_update(
    options: &Options,
    client_instance_id: &str,
) -> Result<BuiltinAIRuntimeUpdateStatus, String> {
    active_adapter().check_update(options, client_instance_id)
}

pub(crate) fn install(
    options: &Options,
    client_instance_id: &str,
) -> Result<BuiltinAIRuntimeStatus, String> {
    let mut ignore_progress = |_: &str, _: u8, _: &str| {};
    install_with_progress(options, client_instance_id, &mut ignore_progress)
}

pub(crate) fn install_with_progress(
    options: &Options,
    client_instance_id: &str,
    report_progress: &mut dyn FnMut(&str, u8, &str),
) -> Result<BuiltinAIRuntimeStatus, String> {
    active_adapter().install(options, client_instance_id, report_progress)
}

/// Install the built-in Runtime and report capabilities that could not be
/// verified on this machine. Degraded capabilities are dropped from the
/// installed contract rather than failing the installation: a workstation
/// without screen-control permission must still be able to run the Agent.
pub(crate) fn install_with_report(
    options: &Options,
    client_instance_id: &str,
    report_progress: &mut dyn FnMut(&str, u8, &str),
) -> Result<
    (
        BuiltinAIRuntimeStatus,
        Vec<deepseek_harness::RuntimeCapabilityDegradation>,
    ),
    String,
> {
    deepseek_harness::install_with_report(options, client_instance_id, report_progress)
        .map(|(status, degraded)| (from_engine_status(status), degraded))
        .map_err(productize_runtime_error)
}

pub(crate) fn update_with_progress(
    options: &Options,
    client_instance_id: &str,
    report_progress: &mut dyn FnMut(&str, u8, &str),
) -> Result<BuiltinAIRuntimeStatus, String> {
    active_adapter().update(options, client_instance_id, report_progress)
}

pub(crate) fn uninstall_with_progress(
    report_progress: &mut dyn FnMut(&str, u8, &str),
) -> Result<BuiltinAIRuntimeStatus, String> {
    active_adapter().uninstall(report_progress)
}

pub(crate) fn prepare_interactive_launch(
    options: &Options,
    workspace: Option<&Path>,
) -> Result<BuiltinAIInteractiveLaunch, String> {
    active_adapter().prepare_interactive_launch(options, workspace)
}

pub(crate) fn prepare_interactive_launch_allow_degraded(
    options: &Options,
    workspace: Option<&Path>,
) -> Result<BuiltinAIInteractiveLaunch, String> {
    active_adapter().prepare_interactive_launch_allow_degraded(options, workspace)
}

pub(crate) fn interactive_tool_context_summary(
    options: &Options,
) -> Result<BuiltinAIToolContextSummary, String> {
    active_adapter().interactive_tool_context_summary(options)
}

pub(crate) fn interactive_home_path() -> Result<PathBuf, String> {
    deepseek_harness::interactive_home_path()
}

pub(crate) fn interactive_executable() -> Result<PathBuf, String> {
    deepseek_harness::interactive_executable()
}

pub(crate) fn recent_interactive_workspace() -> Option<PathBuf> {
    deepseek_harness::recent_interactive_workspace()
}

pub(crate) fn interactive_event_projector() -> BuiltinAIEventProjector {
    active_adapter().interactive_event_projector()
}

pub(crate) fn execute(
    client: &Client,
    options: &Options,
    agent_id: &str,
    task: &Task,
    envelope: &AgentRunEnvelope,
) -> Result<Value, Box<dyn Error>> {
    active_adapter().execute(client, options, agent_id, task, envelope)
}

impl AIRuntimeAdapter for DeepSeekHarnessAdapter {
    fn probe(&self) -> RuntimeInstallationReport {
        deepseek_harness::probe()
    }

    fn status(&self) -> BuiltinAIRuntimeStatus {
        from_engine_status(deepseek_harness::status())
    }

    fn check_update(
        &self,
        options: &Options,
        client_instance_id: &str,
    ) -> Result<BuiltinAIRuntimeUpdateStatus, String> {
        deepseek_harness::check_update(options, client_instance_id)
            .map(|update| BuiltinAIRuntimeUpdateStatus {
                update_available: update.update_available,
                current_version: update.current_version,
                available_version: update.available_version,
                release_notes: update.release_notes,
                mandatory: update.mandatory,
            })
            .map_err(productize_runtime_error)
    }

    fn install(
        &self,
        options: &Options,
        client_instance_id: &str,
        report_progress: &mut dyn FnMut(&str, u8, &str),
    ) -> Result<BuiltinAIRuntimeStatus, String> {
        deepseek_harness::install_with_progress(options, client_instance_id, report_progress)
            .map(from_engine_status)
            .map_err(productize_runtime_error)
    }

    fn update(
        &self,
        options: &Options,
        client_instance_id: &str,
        report_progress: &mut dyn FnMut(&str, u8, &str),
    ) -> Result<BuiltinAIRuntimeStatus, String> {
        deepseek_harness::update_with_progress(options, client_instance_id, report_progress)
            .map(from_engine_status)
            .map_err(productize_runtime_error)
    }

    fn uninstall(
        &self,
        report_progress: &mut dyn FnMut(&str, u8, &str),
    ) -> Result<BuiltinAIRuntimeStatus, String> {
        deepseek_harness::uninstall_with_progress(report_progress)
            .map(from_engine_status)
            .map_err(productize_runtime_error)
    }

    fn prepare_interactive_launch(
        &self,
        options: &Options,
        workspace: Option<&Path>,
    ) -> Result<BuiltinAIInteractiveLaunch, String> {
        from_engine_launch(deepseek_harness::prepare_interactive_launch(
            options, workspace,
        ))
    }

    fn prepare_interactive_launch_allow_degraded(
        &self,
        options: &Options,
        workspace: Option<&Path>,
    ) -> Result<BuiltinAIInteractiveLaunch, String> {
        from_engine_launch(deepseek_harness::prepare_interactive_launch_allow_degraded(
            options, workspace,
        ))
    }

    fn interactive_tool_context_summary(
        &self,
        options: &Options,
    ) -> Result<BuiltinAIToolContextSummary, String> {
        deepseek_harness::interactive_tool_context_summary(options).map(|summary| {
            BuiltinAIToolContextSummary {
                skills: summary.skills,
                mcp_services: summary.mcp_services,
            }
        })
    }

    fn interactive_event_projector(&self) -> BuiltinAIEventProjector {
        BuiltinAIEventProjector {
            inner: deepseek_harness::InteractiveEventProjector::default(),
        }
    }

    fn execute(
        &self,
        client: &Client,
        options: &Options,
        agent_id: &str,
        task: &Task,
        envelope: &AgentRunEnvelope,
    ) -> Result<Value, Box<dyn Error>> {
        deepseek_harness::execute(client, options, agent_id, task, envelope)
    }
}

fn from_engine_status(
    engine: deepseek_harness::DeepSeekHarnessRuntimeStatus,
) -> BuiltinAIRuntimeStatus {
    let ready = engine.status == "ready" && engine.cli_compatible;
    BuiltinAIRuntimeStatus {
        provider: PROVIDER_BUILTIN.to_string(),
        status: if engine.status == "retired" {
            "retired"
        } else if ready {
            "ready"
        } else {
            "unavailable"
        }
        .to_string(),
        version: engine.version,
        compatible: ready,
        compatible_with_agent: engine.compatible_with_agent,
        min_agent_version: engine.min_agent_version,
        max_agent_version: engine.max_agent_version,
        capabilities: engine.capabilities,
        message: if engine.status == "retired" {
            "内嵌 DSH 已退役，请选择已安装的官方执行器。".to_string()
        } else if ready {
            "HiMind AI 已就绪。".to_string()
        } else if !engine.compatible_with_agent {
            "HiMind AI 运行时与当前 Agent 版本不兼容。".to_string()
        } else {
            "HiMind AI 运行时尚未安装或需要修复。".to_string()
        },
        diagnostics: BuiltinAIRuntimeDiagnostics {
            engine_id: ENGINE_ID.to_string(),
            executable_path: engine.executable_path,
            contract_version: CONTRACT_VERSION,
            update_mode: "retired".to_string(),
        },
    }
}

fn productize_runtime_error(error: String) -> String {
    error
        .replace("DeepSeek Harness Runtime", "HiMind AI 运行时")
        .replace("Dashboard Runtime", "HiMind AI 运行时")
        .replace("Runtime", "运行时")
        .replace("manifest", "安装清单")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_status_is_projected_to_stable_product_contract() {
        let status = from_engine_status(deepseek_harness::DeepSeekHarnessRuntimeStatus {
            provider: "internal-engine".to_string(),
            status: "ready".to_string(),
            version: "1.2.3".to_string(),
            cli_compatible: true,
            executable_path: "engine.cmd".to_string(),
            install_command: String::new(),
            message: String::new(),
            candidate: false,
            compatible_with_agent: true,
            min_agent_version: "0.3.0".to_string(),
            max_agent_version: String::new(),
            capabilities: vec!["interactive".to_string(), "workflow".to_string()],
        });
        assert_eq!(status.provider, PROVIDER_BUILTIN);
        assert_eq!(status.status, "ready");
        assert_eq!(status.diagnostics.engine_id, ENGINE_ID);
        assert!(!status.message.contains("DeepSeek"));
    }

    #[test]
    fn runtime_errors_do_not_leak_internal_product_names() {
        let error = productize_runtime_error(
            "Dashboard Runtime manifest for DeepSeek Harness Runtime is invalid".to_string(),
        );
        assert!(!error.contains("DeepSeek"));
        assert!(!error.contains("Dashboard Runtime"));
        assert!(error.contains("HiMind AI 运行时"));
        assert!(error.contains("安装清单"));
    }

    #[test]
    fn incompatible_runtime_is_not_projected_as_ready() {
        let status = from_engine_status(deepseek_harness::DeepSeekHarnessRuntimeStatus {
            provider: "internal-engine".to_string(),
            status: "incompatible".to_string(),
            version: "1.2.3".to_string(),
            cli_compatible: true,
            executable_path: "engine.cmd".to_string(),
            install_command: String::new(),
            message: "当前 Agent 低于运行时要求".to_string(),
            candidate: false,
            compatible_with_agent: false,
            min_agent_version: "99.0.0".to_string(),
            max_agent_version: String::new(),
            capabilities: Vec::new(),
        });
        assert!(!status.compatible);
        assert!(status.message.contains("不兼容"));
    }
}
