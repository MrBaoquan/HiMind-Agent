use rand::{distributions::Alphanumeric, Rng, RngCore};
use rusqlite::{backup::Backup, params, Connection, OptionalExtension, TransactionBehavior};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::error::Error;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use toml_edit::{value, DocumentMut, Item, Table};
use url::Url;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::api::ai::{fetch_client_credential, fetch_managed_service_revision, AIClientCredential};

mod antigravity;
mod bindings_store;
pub(crate) mod client_source;
mod client_sqlite;
mod client_transaction;
pub(crate) mod deepseek_harness;
pub(crate) mod deepseek_harness_native;
mod gateway_access;
mod gateway_registration;
mod route_priority;
use crate::app::ai_clients::workbuddy_executable_exists;
use crate::store::ai_services::{AIServiceEndpoint, AIServiceProtocolFamily, CustomAIService};
use crate::Options;
pub(crate) use gateway_access::{
    gateway_legacy_compatibility_status, set_gateway_legacy_compatibility,
    GatewayLegacyCompatibilityInput,
};
pub(crate) use gateway_registration::{
    set_registered_gateway_port, start_registered_gateway, stop_registered_gateway_if_unbound,
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;
const MANAGED_VENDOR: &str = "HiMind";
const CC_SWITCH_PROVIDER_ID: &str = "himind-codex";
const CODEX_HIMIND_MODELS_FILE: &str = "himind-models.json";
// Codex 原生 /responses 第三方网关的目录条目以 cc-switch 的
// `codex_native_responses_template.json` 为对齐基准：中性身份指令 + shell_type
// 走 shell_command（不声明 freeform apply_patch，原生网关可能拒收该自定义工具）。
// 取 cc-switch 的原文，避免自带一段会随 Codex 版本过时的系统提示词。
const CODEX_NATIVE_BASE_INSTRUCTIONS: &str =
    "You are Codex, a coding agent. You and the user share the same workspace and collaborate to achieve the user's goals.";
const CODEX_PROVIDER_ID: &str = "himind";
const KIMI_CODE_PROVIDER_ID: &str = "himind";
const KIMI_CODE_HIMIND_PREFIX: &str = "himind/";
const KIMI_CODE_DEFAULT_CONTEXT: u64 = 1_048_576;
const QWEN_CODE_PROVIDER_ID: &str = "himind";
const QWEN_CODE_ENV_KEY: &str = "HIMIND_API_KEY";
// OpenCode 通过 provider.<id>.npm 指定 AI SDK 适配包：OpenAI Chat 兼容用
// @ai-sdk/openai-compatible，/v1/responses 用 @ai-sdk/openai，Anthropic Messages
// 用 @ai-sdk/anthropic（官方文档点名的包）。
const OPENCODE_PROVIDER_ID: &str = "himind";
const OPENCODE_NPM_OPENAI_COMPATIBLE: &str = "@ai-sdk/openai-compatible";
const OPENCODE_NPM_OPENAI_RESPONSES: &str = "@ai-sdk/openai";
const OPENCODE_NPM_ANTHROPIC: &str = "@ai-sdk/anthropic";
// Claude Code / Claude Desktop 通过 settings env 块注入 Anthropic 协议端点。
// Anthropic SDK 会在 base_url 后追加 /v1/messages，故 base_url 需剥掉网关路径末尾的 /v1。
const CLAUDE_BASE_URL_ENV: &str = "ANTHROPIC_BASE_URL";
const CLAUDE_AUTH_TOKEN_ENV: &str = "ANTHROPIC_AUTH_TOKEN";
const CLAUDE_MODEL_ENV: &str = "ANTHROPIC_MODEL";
const CLAUDE_CUSTOM_MODEL_OPTION: &str = "ANTHROPIC_CUSTOM_MODEL_OPTION";
const CLAUDE_CONTEXT_TOKENS_ENV: &str = "CLAUDE_CODE_MAX_CONTEXT_TOKENS";
const VSCODE_EXTENSION_ID: &str = "himind.himind-ai";
const VSCODE_CHAT_PROVIDER_PROPOSAL: &str = "chatProvider";
// Keep the handoff short-lived, but long enough for a cold VS Code process,
// extension host startup and antivirus scanning on a first-use machine.
const VSCODE_ENROLLMENT_TTL_SECONDS: u64 = 180;
const MIN_SUPPORTED_VSCODE_VERSION: &str = "1.120.0";
const VSCODE_ENROLLMENT_HANDOFF_FILE: &str = "vscode-enrollment-v2.json";
const VSCODE_IMPORT_STATUS_FILE: &str = "vscode-import-status.json";
const IMPORT_BINDINGS_FILE: &str = "ai-provider-import-bindings.json";

#[derive(Debug, Serialize)]
pub(crate) struct VSCodeEnrollmentCredential {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub models: Vec<String>,
    pub expires_at: u64,
    pub import_status_path: String,
}

struct PendingVSCodeEnrollment {
    credential: VSCodeEnrollmentCredential,
    ready: bool,
}

#[derive(Serialize)]
struct VSCodeEnrollmentHandoff<'a> {
    port: u16,
    code: &'a str,
    expires_at: u64,
}

static VSCODE_ENROLLMENTS: OnceLock<Mutex<HashMap<String, PendingVSCodeEnrollment>>> =
    OnceLock::new();
static VSCODE_EXTENSION_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Deserialize)]
pub(crate) struct AIProviderImportRequest {
    pub target: String,
    /// 服务源：`managed`（默认，HiMind Dashboard 分发）或 `custom:<id>`（本机自定义服务）。
    #[serde(default)]
    pub service: String,
    /// 目标客户端已注册其它来源时，先撤销旧注册再写入新来源。
    ///
    /// 默认 `false`：一个客户端同时只属于一个来源，冲突时先返回错误，
    /// 让调用方明确表达"切换"意图，而不是被动覆盖用户已有的注册。
    #[serde(default)]
    pub replace: bool,
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct AIProviderSyncRequest {
    pub target: String,
    /// 调用方从 sync.plan 拿到的期望修订号；用于拒绝执行过期计划。
    #[serde(default)]
    pub expected_revision: String,
    /// 用户在确认框里明确同意「覆盖外部修改」后置 true。
    ///
    /// 默认 `false`：客户端配置里由 HiMind 写入的字段被外部改过时，同步拒绝写入
    /// 并返回 `conflict`，避免静默覆盖用户或其它工具的选择。
    #[serde(default)]
    pub accept_drift: bool,
}

impl AIProviderImportRequest {
    pub(crate) fn service_source(&self) -> &str {
        if self.service.trim().is_empty() {
            "managed"
        } else {
            self.service.trim()
        }
    }
}

/// 每种 AI 客户端的独立 Adapter 契约。
///
/// 各实现负责该客户端的检测、状态、接入计划、写配置、备份与移除；
/// 不允许把客户端特定逻辑复制到 HTTP、Tauri 或 MCP 适配层。
pub(crate) trait AIClientAdapter {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn source_capabilities(&self) -> client_source::ClientSourceCapabilities {
        client_source::capabilities(self.id())
    }
    fn status(&self, options: &Options) -> AIProviderImportStatus;
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan;
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>>;

    /// 导入前，对「本次会被覆盖、且属于用户既有配置」的键做快照，随簿记一起落盘。
    ///
    /// 取消导入时按同一份快照精确还原用户原值；只做新增式合并、不会覆盖用户既有值
    /// 的客户端返回 `None`（默认）。快照是适配器私有的不透明 JSON，其他层不解释。
    fn owned_snapshot(&self, _options: &Options) -> Option<Value> {
        None
    }

    /// 取消导入。`restore` 为导入时记录的快照，`None` 表示旧簿记或无快照，
    /// 此时只移除 HiMind 自己写入、且仍带 HiMind 标记的键。
    fn cancel(
        &self,
        options: &Options,
        restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>>;

    /// 本次适配器写入的**托管字段**。README 语义见 [`ManagedFields`]。
    ///
    /// 只应包含「HiMind 自己写入、且外部改动即为漂移」的字段：
    /// 不含凭据明文（用 [`secret_placeholder`] 代替）、不含用户自有配置。
    /// 默认返回 `None`，表示该适配器暂不参与字段级漂移检测——行为与引入本
    /// 方法之前完全一致。
    fn managed_fields(&self, _options: &Options) -> Option<ManagedFields> {
        None
    }

    /// 从当前磁盘上的客户端配置读出托管字段，与 [`AIClientAdapter::managed_fields`]
    /// 同构。用于「文件现在是什么样」与「我写的是什么样」逐字段比对。
    ///
    /// 不存在的文件或字段应以 `None` 表达，而不是报错；无法解析时返回
    /// [`ManagedFieldsError::Unparseable`]，由调用方映射成 `blocked`。
    fn current_managed_fields(
        &self,
        _options: &Options,
    ) -> Result<Option<ManagedFields>, ManagedFieldsError> {
        Err(ManagedFieldsError::Unsupported)
    }
}

pub(crate) struct VSCodeAdapter;
pub(crate) struct CCSwitchAdapter;
pub(crate) struct CodexAdapter;
pub(crate) struct WorkBuddyAdapter;

impl AIClientAdapter for VSCodeAdapter {
    fn id(&self) -> &'static str {
        "vscode"
    }
    fn display_name(&self) -> &'static str {
        "VS Code"
    }
    fn status(&self, options: &Options) -> AIProviderImportStatus {
        vscode_import_status(options)
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for("vscode", action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_vscode(options, user_id, service)
    }
    fn cancel(
        &self,
        options: &Options,
        _restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_vscode(options)
    }
}

impl AIClientAdapter for CCSwitchAdapter {
    fn id(&self) -> &'static str {
        "cc-switch"
    }
    fn display_name(&self) -> &'static str {
        "CC Switch"
    }
    fn status(&self, _options: &Options) -> AIProviderImportStatus {
        cc_switch_import_status()
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for("cc-switch", action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_cc_switch(options, user_id, service)
    }
    fn cancel(
        &self,
        _options: &Options,
        _restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_cc_switch()
    }
}

impl AIClientAdapter for CodexAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }
    fn display_name(&self) -> &'static str {
        "Codex"
    }
    fn status(&self, options: &Options) -> AIProviderImportStatus {
        codex_import_status(options)
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for("codex", action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_codex(options, user_id, service)
    }
    fn owned_snapshot(&self, _options: &Options) -> Option<Value> {
        codex_owned_snapshot()
    }
    fn cancel(
        &self,
        options: &Options,
        restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_codex(options, restore)
    }
    fn managed_fields(&self, _options: &Options) -> Option<ManagedFields> {
        codex_managed_fields()
    }
    fn current_managed_fields(
        &self,
        _options: &Options,
    ) -> Result<Option<ManagedFields>, ManagedFieldsError> {
        codex_current_managed_fields()
    }
}

impl AIClientAdapter for WorkBuddyAdapter {
    fn id(&self) -> &'static str {
        "workbuddy"
    }
    fn display_name(&self) -> &'static str {
        "WorkBuddy"
    }
    fn status(&self, _options: &Options) -> AIProviderImportStatus {
        workbuddy_import_status()
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for("workbuddy", action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_workbuddy(options, user_id, service)
    }
    fn cancel(
        &self,
        _options: &Options,
        _restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_workbuddy()
    }
}

pub(crate) struct KimiCodeAdapter;
pub(crate) struct QwenCodeAdapter;

impl AIClientAdapter for KimiCodeAdapter {
    fn id(&self) -> &'static str {
        "kimi-code"
    }
    fn display_name(&self) -> &'static str {
        "Kimi Code"
    }
    fn status(&self, _options: &Options) -> AIProviderImportStatus {
        kimi_code_import_status()
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for("kimi-code", action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_kimi_code(options, user_id, service)
    }
    fn owned_snapshot(&self, _options: &Options) -> Option<Value> {
        kimi_code_owned_snapshot()
    }
    fn cancel(
        &self,
        _options: &Options,
        restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_kimi_code(restore)
    }
}

impl AIClientAdapter for QwenCodeAdapter {
    fn id(&self) -> &'static str {
        "qwen-code"
    }
    fn display_name(&self) -> &'static str {
        "Qwen Code"
    }
    fn status(&self, _options: &Options) -> AIProviderImportStatus {
        qwen_code_import_status()
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for("qwen-code", action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_qwen_code(options, user_id, service)
    }
    fn owned_snapshot(&self, _options: &Options) -> Option<Value> {
        qwen_code_owned_snapshot()
    }
    fn cancel(
        &self,
        _options: &Options,
        restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_qwen_code(restore)
    }
}

pub(crate) struct ClaudeCodeAdapter;
pub(crate) struct ClaudeDesktopAdapter;
pub(crate) struct OpenCodeAdapter;

impl AIClientAdapter for ClaudeCodeAdapter {
    fn id(&self) -> &'static str {
        "claude-code"
    }
    fn display_name(&self) -> &'static str {
        "Claude Code"
    }
    fn status(&self, _options: &Options) -> AIProviderImportStatus {
        claude_code_import_status()
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for("claude-code", action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_claude_code(options, user_id, service)
    }
    fn owned_snapshot(&self, _options: &Options) -> Option<Value> {
        claude_owned_snapshot(&claude_code_settings_path())
    }
    fn cancel(
        &self,
        _options: &Options,
        restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_claude_code(restore)
    }
    fn managed_fields(&self, _options: &Options) -> Option<ManagedFields> {
        claude_code_managed_fields()
    }
    fn current_managed_fields(
        &self,
        _options: &Options,
    ) -> Result<Option<ManagedFields>, ManagedFieldsError> {
        current_claude_code_managed_fields()
    }
}

impl AIClientAdapter for ClaudeDesktopAdapter {
    fn id(&self) -> &'static str {
        "claude-desktop"
    }
    fn display_name(&self) -> &'static str {
        "Claude Desktop"
    }
    fn status(&self, _options: &Options) -> AIProviderImportStatus {
        claude_desktop_import_status()
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for("claude-desktop", action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_claude_desktop(options, user_id, service)
    }
    fn owned_snapshot(&self, _options: &Options) -> Option<Value> {
        claude_desktop_owned_snapshot()
    }
    fn cancel(
        &self,
        _options: &Options,
        restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_claude_desktop(restore)
    }
    fn managed_fields(&self, _options: &Options) -> Option<ManagedFields> {
        claude_desktop_managed_fields()
    }
    fn current_managed_fields(
        &self,
        _options: &Options,
    ) -> Result<Option<ManagedFields>, ManagedFieldsError> {
        current_claude_desktop_managed_fields()
    }
}

impl AIClientAdapter for OpenCodeAdapter {
    fn id(&self) -> &'static str {
        "opencode"
    }
    fn display_name(&self) -> &'static str {
        "OpenCode"
    }
    fn status(&self, _options: &Options) -> AIProviderImportStatus {
        opencode_import_status()
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for("opencode", action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_opencode(options, user_id, service)
    }
    fn owned_snapshot(&self, _options: &Options) -> Option<Value> {
        let path = opencode_config_path();
        if !path.exists() {
            return Some(json!({ "model": null }));
        }
        let root = read_opencode_config(&path)?;
        Some(json!({ "model": root.get("model") }))
    }
    fn cancel(
        &self,
        _options: &Options,
        restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_opencode(restore)
    }
    fn managed_fields(&self, _options: &Options) -> Option<ManagedFields> {
        opencode_current_managed_fields().ok().flatten()
    }
    fn current_managed_fields(
        &self,
        _options: &Options,
    ) -> Result<Option<ManagedFields>, ManagedFieldsError> {
        opencode_current_managed_fields()
    }
}

pub(crate) fn adapter_for(target: &str) -> Option<&'static dyn AIClientAdapter> {
    let target = target.trim();
    match target {
        "vscode" => Some(&VSCodeAdapter),
        "cc-switch" => Some(&CCSwitchAdapter),
        "codex" => Some(&CodexAdapter),
        "workbuddy" => Some(&WorkBuddyAdapter),
        "kimi-code" => Some(&KimiCodeAdapter),
        "qwen-code" => Some(&QwenCodeAdapter),
        "claude-code" => Some(&ClaudeCodeAdapter),
        "claude-desktop" => Some(&ClaudeDesktopAdapter),
        "opencode" => Some(&OpenCodeAdapter),
        "antigravity" => Some(&antigravity::AntigravityAdapter),
        "deepseek-harness" => Some(&deepseek_harness::DeepSeekHarnessAdapter),
        // 声明式适配表：新增同类客户端只加一行数据。
        _ => declarative_provider_adapters()
            .into_iter()
            .find(|adapter| adapter.id() == target),
    }
}

pub(crate) fn known_adapters() -> Vec<&'static dyn AIClientAdapter> {
    let mut adapters: Vec<&'static dyn AIClientAdapter> = vec![
        &VSCodeAdapter,
        &CCSwitchAdapter,
        &CodexAdapter,
        &WorkBuddyAdapter,
        &KimiCodeAdapter,
        &QwenCodeAdapter,
        &ClaudeCodeAdapter,
        &ClaudeDesktopAdapter,
        &OpenCodeAdapter,
        &antigravity::AntigravityAdapter,
        &deepseek_harness::DeepSeekHarnessAdapter,
    ];
    adapters.extend(declarative_provider_adapters());
    adapters
}

pub(crate) fn known_adapter_ids() -> Vec<&'static str> {
    known_adapters()
        .into_iter()
        .map(AIClientAdapter::id)
        .collect()
}

#[derive(Debug, Serialize, Default)]
pub(crate) struct AIProviderImportResult {
    pub ok: bool,
    pub target: String,
    pub status: String,
    pub model_count: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub config_path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub backup_path: String,
    pub client_detected: bool,
    /// ADR 0114 生命周期：写入落盘后的同步状态。
    /// `file_written` = 已写入并复核；`conflict` = 写入后复核未通过。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sync_status: String,
    /// ADR 0114 生命周期：验证等级。
    /// `file_verified` = 回读目标文件确认 HiMind 标记在位；
    /// `client_load_unverified` = 写入本身正确，但客户端是否加载无法证明；
    /// `client_load_verified` = 有真实探针（本机网关可达）证明客户端能加载。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub verification_status: String,
}

const BINDING_PROJECTION_SCHEMA_VERSION: u32 = 1;
const SYNC_STATE_SYNCED: &str = "synced";
const SYNC_STATE_NEEDS_UPDATE: &str = "needs_update";
const SYNC_STATE_BLOCKED: &str = "blocked";
const SYNC_STATE_CONFLICT: &str = "conflict";
const SYNC_STATE_FAILED: &str = "failed";
const SYNC_REASON_METADATA_MISSING: &str = "binding_metadata_missing";
const SYNC_REASON_SOURCE_CHANGED: &str = "source_changed";
const SYNC_REASON_PROFILE_CHANGED: &str = "gateway_profile_changed";
const SYNC_REASON_ENDPOINT_CHANGED: &str = "gateway_endpoint_changed";
const SYNC_REASON_PROFILE_UNAVAILABLE: &str = "gateway_profile_unavailable";
const SYNC_REASON_NO_MODELS: &str = "gateway_models_unavailable";
const SYNC_REASON_CONFIG_MISSING: &str = "client_config_missing";
/// 托管字段仍在，但值已被外部改写（用户手工改回、或被其它工具覆写）。
const SYNC_REASON_FIELDS_MODIFIED: &str = "client_fields_modified";
/// 适配器写入的托管段整体消失（例如 `[model_providers.himind]` 被删）。
const SYNC_REASON_SEGMENT_REMOVED: &str = "client_managed_segment_removed";
/// 客户端配置文件无法解析，无法判断漂移。
const SYNC_REASON_UNPARSEABLE: &str = "client_config_unparseable";
/// 本次同步被漂移拦截（默认不覆盖外部改动），等待用户显式确认。
const SYNC_REASON_DRIFT_UNCONFIRMED: &str = "client_drift_unconfirmed";

/// 适配器「托管字段」的落盘快照。
///
/// 存在意义：`desired_revision` 只能回答「上游/Profile 变了没有」，回答不了
/// 「客户端文件还是不是我们写的」。后者需要读文件，所以由适配器提供
/// [`AIClientAdapter::managed_fields`]（我写了什么）和
/// [`AIClientAdapter::current_managed_fields`]（现在是什么）两侧，本模块比对。
///
/// 约定：
/// - `keys` 是扁平的 `路径 -> 可比较值` 映射（用 `.` 分隔嵌套），由适配器自行组织；
/// - 凭据位置一律用 [`secret_placeholder`]，绝不落明文；
/// - `segments` 记录适配器拥有的「段」是否存在（例如 `model_providers.himind`），
///   用于区分「字段被改」与「整段被删」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub(crate) struct ManagedFields {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keys: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    segments: Vec<String>,
}

impl ManagedFields {
    fn with_key(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.keys.insert(key.into(), value.into());
        self
    }

    fn with_segment(mut self, segment: impl Into<String>) -> Self {
        self.segments.push(segment.into());
        self
    }
}

/// 凭据占位值。两侧都用它，因此「凭据是否存在」可比、明文永不出现在簿记或日志里。
fn secret_placeholder() -> String {
    "<secret>".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ManagedFieldsError {
    /// 适配器尚未实现托管字段读取；调用方应视为「无漂移信息」，不改变状态。
    Unsupported,
    /// 文件存在但无法解析；这是明确的异常，应报 `blocked`。
    Unparseable(String),
}

/// 托管字段比对结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DriftVerdict {
    /// 无从比对（适配器未实现，或从未写入过快照）。
    Unknown,
    /// 托管字段与写入时一致。
    Intact,
    /// 有字段被改，或整段已消失。
    Drifted(DriftKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DriftKind {
    FieldsModified,
    SegmentRemoved,
    Unparseable,
}

fn compare_managed_fields(applied: &ManagedFields, current: &ManagedFields) -> DriftVerdict {
    // 先看段：段整体消失是最强信号，优先于逐字段差异上报。
    let missing_segment = applied
        .segments
        .iter()
        .find(|segment| !current.segments.contains(segment));
    if missing_segment.is_some() {
        return DriftVerdict::Drifted(DriftKind::SegmentRemoved);
    }
    // 再看字段：只比较「我们写过」的键。用户新增自己的键不在 applied 里，天然不参与。
    let changed = applied.keys.iter().any(|(key, expected)| {
        current
            .keys
            .get(key)
            .is_none_or(|actual| actual != expected)
    });
    if changed {
        DriftVerdict::Drifted(DriftKind::FieldsModified)
    } else {
        DriftVerdict::Intact
    }
}

/// 漂移结论 + 可读差异说明。`detail` 只在确实漂移时非空。
#[derive(Debug, Clone, Default)]
struct DriftReport {
    verdict: DriftVerdict,
    detail: String,
}

impl DriftReport {
    fn unknown() -> Self {
        Self::default()
    }
}

impl Default for DriftVerdict {
    fn default() -> Self {
        DriftVerdict::Unknown
    }
}

/// 计算某个绑定的漂移结论。
///
/// 三条早退：
/// - 适配器未实现（`Unsupported`）→ `Unknown`，绝不因此把客户端标成异常；
/// - 簿记里没有 `applied_fields`（旧簿记或从未成功写入）→ `Unknown`；
/// - 文件无法解析 → `Drifted(Unparseable)`，这是需要用户看一眼的真实异常。
fn managed_field_drift(
    adapter: &dyn AIClientAdapter,
    options: &Options,
    binding: &AIProviderImportBinding,
) -> DriftReport {
    let Some(applied) = binding.applied_fields.as_ref() else {
        return DriftReport::unknown();
    };
    let Ok(applied) = serde_json::from_value::<ManagedFields>(applied.clone()) else {
        return DriftReport::unknown();
    };
    match adapter.current_managed_fields(options) {
        Ok(Some(current)) => {
            let verdict = compare_managed_fields(&applied, &current);
            DriftReport {
                detail: describe_drift(&applied, &current, verdict),
                verdict,
            }
        }
        // 文件整个不见了：托管段当然也消失。
        Ok(None) => DriftReport {
            verdict: DriftVerdict::Drifted(DriftKind::SegmentRemoved),
            detail: "客户端配置文件已不存在".to_string(),
        },
        Err(ManagedFieldsError::Unsupported) => DriftReport::unknown(),
        Err(ManagedFieldsError::Unparseable(error)) => DriftReport {
            verdict: DriftVerdict::Drifted(DriftKind::Unparseable),
            detail: format!("客户端配置文件无法解析：{error}"),
        },
    }
}

/// 生成「差在哪」的可读说明。只列键名与两侧取值，不打印凭据（两侧都是占位符）。
fn describe_drift(
    applied: &ManagedFields,
    current: &ManagedFields,
    verdict: DriftVerdict,
) -> String {
    match verdict {
        DriftVerdict::Intact | DriftVerdict::Unknown => String::new(),
        DriftVerdict::Drifted(DriftKind::SegmentRemoved) => {
            let missing = applied
                .segments
                .iter()
                .filter(|segment| !current.segments.contains(segment))
                .cloned()
                .collect::<Vec<_>>();
            if missing.is_empty() {
                "托管段已不存在".to_string()
            } else {
                format!("托管段已不存在：{}", missing.join("、"))
            }
        }
        DriftVerdict::Drifted(DriftKind::Unparseable) => "配置文件无法解析".to_string(),
        DriftVerdict::Drifted(DriftKind::FieldsModified) => {
            let secret = secret_placeholder();
            let mut changes = Vec::new();
            for (key, expected) in &applied.keys {
                match current.keys.get(key) {
                    Some(actual) if actual == expected => {}
                    // 凭据位置两侧都用占位符表达，差异同样只能说明「变了」：
                    // 绝不能把任何一侧的值打进日志或界面。
                    Some(actual) if expected == &secret || actual == &secret => {
                        changes.push(format!("{key}：已变更"))
                    }
                    Some(actual) => changes.push(format!("{key}：{expected} → {actual}")),
                    None => changes.push(format!("{key}：已删除")),
                }
                if changes.len() >= 4 {
                    changes.push("…".to_string());
                    break;
                }
            }
            if changes.is_empty() {
                "托管字段与写入时不一致".to_string()
            } else {
                format!("托管字段已被修改：{}", changes.join("；"))
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AIProviderImportBinding {
    service: String,
    /// 注入模式：空串 = 直连（旧格式与默认）；`gateway` = 走本机推理网关。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    mode: String,
    /// 网关模式的上游与令牌事实；直连模式为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gateway: Option<AIProviderGatewayBinding>,
    /// 最近一次写入该客户端配置的时间（RFC 3339）。旧簿记没有这个字段，
    /// 因此默认空串，UI 在没有时间可显示时就不显示这一行。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    updated_at: String,
    /// 导入前被覆盖字段的原值快照（适配器私有格式）。取消导入时按它还原用户
    /// 原有配置；旧簿记没有这个字段，退化为「只移除自己写入的键」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restore: Option<Value>,
    /// 最近一次写入后复核得到的验证等级，供状态检测回显。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    verification_status: String,
    /// 最近一次成功写入时，适配器声明的**托管字段**落盘快照（适配器私有格式）。
    ///
    /// 与 `restore` 不同：`restore` 是「用户原来是什么」，用于取消导入时还原；
    /// 这里是「我写了什么」，用于之后判断托管字段是否被外部改动。
    /// 只含可比较的非秘密标记，不含明文凭据（凭据位置以「存在 + 摘要」记录）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    applied_fields: Option<Value>,
    /// ADR 0118：写入时源凭据的修订号（`managed` 为 `updated_at|rotated_at|model_metadata_digest`，
    /// `custom:<id>` 为服务 `updated_at`）。客户端持有的凭据与当前接入来源修订号
    /// 不一致，即说明 Key 已轮换或来源已切换，注册已过期。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    service_revision: String,
    /// 当前期望的客户端投影摘要。只包含会影响客户端文件的非秘密字段。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    desired_revision: String,
    /// 最近一次成功同步的投影摘要。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    applied_revision: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    applied_at: String,
    /// synced / needs_update / blocked / conflict / failed。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    sync_state: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sync_reason_codes: Vec<String>,
    #[serde(default)]
    restart_required: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    last_error: String,
    /// 最近一次用户确认直连风险的时间与原文；治理审计用。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    direct_risk_acknowledged_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    direct_risk_reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AIProviderImportBindings {
    clients: HashMap<String, AIProviderImportBinding>,
    /// Digest of the exact bytes read; never persisted in the legacy document.
    #[serde(skip)]
    store_revision: Option<String>,
}

/// ADR 0118 P1b：心跳上报的客户端注册事实投影。只带「登记了什么」，不带任何凭据；
/// 工作台在没有 loopback 通道时据此只读展示本机客户端，事实态不再依赖同机可达。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct AIClientBindingReport {
    pub target: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub service: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub verification_status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub service_revision: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub synced_at: String,
}

#[derive(Debug, Serialize, Default)]
pub(crate) struct AIProviderImportStatus {
    /// Configuration observations are separate from account authentication and live session state.
    pub source: client_source::ClientSourceStatus,
    pub target: String,
    pub state: String,
    pub client_detected: bool,
    pub detail: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub config_path: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub synced_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub service: String,
    /// ADR 0114：该客户端最近一次写入后的验证等级（来自簿记）。客户端自身状态探测
    /// 无法证明「已加载」时，UI 用它区分「文件已写入」与「客户端已加载」。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub verification_status: String,
    /// ADR 0118：该客户端注册时源凭据的修订号（来自簿记）。工作台用它判断客户端
    /// 持有的凭据是否仍是当前接入来源（Key 轮换 / 来源切换后应显示为待同步）。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub service_revision: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub desired_revision: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub applied_revision: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sync_state: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sync_reason_codes: Vec<String>,
    pub restart_required: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_error: String,
    /// 客户端配置中 HiMind 托管字段被外部修改时的可读差异说明。
    ///
    /// 与 `detail` 分开：`detail` 描述「注册/同步这个动作」的状态，这里描述
    /// 「文件现在与写入时差在哪」，UI 在 `conflict` 行直接展示它。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub drift_detail: String,
    /// 自检告警：条目「看起来已注册、实际会失败」时的可读修复建议（当前用于
    /// Claude Desktop 的 3P 网关档案）。为空表示自检通过。与 `detail` 分开是因为
    /// `detail` 只在未注册时渲染，已注册的告警需要一个独立通道才可见。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub warning: String,
    /// 直连风险提示：无论当前是否已经直连都计算，供 UI 在「切到直连」前确认。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub direct_warning: String,
    /// 最近一次确认直连风险的时间；为空表示从未确认过。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub direct_risk_acknowledged_at: String,
    /// 确认时记录的风险原文，作为审计事实保留。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub direct_risk_reason: String,
}

#[derive(Debug, Default, Deserialize)]
struct VSCodeImportStatusFile {
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    synced_at: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct AIProviderImportStatusOverview {
    pub targets: Vec<AIProviderImportStatus>,
    pub binding_store_state: bindings_store::ReadState,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub binding_store_error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub binding_store_revision: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct AIProviderImportCancelResult {
    pub ok: bool,
    pub target: String,
    pub status: String,
    pub changed: bool,
    pub client_detected: bool,
    pub detail: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub backup_path: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct AIProviderImportPlan {
    pub target: String,
    pub action: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub service: String,
    pub client_detected: bool,
    pub already_imported: bool,
    pub will_write: Vec<String>,
    pub will_backup: Vec<String>,
    pub detail: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub revision: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub current_service: String,
}

#[derive(Debug, Serialize, Default)]
pub(crate) struct AIProviderSyncPlan {
    pub ok: bool,
    pub target: String,
    pub sync_state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub service: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub desired_revision: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub applied_revision: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reason_codes: Vec<String>,
    pub blocked: bool,
    pub restart_required: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub will_write: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub will_backup: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Serialize, Default)]
pub(crate) struct AIProviderSyncResult {
    pub ok: bool,
    pub target: String,
    pub sync_state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub desired_revision: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub applied_revision: String,
    pub model_count: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub config_path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub backup_path: String,
    pub restart_required: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

#[derive(Debug, Serialize, Default)]
pub(crate) struct AIProviderSyncAllResult {
    pub ok: bool,
    pub synced: Vec<String>,
    pub skipped: Vec<String>,
    pub failed: Vec<serde_json::Value>,
}

pub(crate) fn plan(
    options: &Options,
    target: &str,
    action: &str,
) -> Result<AIProviderImportPlan, Box<dyn Error>> {
    plan_with_service(options, target, action, "")
}

pub(crate) fn plan_with_service(
    options: &Options,
    target: &str,
    action: &str,
    service: &str,
) -> Result<AIProviderImportPlan, Box<dyn Error>> {
    ensure_binding_store_available(options)?;
    if target.trim() == crate::runtime::acp::deepseek_harness::TARGET {
        return deepseek_harness::plan_registration(options, action, service);
    }
    let adapter = adapter_for(target).ok_or_else(|| format!("不支持的 AI 客户端：{target}"))?;
    let status = status(options)
        .targets
        .into_iter()
        .find(|item| item.target == target.trim())
        .ok_or_else(|| format!("不支持的 AI 客户端：{target}"))?;
    let mut result = adapter.plan(action, &status);
    result.service = service.trim().to_string();
    if action == "import" && service.trim().starts_with("custom:") && result.already_imported {
        result.detail = format!(
            "{}；切换到自定义服务前请先移除客户端当前接入",
            result.detail
        );
    }
    Ok(result)
}

fn plan_for(target: &str, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
    let (will_write, will_backup) = match action {
        "import" => plan_import(target, status),
        "remove" => plan_remove(target, status),
        _ => (Vec::new(), Vec::new()),
    };
    AIProviderImportPlan {
        target: target.to_string(),
        action: action.to_string(),
        service: String::new(),
        client_detected: status.client_detected,
        already_imported: status.state == "imported",
        will_write,
        will_backup,
        detail: status.detail.clone(),
        revision: String::new(),
        current_service: String::new(),
    }
}

/// 计划里要展示的写入/备份文件：声明式客户端可能有多个文件（ZCode 是两份），
/// 其余客户端沿用状态里的单一配置路径。
fn planned_config_paths(target: &str, status: &AIProviderImportStatus) -> Vec<String> {
    if let Some(definition) = provider_target_definition(target) {
        return provider_config_file_paths(definition)
            .into_iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect();
    }
    if status.config_path.is_empty() {
        Vec::new()
    } else {
        vec![status.config_path.clone()]
    }
}

fn plan_import(target: &str, status: &AIProviderImportStatus) -> (Vec<String>, Vec<String>) {
    let mut will_write = Vec::new();
    let mut will_backup = Vec::new();
    let paths = planned_config_paths(target, status);
    for path in paths {
        will_backup.push(path.clone());
        will_write.push(path);
    }
    match target {
        "codex" => {
            will_write
                .push("写入 Codex config.toml 的 [model_providers.himind] 与模型目录".to_string());
        }
        "cc-switch" => {
            will_write.push("向 CC Switch 数据库写入 HiMind 供应商配置".to_string());
        }
        "workbuddy" => {
            will_write.push("向 WorkBuddy models 配置写入 HiMind 模型".to_string());
        }
        "vscode" => {
            will_write.push("安装/更新 HiMind VS Code 扩展并打开授权页".to_string());
        }
        "kimi-code" => {
            will_write.push(
                "写入 Kimi Code config.toml 的 [providers.himind] 与 [models] 配置".to_string(),
            );
        }
        "qwen-code" => {
            will_write.push("写入 Qwen Code settings.json 的 modelProviders 与 env".to_string());
        }
        "claude-code" => {
            will_write.push(
                "写入 Claude Code settings.json env 的 ANTHROPIC_BASE_URL/AUTH_TOKEN/MODEL"
                    .to_string(),
            );
        }
        "claude-desktop" => {
            will_write.push(
                "在 Claude Desktop 第三方档案（Claude-3p）的 configLibrary 写入 HiMind 网关条目"
                    .to_string(),
            );
            will_write.push(
                "把第三方档案设为当前档案（claude_desktop_config.json 的 deploymentMode）"
                    .to_string(),
            );
            will_write.push("模型由网关 /v1/models 自动发现，无需在档案里声明".to_string());
        }
        "opencode" => {
            will_write
                .push("写入 OpenCode opencode.json 的 provider.himind 与模型目录".to_string());
        }
        _ => {}
    }
    if let Some(definition) = provider_target_definition(target) {
        will_write.push(definition.import_summary.to_string());
    }
    (will_write, will_backup)
}

fn plan_remove(target: &str, status: &AIProviderImportStatus) -> (Vec<String>, Vec<String>) {
    let mut will_write = Vec::new();
    let mut will_backup = Vec::new();
    let paths = planned_config_paths(target, status);
    for path in paths {
        will_backup.push(path.clone());
        will_write.push(path);
    }
    match target {
        "codex" => {
            will_write.push(
                "移除 Codex config.toml 的 [model_providers.himind] 配置与模型目录".to_string(),
            );
        }
        "cc-switch" => {
            will_write.push("移除 CC Switch 数据库中的 HiMind 供应商配置".to_string());
        }
        "workbuddy" => {
            will_write.push("移除 WorkBuddy models 配置中的 HiMind 模型".to_string());
        }
        "vscode" => {
            will_write.push("移除 HiMind VS Code 扩展中的 HiMind 服务配置".to_string());
        }
        "kimi-code" => {
            will_write
                .push("移除 Kimi Code config.toml 中的 HiMind provider 与相关模型配置".to_string());
        }
        "qwen-code" => {
            will_write.push(
                "移除 Qwen Code settings.json 中的 HiMind modelProviders 条目与 env key"
                    .to_string(),
            );
        }
        "claude-code" => {
            will_write.push(
                "移除 Claude Code settings.json env 中的 HiMind ANTHROPIC_* 配置".to_string(),
            );
        }
        "claude-desktop" => {
            will_write.push(
                "从 Claude Desktop 第三方档案的 configLibrary 移除 HiMind 网关条目".to_string(),
            );
            will_write
                .push("保留 deploymentMode 与用户的其它档案条目、mcpServers 不变".to_string());
        }
        "opencode" => {
            will_write.push("移除 OpenCode opencode.json 中的 provider.himind".to_string());
        }
        _ => {}
    }
    if let Some(definition) = provider_target_definition(target) {
        will_write.push(definition.remove_summary.to_string());
    }
    (will_write, will_backup)
}

pub(crate) fn import(
    options: &Options,
    expected_user_id: &str,
    request: &AIProviderImportRequest,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    // Only the local gateway token may be written to Antigravity's shared App/agy config.
    // Resolve the gateway outside the registry transaction (the probe also reads it).
    if request.target.trim() == "antigravity"
        && gateway_override_for(request.service_source()).is_none()
    {
        antigravity::check_registration(options, request)?;
        return enable_gateway_binding(
            options,
            expected_user_id,
            "antigravity",
            request.service_source(),
        );
    }
    let mut result = client_transaction::run(&import_bindings_path(options), || {
        let _registry = crate::store::ai_registry::lock()?;
        // Refuse before any client file or credential resolution is touched.
        load_import_bindings(options)?;
        if request.target.trim() == crate::runtime::acp::deepseek_harness::TARGET {
            return deepseek_harness::import_registered(options, expected_user_id, request);
        }
        let adapter = adapter_for(&request.target)
            .ok_or_else(|| format!("不支持的 AI 客户端：{}", request.target))?;
        let target = request.target.trim();
        // 一个客户端只能绑定一个来源：相同来源再次执行即为同步；不同来源需要
        // 显式请求切换（`replace`），否则先返回错误，由调用方决定是否切换。
        let service_source = request.service_source();
        // Claude Desktop 启动即调用 `/v1/models`。Agent Plan 这类目录型套餐没有发现
        // 端点，直连会把模型选择器留空；注册阶段自动改走本机聚合网关，由网关生成目录。
        // 网关模式内部会带 override 再次调用 import，不能在此递归。
        if target == "claude-desktop"
            && gateway_override_for(&service_source).is_none()
            && custom_service_requires_gateway(&service_source)?
        {
            return enable_gateway_binding(options, expected_user_id, target, &service_source);
        }
        let current = status(options)
            .targets
            .into_iter()
            .find(|item| item.target == target);
        // `Some(prior_restore)` 表示本次是「同一来源的重复导入」：沿用首次导入时保存的
        // 原始快照，不要重新采集——此时目标文件已经含 HiMind 内容，重新采集会把原始
        // 快照覆盖成 HiMind 状态，导致取消时无法还原用户在导入前的配置。
        let mut prior_binding_restore: Option<Option<Value>> = None;
        if current
            .as_ref()
            .is_some_and(|item| item.state == "imported")
        {
            let bindings = load_import_bindings(options)?;
            let existing_binding = bindings.clients.get(target);
            let existing = existing_binding.map(|binding| binding.service.clone());
            if existing.as_deref() != Some(service_source) {
                if !request.replace {
                    return Err(match existing {
                        Some(_) => {
                            format!("客户端 {target} 已注册其他模型服务，请先取消分发后再切换")
                                .into()
                        }
                        None => format!("客户端 {target} 的注册来源未知，请先取消注册后再重新注册")
                            .into(),
                    });
                }
                // 切换来源：先按旧快照撤销旧注册（会写回客户端的原始配置并留下备份），
                // 再按新来源写入。撤销后立刻落盘簿记，避免中途失败留下错误的归属。
                let previous_restore = existing_binding.and_then(|binding| binding.restore.clone());
                adapter.cancel(options, previous_restore.as_ref())?;
                let mut bindings = load_import_bindings(options)?;
                bindings.clients.remove(target);
                save_import_bindings(options, &bindings)?;
            } else {
                prior_binding_restore =
                    Some(existing_binding.and_then(|binding| binding.restore.clone()));
            }
        }
        // 快照在写入前采集，且排在「切换来源」的还原之后：此时客户端已是用户原始配置。
        // 同一来源重复导入时沿用首次快照（见上），否则重新采集。
        let snapshot = match prior_binding_restore {
            Some(restore) => restore,
            None => adapter.owned_snapshot(options),
        };
        if target == "antigravity" && snapshot.is_none() {
            return Err("Antigravity 原配置快照不可用，未写入".into());
        }
        let mut result = adapter.import(options, expected_user_id, service_source)?;
        // ADR 0114 §2：写入后按内容判定 `file_written` / `file_unchanged`（重复导入同一
        // 来源时客户端配置逐字节不变，应报「已是最新」而不是又写了一次）。
        result.sync_status = if import_was_noop(&result) {
            "file_unchanged".to_string()
        } else {
            "file_written".to_string()
        };
        // ADR 0114：写入不是完成，回读目标确认 HiMind 标记实际落盘才算 `file_verified`。
        // 客户端是否「已加载」外部无法可靠证明（有些客户端是异步完成注册的），
        // 缺省只能到 `client_load_unverified`。
        let verification_status = if target != "vscode" && client_config_verified(options, target) {
            FILE_VERIFIED.to_string()
        } else {
            CLIENT_LOAD_UNVERIFIED.to_string()
        };
        result.verification_status = verification_status.clone();
        let mut bindings = load_import_bindings(options)?;
        let mut binding = AIProviderImportBinding {
            service: service_source.to_string(),
            // 走现有导入路径就是直连：真实凭据写进客户端，用量不计入本机口径。
            mode: String::new(),
            gateway: None,
            updated_at: now_rfc3339(),
            restore: snapshot,
            verification_status,
            service_revision: resolve_service_revision(options, expected_user_id, service_source),
            ..Default::default()
        };
        if target == "antigravity" {
            record_applied_fields(options, target, &mut binding);
        }
        let desired = desired_state_for_binding(options, target, &binding);
        mark_binding_applied(&mut binding, &desired);
        let desired = desired_state_for_binding(options, target, &binding);
        apply_desired_state(&mut binding, &desired);
        bindings.clients.insert(target.to_string(), binding);
        save_import_bindings(options, &bindings)?;
        Ok(result)
    })?;
    confirm_persisted_gateway_binding(options, &request.target, &mut result);
    Ok(result)
}

/// ADR 0114 验证等级取值。
const FILE_VERIFIED: &str = "file_verified";
const CLIENT_LOAD_UNVERIFIED: &str = "client_load_unverified";
const CLIENT_LOAD_VERIFIED: &str = "client_load_verified";

/// 回读客户端状态，确认 HiMind 标记真实落盘（ADR 0114 `file_verified`）。
fn client_config_verified(options: &Options, target: &str) -> bool {
    status(options)
        .targets
        .into_iter()
        .any(|item| item.target == target && item.state == "imported")
}

/// 判断本次导入是否实际改动了目标配置（ADR 0114 `file_unchanged`）。
///
/// `backup_and_write` 在写入前把原文件复制成 `.himind-backup-*.bak`，所以备份内容就是
/// 写前内容；若它与写后内容逐字节相同，说明这次导入是空操作。目标文件原本不存在
/// （无备份）或适配器没有主配置文件时无法判断，保守地按 `file_written`。
fn import_was_noop(result: &AIProviderImportResult) -> bool {
    if result.backup_path.trim().is_empty() || result.config_path.trim().is_empty() {
        return false;
    }
    match (fs::read(&result.backup_path), fs::read(&result.config_path)) {
        (Ok(backup), Ok(current)) => backup == current,
        _ => false,
    }
}

fn backup_and_write(path: &Path, content: &[u8]) -> Result<Option<PathBuf>, Box<dyn Error>> {
    client_transaction::record(path, Some(content))?;
    let result = crate::app::ai_clients::backup_and_write(path, content)?;
    #[cfg(test)]
    crate::store::atomic_file::interruption_point("client_file_written");
    Ok(result)
}

fn remove_client_file(path: &Path) -> Result<(), Box<dyn Error>> {
    client_transaction::record(path, None)?;
    fs::remove_file(path)?;
    #[cfg(test)]
    crate::store::atomic_file::interruption_point("client_file_written");
    Ok(())
}

fn confirm_persisted_gateway_binding(
    options: &Options,
    target: &str,
    result: &mut AIProviderImportResult,
) {
    if client_transaction::is_active() {
        return;
    }
    let Ok(bindings) = load_import_bindings(options) else {
        return;
    };
    let Some(gateway) = bindings
        .clients
        .get(target.trim())
        .and_then(|b| b.gateway.as_ref())
    else {
        return;
    };
    let Ok(token) =
        crate::store::credentials::unprotect_secret_for_current_user(&gateway.token_protected)
    else {
        return;
    };
    confirm_gateway_binding(options, target, &gateway.gateway_endpoint, &token, result);
}

/// 簿记时间戳。用 UTC 秒级 RFC 3339，跨时区显示交给 UI。
fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn import_bindings_path(options: &Options) -> PathBuf {
    options
        .state_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(IMPORT_BINDINGS_FILE)
}

fn load_import_bindings(options: &Options) -> Result<AIProviderImportBindings, Box<dyn Error>> {
    Ok(bindings_store::read(&import_bindings_path(options))?.bindings)
}

pub(crate) fn ensure_binding_store_available(options: &Options) -> Result<(), Box<dyn Error>> {
    load_import_bindings(options)?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
struct BindingDesiredState {
    desired_revision: String,
    profile_revision: String,
    gateway_endpoint: String,
    sync_state: String,
    reason_codes: Vec<String>,
    restart_required: bool,
    detail: String,
    /// 仅在漂移判定时填充：客户端文件与写入快照的差异说明。
    drift_detail: String,
}

fn projection_digest(value: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).unwrap_or_default())
    )
}

fn configured_gateway_endpoint(options: &Options) -> String {
    format!(
        "http://127.0.0.1:{}",
        crate::app::inference_gateway::configured_port(&options.state_path)
    )
}

fn adapter_projection_schema(target: &str) -> String {
    // 适配器投影规则变化时提升这里，让已有绑定进入待更新，而不是静默沿用旧文件布局。
    // Codex v2 引入模型级推理档位；v3 收紧档位枚举（移除 max/ultra，它们会让
    // 0.150 的目录解析器整份失败）。旧绑定的 himind-models.json 必须重建。
    let schema_version = if target.trim() == "codex" { 3 } else { 1 };
    format!("{}:{schema_version}", target.trim())
}

fn adapter_requires_restart(target: &str) -> bool {
    !matches!(target.trim(), "vscode" | "cc-switch" | "deepseek-harness")
}

fn profile_projection_revision(
    profile: &crate::store::gateway_profiles::GatewayProfile,
    entry: &crate::store::ai_services::AIServiceProtocol,
    service_protocols: &BTreeMap<String, crate::store::ai_services::AIServiceProtocol>,
) -> (String, Vec<String>, String) {
    let routes = enabled_profile_routes_for_entry(profile, entry, service_protocols);
    let models = routes
        .iter()
        .map(|route| route.exposed_model.clone())
        .collect::<Vec<_>>();
    let default_model = if models.iter().any(|model| model == &profile.default_model) {
        profile.default_model.clone()
    } else {
        models.first().cloned().unwrap_or_default()
    };
    let route_signature = routes
        .iter()
        .map(|route| {
            json!({
                "exposed_model": route.exposed_model,
                "service_id": route.service_id,
                "upstream_model": route.upstream_model,
                "service_protocol": service_protocols
                    .get(&route.service_id)
                    .map(|protocol| protocol.as_str())
                    .unwrap_or(""),
            })
        })
        .collect::<Vec<_>>();
    let revision = projection_digest(&json!({
        "schema": BINDING_PROJECTION_SCHEMA_VERSION,
        "profile_id": profile.id,
        "enabled": profile.enabled,
        "entry_protocol": entry.as_str(),
        "default_model": default_model,
        "routes": route_signature,
    }));
    (revision, models, default_model)
}

fn custom_service_projection_revision(service_id: &str) -> String {
    let Ok(services) = crate::store::ai_services::list() else {
        return String::new();
    };
    let Some(service) = services
        .into_iter()
        .find(|service| service.id == service_id)
    else {
        return String::new();
    };
    projection_digest(&json!({
        "schema": BINDING_PROJECTION_SCHEMA_VERSION,
        "service_id": service.id,
        "endpoints": service
            .endpoints
            .iter()
            .map(|endpoint| json!({
                "protocol": endpoint.protocol.as_str(),
                "base_url": endpoint.base_url,
            }))
            .collect::<Vec<_>>(),
        "base_url": service.base_url,
        "protocol": service.protocol.as_str(),
        "model": service.model,
        "models": service.models,
    }))
}

fn desired_state_for_binding(
    options: &Options,
    target: &str,
    binding: &AIProviderImportBinding,
) -> BindingDesiredState {
    let mut result = BindingDesiredState {
        restart_required: adapter_requires_restart(target),
        ..Default::default()
    };
    // 字段级漂移：先看客户端文件现在是不是我们写的样子。
    //
    // 这一步只读文件、不改任何东西，因此可以在状态查询里直接调用。漂移的优先级
    // 高于「上游变了没有」——文件已经不是我们的，讨论期望态没有意义。
    let drift_report = adapter_for(target)
        .map(|adapter| managed_field_drift(adapter, options, binding))
        .unwrap_or(DriftReport::unknown());
    if let DriftVerdict::Drifted(kind) = drift_report.verdict {
        result.reason_codes.push(
            match kind {
                DriftKind::FieldsModified => SYNC_REASON_FIELDS_MODIFIED,
                DriftKind::SegmentRemoved => SYNC_REASON_SEGMENT_REMOVED,
                DriftKind::Unparseable => SYNC_REASON_UNPARSEABLE,
            }
            .to_string(),
        );
        result.drift_detail = drift_report.detail;
        result.sync_state = if kind == DriftKind::Unparseable {
            SYNC_STATE_BLOCKED.to_string()
        } else {
            SYNC_STATE_CONFLICT.to_string()
        };
        result.detail = match kind {
            DriftKind::FieldsModified => {
                "客户端配置中由 HiMind 写入的字段已被外部修改；同步会覆盖这些改动".to_string()
            }
            DriftKind::SegmentRemoved => {
                "客户端配置中由 HiMind 写入的段落已不存在（可能被其它工具覆盖或手工删除）"
                    .to_string()
            }
            DriftKind::Unparseable => {
                "客户端配置文件无法解析，无法判断是否仍指向 HiMind".to_string()
            }
        };
        result.desired_revision = projection_digest(&json!({
            "schema": BINDING_PROJECTION_SCHEMA_VERSION,
            "target": target,
            "drift": format!("{kind:?}"),
        }));
        return result;
    }
    let Some(gateway) = binding.gateway.as_ref() else {
        let current_source_revision = if binding.service.starts_with("custom:") {
            resolve_service_revision(options, "", &binding.service)
        } else {
            binding.service_revision.clone()
        };
        if !binding.applied_revision.trim().is_empty()
            && !current_source_revision.trim().is_empty()
            && current_source_revision != binding.service_revision
        {
            result
                .reason_codes
                .push(SYNC_REASON_SOURCE_CHANGED.to_string());
        }
        result.desired_revision = projection_digest(&json!({
            "schema": BINDING_PROJECTION_SCHEMA_VERSION,
            "target": target,
            "adapter": adapter_projection_schema(target),
            "service": binding.service,
            "source_revision": current_source_revision,
        }));
        if binding.applied_revision.trim().is_empty() {
            result
                .reason_codes
                .push(SYNC_REASON_METADATA_MISSING.to_string());
        } else if result.desired_revision != binding.applied_revision {
            result
                .reason_codes
                .push(SYNC_REASON_SOURCE_CHANGED.to_string());
        }
        result.reason_codes.sort();
        result.reason_codes.dedup();
        result.sync_state = if result.reason_codes.is_empty() {
            SYNC_STATE_SYNCED.to_string()
        } else {
            SYNC_STATE_NEEDS_UPDATE.to_string()
        };
        return result;
    };

    let endpoint = configured_gateway_endpoint(options);
    result.gateway_endpoint = endpoint.clone();
    let mut source_revision = String::new();
    let mut protocol = gateway.protocol.clone();
    let mut models = gateway.models.clone();
    let mut default_model = gateway.default_model.clone();
    let mut profile_revision = String::new();

    if !gateway.profile_id.trim().is_empty() {
        let profile = crate::store::gateway_profiles::get(&gateway.profile_id);
        match profile {
            Ok(profile) if profile.enabled => {
                let entry = crate::store::ai_services::AIServiceProtocol::parse(&gateway.protocol)
                    .unwrap_or_else(|_| profile.entry_protocol.clone());
                protocol = entry.as_str().to_string();
                let service_protocols = crate::store::ai_services::list()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|service| (service.id, service.protocol))
                    .collect::<BTreeMap<_, _>>();
                let (revision, projected_models, projected_default) =
                    profile_projection_revision(&profile, &entry, &service_protocols);
                profile_revision = revision.clone();
                models = projected_models;
                default_model = projected_default;
                source_revision = revision;
                if models.is_empty() {
                    result.reason_codes.push(SYNC_REASON_NO_MODELS.to_string());
                }
                if !gateway.profile_revision.trim().is_empty()
                    && gateway.profile_revision != profile_revision
                {
                    result
                        .reason_codes
                        .push(SYNC_REASON_PROFILE_CHANGED.to_string());
                }
            }
            Ok(profile) => {
                profile_revision = projection_digest(&json!({
                    "profile_id": profile.id,
                    "enabled": profile.enabled,
                }));
                result
                    .reason_codes
                    .push(SYNC_REASON_PROFILE_UNAVAILABLE.to_string());
            }
            Err(_) => {
                result
                    .reason_codes
                    .push(SYNC_REASON_PROFILE_UNAVAILABLE.to_string());
            }
        }
    } else {
        source_revision = if binding.service.starts_with("custom:") {
            binding
                .service
                .strip_prefix("custom:")
                .map(custom_service_projection_revision)
                .unwrap_or_default()
        } else {
            binding.service_revision.clone()
        };
    }

    if !gateway.gateway_endpoint.trim().is_empty() && gateway.gateway_endpoint != endpoint {
        result
            .reason_codes
            .push(SYNC_REASON_ENDPOINT_CHANGED.to_string());
    }
    result.profile_revision = profile_revision;
    result.desired_revision = projection_digest(&json!({
        "schema": BINDING_PROJECTION_SCHEMA_VERSION,
        "target": target,
        "adapter": adapter_projection_schema(target),
        "source_revision": source_revision,
        "gateway_endpoint": endpoint,
        "profile_id": gateway.profile_id,
        "profile_revision": result.profile_revision,
        "protocol": protocol,
        "models": models,
        "default_model": default_model,
    }));
    if binding.applied_revision.trim().is_empty() {
        result
            .reason_codes
            .push(SYNC_REASON_METADATA_MISSING.to_string());
    } else if result.desired_revision != binding.applied_revision {
        result
            .reason_codes
            .push(SYNC_REASON_SOURCE_CHANGED.to_string());
    }
    result.reason_codes.sort();
    result.reason_codes.dedup();
    if result
        .reason_codes
        .iter()
        .any(|reason| reason == SYNC_REASON_PROFILE_UNAVAILABLE || reason == SYNC_REASON_NO_MODELS)
    {
        result.sync_state = SYNC_STATE_BLOCKED.to_string();
        result.detail = "聚合入口不可用或没有当前客户端协议的模型".to_string();
    } else if result.reason_codes.is_empty() {
        result.sync_state = SYNC_STATE_SYNCED.to_string();
    } else {
        result.sync_state = SYNC_STATE_NEEDS_UPDATE.to_string();
    }
    result
}

fn apply_desired_state(binding: &mut AIProviderImportBinding, desired: &BindingDesiredState) {
    binding.desired_revision = desired.desired_revision.clone();
    binding.sync_state = desired.sync_state.clone();
    binding.sync_reason_codes = desired.reason_codes.clone();
    binding.restart_required = desired.restart_required;
}

/// 写入成功后，把适配器声明的托管字段落成快照。
///
/// 必须在**同一次写入之后**立刻调用：延迟采集会让快照反映到别人的改动上去，
/// 之后就无法区分漂移。适配器未实现时保持 `None`（不参与漂移检测）。
fn record_applied_fields(options: &Options, target: &str, binding: &mut AIProviderImportBinding) {
    binding.applied_fields = adapter_for(target)
        .and_then(|adapter| adapter.managed_fields(options))
        .and_then(|fields| serde_json::to_value(fields).ok());
}

fn mark_binding_applied(binding: &mut AIProviderImportBinding, desired: &BindingDesiredState) {
    apply_desired_state(binding, desired);
    binding.applied_revision = desired.desired_revision.clone();
    binding.applied_at = now_rfc3339();
    binding.last_error.clear();
    if let Some(gateway) = binding.gateway.as_mut() {
        gateway.gateway_endpoint = desired.gateway_endpoint.clone();
        gateway.profile_revision = desired.profile_revision.clone();
    }
}

/// 重新计算并持久化所有绑定的同步状态。只在只读状态检查和变更落盘后调用。
pub(crate) fn refresh_all_binding_sync_states(
    options: &Options,
) -> Result<Vec<String>, Box<dyn Error>> {
    let _registry = crate::store::ai_registry::lock()?;
    let mut bindings = load_import_bindings(options)?;
    let mut changed = Vec::new();
    for (target, binding) in bindings.clients.iter_mut() {
        let desired = desired_state_for_binding(options, target, binding);
        if binding.desired_revision != desired.desired_revision
            || binding.sync_state != desired.sync_state
            || binding.sync_reason_codes != desired.reason_codes
            || binding.restart_required != desired.restart_required
        {
            apply_desired_state(binding, &desired);
            changed.push(target.clone());
        }
    }
    if !changed.is_empty() {
        save_import_bindings(options, &bindings)?;
    }
    Ok(changed)
}

pub(crate) fn clients_bound_to_service(
    options: &Options,
    service_id: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    let source = format!("custom:{}", service_id.trim());
    let profiles = crate::store::gateway_profiles::profiles_referencing_service(service_id)?
        .into_iter()
        .collect::<HashSet<_>>();
    let mut clients = load_import_bindings(options)?
        .clients
        .into_iter()
        .filter(|(_, binding)| {
            binding.service == source
                || binding
                    .gateway
                    .as_ref()
                    .is_some_and(|gateway| profiles.contains(&gateway.profile_id))
        })
        .map(|(target, _)| target)
        .collect::<Vec<_>>();
    clients.sort();
    Ok(clients)
}

pub(crate) fn clients_bound_to_gateway(options: &Options) -> Result<Vec<String>, Box<dyn Error>> {
    let mut clients = load_import_bindings(options)?
        .clients
        .into_iter()
        .filter(|(_, binding)| binding.mode == BINDING_MODE_GATEWAY || binding.gateway.is_some())
        .map(|(target, _)| target)
        .collect::<Vec<_>>();
    clients.sort();
    Ok(clients)
}

/// ADR 0118 P1b：把簿记投影成心跳上报的客户端注册事实（不含凭据）。
/// 工作台在没有 loopback 通道时据此只读展示「本机登记了哪些客户端」，
/// 让事实态不再依赖工作台与本机 Agent 同机可达。不可读返回 null（未知），
/// 心跳应省略该字段，不能把未知上报为已确认的空清单。
pub(crate) fn heartbeat_ai_client_bindings(options: &Options) -> Value {
    let Ok(bindings) = load_import_bindings(options) else {
        return Value::Null;
    };
    let mut reports: Vec<AIClientBindingReport> = bindings
        .clients
        .into_iter()
        .filter(|(target, _)| !target.trim().is_empty())
        .map(|(target, binding)| AIClientBindingReport {
            target,
            service: binding.service,
            mode: binding.mode,
            verification_status: binding.verification_status,
            service_revision: binding.service_revision,
            synced_at: binding.updated_at,
        })
        .collect();
    reports.sort_by(|a, b| a.target.cmp(&b.target));
    serde_json::to_value(reports).unwrap_or_else(|_| Value::Array(Vec::new()))
}

fn save_import_bindings(
    options: &Options,
    bindings: &AIProviderImportBindings,
) -> Result<(), Box<dyn Error>> {
    bindings_store::save(&import_bindings_path(options), bindings)?;
    Ok(())
}

/// 网关模式的上游事实：真实凭据只在 Agent 内保存（DPAPI 保护），客户端只拿到本机令牌。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AIProviderGatewayBinding {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    token_protected: String,
    /// 聚合入口 ID。空串表示旧版单服务网关绑定。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    profile_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    base_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    api_key_protected: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    protocol: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    models: Vec<String>,
    /// 翻译请求时的模型名兜底。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    default_model: String,
    /// 注册/同步时使用的稳定本机网关入口。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    gateway_endpoint: String,
    /// 聚合 Profile 影响客户端投影的内容摘要；单服务绑定为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    profile_revision: String,
}

const BINDING_MODE_GATEWAY: &str = "gateway";

fn new_binding_token() -> String {
    use base64::Engine as _;
    let mut bytes = [0_u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// 客户端要求的线格式族。注册器只关心「这个客户端讲哪一族」，具体是
/// Chat 还是 Responses 由服务端点里已声明的写法决定。
///
/// 客户端与服务端点各有「族」，两者一致就能直连；不一致才需要网关互译。
/// 这样同一服务声明了 `openai-responses` + `anthropic` 两条端点后，
/// Codex 与 Claude Desktop 各自拿到自己那一族，不必建两条服务。
fn required_protocol_family(target: &str) -> Option<AIServiceProtocolFamily> {
    match target {
        "codex" | "workbuddy" | "vscode" | "cc-switch" | "kimi-code" | "qwen-code"
        | "antigravity" => Some(AIServiceProtocolFamily::OpenAi),
        "claude-code" | "claude-desktop" => Some(AIServiceProtocolFamily::Anthropic),
        _ => None,
    }
}

/// 服务在客户端要求的族上实际可用的端点。
///
/// 返回 `None` 表示服务没有声明这一族端点——上游就是这个协议，直连不可能成功，
/// 调用方应提示补端点或改走本机网关，而不是让用户复制一条服务再撞一次同一堵墙。
fn endpoint_for_required_family(
    service: &CustomAIService,
    required: AIServiceProtocolFamily,
) -> Option<AIServiceEndpoint> {
    service.endpoint_for(required).cloned()
}

fn service_family_available(service: &CustomAIService, required: AIServiceProtocolFamily) -> bool {
    endpoint_for_required_family(service, required).is_some()
}

/// `custom:<id>` 服务源对应的服务事实；`managed` 或其它来源返回 `None`。
fn custom_service_for_source(service: &str) -> Option<(CustomAIService, String)> {
    let id = service.trim().strip_prefix("custom:")?;
    crate::store::ai_services::load_secret(id).ok()
}

/// 该族在服务上的端点缺失时，给用户一条可执行的下一步。
fn missing_family_hint(client_label: &str, required: AIServiceProtocolFamily) -> String {
    match required {
        AIServiceProtocolFamily::Anthropic => format!(
            "{client_label} 只讲 Anthropic Messages，该服务没有声明 Anthropic 端点。\
             请在服务的「接入端点」里补一条 anthropic 地址（常见为 `<站点>/anthropic`），\
             或改用本机网关聚合入口。"
        ),
        AIServiceProtocolFamily::OpenAi => format!(
            "{client_label} 只讲 OpenAI 兼容协议，该服务没有声明 OpenAI 兼容端点。\
             请在服务的「接入端点」里补一条 openai 地址，或改用本机网关聚合入口。"
        ),
    }
}

/// 把服务的凭据投影到客户端要求的那一族上。
///
/// 服务只有一族端点时行为与旧版一致；有两族时按客户端选择地址与协议，
/// 真实 API Key 与模型目录不变——它们属于账号，不属于端点。
fn rebase_credential_to_family(
    credential: &AIClientCredential,
    service: &CustomAIService,
    required: AIServiceProtocolFamily,
) -> AIClientCredential {
    let Some(endpoint) = endpoint_for_required_family(service, required) else {
        return credential.clone();
    };
    let mut rebased = credential.clone();
    rebased.access.base_url = endpoint.base_url;
    rebased.access.protocol = required
        .normalize_protocol(&endpoint.protocol)
        .as_str()
        .to_string();
    rebased
}

/// 网关转发上游时用哪条端点：入口协议属于哪一族就用哪一族，服务没有该族
/// （网关会互译）时回落到服务主端点。
fn gateway_upstream_endpoint(
    service: &CustomAIService,
    entry: &crate::store::ai_services::AIServiceProtocol,
) -> crate::store::ai_services::AIServiceEndpoint {
    service
        .endpoint_for(entry.family())
        .cloned()
        .unwrap_or_else(|| {
            crate::store::ai_services::AIServiceEndpoint::new(
                service.protocol.clone(),
                service.base_url.clone(),
            )
        })
}

fn gateway_upstream_protocol(
    service: &CustomAIService,
    entry: &crate::store::ai_services::AIServiceProtocol,
) -> String {
    gateway_upstream_endpoint(service, entry)
        .protocol
        .as_str()
        .to_string()
}

fn gateway_upstream_base_url(
    service: &CustomAIService,
    entry: &crate::store::ai_services::AIServiceProtocol,
) -> String {
    gateway_upstream_endpoint(service, entry).base_url
}

fn custom_service_requires_gateway(service_source: &str) -> Result<bool, Box<dyn Error>> {
    let Some(id) = service_source.trim().strip_prefix("custom:") else {
        return Ok(false);
    };
    let (service, _) = crate::store::ai_services::load_secret(id)?;
    Ok(service.protocol.is_anthropic()
        && !crate::store::ai_services::supports_model_discovery(&service.base_url))
}

fn direct_compatibility_warning(target: &str, _service_source: &str) -> String {
    let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
    let Some(client) = matrix.client(target) else {
        return String::new();
    };
    if !client.rich_tool_client || !client.default_gateway {
        return String::new();
    }
    format!(
        "{} 将直接连接所选 AI 服务，兼容处理由客户端与该服务负责。HiMind 本机网关提供的格式适配和用量记录仅在网关模式下生效。",
        client.display_name
    )
}

/// 切回直连前的治理闸门：富工具客户端存在风险时，必须有显式确认才能继续。
/// 返回值是风险原文，调用方在确认后把它写进绑定簿记作为审计事实。
fn require_direct_risk_acknowledgement(
    target: &str,
    service_source: &str,
    acknowledged: bool,
) -> Result<String, String> {
    let warning = direct_compatibility_warning(target, service_source);
    if !warning.is_empty() && !acknowledged {
        return Err(format!(
            "直连风险未确认：{warning} 如果仍要直连，请确认风险后重试。"
        ));
    }
    Ok(warning)
}

/// 本机网关地址：优先使用当前进程已启动的网关；命令行或诊断进程没有网关单例时，
/// 回退到当前 profile 的持久化端口，并确认该端口确实由 HiMind 网关监听。
///
/// **调用方不得持有 `ai_registry` 租约**：网关解析请求路由时会反向申请同一把跨进程
/// 锁，持锁探测会等待到超时，最终误报“本机推理网关未启动”。
fn local_gateway_url(options: &Options) -> Option<String> {
    if let Some(url) = crate::app::inference_gateway::url() {
        return Some(url);
    }
    let port = crate::app::inference_gateway::configured_port(&options.state_path);
    let url = format!("http://127.0.0.1:{port}");
    let client = reqwest::blocking::Client::builder()
        // This is always a direct local check. System proxies must not handle it.
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?;
    let response = client
        .get(format!("{url}/v1/models"))
        .bearer_auth("himind-binding-probe")
        .send()
        .ok()?;
    let status = response.status().as_u16();
    let body = response.text().unwrap_or_default();
    (status == 401 && body.contains("himind_gateway_unknown_token")).then_some(url)
}

fn required_gateway_url(options: &Options) -> Result<String, Box<dyn Error>> {
    local_gateway_url(options).ok_or_else(|| "本机推理网关未启动，无法切换到网关模式".into())
}

/// 切换到本机网关模式（ADR 0113）。客户端只拿到本机地址与令牌，真实凭据留在 Agent。
pub(crate) fn enable_gateway_binding(
    options: &Options,
    expected_user_id: &str,
    target: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    if target.trim() == "antigravity" {
        antigravity::check_registration(
            options,
            &AIProviderImportRequest {
                target: target.into(),
                service: service.into(),
                replace: true,
            },
        )?;
    }
    // 网关探测必须在 `ai_registry` 租约之外完成：网关每次请求都会反向申请同一把
    // 锁来解析绑定，持锁探测在 CLI/MCP 等独立进程里必然超时（见 local_gateway_url）。
    let gateway_url = required_gateway_url(options)?;
    let mut result = client_transaction::run(&import_bindings_path(options), || {
        let _registry = crate::store::ai_registry::lock()?;
        load_import_bindings(options)?;
        let target = target.trim();
        let adapter = adapter_for(target).ok_or_else(|| format!("不支持的 AI 客户端：{target}"))?;
        let credential = resolve_credential(
            options,
            expected_user_id,
            if target == "antigravity" {
                "antigravity-import"
            } else {
                "gateway-binding"
            },
            service,
        )?;
        let models = available_models(&credential)?;
        let preferred = preferred_model(&credential)?;
        let mut model_metadata = credential.model_metadata.clone();
        fill_known_model_metadata(&models, &mut model_metadata);
        let token = new_binding_token();
        // 客户端看到的是网关，网关再按上游真实协议转发或互译。
        let proxy_protocol = gateway_proxy_protocol(adapter.id(), &credential.access.protocol)?;
        let mut client_access = credential.access.clone();
        client_access.base_url = gateway_url.clone();
        client_access.protocol = proxy_protocol.to_string();
        let client_credential = AIClientCredential {
            access: client_access,
            api_key: token.clone(),
            model_metadata,
        };
        let service_source = if service.trim().is_empty() {
            "managed".to_string()
        } else {
            service.trim().to_string()
        };
        // 走客户端自己的写入面：把「客户端看到的凭据」临时替换成网关凭据，
        // 各适配器的协议校验、备份、合并与还原逻辑全部原样复用。
        let mut result = {
            let _guard = set_gateway_override(&service_source, client_credential);
            import(
                options,
                expected_user_id,
                &AIProviderImportRequest {
                    target: target.to_string(),
                    service: if service_source == "managed" {
                        String::new()
                    } else {
                        service_source.clone()
                    },
                    replace: true,
                },
            )?
        };
        // 网关模式的意义就是请求真的经过本机网关。探针必须放在绑定落盘之后：
        // 网关每次请求都从绑定文件重建令牌表，先探后存只会稳定得到 401，
        // 让状态永远停在 file_verified（ADR 0114）。
        let verification_status = result.verification_status.clone();

        // 客户端配置已写好，再把绑定事实改成网关模式：真实凭据只留在 Agent。
        let mut bindings = load_import_bindings(options)?;
        let mut binding = AIProviderImportBinding {
            service: service_source.clone(),
            mode: BINDING_MODE_GATEWAY.to_string(),
            gateway: Some(AIProviderGatewayBinding {
                token_protected: crate::store::credentials::protect_secret_for_current_user(
                    &token,
                )?,
                profile_id: String::new(),
                base_url: credential.access.base_url.clone(),
                api_key_protected: crate::store::credentials::protect_secret_for_current_user(
                    &credential.api_key,
                )?,
                protocol: credential.access.protocol.clone(),
                models: models.clone(),
                default_model: preferred.clone(),
                gateway_endpoint: gateway_url.clone(),
                profile_revision: String::new(),
            }),
            updated_at: now_rfc3339(),
            // 保留 import 刚写下的「用户原始配置」快照，切回直连时用它还原。
            restore: bindings
                .clients
                .get(target)
                .and_then(|binding| binding.restore.clone()),
            verification_status,
            service_revision: resolve_service_revision(options, expected_user_id, &service_source),
            ..Default::default()
        };
        record_applied_fields(options, target, &mut binding);
        let desired = desired_state_for_binding(options, target, &binding);
        mark_binding_applied(&mut binding, &desired);
        // applied_revision 写入后再计算一次，否则首次绑定会永久残留
        // `binding_metadata_missing`，界面误报“需要同步”。
        let desired = desired_state_for_binding(options, target, &binding);
        apply_desired_state(&mut binding, &desired);
        bindings.clients.insert(target.to_string(), binding);
        save_import_bindings(options, &bindings)?;
        drop(_registry);
        // Gateway confirmation runs after the outer transaction releases its lease.
        Ok(result)
    })?;
    confirm_persisted_gateway_binding(options, target, &mut result);
    Ok(result)
}

fn enabled_profile_routes_for_entry<'a>(
    profile: &'a crate::store::gateway_profiles::GatewayProfile,
    entry: &crate::store::ai_services::AIServiceProtocol,
    service_protocols: &BTreeMap<String, crate::store::ai_services::AIServiceProtocol>,
) -> Vec<&'a crate::store::gateway_profiles::GatewayModelRoute> {
    profile
        .routes
        .iter()
        .filter(|route| route.enabled)
        .filter(|route| {
            service_protocols
                .get(&route.service_id)
                .is_some_and(|protocol| {
                    crate::store::gateway_profiles::protocol_supported(entry, protocol)
                })
        })
        .collect()
}

/// 把客户端绑定到聚合 Profile。
///
/// `service` 参数保留客户端原本的直连来源，切回直连时沿用现有还原路径；
/// 真正写入客户端的是 Profile 的入口协议、模型别名和本机令牌。
pub(crate) fn enable_gateway_profile_binding(
    options: &Options,
    expected_user_id: &str,
    target: &str,
    profile_id: &str,
    direct_service: Option<&str>,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    if target.trim() == "antigravity" {
        antigravity::check_registration(
            options,
            &AIProviderImportRequest {
                target: target.into(),
                service: direct_service.unwrap_or_default().into(),
                replace: true,
            },
        )?;
    }
    // 同上：网关探测必须在 `ai_registry` 租约之外完成。
    let gateway_url = required_gateway_url(options)?;
    let mut result = client_transaction::run(&import_bindings_path(options), || {
        let _registry = crate::store::ai_registry::lock()?;
        load_import_bindings(options)?;
        let target = target.trim();
        let adapter = adapter_for(target).ok_or_else(|| format!("不支持的 AI 客户端：{target}"))?;
        let profile = crate::store::gateway_profiles::get(profile_id)?;
        if !profile.enabled {
            return Err(format!("聚合入口已停用：{}", profile.name).into());
        }
        let entry_protocol = profile_client_entry_protocol(adapter.id(), &profile)?;
        let service_protocols = crate::store::ai_services::list()?
            .into_iter()
            .map(|service| (service.id, service.protocol))
            .collect::<BTreeMap<_, _>>();
        let routes =
            enabled_profile_routes_for_entry(&profile, &entry_protocol, &service_protocols);
        if routes.is_empty() {
            return Err(format!(
                "客户端协议 {} 在聚合入口中没有兼容的启用模型",
                entry_protocol.as_str()
            )
            .into());
        }
        let service_source = direct_service
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .or(binding_service(options, target)?)
            .unwrap_or_else(|| format!("custom:{}", routes[0].service_id));
        let credential = resolve_credential(
            options,
            expected_user_id,
            "gateway-profile-binding",
            &service_source,
        )?;
        let models = routes
            .iter()
            .map(|route| route.exposed_model.clone())
            .collect::<Vec<_>>();
        let default_model = if !profile.default_model.trim().is_empty()
            && models.iter().any(|model| model == &profile.default_model)
        {
            profile.default_model.clone()
        } else {
            models.first().cloned().unwrap_or_default()
        };
        let token = new_binding_token();
        let mut client_access = credential.access.clone();
        client_access.base_url = gateway_url.clone();
        client_access.protocol = entry_protocol.as_str().to_string();
        client_access.model = default_model.clone();
        client_access.models = models.clone();
        let mut model_metadata = BTreeMap::new();
        for route in &routes {
            let mut metadata = credential
                .model_metadata
                .get(&route.upstream_model)
                .cloned()
                .unwrap_or_default();
            crate::api::ai::merge_known_model_metadata(&route.upstream_model, &mut metadata);
            model_metadata.insert(
                route.exposed_model.clone(),
                crate::api::ai::normalize_model_reasoning_metadata(metadata),
            );
        }
        let client_credential = AIClientCredential {
            access: client_access,
            api_key: token.clone(),
            model_metadata,
        };
        let mut result = {
            let _guard = set_gateway_override(&service_source, client_credential);
            import(
                options,
                expected_user_id,
                &AIProviderImportRequest {
                    target: target.to_string(),
                    service: if service_source == "managed" {
                        String::new()
                    } else {
                        service_source.clone()
                    },
                    replace: true,
                },
            )?
        };
        result.model = default_model.clone();
        result.model_count = models.len();
        // 探针排在绑定落盘之后（见 confirm_gateway_binding）：这里先沿用 import 的
        // 文件级结论，网关真的认这枚令牌时再升级。
        let verification_status = result.verification_status.clone();

        let mut bindings = load_import_bindings(options)?;
        let mut binding = AIProviderImportBinding {
            service: service_source.clone(),
            mode: BINDING_MODE_GATEWAY.to_string(),
            gateway: Some(AIProviderGatewayBinding {
                token_protected: crate::store::credentials::protect_secret_for_current_user(
                    &token,
                )?,
                profile_id: profile.id.clone(),
                base_url: String::new(),
                api_key_protected: String::new(),
                protocol: entry_protocol.as_str().to_string(),
                models,
                default_model,
                gateway_endpoint: gateway_url.clone(),
                profile_revision: String::new(),
            }),
            updated_at: now_rfc3339(),
            restore: bindings
                .clients
                .get(target)
                .and_then(|binding| binding.restore.clone()),
            verification_status,
            service_revision: resolve_service_revision(options, expected_user_id, &service_source),
            ..Default::default()
        };
        record_applied_fields(options, target, &mut binding);
        let desired = desired_state_for_binding(options, target, &binding);
        mark_binding_applied(&mut binding, &desired);
        // applied_revision 写入后再计算一次，否则首次绑定会永久残留
        // `binding_metadata_missing`，界面误报“需要同步”。
        let desired = desired_state_for_binding(options, target, &binding);
        apply_desired_state(&mut binding, &desired);
        bindings.clients.insert(target.to_string(), binding);
        save_import_bindings(options, &bindings)?;
        drop(_registry);
        // Gateway confirmation runs after the outer transaction releases its lease.
        Ok(result)
    })?;
    confirm_persisted_gateway_binding(options, target, &mut result);
    Ok(result)
}

fn profile_client_entry_protocol(
    adapter_id: &str,
    profile: &crate::store::gateway_profiles::GatewayProfile,
) -> Result<crate::store::ai_services::AIServiceProtocol, Box<dyn Error>> {
    use crate::store::ai_services::AIServiceProtocol;

    let protocols = if profile.entry_protocols.is_empty() {
        vec![profile.entry_protocol.clone()]
    } else {
        profile.entry_protocols.clone()
    };
    if adapter_id == "antigravity" {
        return protocols
            .into_iter()
            .find(|p| matches!(p, AIServiceProtocol::OpenaiChat))
            .ok_or_else(|| "Antigravity 企业网关入口必须包含 openai-chat 协议".into());
    }
    if adapter_id == "codex" {
        return protocols
            .into_iter()
            .find(|protocol| matches!(protocol, AIServiceProtocol::OpenaiResponses))
            .ok_or_else(|| "Codex 绑定的聚合入口必须包含 openai-responses 协议".into());
    }
    if matches!(adapter_id, "claude-code" | "claude-desktop" | "zcode") {
        return protocols
            .into_iter()
            .find(|protocol| matches!(protocol, AIServiceProtocol::Anthropic))
            .ok_or_else(|| "Claude 系客户端绑定的聚合入口必须包含 anthropic 协议".into());
    }
    // 通用 OpenAI 兼容客户端优先使用 Chat；只有 Profile 没有 Chat 时才回退到
    // Responses 或 Anthropic，避免入口主协议顺序改变客户端实际使用的协议。
    for preferred in [
        AIServiceProtocol::OpenaiChat,
        AIServiceProtocol::OpenaiResponses,
        AIServiceProtocol::Anthropic,
    ] {
        if protocols.contains(&preferred) {
            return Ok(preferred);
        }
    }
    Err("聚合入口没有客户端协议".into())
}

struct ProfileBindingProjection {
    service_source: String,
    client_credential: AIClientCredential,
    models: Vec<String>,
    default_model: String,
    entry_protocol: crate::store::ai_services::AIServiceProtocol,
    gateway_url: String,
    profile_revision: String,
}

fn build_profile_binding_projection(
    options: &Options,
    expected_user_id: &str,
    target: &str,
    profile_id: &str,
    direct_service: Option<&str>,
    token: String,
    gateway_url: &str,
) -> Result<ProfileBindingProjection, Box<dyn Error>> {
    let adapter = adapter_for(target).ok_or_else(|| format!("不支持的 AI 客户端：{target}"))?;
    let profile = crate::store::gateway_profiles::get(profile_id)?;
    if !profile.enabled {
        return Err(format!("聚合入口已停用：{}", profile.name).into());
    }
    let entry_protocol = profile_client_entry_protocol(adapter.id(), &profile)?;
    let service_protocols = crate::store::ai_services::list()?
        .into_iter()
        .map(|service| (service.id, service.protocol))
        .collect::<BTreeMap<_, _>>();
    let routes = enabled_profile_routes_for_entry(&profile, &entry_protocol, &service_protocols);
    if routes.is_empty() {
        return Err(format!(
            "客户端协议 {} 在聚合入口中没有兼容的启用模型",
            entry_protocol.as_str()
        )
        .into());
    }
    let service_source = direct_service
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .or(binding_service(options, target)?)
        .unwrap_or_else(|| format!("custom:{}", routes[0].service_id));
    let credential = resolve_credential(
        options,
        expected_user_id,
        "gateway-profile-binding",
        &service_source,
    )?;
    let models = routes
        .iter()
        .map(|route| route.exposed_model.clone())
        .collect::<Vec<_>>();
    let default_model = if !profile.default_model.trim().is_empty()
        && models.iter().any(|model| model == &profile.default_model)
    {
        profile.default_model.clone()
    } else {
        models.first().cloned().unwrap_or_default()
    };
    let mut client_access = credential.access.clone();
    client_access.base_url = gateway_url.to_string();
    client_access.protocol = entry_protocol.as_str().to_string();
    client_access.model = default_model.clone();
    client_access.models = models.clone();
    let mut model_metadata = BTreeMap::new();
    for route in &routes {
        if let Some(metadata) = credential.model_metadata.get(&route.upstream_model) {
            model_metadata.insert(route.exposed_model.clone(), metadata.clone());
        }
    }
    let revision = profile_projection_revision(&profile, &entry_protocol, &service_protocols).0;
    Ok(ProfileBindingProjection {
        service_source,
        client_credential: AIClientCredential {
            access: client_access,
            api_key: token,
            model_metadata,
        },
        models,
        default_model,
        entry_protocol,
        gateway_url: gateway_url.to_string(),
        profile_revision: revision,
    })
}

/// 哪些客户端正在使用某个聚合 Profile。删除前必须为空。
pub(crate) fn clients_bound_to_profile(
    options: &Options,
    profile_id: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    let mut clients = load_import_bindings(options)?
        .clients
        .into_iter()
        .filter(|(_, binding)| {
            binding
                .gateway
                .as_ref()
                .is_some_and(|gateway| gateway.profile_id == profile_id)
        })
        .map(|(client, _)| client)
        .collect::<Vec<_>>();
    clients.sort();
    Ok(clients)
}
pub(crate) fn bound_client_protocols_for_profile(
    options: &Options,
    profile_id: &str,
) -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let mut clients = load_import_bindings(options)?
        .clients
        .into_iter()
        .filter_map(|(target, binding)| {
            binding
                .gateway
                .filter(|gateway| gateway.profile_id == profile_id)
                .map(|gateway| (target, gateway.protocol))
        })
        .collect::<Vec<_>>();
    clients.sort();
    Ok(clients)
}

pub(crate) fn validate_profile_update_for_bound_clients(
    options: &Options,
    input: &crate::store::gateway_profiles::GatewayProfileInput,
) -> Result<(), Box<dyn Error>> {
    let bound = bound_client_protocols_for_profile(options, input.id.trim())?;
    if bound.is_empty() {
        return Ok(());
    }
    let clients = bound
        .iter()
        .map(|(target, _)| target.as_str())
        .collect::<Vec<_>>()
        .join("、");
    if !input.enabled {
        return Err(format!(
            "聚合入口仍被这些 AI 工具使用：{clients}。停用前请先切回直连或改用其它入口。"
        )
        .into());
    }
    let entry_protocols = if input.entry_protocols.is_empty() {
        vec![input.entry_protocol.trim()]
    } else {
        input
            .entry_protocols
            .iter()
            .map(|protocol| protocol.trim())
            .collect()
    };
    let service_protocols = crate::store::ai_services::list()?
        .into_iter()
        .map(|service| (service.id, service.protocol))
        .collect::<BTreeMap<_, _>>();
    for (target, protocol) in bound {
        let entry = crate::store::ai_services::AIServiceProtocol::parse(&protocol)?;
        if !entry_protocols.iter().any(|value| *value == protocol) {
            return Err(format!(
                "AI 工具 {target} 仍绑定协议 {protocol}；保存前请先更新该客户端或解除绑定。"
            )
            .into());
        }
        let has_route = input.routes.iter().any(|route| {
            route.enabled
                && service_protocols
                    .get(&route.service_id)
                    .is_some_and(|protocol| {
                        crate::store::gateway_profiles::protocol_supported(&entry, protocol)
                    })
        });
        if !has_route {
            return Err(format!(
                "AI 工具 {target} 使用的协议 {protocol} 在保存后没有兼容模型；请先解除绑定或补充路由。"
            )
            .into());
        }
    }
    Ok(())
}

/// 探本机网关是否认可这枚绑定令牌（`GET /v1/models`）。
/// 命中即可证明「客户端走网关」这条链路真实可用（ADR 0114 `client_load_verified`）。
/// 探测失败只降级验证等级，不影响已经写好的客户端配置。
fn gateway_binding_reachable(gateway_url: &str, token: &str) -> bool {
    let url = format!("{}/v1/models", gateway_url.trim_end_matches('/'));
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    else {
        return false;
    };
    client
        .get(url)
        .bearer_auth(token)
        .header("x-api-key", token)
        .send()
        .map(|response| response.status().is_success())
        .unwrap_or(false)
}

/// 绑定落盘之后再探一次网关，命中才升级为 `client_load_verified`。
///
/// 顺序不能反：网关按绑定文件重建令牌表，先探后存只能拿到 401。探测失败只降级
/// 验证等级，不影响已经写好的客户端配置。
fn confirm_gateway_binding(
    options: &Options,
    target: &str,
    gateway_url: &str,
    token: &str,
    result: &mut AIProviderImportResult,
) {
    // A successful host probe proves routing, not that the App loaded its config.
    if target == "antigravity" {
        return;
    }
    if !gateway_binding_reachable(gateway_url, token) {
        return;
    }
    let Ok(_registry) = crate::store::ai_registry::lock() else {
        return;
    };
    let Ok(mut bindings) = load_import_bindings(options) else {
        return;
    };
    let Some(binding) = bindings.clients.get_mut(target) else {
        return;
    };
    if binding
        .gateway
        .as_ref()
        .and_then(|gateway| {
            crate::store::credentials::unprotect_secret_for_current_user(&gateway.token_protected)
                .ok()
        })
        .as_deref()
        != Some(token)
    {
        return;
    }
    binding.verification_status = CLIENT_LOAD_VERIFIED.to_string();
    if save_import_bindings(options, &bindings).is_ok() {
        result.sync_status = "file_written".to_string();
        result.verification_status = CLIENT_LOAD_VERIFIED.to_string();
    }
}

/// 客户端要求的入口协议与上游真实协议的组合是否有互译实现。
///
/// 多端点服务在 `resolve_credential` 里已经把上游换成客户端讲得通的那一族，
/// 这里通常直接命中 `anthropic`；剩下的分支用于服务确实只有单一协议、
/// 需要网关互译的场景。其它组合必须明确报错，而不是让客户端拿到一个
/// 它读不懂的响应。
fn gateway_proxy_protocol(
    adapter_id: &str,
    upstream_protocol: &str,
) -> Result<&'static str, Box<dyn Error>> {
    if adapter_id == "antigravity" {
        return match upstream_protocol {
            "openai-chat" | "openai-responses" => Ok("openai-chat"),
            _ => Err("Antigravity 当前仅接入已有 OpenAI Chat/Responses 服务；未实现 Chat → Anthropic 互译".into()),
        };
    }
    // Codex 0.150 起只讲 Responses（`wire_api = "chat"` 已被移除）：客户端看到
    // Responses，Chat 类上游由网关互译，否则会写出一个 CLI 直接拒绝加载的配置。
    if adapter_id == "codex" {
        return match upstream_protocol {
            "openai-responses" | "openai-chat" => Ok("openai-responses"),
            other => Err(format!("Codex 暂不支持 {other} 上游").into()),
        };
    }
    let anthropic_client = matches!(adapter_id, "claude-code" | "claude-desktop" | "zcode");
    if anthropic_client {
        return match upstream_protocol {
            // Anthropic 入口直通 Anthropic 上游；模型发现由本机网关补齐。
            "anthropic" => Ok("anthropic"),
            "openai-chat" | "openai-responses" => Ok("anthropic"),
            other => Err(format!("该客户端只讲 Anthropic 协议，暂不支持接入 {other} 上游").into()),
        };
    }
    match upstream_protocol {
        "openai-chat" => Ok("openai-chat"),
        "openai-responses" => Ok("openai-responses"),
        other => Err(format!("暂不支持把 {other} 上游接入这类客户端").into()),
    }
}

/// 客户端配置里写入的凭据在导入期间被临时替换成网关凭据。
///
/// 单用户桌面应用，导入操作由界面串行化，所以这个窗口足够小；用锁而不是
/// 全局变量是为了让并发调用下也不会读到半套状态。
struct GatewayCredentialOverride {
    service: String,
    credential: AIClientCredential,
}

static GATEWAY_CREDENTIAL_OVERRIDE: OnceLock<Mutex<Option<GatewayCredentialOverride>>> =
    OnceLock::new();

fn gateway_override_slot() -> &'static Mutex<Option<GatewayCredentialOverride>> {
    GATEWAY_CREDENTIAL_OVERRIDE.get_or_init(|| Mutex::new(None))
}

fn set_gateway_override(service: &str, credential: AIClientCredential) -> GatewayOverrideGuard {
    if let Ok(mut slot) = gateway_override_slot().lock() {
        *slot = Some(GatewayCredentialOverride {
            service: service.trim().to_string(),
            credential,
        });
    }
    GatewayOverrideGuard
}

struct GatewayOverrideGuard;

impl Drop for GatewayOverrideGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = gateway_override_slot().lock() {
            *slot = None;
        }
    }
}

fn gateway_override_for(service: &str) -> Option<AIClientCredential> {
    let slot = gateway_override_slot().lock().ok()?;
    let current = slot.as_ref()?;
    if current.service != service.trim() {
        return None;
    }
    Some(current.credential.clone())
}

/// 切回直连：丢弃本机令牌，把真实凭据按现有导入路径写回客户端。
pub(crate) fn disable_gateway_binding(
    options: &Options,
    expected_user_id: &str,
    target: &str,
    allow_direct_risk: bool,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    if target.trim() == "antigravity" {
        return Err("Antigravity 仅使用本机企业网关；请撤销注册以恢复原来源".into());
    }
    let mut result = client_transaction::run(&import_bindings_path(options), || {
        let _registry = crate::store::ai_registry::lock()?;
        let target = target.trim();
        let bindings = load_import_bindings(options)?;
        let service = bindings
            .clients
            .get(target)
            .map(|binding| binding.service.clone())
            .unwrap_or_else(|| "managed".to_string());
        // 先过治理闸门，再动客户端配置：未确认的风险不能留下半切状态。
        let direct_risk = require_direct_risk_acknowledgement(target, &service, allow_direct_risk)?;
        let result = import(
            options,
            expected_user_id,
            &AIProviderImportRequest {
                target: target.to_string(),
                service: if service == "managed" {
                    String::new()
                } else {
                    service
                },
                replace: true,
            },
        )?;
        let mut bindings = load_import_bindings(options)?;
        if let Some(binding) = bindings.clients.get_mut(target) {
            binding.mode.clear();
            binding.gateway = None;
            if direct_risk.is_empty() {
                binding.direct_risk_acknowledged_at.clear();
                binding.direct_risk_reason.clear();
            } else {
                let service_label = binding.service.clone();
                binding.direct_risk_acknowledged_at = now_rfc3339();
                binding.direct_risk_reason = direct_risk.clone();
                crate::approval::manager::append_event_log(
                    "warn",
                    &format!(
                    "直连风险已确认：client={target} service={service_label} reason={direct_risk}"
                ),
                );
            }
        }
        save_import_bindings(options, &bindings)?;
        Ok(result)
    })?;
    confirm_persisted_gateway_binding(options, target, &mut result);
    Ok(result)
}

/// Resolve one effective static revision; policy and health stay per-request.
pub(crate) fn gateway_bindings(
    options: &Options,
) -> Result<Vec<crate::app::inference_gateway::GatewayBinding>, String> {
    use crate::app::inference_gateway::{access_policy, route_snapshot};
    let _registry =
        crate::store::ai_registry::lock().map_err(|_| "AI 服务注册锁不可用，无法读取网关路由。")?;
    let policy = access_policy::read(&options.state_path)?;
    let bindings = route_snapshot::source_paths(import_bindings_path(options));
    let mut paths = route_snapshot::source_paths(
        crate::store::gateway_profiles::store_path().map_err(|_| "聚合入口目录不可用。")?,
    );
    paths.extend(route_snapshot::source_paths(
        crate::store::ai_services::store_path().map_err(|_| "AI 服务目录不可用。")?,
    ));
    let routes =
        route_snapshot::resolve_with_bindings(b"imported-gateway", &paths, &bindings, || {
            build_gateway_bindings(options)
        })?;
    let identities = routes
        .iter()
        .map(|binding| {
            crate::store::ai_route_health::identity(
                &binding.service,
                &binding.base_url,
                &binding.upstream_model,
                &binding.protocol,
                &binding.api_key,
            )
        })
        .collect::<Vec<_>>();
    let eligible = crate::store::ai_route_health::eligibility_snapshot(&identities);
    let mut routes = route_priority::stable_by_model(
        routes
            .into_iter()
            .zip(eligible)
            .map(|(binding, healthy)| {
                let group = serde_json::to_string(&(
                    &binding.client,
                    &binding.profile_id,
                    &binding.entry_protocol,
                    &binding.exposed_model,
                ))
                .expect("string route group");
                let healthy = binding.profile_id.is_empty() || healthy;
                (group, healthy, binding)
            })
            .collect(),
    );
    // Always read/apply current grants, including revocations and invalid policy.
    policy.apply(&mut routes);
    Ok(routes)
}

fn build_gateway_bindings(
    options: &Options,
) -> Result<(Vec<crate::app::inference_gateway::GatewayBinding>, bool), String> {
    use crate::app::inference_gateway::GatewayBinding;
    let mut result = Vec::new();
    let mut complete = true;
    for (client, binding) in load_import_bindings(options)
        .map_err(|error| error.to_string())?
        .clients
    {
        if binding.mode != BINDING_MODE_GATEWAY {
            continue;
        }
        let Some(gateway) = binding.gateway.as_ref() else {
            continue;
        };
        let Ok(token) =
            crate::store::credentials::unprotect_secret_for_current_user(&gateway.token_protected)
        else {
            complete = false;
            continue;
        };

        if token.trim().is_empty() {
            continue;
        }
        if !gateway.profile_id.trim().is_empty() {
            let Ok(profile) = crate::store::gateway_profiles::get(&gateway.profile_id) else {
                complete = false;
                continue;
            };
            if !profile.enabled {
                continue;
            }
            let entry_protocol = if gateway.protocol.trim().is_empty() {
                profile.entry_protocol.clone()
            } else {
                crate::store::ai_services::AIServiceProtocol::parse(&gateway.protocol)
                    .unwrap_or_else(|_| profile.entry_protocol.clone())
            };
            let mut routes = Vec::new();
            for route in profile.routes.iter().filter(|route| route.enabled) {
                let Ok((service, api_key)) =
                    crate::store::ai_services::load_secret(&route.service_id)
                else {
                    complete = false;
                    continue;
                };
                if !crate::store::gateway_profiles::service_supports_entry(
                    &service,
                    &entry_protocol,
                ) {
                    continue;
                }
                routes.push((route, service, api_key));
            }
            let default_model = routes
                .iter()
                .find(|(route, _, _)| route.exposed_model == profile.default_model)
                .or_else(|| routes.first())
                .map(|(route, _, _)| route.exposed_model.clone())
                .unwrap_or_default();
            for (route, service, api_key) in routes {
                result.push(GatewayBinding {
                    id: format!(
                        "{client}:{}:{}:{}:{}",
                        profile.id, route.exposed_model, service.id, route.upstream_model
                    ),
                    client: client.clone(),
                    service: format!("custom:{}", service.id),
                    profile_id: profile.id.clone(),
                    entry_protocol: entry_protocol.as_str().to_string(),
                    exposed_model: route.exposed_model.clone(),
                    models: vec![route.exposed_model.clone()],
                    default_model: route.upstream_model.clone(),
                    upstream_model: route.upstream_model.clone(),
                    is_default: default_model == route.exposed_model,
                    // 网关按客户端入口协议选上游端点：同一服务可能同时有
                    // OpenAI 兼容与 Anthropic 两条地址，转发时必须用入口那一族。
                    protocol: gateway_upstream_protocol(&service, &entry_protocol),
                    base_url: gateway_upstream_base_url(&service, &entry_protocol),
                    api_key,
                    token: token.clone(),
                    allow_legacy_tokenless: false,
                    platform_metered: false,
                });
            }
            continue;
        }

        let Ok(api_key) = crate::store::credentials::unprotect_secret_for_current_user(
            &gateway.api_key_protected,
        ) else {
            complete = false;
            continue;
        };
        let default_model = if gateway.default_model.trim().is_empty() {
            gateway.models.first().cloned().unwrap_or_default()
        } else {
            gateway.default_model.clone()
        };
        let mut models = if gateway.models.is_empty() {
            (!default_model.is_empty())
                .then_some(default_model.clone())
                .into_iter()
                .collect::<Vec<_>>()
        } else {
            gateway.models.clone()
        };
        models.sort();
        models.dedup();
        for model in models {
            result.push(GatewayBinding {
                id: format!("{client}:{}:{model}", binding.service),
                client: client.clone(),
                service: binding.service.clone(),
                profile_id: String::new(),
                entry_protocol: if client == "antigravity" {
                    "openai-chat".to_string()
                } else if gateway.protocol.trim().is_empty() {
                    "openai-responses".to_string()
                } else {
                    gateway.protocol.clone()
                },
                exposed_model: model.clone(),
                models: vec![model.clone()],
                default_model: model.clone(),
                upstream_model: model.clone(),
                is_default: model == default_model,
                protocol: if gateway.protocol.trim().is_empty() {
                    "openai-responses".to_string()
                } else {
                    gateway.protocol.clone()
                },
                base_url: gateway.base_url.clone(),
                api_key: api_key.clone(),
                token: token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: binding.service == "managed",
            });
        }
    }
    Ok((result, complete))
}

/// 直连注入的客户端清单：其用量不计入本机口径，面板据此点名。
pub(crate) fn direct_bound_clients(options: &Options) -> Result<Vec<String>, Box<dyn Error>> {
    let mut clients = load_import_bindings(options)?
        .clients
        .into_iter()
        .filter(|(_, binding)| binding.mode != BINDING_MODE_GATEWAY)
        .map(|(client, _)| client)
        .collect::<Vec<_>>();
    clients.sort();
    Ok(clients)
}

/// 某客户端当前绑定的服务源；未绑定时为 `None`。
pub(crate) fn binding_service(
    options: &Options,
    target: &str,
) -> Result<Option<String>, Box<dyn Error>> {
    Ok(load_import_bindings(options)?
        .clients
        .get(target.trim())
        .map(|binding| binding.service.clone())
        .filter(|service| !service.trim().is_empty()))
}

/// 删除自定义 AI 服务前的占用检查。
///
/// 只有**真正绑定了该服务**的客户端会阻止删除：簿记里 `service == custom:<id>` 时删掉
/// 服务会留下悬空的归属，必须先断开。
///
/// **来源不明**的注册（旧版本或人工写入的 `provider.himind`，簿记里查不到归属）不阻止
/// 删除，也不该阻止：它没有指向任何具体服务 id，删服务既不会改写客户端配置，也不会让
/// 已有绑定悬空。这类注册在 UI 上单独标注、可单独断开，而不是把整个服务列表锁死。
pub(crate) fn ensure_service_not_in_use(
    options: &Options,
    service_id: &str,
) -> Result<(), Box<dyn Error>> {
    let source = format!("custom:{}", service_id.trim());
    let bindings = load_import_bindings(options)?;
    let clients = bindings
        .clients
        .iter()
        .filter(|(_, binding)| binding.service == source)
        .map(|(target, _)| target.clone())
        .collect::<Vec<_>>();
    if clients.is_empty() {
        return Ok(());
    }
    Err(format!(
        "请先断开正在使用该服务的 AI 工具（{}），再删除此服务",
        clients.join("、")
    )
    .into())
}

pub(crate) fn status(options: &Options) -> AIProviderImportStatusOverview {
    let snapshot = match bindings_store::read(&import_bindings_path(options)) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let detail = error.to_string();
            return AIProviderImportStatusOverview {
                binding_store_state: error.state(),
                binding_store_error: detail.clone(),
                binding_store_revision: String::new(),
                targets: known_adapters()
                    .into_iter()
                    .map(|adapter| {
                        let mut status = adapter.status(options);
                        status.state = "error".into();
                        status.sync_state = SYNC_STATE_BLOCKED.into();
                        status.sync_reason_codes = vec![error.code.into()];
                        status.detail = detail.clone();
                        status.warning = detail.clone();
                        status.last_error = detail.clone();
                        status.source = client_source::ClientSourceStatus {
                            capabilities: adapter.source_capabilities(),
                            configured_source: "unknown".into(),
                            auth_status: "unknown".into(),
                            effective_status: "unknown".into(),
                            config_path: status.config_path.clone(),
                            warnings: vec![detail.clone()],
                            ..Default::default()
                        };
                        status
                    })
                    .collect(),
            };
        }
    };
    let recovered = snapshot.state == bindings_store::ReadState::Recovered;
    let bindings = snapshot.bindings;
    AIProviderImportStatusOverview {
        binding_store_state: snapshot.state,
        binding_store_error: String::new(),
        binding_store_revision: snapshot.revision,
        targets: known_adapters()
            .into_iter()
            .map(|adapter| {
                let mut status = adapter.status(options);
                if status.state == "imported" {
                    if let Some(binding) = bindings.clients.get(status.target.as_str()) {
                        status.service = binding.service.clone();
                        status.verification_status = binding.verification_status.clone();
                        status.service_revision = binding.service_revision.clone();
                        let desired =
                            desired_state_for_binding(options, status.target.as_str(), binding);
                        status.desired_revision = desired.desired_revision;
                        status.applied_revision = binding.applied_revision.clone();
                        status.sync_state = desired.sync_state;
                        status.sync_reason_codes = desired.reason_codes;
                        status.restart_required = desired.restart_required;
                        status.drift_detail = desired.drift_detail;
                        status.last_error = binding.last_error.clone();
                        // 直连风险无论当前模式都要计算：UI 在「切到直连」之前
                        // 需要先看到它，不能等切换完才提示。
                        let direct_warning = direct_compatibility_warning(
                            status.target.as_str(),
                            binding.service.as_str(),
                        );
                        status.direct_warning = direct_warning.clone();
                        status.direct_risk_acknowledged_at =
                            binding.direct_risk_acknowledged_at.clone();
                        status.direct_risk_reason = binding.direct_risk_reason.clone();
                        // 客户端自己不记时间时，用簿记时间兜底，UI 才能显示「最近同步」。
                        if status.synced_at.is_empty() {
                            status.synced_at = if binding.applied_at.is_empty() {
                                binding.updated_at.clone()
                            } else {
                                binding.applied_at.clone()
                            };
                        }
                    }
                }
                status.source = client_source::observe(
                    adapter,
                    &status,
                    bindings.clients.get(status.target.as_str()),
                );
                if recovered {
                    let warning = "AI 客户端绑定记录已从有效备份恢复，请核对分发状态";
                    if !status.warning.is_empty() {
                        status.warning.push('；');
                    }
                    status.warning.push_str(warning);
                    status.source.warnings.push(warning.into());
                }
                status
            })
            .collect(),
    }
}

fn mark_binding_sync_failure(options: &Options, target: &str, error: &str) {
    let Ok(_registry) = crate::store::ai_registry::lock() else {
        return;
    };
    let Ok(mut bindings) = load_import_bindings(options) else {
        return;
    };
    if let Some(binding) = bindings.clients.get_mut(target.trim()) {
        binding.sync_state = SYNC_STATE_FAILED.to_string();
        binding.last_error = error.to_string();
        let _ = save_import_bindings(options, &bindings);
    }
}

pub(crate) fn sync_plan(
    options: &Options,
    target: &str,
) -> Result<AIProviderSyncPlan, Box<dyn Error>> {
    let target = target.trim();
    let adapter = adapter_for(target).ok_or_else(|| format!("不支持的 AI 客户端：{target}"))?;
    let bindings = load_import_bindings(options)?;
    let binding = bindings
        .clients
        .get(target)
        .ok_or_else(|| format!("客户端 {target} 尚未注册"))?;
    let desired = desired_state_for_binding(options, target, binding);
    let current = adapter.status(options);
    let import_plan = adapter.plan("import", &current);
    let mut reason_codes = desired.reason_codes.clone();
    if current.state != "imported" {
        reason_codes.push(SYNC_REASON_CONFIG_MISSING.to_string());
    }
    reason_codes.sort();
    reason_codes.dedup();
    let blocked = desired.sync_state == SYNC_STATE_BLOCKED || current.state != "imported";
    let detail = if blocked {
        if !desired.detail.is_empty() {
            desired.detail.clone()
        } else if current.state != "imported" {
            "客户端当前没有可同步的 HiMind 配置".to_string()
        } else {
            "当前绑定被阻止，需先修复来源或聚合入口".to_string()
        }
    } else if desired.sync_state == SYNC_STATE_SYNCED {
        "客户端已是最新期望态".to_string()
    } else {
        "客户端配置与当前期望态不一致，可执行同步".to_string()
    };
    Ok(AIProviderSyncPlan {
        ok: !blocked,
        target: target.to_string(),
        sync_state: if blocked {
            SYNC_STATE_BLOCKED.to_string()
        } else {
            desired.sync_state
        },
        service: binding.service.clone(),
        desired_revision: desired.desired_revision,
        applied_revision: binding.applied_revision.clone(),
        reason_codes,
        blocked,
        restart_required: desired.restart_required,
        will_write: import_plan.will_write,
        will_backup: import_plan.will_backup,
        detail,
    })
}

fn sync_profile_binding(
    options: &Options,
    expected_user_id: &str,
    target: &str,
    binding: &AIProviderImportBinding,
    gateway_url: Option<&str>,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let gateway = binding
        .gateway
        .as_ref()
        .ok_or("聚合 Profile 绑定缺少网关事实")?;
    let gateway_url = gateway_url.ok_or("本机推理网关未启动，无法切换到网关模式")?;
    let token =
        crate::store::credentials::unprotect_secret_for_current_user(&gateway.token_protected)?;
    let projection = build_profile_binding_projection(
        options,
        expected_user_id,
        target,
        &gateway.profile_id,
        Some(binding.service.as_str()),
        token,
        gateway_url,
    )?;
    let mut result = {
        let _guard = set_gateway_override(&projection.service_source, projection.client_credential);
        import(
            options,
            expected_user_id,
            &AIProviderImportRequest {
                target: target.to_string(),
                service: if projection.service_source == "managed" {
                    String::new()
                } else {
                    projection.service_source.clone()
                },
                replace: true,
            },
        )?
    };
    result.model = projection.default_model.clone();
    result.model_count = projection.models.len();
    let mut bindings = load_import_bindings(options)?;
    let binding = bindings
        .clients
        .get_mut(target)
        .ok_or("同步后绑定簿记丢失")?;
    binding.service = projection.service_source.clone();
    binding.mode = BINDING_MODE_GATEWAY.to_string();
    binding.gateway = Some(AIProviderGatewayBinding {
        token_protected: gateway.token_protected.clone(),
        profile_id: gateway.profile_id.clone(),
        base_url: String::new(),
        api_key_protected: String::new(),
        protocol: projection.entry_protocol.as_str().to_string(),
        models: projection.models.clone(),
        default_model: projection.default_model.clone(),
        gateway_endpoint: projection.gateway_url.clone(),
        profile_revision: projection.profile_revision.clone(),
    });
    binding.service_revision =
        resolve_service_revision(options, expected_user_id, &projection.service_source);
    record_applied_fields(options, target, binding);
    let desired = desired_state_for_binding(options, target, binding);
    mark_binding_applied(binding, &desired);
    save_import_bindings(options, &bindings)?;
    Ok(AIProviderImportResult {
        ok: true,
        target: target.to_string(),
        status: "configured".to_string(),
        model_count: projection.models.len(),
        model: projection.default_model,
        config_path: result.config_path,
        backup_path: result.backup_path,
        sync_status: result.sync_status,
        verification_status: result.verification_status,
        client_detected: true,
        ..Default::default()
    })
}

fn sync_legacy_gateway_binding(
    options: &Options,
    expected_user_id: &str,
    target: &str,
    binding: &AIProviderImportBinding,
    gateway_url: Option<&str>,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let adapter = adapter_for(target).ok_or_else(|| format!("不支持的 AI 客户端：{target}"))?;
    let gateway = binding.gateway.as_ref().ok_or("网关绑定缺少网关事实")?;
    let token =
        crate::store::credentials::unprotect_secret_for_current_user(&gateway.token_protected)?;
    let gateway_url = gateway_url.ok_or("本机推理网关未启动，无法同步网关绑定")?;
    let credential = resolve_credential(
        options,
        expected_user_id,
        if target == "antigravity" {
            "antigravity-import"
        } else {
            "gateway-binding"
        },
        &binding.service,
    )?;
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    let mut model_metadata = credential.model_metadata.clone();
    fill_known_model_metadata(&models, &mut model_metadata);
    let proxy_protocol = gateway_proxy_protocol(adapter.id(), &credential.access.protocol)?;
    let mut client_access = credential.access.clone();
    client_access.base_url = gateway_url.to_string();
    client_access.protocol = proxy_protocol.to_string();
    let client_credential = AIClientCredential {
        access: client_access,
        api_key: token.clone(),
        model_metadata,
    };
    let mut result = {
        let _guard = set_gateway_override(&binding.service, client_credential);
        import(
            options,
            expected_user_id,
            &AIProviderImportRequest {
                target: target.to_string(),
                service: if binding.service == "managed" {
                    String::new()
                } else {
                    binding.service.clone()
                },
                replace: true,
            },
        )?
    };
    let mut bindings = load_import_bindings(options)?;
    let binding = bindings
        .clients
        .get_mut(target)
        .ok_or("同步后绑定簿记丢失")?;
    binding.mode = BINDING_MODE_GATEWAY.to_string();
    binding.gateway = Some(AIProviderGatewayBinding {
        token_protected: gateway.token_protected.clone(),
        profile_id: String::new(),
        base_url: credential.access.base_url.clone(),
        api_key_protected: crate::store::credentials::protect_secret_for_current_user(
            &credential.api_key,
        )?,
        protocol: credential.access.protocol.clone(),
        models: models.clone(),
        default_model: preferred.clone(),
        gateway_endpoint: gateway_url.to_string(),
        profile_revision: String::new(),
    });
    binding.service_revision =
        resolve_service_revision(options, expected_user_id, &binding.service);
    record_applied_fields(options, target, binding);
    let desired = desired_state_for_binding(options, target, binding);
    mark_binding_applied(binding, &desired);
    save_import_bindings(options, &bindings)?;
    result.model = preferred;
    result.model_count = models.len();
    Ok(result)
}

pub(crate) fn sync_binding(
    options: &Options,
    expected_user_id: &str,
    target: &str,
    expected_revision: Option<&str>,
) -> Result<AIProviderSyncResult, Box<dyn Error>> {
    sync_binding_with_drift_consent(options, expected_user_id, target, expected_revision, false)
}

/// [`sync_binding`] 的完整形态：`accept_drift` 为 true 才允许覆盖外部改动。
pub(crate) fn sync_binding_with_drift_consent(
    options: &Options,
    expected_user_id: &str,
    target: &str,
    expected_revision: Option<&str>,
    accept_drift: bool,
) -> Result<AIProviderSyncResult, Box<dyn Error>> {
    // 网关 URL 也在租约外解析：网关解析路由会反向申请同一把 `ai_registry` 锁。
    // 没有在跑的网关时这里只是快速失败，直连绑定不会因此被拒绝。
    let resolved_gateway_url = local_gateway_url(options);
    client_transaction::run(&import_bindings_path(options), || {
        let _registry = crate::store::ai_registry::lock()?;
        let target = target.trim();
        let bindings = load_import_bindings(options)?;
        let binding = bindings
            .clients
            .get(target)
            .cloned()
            .ok_or_else(|| format!("客户端 {target} 尚未注册"))?;
        let desired = desired_state_for_binding(options, target, &binding);
        if let Some(expected) = expected_revision.filter(|value| !value.trim().is_empty()) {
            if expected != desired.desired_revision {
                return Err("同步计划已过期，请重新读取客户端状态后再同步".into());
            }
        }
        // 漂移拦截排在 `blocked` 之前：文件已不是我们的，先说清楚这一点，比先报
        // 「聚合入口不可用」更能让用户找对方向。
        if desired.sync_state == SYNC_STATE_CONFLICT && !accept_drift {
            return Err(format!(
                "{}；已停止写入。请在界面上确认「覆盖外部修改」后重试。",
                desired.detail
            )
            .into());
        }
        if desired.sync_state == SYNC_STATE_BLOCKED {
            return Err(desired.detail.into());
        }
        let outcome = if binding.mode == BINDING_MODE_GATEWAY {
            if binding
                .gateway
                .as_ref()
                .is_some_and(|gateway| !gateway.profile_id.trim().is_empty())
            {
                sync_profile_binding(
                    options,
                    expected_user_id,
                    target,
                    &binding,
                    resolved_gateway_url.as_deref(),
                )
            } else {
                sync_legacy_gateway_binding(
                    options,
                    expected_user_id,
                    target,
                    &binding,
                    resolved_gateway_url.as_deref(),
                )
            }
        } else {
            import(
                options,
                expected_user_id,
                &AIProviderImportRequest {
                    target: target.to_string(),
                    service: if binding.service == "managed" {
                        String::new()
                    } else {
                        binding.service.clone()
                    },
                    replace: true,
                },
            )
        };
        let result = match outcome {
            Ok(result) => result,
            Err(error) => {
                mark_binding_sync_failure(options, target, &error.to_string());
                return Err(error);
            }
        };
        let mut bindings = load_import_bindings(options)?;
        let Some(binding) = bindings.clients.get_mut(target) else {
            return Err("同步后绑定簿记丢失".into());
        };
        // Harness registration already persists applied metadata in its rollback scope.
        // A second binding save would create an unprotected failure after commit.
        let already_recorded = target == crate::runtime::acp::deepseek_harness::TARGET
            && binding.mode != BINDING_MODE_GATEWAY;
        if !already_recorded {
            record_applied_fields(options, target, binding);
        }
        let desired = desired_state_for_binding(options, target, binding);
        if !already_recorded {
            mark_binding_applied(binding, &desired);
        }
        let desired_revision = desired.desired_revision;
        let applied_revision = binding.applied_revision.clone();
        let restart_required = desired.restart_required;
        if !already_recorded {
            save_import_bindings(options, &bindings)?;
        }
        Ok(AIProviderSyncResult {
            ok: true,
            target: target.to_string(),
            sync_state: SYNC_STATE_SYNCED.to_string(),
            desired_revision,
            applied_revision,
            model_count: result.model_count,
            model: result.model,
            config_path: result.config_path,
            backup_path: result.backup_path,
            restart_required,
            detail: "客户端配置已同步；客户端加载状态需另行验证".to_string(),
        })
    })
}

pub(crate) fn sync_all(options: &Options, expected_user_id: &str) -> AIProviderSyncAllResult {
    let registered = match refresh_all_binding_sync_states(options)
        .and_then(|_| load_import_bindings(options))
    {
        Ok(bindings) => bindings.clients,
        Err(error) => {
            return AIProviderSyncAllResult {
                ok: false,
                failed: vec![json!({"target": "binding_store", "error": error.to_string()})],
                ..Default::default()
            }
        }
    };
    let statuses = status(options).targets;
    let mut result = AIProviderSyncAllResult::default();
    for status in statuses {
        if !registered.contains_key(&status.target) || status.state != "imported" {
            continue;
        }
        if status.sync_state == SYNC_STATE_SYNCED {
            result.skipped.push(status.target);
            continue;
        }
        // `conflict` 是「被外部改过、等待用户确认」，批量同步不得替用户做这个
        // 决定，因此与 `blocked` 一样跳过，由用户逐个确认。
        if status.sync_state == SYNC_STATE_BLOCKED || status.sync_state == SYNC_STATE_CONFLICT {
            result.skipped.push(status.target);
            continue;
        }
        match sync_binding(
            options,
            expected_user_id,
            &status.target,
            Some(status.desired_revision.as_str()),
        ) {
            Ok(_) => result.synced.push(status.target),
            Err(error) => result.failed.push(json!({
                "target": status.target,
                "error": error.to_string(),
            })),
        }
    }
    result.ok = result.failed.is_empty();
    result
}

pub(crate) fn cancel(
    options: &Options,
    target: &str,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    client_transaction::run(&import_bindings_path(options), || {
        let _registry = crate::store::ai_registry::lock()?;
        if target.trim() == crate::runtime::acp::deepseek_harness::TARGET {
            return deepseek_harness::cancel_registration(options, None);
        }
        let adapter = adapter_for(target).ok_or_else(|| format!("不支持的 AI 客户端：{target}"))?;
        let bindings = load_import_bindings(options)?;
        let restore = bindings
            .clients
            .get(target.trim())
            .and_then(|binding| binding.restore.clone());
        let result = adapter.cancel(options, restore.as_ref())?;
        // 取消后客户端已回到用户原始配置：托管字段快照随之失效，留着会在下次重新
        // 注册前造成一个假 conflict。
        let mut bindings = load_import_bindings(options)?;
        bindings.clients.remove(target.trim());
        save_import_bindings(options, &bindings)?;
        Ok(result)
    })
}

/// 解析服务源对应的 AI 凭据。
///
/// `service` 为 `managed`（默认）时走 HiMind Dashboard 分发；
/// 为 `custom:<id>` 时从本机自定义服务读取（API Key 经 DPAPI 解密）。
pub(crate) fn custom_service_model_metadata(
    service_id: &str,
) -> Result<BTreeMap<String, crate::api::ai::AIModelMetadata>, Box<dyn Error>> {
    let credential = resolve_credential(
        &Options::from_env(),
        "",
        "himind-runtime",
        &format!("custom:{service_id}"),
    )?;
    let mut metadata = credential.model_metadata;
    if let Some(service) = crate::store::ai_services::list()?
        .into_iter()
        .find(|service| service.id == service_id)
    {
        let path = image_observations_path();
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(observations) = serde_json::from_slice::<BTreeMap<String, Value>>(&bytes) {
                for model in std::iter::once(&service.model).chain(service.models.iter()) {
                    if observations
                        .get(&image_observation_key(&service, model))
                        .is_some()
                    {
                        let entry = metadata.entry(model.clone()).or_default();
                        if !entry.supports_image() {
                            entry.input_modalities.push("image".into());
                        }
                    }
                }
            }
        }
    }
    Ok(metadata)
}

fn image_observations_path() -> PathBuf {
    crate::store::paths::agent_home().join("data/model-image-observations.json")
}

fn image_observation_key(
    service: &crate::store::ai_services::CustomAIService,
    model: &str,
) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(
            format!(
                "{}\n{}\n{}\n{}\n{}",
                service.id,
                service.base_url,
                service.protocol.as_str(),
                service.updated_at,
                model
            )
            .as_bytes()
        )
    )
}

/// Only a successful image request records this fact. It is scoped to the
/// service configuration and model, so it cannot enable every GPT alias or
/// survive an unrelated provider configuration change.
pub(crate) fn record_image_input_observed(
    service: &crate::store::ai_services::CustomAIService,
    model: &str,
) -> Result<(), Box<dyn Error>> {
    let path = image_observations_path();
    let _lock = crate::store::atomic_file::lock(&path)?;
    let mut observations: BTreeMap<String, Value> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    observations.insert(
        image_observation_key(service, model),
        json!({"service_id":service.id,
        "model":model,"input":"image","source":"successful_image_request",
        "observed_at":chrono::Utc::now().to_rfc3339()}),
    );
    crate::store::atomic_file::atomic_write(&path, &serde_json::to_vec_pretty(&observations)?)?;
    Ok(())
}

fn resolve_credential(
    options: &Options,
    expected_user_id: &str,
    client_id: &str,
    service: &str,
) -> Result<AIClientCredential, Box<dyn Error>> {
    let service = service.trim();
    // 网关模式下，写进客户端的是「网关地址 + 本机令牌」；真实凭据留在 Agent。
    if let Some(credential) = gateway_override_for(service) {
        return Ok(credential);
    }
    let mut credential = if service.is_empty() || service == "managed" {
        if !crate::app::control_plane_provider::available(options) {
            return Err(
                "HiMind 分发服务需要先对接 AI 工作台；未对接时请从本机自定义模型服务导入".into(),
            );
        }
        fetch_client_credential(options, expected_user_id, client_id)?
    } else {
        let custom_id = service
            .strip_prefix("custom:")
            .ok_or_else(|| format!("不支持的服务源：{service}，应为 managed 或 custom:<id>"))?;
        let (custom, api_key) = crate::store::ai_services::load_secret(custom_id)?;
        let access = crate::api::ai::AIUserCredential {
            active_entitlement_id: String::new(),
            active_personal_connection_id: String::new(),
            status: "active".to_string(),
            created_at: custom.created_at.clone(),
            updated_at: custom.updated_at.clone(),
            rotated_at: String::new(),
            base_url: custom.base_url.clone(),
            model: custom.model.clone(),
            models: custom.models.clone(),
            protocol: custom.protocol.as_str().to_string(),
            model_metadata: BTreeMap::new(),
        };
        let credential = AIClientCredential {
            access,
            api_key,
            model_metadata: BTreeMap::new(),
        };
        // 一个服务可以声明多族端点：按当前客户端挑它讲得通的那一条，
        // 而不是把服务的「主协议」硬塞给所有客户端。
        match client_id
            .strip_suffix("-import")
            .and_then(required_protocol_family)
        {
            Some(family) => rebase_credential_to_family(&credential, &custom, family),
            None => credential,
        }
    };
    attach_model_metadata(&mut credential);
    Ok(credential)
}

/// 注册不同客户端时共用的模型能力事实。
///
/// 模型的上下文窗口和输入模态属于模型本身，不属于某个客户端。注册器一旦按
/// 供应商写死（例如所有模型都写 1,048,576、只允许文本），客户端就会把可用的
/// 图片入口和真实的上下文预算一起丢掉。这里优先读供应商 `/v1/models`，读不到
/// 时只对明确已知的 HiMind 模型做保守兜底；未知模型不伪造窗口，交给客户端缺省。
fn fill_known_model_metadata(
    models: &[String],
    metadata: &mut BTreeMap<String, crate::api::ai::AIModelMetadata>,
) {
    for model in models {
        let entry = metadata.entry(model.clone()).or_default();
        crate::api::ai::merge_known_model_metadata(model, entry);
        *entry = crate::api::ai::normalize_model_reasoning_metadata(entry.clone());
    }
}

fn attach_model_metadata(credential: &mut AIClientCredential) {
    // Dashboard/AI Control metadata is the authoritative, versioned model
    // contract. Live provider discovery only fills fields the control plane did
    // not know, and the built-in fallback only fills what neither supplied.
    let mut metadata = credential.access.model_metadata.clone();
    for (model, discovered) in fetch_provider_model_metadata(credential) {
        let entry = metadata.entry(model).or_default();
        if entry.context_window.is_none() {
            entry.context_window = discovered.context_window;
        }
        if entry.max_output_tokens.is_none() {
            entry.max_output_tokens = discovered.max_output_tokens;
        }
        if entry.input_modalities.is_empty() {
            entry.input_modalities = discovered.input_modalities;
        }
        if entry.reasoning_efforts.is_empty() {
            entry.reasoning_efforts = discovered.reasoning_efforts;
        }
        if entry.default_reasoning_effort.trim().is_empty() {
            entry.default_reasoning_effort = discovered.default_reasoning_effort;
        }
    }
    let mut declared = credential.access.models.clone();
    let default_model = credential.access.model.trim();
    if !default_model.is_empty() {
        declared.push(default_model.to_string());
    }
    for model in declared {
        let model = model.trim();
        if model.is_empty() {
            continue;
        }
        let entry = metadata.entry(model.to_string()).or_default();
        crate::api::ai::merge_known_model_metadata(model, entry);
        *entry = crate::api::ai::normalize_model_reasoning_metadata(entry.clone());
    }
    credential.model_metadata = metadata;
}

fn credential_model_metadata<'a>(
    credential: &'a AIClientCredential,
    model: &str,
) -> Option<&'a crate::api::ai::AIModelMetadata> {
    credential.model_metadata.get(model).or_else(|| {
        credential
            .model_metadata
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(model))
            .map(|(_, value)| value)
    })
}

fn model_metadata_or_known(
    credential: &AIClientCredential,
    model: &str,
) -> crate::api::ai::AIModelMetadata {
    let mut metadata = credential_model_metadata(credential, model)
        .cloned()
        .unwrap_or_default();
    crate::api::ai::merge_known_model_metadata(model, &mut metadata);
    metadata
}

#[cfg(not(test))]
fn fetch_provider_model_metadata(
    credential: &AIClientCredential,
) -> BTreeMap<String, crate::api::ai::AIModelMetadata> {
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
    else {
        return BTreeMap::new();
    };
    let anthropic = credential.access.protocol.trim() == "anthropic";
    let Ok(url) = (|| -> Result<String, Box<dyn Error>> {
        if anthropic {
            let root = anthropic_base_url(&credential.access.base_url)?;
            Ok(format!("{root}/v1/models"))
        } else {
            let base = normalized_base_url(&credential.access.base_url)?;
            Ok(format!("{base}/models"))
        }
    })() else {
        return BTreeMap::new();
    };
    let mut request = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json");
    request = if anthropic {
        request
            .header("x-api-key", credential.api_key.as_str())
            .header("anthropic-version", "2023-06-01")
    } else {
        request.bearer_auth(credential.api_key.as_str())
    };
    let Ok(response) = request.send() else {
        return BTreeMap::new();
    };
    if !response.status().is_success() {
        return BTreeMap::new();
    }
    let Ok(payload) = response.json::<Value>() else {
        return BTreeMap::new();
    };
    parse_provider_model_metadata(&payload)
}

#[cfg(test)]
fn fetch_provider_model_metadata(
    _credential: &AIClientCredential,
) -> BTreeMap<String, crate::api::ai::AIModelMetadata> {
    BTreeMap::new()
}

fn parse_provider_model_metadata(
    payload: &Value,
) -> BTreeMap<String, crate::api::ai::AIModelMetadata> {
    let items = payload
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| payload.get("models").and_then(Value::as_array))
        .or_else(|| payload.as_array());
    let mut result = BTreeMap::new();
    let Some(items) = items else {
        return result;
    };
    for item in items {
        let Some(id) = ["id", "model", "slug", "model_name"]
            .iter()
            .find_map(|key| item.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let metadata =
            crate::api::ai::normalize_model_reasoning_metadata(crate::api::ai::AIModelMetadata {
                context_window: parse_model_context_window(item),
                max_output_tokens: parse_model_output_tokens(item),
                input_modalities: parse_model_input_modalities(item),
                reasoning_efforts: parse_model_reasoning_efforts(item),
                default_reasoning_effort: parse_model_default_reasoning_effort(item),
            });
        result.insert(id.to_string(), metadata);
    }
    result
}

fn reasoning_values(value: &Value) -> Vec<String> {
    if let Some(text) = value.as_str() {
        return vec![text.to_string()];
    }
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for item in items {
        if let Some(text) = item.as_str() {
            result.push(text.to_string());
            continue;
        }
        for key in ["effort", "id", "name", "reasoning_effort"] {
            if let Some(text) = item.get(key).and_then(Value::as_str) {
                result.push(text.to_string());
                break;
            }
        }
    }
    result
}

fn parse_model_reasoning_efforts(item: &Value) -> Vec<String> {
    let mut result = Vec::new();
    for container in [Some(item), item.get("capabilities"), item.get("reasoning")]
        .into_iter()
        .flatten()
    {
        for key in [
            "reasoning_efforts",
            "reasoningEfforts",
            "reasoning_effort",
            "reasoningEffort",
            "supported_reasoning_levels",
            "supportedReasoningLevels",
        ] {
            if let Some(value) = container.get(key) {
                result.extend(reasoning_values(value));
            }
        }
        if let Some(value) = container.get("efforts") {
            result.extend(reasoning_values(value));
        }
    }
    crate::api::ai::normalize_reasoning_efforts(&result)
}

fn parse_model_default_reasoning_effort(item: &Value) -> String {
    for container in [Some(item), item.get("capabilities"), item.get("reasoning")]
        .into_iter()
        .flatten()
    {
        for key in [
            "default_reasoning_effort",
            "defaultReasoningEffort",
            "default_reasoning_level",
            "defaultReasoningLevel",
        ] {
            if let Some(value) = container.get(key).and_then(Value::as_str) {
                return value.trim().to_ascii_lowercase();
            }
        }
        if let Some(value) = container.get("effort").and_then(Value::as_str) {
            return value.trim().to_ascii_lowercase();
        }
    }
    String::new()
}

fn model_number(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    if let Some(number) = value.as_u64() {
        return (number > 0).then_some(number);
    }
    if let Some(number) = value.as_i64() {
        return (number > 0).then_some(number as u64);
    }
    if let Some(number) = value.as_f64() {
        return (number.is_finite() && number > 0.0).then_some(number as u64);
    }
    value
        .as_str()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .filter(|number| *number > 0)
}

fn first_model_number(item: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| model_number(item.get(*key)))
}

fn parse_model_context_window(item: &Value) -> Option<u64> {
    if let Some(value) = first_model_number(
        item,
        &[
            "context_window",
            "max_context_window",
            "context_length",
            "max_input_tokens",
            "input_token_limit",
            "contextWindow",
        ],
    ) {
        return Some(value);
    }
    if let Some(limit) = item.get("limit") {
        if let Some(value) = model_number(limit.get("context")) {
            return Some(value);
        }
    }
    if let Some(metadata) = item.get("metadata") {
        if let Some(value) = first_model_number(
            metadata,
            &["context_window", "max_context_window", "max_input_tokens"],
        ) {
            return Some(value);
        }
    }
    if let Some(sizes) = item.get("contextSize").and_then(Value::as_array) {
        if let Some(max) = sizes
            .iter()
            .filter_map(|value| model_number(Some(value)))
            .max()
        {
            return Some(max);
        }
    }
    if item.get("supports_1m").and_then(Value::as_bool) == Some(true) {
        return Some(1_000_000);
    }
    None
}

fn parse_model_output_tokens(item: &Value) -> Option<u64> {
    first_model_number(
        item,
        &[
            "max_output_tokens",
            "max_completion_tokens",
            "output_token_limit",
        ],
    )
    .or_else(|| {
        item.get("limit")
            .and_then(|limit| model_number(limit.get("output")))
    })
}

fn parse_model_input_modalities(item: &Value) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    for path in [
        &["input_modalities"][..],
        &["architecture", "input_modalities"][..],
        &["modalities", "input"][..],
    ] {
        let mut current = item;
        let mut found = true;
        for segment in path {
            let Some(next) = current.get(*segment) else {
                found = false;
                break;
            };
            current = next;
        }
        if found {
            if let Some(array) = current.as_array() {
                for value in array {
                    if let Some(value) = value.as_str() {
                        values.push(value.to_string());
                    }
                }
            }
        }
    }
    if let Some(capabilities) = item.get("capabilities") {
        match capabilities {
            Value::Array(items) => {
                for value in items {
                    if let Some(value) = value.as_str() {
                        values.push(value.to_string());
                    }
                }
            }
            Value::Object(object) => {
                for (key, value) in object {
                    if value.as_bool() == Some(true)
                        && matches!(
                            key.to_ascii_lowercase().as_str(),
                            "imageinput" | "image_input" | "vision" | "supports_vision"
                        )
                    {
                        values.push("image".to_string());
                    }
                }
            }
            _ => {}
        }
    }
    for key in [
        "supports_vision",
        "supports_image_input",
        "image_input",
        "vision",
    ] {
        if item.get(key).and_then(Value::as_bool) == Some(true) {
            values.push("image".to_string());
        }
    }
    normalize_input_modalities(&values)
}

fn normalize_input_modalities(values: &[String]) -> Vec<String> {
    let mut text = false;
    let mut image = false;
    let mut audio = false;
    for value in values {
        match value.trim().to_ascii_lowercase().as_str() {
            "text" => text = true,
            "image" | "vision" | "image_input" | "image.input" | "supports_vision" => image = true,
            "audio" => audio = true,
            _ => {}
        }
    }
    if image || audio || text {
        let mut result = vec!["text".to_string()];
        if image {
            result.push("image".to_string());
        }
        if audio {
            result.push("audio".to_string());
        }
        result
    } else {
        Vec::new()
    }
}

/// ADR 0118：解析服务源当前的修订号，供工作台判断客户端持有的凭据是否已过期。
///
/// `managed` 取 Dashboard `/api/integrations/ai/access` 的 `updated_at|rotated_at|model_metadata_digest`
/// （与工作台 `activeServiceRevision` 同源）；`custom:<id>` 取本机服务的 `updated_at`。
/// 任一步失败都返回空串——空修订号等于退回「不参与对账」的旧行为，绝不把读取失败
/// 误判成不同步。
fn resolve_service_revision(options: &Options, expected_user_id: &str, service: &str) -> String {
    let service = service.trim();
    if service.is_empty() || service == "managed" {
        return fetch_managed_service_revision(options, expected_user_id).unwrap_or_default();
    }
    let Some(custom_id) = service.strip_prefix("custom:") else {
        return String::new();
    };
    crate::store::ai_services::load_secret(custom_id)
        .map(|(custom, api_key)| {
            projection_digest(&json!({
                "service_id": custom.id,
                // 端点列表进入修订号：给服务补一条 anthropic 端点后，原先
                // 因此失败或走网关的绑定必须被判定为「需要同步」。
                "endpoints": custom
                    .endpoints
                    .iter()
                    .map(|endpoint| json!({
                        "protocol": endpoint.protocol.as_str(),
                        "base_url": endpoint.base_url,
                    }))
                    .collect::<Vec<_>>(),
                "base_url": custom.base_url,
                "protocol": custom.protocol.as_str(),
                "model": custom.model,
                "models": custom.models,
                "updated_at": custom.updated_at,
                "credential": projection_digest(&json!({ "api_key": api_key })),
            }))
        })
        .unwrap_or_default()
}

fn import_vscode(
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let vscode_cli = locate_vscode_cli().ok_or("未检测到 VS Code，请先安装后重试")?;
    ensure_supported_vscode_version(&vscode_cli)?;
    let credential = resolve_credential(options, expected_user_id, "vscode-import", service)?;
    ensure_openai_compatible(&credential, "VS Code 扩展")?;
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    let code = create_vscode_enrollment(
        credential,
        preferred.clone(),
        models.clone(),
        vscode_import_status_path(options)
            .to_string_lossy()
            .to_string(),
    )?;
    let enrollment_url = build_vscode_enrollment_url(options.local_port, &code)?;
    let handoff = write_vscode_enrollment_handoff(options, &code)?;
    client_transaction::after_commit("vscode", move || {
        // Installation and the optional product allowlist are external setup
        // effects too. A failed root transaction must never start them.
        let vscode_cli = ensure_vscode_extension()?;
        handoff.publish()?;
        launch_vscode(&vscode_cli, &enrollment_url)
    })?;
    Ok(AIProviderImportResult {
        ok: true,
        target: "vscode".to_string(),
        status: "authorization_opened".to_string(),
        model_count: models.len(),
        model: preferred,
        config_path: String::new(),
        backup_path: String::new(),
        client_detected: true,
        ..Default::default()
    })
}

struct PreparedVSCodeHandoff {
    path: PathBuf,
    staging: PathBuf,
    bytes: Vec<u8>,
    code: String,
}

impl PreparedVSCodeHandoff {
    fn publish(self) -> Result<(), Box<dyn Error>> {
        let _registry = crate::store::ai_registry::lock()?;
        if fs::read(&self.staging).map_err(|_| "vscode_handoff_staging_unavailable")? != self.bytes
        {
            return Err("vscode_handoff_staging_changed".into());
        }
        let mut enrollments = VSCODE_ENROLLMENTS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .map_err(|_| "vscode_enrollment_unavailable")?;
        let status_path = enrollments
            .get(&self.code)
            .ok_or("vscode_enrollment_expired")?
            .credential
            .import_status_path
            .clone();
        enrollments.retain(|code, pending| {
            code == &self.code || pending.credential.import_status_path != status_path
        });
        enrollments
            .get_mut(&self.code)
            .ok_or("vscode_enrollment_expired")?
            .ready = true;
        drop(enrollments);
        crate::store::atomic_file::write_without_backup(&self.path, &self.bytes)?;
        // Once published the extension may claim it immediately. That external
        // effect is intentionally never part of file compensation.
        fs::remove_file(&self.staging)?;
        Ok(())
    }
}

fn write_vscode_enrollment_handoff(
    options: &Options,
    code: &str,
) -> Result<PreparedVSCodeHandoff, Box<dyn Error>> {
    if !client_transaction::is_active() {
        return Err("client_transaction_scope_required".into());
    }
    let directory = options
        .state_path
        .parent()
        .ok_or("HiMind Agent state directory is unavailable")?;
    fs::create_dir_all(directory)?;
    let path = directory.join(VSCODE_ENROLLMENT_HANDOFF_FILE);
    let staging = directory.join("vscode-enrollment-prepared.json");
    let handoff = VSCodeEnrollmentHandoff {
        port: options.local_port,
        code,
        expires_at: unix_now_seconds().saturating_add(VSCODE_ENROLLMENT_TTL_SECONDS),
    };
    let bytes = serde_json::to_vec(&handoff)?;
    client_transaction::record(&staging, Some(&bytes))?;
    crate::store::atomic_file::write_without_backup(&staging, &bytes)?;
    #[cfg(test)]
    crate::store::atomic_file::interruption_point("vscode_handoff_staged");
    Ok(PreparedVSCodeHandoff {
        path,
        staging,
        bytes,
        code: code.to_string(),
    })
}

fn create_vscode_enrollment(
    credential: AIClientCredential,
    preferred: String,
    models: Vec<String>,
    import_status_path: String,
) -> Result<String, Box<dyn Error>> {
    let code: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(48)
        .map(char::from)
        .collect();
    let now = unix_now_seconds();
    let pending = PendingVSCodeEnrollment {
        ready: !client_transaction::is_active(),
        credential: VSCodeEnrollmentCredential {
            base_url: normalized_base_url(&credential.access.base_url)?,
            api_key: credential.api_key,
            model: preferred,
            models,
            expires_at: now.saturating_add(VSCODE_ENROLLMENT_TTL_SECONDS),
            import_status_path,
        },
    };
    let enrollments = VSCODE_ENROLLMENTS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut enrollments = enrollments
        .lock()
        .map_err(|_| "VS Code 授权状态暂时不可用")?;
    enrollments.retain(|_, item| item.credential.expires_at > now);
    enrollments.insert(code.clone(), pending);
    Ok(code)
}

pub(crate) fn consume_vscode_enrollment(
    code: &str,
) -> Result<VSCodeEnrollmentCredential, Box<dyn Error>> {
    if code.len() < 32
        || !code
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
    {
        return Err("VS Code 授权码无效".into());
    }
    let enrollments = VSCODE_ENROLLMENTS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut enrollments = enrollments
        .lock()
        .map_err(|_| "VS Code 授权状态暂时不可用")?;
    if enrollments.get(code).is_some_and(|pending| !pending.ready) {
        return Err("VS Code 授权尚未提交，请稍后重试".into());
    }
    let pending = enrollments
        .remove(code)
        .ok_or("VS Code 授权码无效或已使用")?;
    if pending.credential.expires_at <= unix_now_seconds() {
        return Err("VS Code 授权码已过期，请从 Dashboard 重新导入".into());
    }
    Ok(pending.credential)
}

fn build_vscode_enrollment_url(port: u16, code: &str) -> Result<String, Box<dyn Error>> {
    if code.len() < 32
        || !code
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
    {
        return Err("VS Code enrollment code is invalid".into());
    }
    Ok(Url::parse(&format!("vscode://himind.himind-ai/enroll/{port}/{code}"))?.into())
}

fn import_cc_switch(
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let path = cc_switch_database_path();
    let client_detected =
        cc_switch_protocol_registered() || running_cc_switch_executable().is_some();
    if !path.is_file() {
        return Err(if client_detected {
            "CC Switch 尚未初始化数据库，请先打开一次 CC Switch 再导入".into()
        } else {
            "未检测到 CC Switch，请先安装并启动一次 CC Switch".into()
        });
    }
    let credential = resolve_credential(options, expected_user_id, "cc-switch-import", service)?;
    ensure_openai_compatible(&credential, "CC Switch")?;
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    let website = Url::parse(&credential.access.base_url)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_default();
    let backup = write_cc_switch_provider_with(&path, &website, |connection| {
        let existing = read_cc_switch_settings_from(connection)?;
        build_cc_switch_provider_settings(&credential, &models, &preferred, existing.as_ref())
    })?;
    Ok(AIProviderImportResult {
        ok: true,
        target: "cc-switch".to_string(),
        status: "configured".to_string(),
        model_count: models.len(),
        model: preferred,
        config_path: path.to_string_lossy().to_string(),
        backup_path: backup.to_string_lossy().to_string(),
        client_detected,
        ..Default::default()
    })
}

fn codex_config_path() -> PathBuf {
    let home = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(user_home);
    if env::var_os("CODEX_HOME").is_none() {
        home.join(".codex")
    } else {
        home
    }
}

fn codex_himind_models_path() -> PathBuf {
    codex_config_path().join(CODEX_HIMIND_MODELS_FILE)
}

/// Codex 内置模型目录已收录的官方模型族。
///
/// `model_catalog_json` 是**整体替换**语义：一旦写入，Codex 只认目录里的模型，内置
/// 定义对所有同名 slug 让位。用自建模板覆盖官方 slug 会连带丢掉内置能力元数据 ——
/// 图像输入（Computer Use / Browser 需要截图）、`tool_mode: "code_mode_only"`、
/// `node_repl_*`、`web_search_tool_type`，以及 medium/xhigh/ultra 推理档位与思考
/// 摘要。因此官方 slug 必须交给 Codex 内置目录，绝不写进自建目录。
///
/// 这正是 cc-switch 的做法：面向官方模型的供应商（云渡）不生成目录，只有自定义
/// 模型的供应商（DeepSeek 等）才生成，从而避免遮蔽内置定义。
fn is_codex_native_model(model: &str) -> bool {
    let slug = model.trim();
    // 带命名空间的别名（聚合入口默认 `<service_id>/<upstream_model>`）是按字面量
    // 对外暴露的新 slug，不是内置模型族：服务 ID 叫 `gpt-yundu` 时，别名
    // `gpt-yundu/gpt-6.1-sol` 仍会被 Codex 当作未知模型，漏掉它就会在 picker 里消失。
    if slug.contains('/') {
        return false;
    }
    if slug.starts_with("gpt-") || slug.starts_with("codex-") {
        return true;
    }
    // o 系列（o1/o3/o4 及 -mini/-pro 变体）。
    let bytes = slug.as_bytes();
    bytes.len() > 1 && bytes[0] == b'o' && bytes[1].is_ascii_digit()
}

/// 需要自建目录条目的模型 = Codex 内置目录不认识的第三方模型。
///
/// 返回空表示整份目录都不必生成（沿用 Codex 内置目录，官方能力保持完整）。
fn codex_catalog_models(models: &[String]) -> Vec<String> {
    models
        .iter()
        .filter(|model| !is_codex_native_model(model))
        .cloned()
        .collect()
}

// Codex 直连只接管必要字段：provider 端点、默认模型、登录方式，以及**按需**生成的
// 模型目录。官方模型沿用 Codex 内置目录（对齐 cc-switch），只有第三方模型才写
// model_catalog_json；key 按官方做法明文写入 experimental_bearer_token（仅本机 config.toml）。
fn import_codex(
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let config_path = codex_config_path();
    let models_path = codex_himind_models_path();
    let client_detected = config_path.join("config.toml").is_file()
        || config_path.join(CODEX_HIMIND_MODELS_FILE).is_file();
    let credential = resolve_credential(options, expected_user_id, "codex-import", service)?;
    ensure_openai_compatible(&credential, "Codex")?;
    // Codex 0.150 起 `wire_api = "chat"` 已不再被接受；直接分发 chat 类服务
    // 会写出一个 CLI 拒绝加载的 config.toml，必须在写入前拦住。
    if openai_protocol_is_chat(&credential) {
        return Err(
            "Codex 只接受 Responses 协议的服务，当前服务声明的是 chat 协议；\
             请把该服务的 OpenAI 兼容端点改成 openai-responses，或改用 Responses 类服务"
                .into(),
        );
    }
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    // 只为 Codex 不认识的模型生成目录；官方模型沿用内置定义（见 is_codex_native_model）。
    let catalog_models = codex_catalog_models(&models);
    let catalog = if catalog_models.is_empty() {
        None
    } else {
        Some(build_codex_models_json(
            &catalog_models,
            &credential.model_metadata,
        )?)
    };
    // 写了目录就整体替换，默认模型必须落在目录内。
    let default_model =
        if catalog.is_none() || catalog_models.iter().any(|model| model == &preferred) {
            preferred.clone()
        } else {
            catalog_models[0].clone()
        };
    let config_file = config_path.join("config.toml");
    let original_config = if config_file.is_file() {
        fs::read_to_string(&config_file)?
    } else {
        String::new()
    };
    let config = build_codex_config_toml(
        &original_config,
        &credential,
        catalog.as_ref().map(|_| models_path.as_path()),
        &default_model,
    )?;
    let catalog_backup = match &catalog {
        Some(catalog) => backup_and_write(&models_path, catalog.as_bytes())?,
        None => {
            // 切回官方模型目录时清掉旧的 HiMind 目录，避免留下误导状态。
            if models_path.is_file() {
                remove_client_file(&models_path)?;
            }
            None
        }
    };
    let config_backup = backup_and_write(&config_file, config.as_bytes())?;
    Ok(AIProviderImportResult {
        ok: true,
        target: "codex".to_string(),
        status: "configured".to_string(),
        model_count: models.len(),
        model: default_model,
        config_path: config_path
            .join("config.toml")
            .to_string_lossy()
            .to_string(),
        backup_path: config_backup
            .or(catalog_backup)
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
        client_detected,
        ..Default::default()
    })
}

// 生成 Codex 直连（wire_api="responses"）的模型目录。调用方必须先用
// `codex_catalog_models` 过滤掉 Codex 内置模型 —— 目录是整体替换语义，混入官方
// slug 会遮蔽内置能力定义。条目形状对齐 cc-switch 的
// `codex_native_responses_template.json`（其把 /responses 第三方网关归为
// NativeResponses 档，用的就是这份中性模板）：
//  * 每行必带 `base_instructions`（中性身份指令）。Codex 0.150 起目录解析器把
//    「base_instructions 或 model_messages.instructions_template 至少其一」视为必需，
//    整份目录缺指令会让解析直接失败、客户端拒绝启动；空串虽能解析，但模型会丢失
//    Codex 默认行为，故用 cc-switch 的中性原文。
//  * 必带 `experimental_supported_tools`（Codex 0.150 起为解析必需字段，空数组即可）
//    与 `supports_reasoning_summaries` / `supports_parallel_tool_calls`。
//  * 原生网关可能拒收 Codex 的 freeform `apply_patch`（type=="custom"）工具，故不声明
//    `apply_patch_tool_type` / `web_search_tool_type` / `model_messages`，编辑改由
//    `shell_type="shell_command"` 承担。这些结论与 cc-switch 完全一致。
fn codex_reasoning_description(effort: &str) -> &'static str {
    match effort {
        "none" => "Disable reasoning for the fastest responses",
        "minimal" => "Minimal reasoning for straightforward tasks",
        "low" => "Fast responses with lighter reasoning",
        "medium" => "Balances speed and reasoning depth for everyday tasks",
        "high" => "Greater reasoning depth for complex problems",
        "xhigh" => "Extra high reasoning depth for complex problems",
        "max" => "Maximum reasoning depth for the hardest problems",
        "ultra" => "Maximum reasoning with automatic task delegation",
        _ => "Model-declared reasoning depth",
    }
}

fn codex_reasoning_contract(
    metadata: Option<&crate::api::ai::AIModelMetadata>,
) -> (Vec<String>, String) {
    let fallback = vec!["low".to_string(), "high".to_string()];
    let mut efforts = metadata
        .map(|value| &value.reasoning_efforts)
        .filter(|value| !value.is_empty())
        .cloned()
        .unwrap_or(fallback);
    efforts = crate::api::ai::normalize_reasoning_efforts(&efforts);
    // 只保留 Codex 目录解析器**认识的**档位。
    //
    // 这里曾经把 `max` / `ultra` 一并放行，理由是「服务目录可能声明了更新的档位」。
    // 但 Codex 对 `supported_reasoning_levels[].effort` 是严格枚举：0.150.1 只接受
    // none/minimal/low/medium/high/xhigh，遇到 `max` 会整份目录解析失败、客户端起不来
    // （表现为 `unknown variant max`）。一个档位换来整份目录不可用，代价完全不对等。
    //
    // 上游若声明了更高的档位，降级到 `xhigh` 表达「最高推理」，而不是让目录失效。
    efforts.retain(|effort| {
        matches!(
            effort.as_str(),
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
        )
    });
    if efforts.is_empty() {
        efforts = vec!["low".to_string(), "high".to_string()];
    }
    let requested = metadata
        .map(|value| value.default_reasoning_effort.as_str())
        .unwrap_or("");
    let default = crate::api::ai::choose_default_reasoning_effort(&efforts, requested);
    (efforts, default)
}

fn build_codex_models_json(
    models: &[String],
    metadata: &BTreeMap<String, crate::api::ai::AIModelMetadata>,
) -> Result<String, Box<dyn Error>> {
    let mut catalog = Vec::new();
    for (index, model) in models.iter().enumerate() {
        let display = model
            .split('-')
            .map(capitalize)
            .collect::<Vec<_>>()
            .join(" ");
        let model_metadata = metadata.get(model).or_else(|| {
            metadata
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(model))
                .map(|(_, value)| value)
        });
        let image_input = model_metadata.is_some_and(|value| value.supports_image());
        let (reasoning_levels, default_reasoning_level) = codex_reasoning_contract(model_metadata);
        let supported_reasoning_levels = reasoning_levels
            .iter()
            .map(|effort| {
                json!({
                    "effort": effort,
                    "description": codex_reasoning_description(effort),
                })
            })
            .collect::<Vec<_>>();
        let mut entry = json!({
            "slug": model,
            "display_name": display,
            "description": "HiMind 网关模型",
            "base_instructions": CODEX_NATIVE_BASE_INSTRUCTIONS,
            "default_reasoning_level": default_reasoning_level,
            "supported_reasoning_levels": supported_reasoning_levels,
            "shell_type": "shell_command",
            "visibility": "list",
            "supported_in_api": true,
            "priority": (index + 1) as i64,
            "supports_reasoning_summaries": true,
            "default_reasoning_summary": "none",
            "support_verbosity": false,
            "truncation_policy": {"mode": "bytes", "limit": 10000},
            "supports_parallel_tool_calls": false,
            "supports_image_detail_original": image_input,
            "effective_context_window_percent": 95,
            // Codex 0.150 的目录解析器要求该字段存在（空数组即可）。
            "experimental_supported_tools": [],
            // Codex 按 input_modalities 决定能否附加图片：只有 "text" 时输入框
            // 会直接拒绝图片，网关模型普遍支持识图，故声明 text+image。
            "input_modalities": ["text", "image"],
            "supports_search_tool": false
        });
        // 上下文窗口是可选字段。供应商没有声明时宁可不写，让 Codex 使用自己的
        // 保守缺省，也不要像旧实现那样把所有模型统一伪装成 1,048,576。
        if let Some(context_window) = model_metadata.and_then(|value| value.context_window) {
            entry["context_window"] = json!(context_window);
            entry["max_context_window"] = json!(context_window);
        }
        catalog.push(entry);
    }
    Ok(serde_json::to_string_pretty(&json!({ "models": catalog }))?)
}

fn capitalize(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

// config.toml 保留式合并：只接管 Codex 直连必需字段、可选的模型目录与
// [model_providers.himind]，mcp_servers、notify、marketplaces、plugins、[projects]
// 等用户配置原样保留。
//
// `model_reasoning_effort` 只在缺失时补默认值：用户（或 cc-switch，如云渡的 xhigh）
// 已选好的档位必须保留，不能被固定值改写。
// `catalog_path` 为 None 表示沿用 Codex 内置模型目录，此时要移除自建目录引用。
fn codex_default_reasoning_effort(credential: &AIClientCredential, model: &str) -> String {
    credential
        .model_metadata
        .get(model)
        .map(|metadata| metadata.default_reasoning_effort.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            credential
                .model_metadata
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(model))
                .map(|(_, metadata)| metadata.default_reasoning_effort.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "high".to_string())
}

/// 清掉旧版 HiMind 写入的登录方式键。
///
/// `preferred_auth_method` 在 Codex 0.171 已不被识别；`forced_login_method = "api"`
/// 会在本机已有 ChatGPT 凭据时让 CLI 直接登出并删除 `auth.json`。导入不再写这两个
/// 键，同时对旧版本留下的同一组值做一次清理；用户自己选的其他登录方式保持原样。
fn strip_codex_legacy_login_fields(document: &mut DocumentMut) {
    if document.get("preferred_auth_method").and_then(Item::as_str) == Some("apikey") {
        document.remove("preferred_auth_method");
    }
    if document.get("forced_login_method").and_then(Item::as_str) == Some("api") {
        document.remove("forced_login_method");
    }
}

fn build_codex_config_toml(
    original: &str,
    credential: &AIClientCredential,
    catalog_path: Option<&Path>,
    model: &str,
) -> Result<String, Box<dyn Error>> {
    let endpoint = normalized_base_url(&credential.access.base_url)?;
    let mut document = original
        .parse::<DocumentMut>()
        .map_err(|error| format!("Codex config.toml 格式无效：{error}"))?;
    document["model"] = value(model);
    document["model_provider"] = value(CODEX_PROVIDER_ID);
    strip_codex_legacy_login_fields(&mut document);
    if document.get("model_reasoning_effort").is_none() {
        document["model_reasoning_effort"] =
            value(codex_default_reasoning_effort(credential, model).as_str());
    }
    match catalog_path {
        Some(path) => {
            let catalog_value = path.to_string_lossy().replace('\\', "/");
            document["model_catalog_json"] = value(catalog_value.as_str());
        }
        None => {
            document.remove("model_catalog_json");
        }
    }
    let providers = document
        .as_table_mut()
        .entry("model_providers")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .ok_or("既有 config.toml 的 model_providers 不是表")?;
    let provider = providers
        .entry(CODEX_PROVIDER_ID)
        .or_insert(Item::Table(Table::new()))
        .as_table_mut()
        .ok_or("既有 config.toml 的 model_providers.himind 不是表")?;
    provider["name"] = value(MANAGED_VENDOR);
    provider["base_url"] = value(endpoint.as_str());
    provider["wire_api"] = value(openai_wire_api(credential));
    provider["experimental_bearer_token"] = value(credential.api_key.as_str());
    Ok(document.to_string())
}

/// Codex 托管字段的**期望值**——与 [`build_codex_config_toml`] 写入的是同一组键。
///
/// 声明清单本身不读文件：它描述「如果现在导入，我会写成什么样」。漂移比对的
/// 另一侧由 [`codex_current_managed_fields`] 从磁盘读，两边同构。
///
/// 凭据用 [`secret_placeholder`]：本函数不接触真实 Key，只声明「这里应有一枚」。
fn codex_managed_fields() -> Option<ManagedFields> {
    let config_file = codex_config_path().join("config.toml");
    let text = fs::read_to_string(&config_file).ok()?;
    let document = text.parse::<DocumentMut>().ok()?;
    // 期望态取自当前文件里我们已写入的值：模型目录路径与默认模型会随导入变化，
    // 「我写了什么」应来自写入结果，而不是凭空重建一份可能与实际不符的期望。
    Some(codex_managed_fields_from_document(&document))
}

fn codex_managed_fields_from_document(document: &DocumentMut) -> ManagedFields {
    let mut fields = ManagedFields::default().with_segment("model_providers.himind");
    for key in ["model", "model_provider", "model_catalog_json"] {
        if let Some(value) = document.get(key).and_then(toml_scalar_text) {
            fields = fields.with_key(key, value);
        }
    }
    if let Some(provider) = document
        .get("model_providers")
        .and_then(Item::as_table)
        .and_then(|table| table.get(CODEX_PROVIDER_ID))
        .and_then(Item::as_table)
    {
        for key in ["name", "base_url", "wire_api"] {
            if let Some(value) = provider.get(key).and_then(toml_scalar_text) {
                fields = fields.with_key(format!("model_providers.himind.{key}"), value);
            }
        }
        // 令牌只记录「有/无」，不落任何可还原的形式。
        if provider.contains_key("experimental_bearer_token") {
            fields = fields.with_key(
                "model_providers.himind.experimental_bearer_token",
                secret_placeholder(),
            );
        }
    }
    fields
}

fn toml_scalar_text(item: &Item) -> Option<String> {
    item.as_str()
        .map(str::to_string)
        .or_else(|| item.as_integer().map(|value| value.to_string()))
        .or_else(|| item.as_bool().map(|value| value.to_string()))
}

fn codex_current_managed_fields() -> Result<Option<ManagedFields>, ManagedFieldsError> {
    let config_file = codex_config_path().join("config.toml");
    let text = match fs::read_to_string(&config_file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ManagedFieldsError::Unparseable(error.to_string())),
    };
    let document = text
        .parse::<DocumentMut>()
        .map_err(|error| ManagedFieldsError::Unparseable(error.to_string()))?;
    Ok(Some(codex_managed_fields_from_document(&document)))
}

fn codex_import_status(_options: &Options) -> AIProviderImportStatus {
    let config_path = codex_config_path();
    let config_file = config_path.join("config.toml");
    let models_path = codex_himind_models_path();
    let client_detected = config_file.is_file();
    let models = read_codex_managed_models(&config_file, &models_path)
        .ok()
        .unwrap_or_default();
    let imported = !models.is_empty() || codex_managed_provider_present(&config_file);
    let catalog_configured = codex_managed_catalog_configured(&config_file, &models_path);
    AIProviderImportStatus {
        target: "codex".to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported && models.is_empty() && catalog_configured {
            "检测到 Codex 已配置 HiMind 供应商，但缺少模型目录（himind-models.json）；重新导入可自动重建".to_string()
        } else if imported && models.is_empty() {
            "已配置 HiMind 供应商，沿用 Codex 内置模型目录；推理由所选服务提供".to_string()
        } else if imported {
            format!(
                "已写入 {} 个 HiMind 模型；重启 Codex 后可在 /model 选择",
                models.len()
            )
        } else if client_detected {
            "已检测到 Codex，尚未导入 HiMind AI".to_string()
        } else {
            "未检测到 Codex 配置目录，请先运行一次 Codex".to_string()
        },
        config_path: config_file.to_string_lossy().to_string(),
        models,
        synced_at: String::new(),
        service: String::new(),
        ..Default::default()
    }
}

/// config.toml 的 `model_catalog_json` 是否指向 HiMind 自建目录。
///
/// 官方模型供应商不写目录，因此“没有目录文件”不等于“导入损坏”——必须结合该引用
/// 才能区分「沿用内置目录」与「目录丢失」。
fn codex_managed_catalog_configured(config_file: &Path, models_path: &Path) -> bool {
    let catalog_target = models_path.to_string_lossy().replace('\\', "/");
    fs::read_to_string(config_file)
        .ok()
        .and_then(|text| text.parse::<DocumentMut>().ok())
        .is_some_and(|document| {
            document
                .get("model_catalog_json")
                .and_then(|item| item.as_str())
                .is_some_and(|value| value.replace('\\', "/") == catalog_target)
        })
}

fn codex_managed_provider_present(config_file: &Path) -> bool {
    fs::read_to_string(config_file)
        .ok()
        .and_then(|text| text.parse::<DocumentMut>().ok())
        .is_some_and(|document| {
            document
                .get("model_provider")
                .and_then(|item| item.as_str())
                == Some(CODEX_PROVIDER_ID)
                || document
                    .get("model_providers")
                    .and_then(|item| item.as_table())
                    .is_some_and(|table| table.contains_key(CODEX_PROVIDER_ID))
        })
}

fn read_codex_model_catalog(models_path: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let content = fs::read_to_string(models_path)?;
    let root: Value = serde_json::from_str(&content)?;
    Ok(root
        .get("models")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("slug").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default())
}

fn read_codex_managed_models(
    config_file: &Path,
    models_path: &Path,
) -> Result<Vec<String>, Box<dyn Error>> {
    if !codex_managed_provider_present(config_file) || !models_path.is_file() {
        return Ok(Vec::new());
    }
    read_codex_model_catalog(models_path)
}

/// Codex 的导入会接管 `model`、`model_provider`、模型目录、推理档位与
/// `[model_providers.himind]`，并清理旧版写入的强制登录方式；其中前几项多半是
/// 用户自己的选择，取消导入必须还原，而不是删掉 —— 否则用户自选的模型与推理档位
/// 会被永久改成 HiMind 的默认值。
fn codex_owned_snapshot() -> Option<Value> {
    let config_file = codex_config_path().join("config.toml");
    let text = match fs::read_to_string(&config_file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    Some(json!({ "config": sanitize_codex_restore_config(&text) }))
}

/// 快照里也不能保留旧版 HiMind 写的强制登录方式。
///
/// 否则“取消导入”会按快照把 `forced_login_method = "api"` 写回去，用户下次运行
/// Codex CLI 再次被登出。只清理 HiMind 写过的同一组值，其余配置原样返回。
fn sanitize_codex_restore_config(text: &str) -> String {
    let Ok(document) = text.parse::<DocumentMut>() else {
        return text.to_string();
    };
    let has_legacy = document.get("preferred_auth_method").and_then(Item::as_str) == Some("apikey")
        || document.get("forced_login_method").and_then(Item::as_str) == Some("api");
    if !has_legacy {
        return text.to_string();
    }
    let mut document = document;
    strip_codex_legacy_login_fields(&mut document);
    document.to_string()
}

fn cancel_codex(
    _options: &Options,
    restore: Option<&Value>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let config_path = codex_config_path();
    let config_file = config_path.join("config.toml");
    let models_path = codex_himind_models_path();
    let client_detected = config_file.is_file();
    let original_config = if config_file.is_file() {
        fs::read_to_string(&config_file)?
    } else {
        String::new()
    };
    let models_present = models_path.is_file();
    let removed_models = if models_present {
        read_codex_model_catalog(&models_path)
            .unwrap_or_default()
            .len()
    } else {
        0
    };
    let previous = restore
        .and_then(|value| value.get("config"))
        .and_then(Value::as_str);
    let (updated, changed) = strip_codex_himind(&original_config, &models_path, previous)?;
    if changed {
        backup_and_write(&config_file, updated.as_bytes())?;
    }
    if models_present {
        remove_client_file(&models_path)?;
    }
    let removed = changed || models_present;
    Ok(AIProviderImportCancelResult {
        ok: true,
        target: "codex".to_string(),
        status: if removed { "cancelled" } else { "not_imported" }.to_string(),
        changed: removed,
        client_detected,
        detail: if removed {
            format!(
                "已从 Codex 移除 HiMind 供应商{}",
                if removed_models > 0 {
                    format!("及 {removed_models} 个模型")
                } else {
                    String::new()
                }
            )
        } else {
            "Codex 当前没有 HiMind 导入记录".to_string()
        },
        backup_path: String::new(),
    })
}

/// Codex 导入会覆盖的顶层键。
const CODEX_OWNED_KEYS: [&str; 6] = [
    "model",
    "model_provider",
    "preferred_auth_method",
    "forced_login_method",
    "model_reasoning_effort",
    "model_catalog_json",
];

/// 移除 HiMind 写入的内容。
///
/// 有导入快照时按快照还原：导入前存在该键就写回原值，导入前不存在才删除；
/// 没有快照（旧簿记）时退化为保守策略 —— 只移除仍带 HiMind 标记的字段，
/// 用户其他配置一律不动。
fn strip_codex_himind(
    config: &str,
    models_path: &Path,
    previous: Option<&str>,
) -> Result<(String, bool), Box<dyn Error>> {
    let mut document = config.parse::<DocumentMut>()?;
    let previous_document = previous
        .map(str::trim)
        .and_then(|text| text.parse::<DocumentMut>().ok());
    let Some(previous_document) = previous_document else {
        return strip_codex_himind_conservative(document, models_path);
    };
    let mut changed = false;
    for key in CODEX_OWNED_KEYS {
        // 旧快照可能仍带着旧版 HiMind 写的强制登录方式；取消导入不能把它写回去。
        let legacy_login_value = match key {
            "preferred_auth_method" => Some("apikey"),
            "forced_login_method" => Some("api"),
            _ => None,
        };
        if let Some(legacy) = legacy_login_value {
            let previous = previous_document.as_table().get(key).and_then(Item::as_str);
            if previous == Some(legacy) {
                changed |= document.as_table_mut().remove(key).is_some();
                continue;
            }
        }
        changed |= restore_document_key(document.as_table_mut(), key, &previous_document);
    }
    if let Some(providers) = document
        .as_table_mut()
        .get_mut("model_providers")
        .and_then(|item| item.as_table_mut())
    {
        let previous_provider = previous_document
            .as_table()
            .get("model_providers")
            .and_then(|item| item.as_table())
            .and_then(|table| table.get(CODEX_PROVIDER_ID))
            .cloned();
        match previous_provider {
            Some(entry) => {
                providers.insert(CODEX_PROVIDER_ID, entry);
                changed = true;
            }
            None => {
                if providers.remove(CODEX_PROVIDER_ID).is_some() {
                    changed = true;
                }
            }
        }
    }
    Ok((document.to_string(), changed))
}

/// 把 `key` 还原成快照里的值；快照没有该键时删除。返回是否有改动。
fn restore_document_key(table: &mut Table, key: &str, previous: &DocumentMut) -> bool {
    match previous.as_table().get(key) {
        Some(item) => {
            if table.get(key).map(|current| current.to_string()) == Some(item.to_string()) {
                return false;
            }
            table.insert(key, item.clone());
            true
        }
        None => table.remove(key).is_some(),
    }
}

/// 无快照时的保守清理：只移除 HiMind 明确写入、且仍带 HiMind 标记的字段。
fn strip_codex_himind_conservative(
    mut document: DocumentMut,
    models_path: &Path,
) -> Result<(String, bool), Box<dyn Error>> {
    let mut changed = false;
    let catalog_target = models_path.to_string_lossy().replace('\\', "/");
    if document
        .get("model_catalog_json")
        .and_then(|item| item.as_str())
        .is_some_and(|value| value.replace('\\', "/") == catalog_target)
    {
        document.remove("model_catalog_json");
        changed = true;
    }
    if let Some(providers) = document
        .get_mut("model_providers")
        .and_then(|item| item.as_table_mut())
    {
        if providers.remove(CODEX_PROVIDER_ID).is_some() {
            changed = true;
        }
    }
    if document
        .get("model_provider")
        .and_then(|item| item.as_str())
        == Some(CODEX_PROVIDER_ID)
    {
        document.remove("model_provider");
        changed = true;
    }
    // 旧簿记没有快照时也要清掉旧版写入的登录方式；只认 HiMind 写过的同一组值，
    // 用户自己选的登录方式保持原样。
    if document
        .get("preferred_auth_method")
        .and_then(|item| item.as_str())
        == Some("apikey")
    {
        document.remove("preferred_auth_method");
        changed = true;
    }
    if document
        .get("forced_login_method")
        .and_then(|item| item.as_str())
        == Some("api")
    {
        document.remove("forced_login_method");
        changed = true;
    }
    Ok((document.to_string(), changed))
}

fn import_workbuddy(
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let credential = resolve_credential(options, expected_user_id, "workbuddy-import", service)?;
    ensure_openai_compatible(&credential, "WorkBuddy")?;
    let path = workbuddy_models_path();
    let original = if path.exists() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let (updated, count) = merge_workbuddy_models(&original, &credential)?;
    let backup = backup_and_write(&path, updated.as_bytes())?;
    migrate_workbuddy_sessions(&path, &available_models(&credential)?)?;
    Ok(AIProviderImportResult {
        ok: true,
        target: "workbuddy".to_string(),
        status: "configured".to_string(),
        model_count: count,
        model: String::new(),
        config_path: path.to_string_lossy().to_string(),
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
        client_detected: workbuddy_executable_exists(),
        ..Default::default()
    })
}

fn vscode_import_status(options: &Options) -> AIProviderImportStatus {
    let path = vscode_import_status_path(options);
    // Status reads must stay side-effect free. The import path performs the
    // CLI version and extension checks when the user explicitly imports; a
    // periodic dashboard refresh only inspects known paths on disk.
    let cli = locate_vscode_cli_for_status();
    let client_detected = cli.is_some();
    let extension_roots = vscode_extension_roots_for_status(cli.as_deref());
    let extension_installed = find_vscode_extension_version(&extension_roots)
        .ok()
        .flatten()
        .is_some();
    let imported = path.is_file();
    let status = fs::read_to_string(&path)
        .ok()
        .and_then(|content| parse_vscode_import_status(&content).ok())
        .unwrap_or_default();
    AIProviderImportStatus {
        target: "vscode".to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported && !status.models.is_empty() {
            format!("VS Code 已同步 {} 个 HiMind 模型", status.models.len())
        } else if imported {
            "VS Code 已保存 HiMind AI 凭据，等待扩展同步模型状态".to_string()
        } else if extension_installed {
            "已安装 HiMind AI 扩展，尚未检测到导入记录".to_string()
        } else if client_detected {
            "已检测到 VS Code，尚未安装 HiMind AI 扩展".to_string()
        } else {
            "未检测到 VS Code，请先安装；便携版可将 HIMIND_VSCODE_CLI 配置为 bin\\code.cmd"
                .to_string()
        },
        config_path: path.to_string_lossy().to_string(),
        models: status.models,
        synced_at: status.synced_at,
        service: String::new(),
        ..Default::default()
    }
}

fn cc_switch_import_status() -> AIProviderImportStatus {
    let path = cc_switch_database_path();
    let client_detected =
        cc_switch_protocol_registered() || running_cc_switch_executable().is_some();
    let models = if path.is_file() {
        read_cc_switch_managed_models(&path)
            .ok()
            .flatten()
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let imported = path.is_file() && cc_switch_managed_provider_count(&path).unwrap_or(0) > 0;
    AIProviderImportStatus {
        target: "cc-switch".to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported && models.is_empty() {
            "检测到 CC Switch 中的 HiMind 供应商，但缺少模型映射，请重新导入".to_string()
        } else if imported {
            format!(
                "已写入 {} 个 HiMind 模型；在 CC Switch 启用 HiMind 并重启 Codex 后可在 /model 选择",
                models.len()
            )
        } else if client_detected || path.is_file() {
            "已检测到 CC Switch，尚未导入 HiMind AI".to_string()
        } else {
            "未检测到 CC Switch".to_string()
        },
        config_path: path.to_string_lossy().to_string(),
        models,
        synced_at: String::new(),
        service: String::new(),
        ..Default::default()
    }
}

fn workbuddy_import_status() -> AIProviderImportStatus {
    let path = workbuddy_models_path();
    let models = fs::read_to_string(&path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .map(|root| managed_workbuddy_model_ids(&root))
        .unwrap_or_default();
    let imported = !models.is_empty();
    let client_detected = workbuddy_executable_exists();
    AIProviderImportStatus {
        target: "workbuddy".to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported {
            format!("检测到 WorkBuddy 中的 {} 个 HiMind 模型", models.len())
        } else if client_detected {
            "已检测到 WorkBuddy，尚未导入 HiMind AI".to_string()
        } else {
            "未检测到 WorkBuddy".to_string()
        },
        config_path: path.to_string_lossy().to_string(),
        models,
        synced_at: String::new(),
        service: String::new(),
        ..Default::default()
    }
}

fn parse_vscode_import_status(content: &str) -> Result<VSCodeImportStatusFile, serde_json::Error> {
    serde_json::from_str(content)
}

fn managed_workbuddy_model_ids(root: &Value) -> Vec<String> {
    let mut seen = HashSet::new();
    root.get("models")
        .and_then(Value::as_array)
        // WorkBuddy 自己写的顶层数组形态：数组本身就是模型列表。
        .or_else(|| root.as_array())
        .into_iter()
        .flatten()
        .filter(|item| is_managed_workbuddy_model(item))
        .filter_map(|item| item.get("id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .filter(|id| seen.insert((*id).to_string()))
        .map(str::to_string)
        .collect()
}

fn cancel_vscode(options: &Options) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let path = vscode_import_status_path(options);
    let directory = path.parent().ok_or("vscode_status_directory_unavailable")?;
    let staged = directory.join("vscode-enrollment-prepared.json");
    let published = directory.join(VSCODE_ENROLLMENT_HANDOFF_FILE);
    let client_detected = locate_vscode_cli().is_some();
    if !path.is_file() && !staged.is_file() && !published.is_file() {
        return Ok(AIProviderImportCancelResult {
            ok: true,
            target: "vscode".to_string(),
            status: "not_imported".to_string(),
            changed: false,
            client_detected,
            detail: "VS Code 当前没有 HiMind 导入记录".to_string(),
            backup_path: String::new(),
        });
    }
    let cli = locate_vscode_cli().ok_or("未检测到 VS Code，无法取消导入")?;
    client_transaction::record(&staged, None)?;
    match fs::remove_file(&staged) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let binding_path = import_bindings_path(options);
    client_transaction::after_commit("vscode", move || {
        {
            let _registry = crate::store::ai_registry::lock()?;
            // Another committed registration supersedes this cancellation.
            if bindings_store::read(&binding_path)?
                .bindings
                .clients
                .contains_key("vscode")
            {
                return Err("vscode_cancellation_superseded".into());
            }
            VSCODE_ENROLLMENTS
                .get_or_init(|| Mutex::new(HashMap::new()))
                .lock()
                .map_err(|_| "vscode_enrollment_unavailable")?
                .retain(|_, pending| {
                    pending.credential.import_status_path != path.to_string_lossy()
                });
            match fs::remove_file(&published) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("vscode_handoff_remove_failed".into()),
            }
        }
        launch_vscode(&cli, "vscode://himind.himind-ai/disconnect")
    })?;
    Ok(AIProviderImportCancelResult {
        ok: true,
        target: "vscode".to_string(),
        status: "cancellation_opened".to_string(),
        changed: true,
        client_detected: true,
        detail: "已发起 VS Code 凭据清除，客户端完成状态尚未验证".to_string(),
        backup_path: String::new(),
    })
}

fn cancel_workbuddy() -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let path = workbuddy_models_path();
    let original = if path.exists() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let (updated, removed) = remove_workbuddy_models(&original)?;
    let backup = if removed > 0 {
        backup_and_write(&path, updated.as_bytes())?
    } else {
        None
    };
    Ok(AIProviderImportCancelResult {
        ok: true,
        target: "workbuddy".to_string(),
        status: if removed > 0 {
            "cancelled"
        } else {
            "not_imported"
        }
        .to_string(),
        changed: removed > 0,
        client_detected: workbuddy_executable_exists(),
        detail: if removed > 0 {
            format!("已移除 {removed} 个 HiMind 模型")
        } else {
            "WorkBuddy 当前没有 HiMind 模型".to_string()
        },
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
    })
}

fn remove_workbuddy_models(content: &str) -> Result<(String, usize), Box<dyn Error>> {
    if content.trim().is_empty() {
        return Ok((String::new(), 0));
    }
    let (mut root, array_root) = workbuddy_root_value(content, "取消导入")?;
    let object = root
        .as_object_mut()
        .ok_or("WorkBuddy models.json 根节点必须是 JSON 对象")?;
    let Some(models_value) = object.get_mut("models") else {
        return Ok((content.to_string(), 0));
    };
    let models = models_value
        .as_array_mut()
        .ok_or_else(|| "WorkBuddy models.json 的 models 必须是数组".to_string())?;
    let mut removed_ids = HashSet::new();
    let mut removed_count = 0usize;
    models.retain(|item| {
        if is_managed_workbuddy_model(item) {
            removed_count += 1;
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                removed_ids.insert(id.to_string());
            }
            false
        } else {
            true
        }
    });
    if let Some(available) = object
        .get_mut("availableModels")
        .and_then(Value::as_array_mut)
    {
        available.retain(|item| {
            item.as_str()
                .map(|id| !removed_ids.contains(id))
                .unwrap_or(true)
        });
    }
    let removed = removed_count;
    if removed == 0 {
        return Ok((content.to_string(), 0));
    }
    Ok((workbuddy_serialize(&root, array_root)?, removed))
}

fn preferred_model(credential: &AIClientCredential) -> Result<String, Box<dyn Error>> {
    let model = credential.access.model.trim();
    if !model.is_empty() {
        return Ok(model.to_string());
    }
    credential
        .access
        .models
        .iter()
        .find(|item| !item.trim().is_empty())
        .map(|item| item.trim().to_string())
        .ok_or_else(|| "当前 AI 接入没有可导入的模型".into())
}

// ---- Kimi Code ----
// Kimi Code CLI 使用 ~/.kimi-code/config.toml（KIMI_CODE_HOME 可重定位）。Provider
// type 支持 openai / openai_responses，与 HiMind 网关的 OpenAI Chat/Responses 协议
// 对齐；模型以 [models."himind/<model>"] 别名表形式暴露，default_model 指向首选别名。
// 采用保留式合并：只接管 providers.himind、himind/* 模型别名与 default_model，
// hooks、permission、services 等用户配置原样保留。
fn kimi_code_config_path() -> PathBuf {
    if let Some(path) = env::var_os("KIMI_CODE_HOME") {
        return PathBuf::from(path).join("config.toml");
    }
    user_home().join(".kimi-code").join("config.toml")
}

fn kimi_code_himind_alias(model: &str) -> String {
    format!("{KIMI_CODE_HIMIND_PREFIX}{model}")
}

fn import_kimi_code(
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let path = kimi_code_config_path();
    let client_detected = path.is_file()
        || user_home().join(".kimi-code").is_dir()
        || env::var_os("KIMI_CODE_HOME").is_some();
    let credential = resolve_credential(options, expected_user_id, "kimi-code-import", service)?;
    ensure_openai_compatible(&credential, "Kimi Code")?;
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    let original = if path.is_file() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let updated = build_kimi_code_config(&original, &credential, &models, &preferred)?;
    let backup = backup_and_write(&path, updated.as_bytes())?;
    Ok(AIProviderImportResult {
        ok: true,
        target: "kimi-code".to_string(),
        status: "configured".to_string(),
        model_count: models.len(),
        model: preferred,
        config_path: path.to_string_lossy().to_string(),
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
        client_detected,
        ..Default::default()
    })
}

fn build_kimi_code_config(
    original: &str,
    credential: &AIClientCredential,
    models: &[String],
    preferred: &str,
) -> Result<String, Box<dyn Error>> {
    let endpoint = normalized_base_url(&credential.access.base_url)?;
    let mut document = original
        .parse::<DocumentMut>()
        .map_err(|error| format!("Kimi Code config.toml 格式无效：{error}"))?;
    let providers = document
        .as_table_mut()
        .entry("providers")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .ok_or("既有 config.toml 的 providers 不是表")?;
    let provider = providers
        .entry(KIMI_CODE_PROVIDER_ID)
        .or_insert(Item::Table(Table::new()))
        .as_table_mut()
        .ok_or("既有 config.toml 的 providers.himind 不是表")?;
    provider["type"] = value(openai_provider_type(credential));
    provider["api_key"] = value(credential.api_key.as_str());
    provider["base_url"] = value(endpoint.as_str());
    let models_table = document
        .as_table_mut()
        .entry("models")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .ok_or("既有 config.toml 的 models 不是表")?;
    for model in models {
        let alias = kimi_code_himind_alias(model);
        let entry = models_table
            .entry(&alias)
            .or_insert(Item::Table(Table::new()))
            .as_table_mut()
            .ok_or("既有 config.toml 的 models 条目不是表")?;
        entry["provider"] = value(KIMI_CODE_PROVIDER_ID);
        entry["model"] = value(model.as_str());
        let metadata = model_metadata_or_known(credential, model);
        entry["max_context_size"] =
            value(metadata.context_window.unwrap_or(KIMI_CODE_DEFAULT_CONTEXT) as i64);
        let mut capabilities = toml_edit::Array::new();
        capabilities.push("tool_use");
        entry["capabilities"] = toml_edit::Item::Value(toml_edit::Value::Array(capabilities));
    }
    document["default_model"] = value(kimi_code_himind_alias(preferred).as_str());
    Ok(document.to_string())
}

fn kimi_code_import_status() -> AIProviderImportStatus {
    let path = kimi_code_config_path();
    let client_detected = path.is_file()
        || user_home().join(".kimi-code").is_dir()
        || env::var_os("KIMI_CODE_HOME").is_some();
    let models = read_kimi_code_himind_models(&path).unwrap_or_default();
    let imported = !models.is_empty() || kimi_code_himind_provider_present(&path);
    AIProviderImportStatus {
        target: "kimi-code".to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported && models.is_empty() {
            "检测到 Kimi Code 已配置 HiMind 供应商，但缺少模型别名，请重新导入".to_string()
        } else if imported {
            format!(
                "已写入 {} 个 HiMind 模型；重启 Kimi Code 后可在模型选择器中使用",
                models.len()
            )
        } else if client_detected {
            "已检测到 Kimi Code，尚未导入 HiMind AI".to_string()
        } else {
            "未检测到 Kimi Code 配置目录，请先运行一次 kimi".to_string()
        },
        config_path: path.to_string_lossy().to_string(),
        models,
        synced_at: String::new(),
        service: String::new(),
        ..Default::default()
    }
}

fn kimi_code_himind_provider_present(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| text.parse::<DocumentMut>().ok())
        .is_some_and(|document| {
            document
                .get("providers")
                .and_then(|item| item.as_table())
                .is_some_and(|table| table.contains_key(KIMI_CODE_PROVIDER_ID))
        })
}

fn read_kimi_code_himind_models(path: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let content = fs::read_to_string(path)?;
    let document = content.parse::<DocumentMut>()?;
    let Some(models) = document.get("models").and_then(|item| item.as_table()) else {
        return Ok(Vec::new());
    };
    let mut result = Vec::new();
    for (alias, item) in models.iter() {
        let Some(model) = alias.strip_prefix(KIMI_CODE_HIMIND_PREFIX) else {
            continue;
        };
        let provider = item
            .get("provider")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if provider == KIMI_CODE_PROVIDER_ID && !model.trim().is_empty() {
            result.push(model.to_string());
        }
    }
    Ok(result)
}

fn cancel_kimi_code(
    restore: Option<&Value>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let path = kimi_code_config_path();
    let client_detected = path.is_file();
    let original = if path.is_file() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let previous = restore
        .and_then(|value| value.get("settings"))
        .and_then(Value::as_str);
    let (updated, removed) = strip_kimi_code_himind(&original, previous)?;
    let backup = if removed {
        backup_and_write(&path, updated.as_bytes())?
    } else {
        None
    };
    Ok(AIProviderImportCancelResult {
        ok: true,
        target: "kimi-code".to_string(),
        status: if removed { "cancelled" } else { "not_imported" }.to_string(),
        changed: removed,
        client_detected,
        detail: if removed {
            "已从 Kimi Code 移除 HiMind 供应商与模型别名".to_string()
        } else {
            "Kimi Code 当前没有 HiMind 导入记录".to_string()
        },
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
    })
}

// 移除 HiMind 明确写入的字段（providers.himind、himind/* 别名、default_model），
// 用户其他配置原样保留。`default_model` 若被导入覆盖，按快照还原用户原值，
// 而不是一律删除（否则用户在导入前设的默认模型会永久丢失）。
fn strip_kimi_code_himind(
    original: &str,
    previous: Option<&str>,
) -> Result<(String, bool), Box<dyn Error>> {
    let mut document = original.parse::<DocumentMut>()?;
    let previous_default = previous
        .filter(|text| !text.trim().is_empty())
        .and_then(|text| text.parse::<DocumentMut>().ok())
        .and_then(|doc| {
            doc.get("default_model")
                .and_then(|item| item.as_str())
                .map(str::to_string)
        });
    let mut changed = false;
    if let Some(providers) = document
        .get_mut("providers")
        .and_then(|item| item.as_table_mut())
    {
        if providers.remove(KIMI_CODE_PROVIDER_ID).is_some() {
            changed = true;
        }
        if providers.is_empty() {
            document.remove("providers");
        }
    }
    if let Some(models) = document
        .get_mut("models")
        .and_then(|item| item.as_table_mut())
    {
        let himind_aliases: Vec<String> = models
            .iter()
            .filter_map(|(alias, _)| {
                alias
                    .strip_prefix(KIMI_CODE_HIMIND_PREFIX)
                    .map(|_| alias.to_string())
            })
            .collect();
        for alias in himind_aliases {
            models.remove(&alias);
            changed = true;
        }
        if models.is_empty() {
            document.remove("models");
        }
    }
    let points_at_himind = document
        .get("default_model")
        .and_then(|item| item.as_str())
        .is_some_and(|value| value.starts_with(KIMI_CODE_HIMIND_PREFIX));
    if points_at_himind {
        // 快照里的原值若也是 himind/*（用户此前就导入过），取消时仍应清空，避免
        // 留下指向已删除别名的悬空默认值。
        match previous_default.filter(|value| !value.starts_with(KIMI_CODE_HIMIND_PREFIX)) {
            Some(previous) => {
                document["default_model"] = value(previous.as_str());
                changed = true;
            }
            None => {
                document.remove("default_model");
                changed = true;
            }
        }
    }
    Ok((document.to_string(), changed))
}

// ---- Qwen Code ----
// Qwen Code 使用 ~/.qwen/settings.json；凭据经顶层 env 存放（envKey 引用），
// modelProviders 声明模型目录，自定义 provider id 经 providerProtocol 映射到
// openai 协议，与 HiMind 网关 OpenAI Chat/Responses 协议对齐。采用保留式合并：
// 只接管 env.HIMIND_API_KEY、modelProviders.himind、providerProtocol.himind 与
// model.name；mcpServers、ui 等用户配置原样保留。
fn qwen_code_settings_path() -> PathBuf {
    if let Some(path) = env::var_os("QWEN_CODE_HOME") {
        return PathBuf::from(path).join("settings.json");
    }
    user_home().join(".qwen").join("settings.json")
}

fn import_qwen_code(
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let path = qwen_code_settings_path();
    let client_detected = path.is_file()
        || user_home().join(".qwen").is_dir()
        || env::var_os("QWEN_CODE_HOME").is_some();
    let credential = resolve_credential(options, expected_user_id, "qwen-code-import", service)?;
    ensure_openai_compatible(&credential, "Qwen Code")?;
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    let original = if path.is_file() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let updated = build_qwen_code_settings(&original, &credential, &models, &preferred)?;
    let backup = backup_and_write(&path, updated.as_bytes())?;
    Ok(AIProviderImportResult {
        ok: true,
        target: "qwen-code".to_string(),
        status: "configured".to_string(),
        model_count: models.len(),
        model: preferred,
        config_path: path.to_string_lossy().to_string(),
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
        client_detected,
        ..Default::default()
    })
}

fn build_qwen_code_settings(
    original: &str,
    credential: &AIClientCredential,
    models: &[String],
    preferred: &str,
) -> Result<String, Box<dyn Error>> {
    let endpoint = normalized_base_url(&credential.access.base_url)?;
    let mut root = if original.trim().is_empty() {
        serde_json::Map::new()
    } else {
        serde_json::from_str::<Value>(original)
            .map_err(|error| format!("Qwen Code settings.json 格式无效：{error}"))?
            .as_object()
            .cloned()
            .ok_or("Qwen Code settings.json 顶层必须是 JSON 对象")?
    };
    let env = root
        .entry("env")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Qwen Code settings.json 的 env 必须是对象")?
        .clone();
    let mut env = env;
    env.insert(QWEN_CODE_ENV_KEY.to_string(), json!(credential.api_key));
    root.insert("env".to_string(), Value::Object(env));
    let provider_models = models
        .iter()
        .map(|model| {
            json!({
                "id": model,
                "name": model,
                "envKey": QWEN_CODE_ENV_KEY,
                "baseUrl": endpoint,
            })
        })
        .collect::<Vec<_>>();
    let mut providers = root
        .entry("modelProviders")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Qwen Code settings.json 的 modelProviders 必须是对象")?
        .clone();
    providers.insert(QWEN_CODE_PROVIDER_ID.to_string(), json!(provider_models));
    root.insert("modelProviders".to_string(), Value::Object(providers));
    let mut protocols = root
        .entry("providerProtocol")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Qwen Code settings.json 的 providerProtocol 必须是对象")?
        .clone();
    // Qwen Code currently exposes the OpenAI Chat provider name only. Its
    // `providerProtocol` value is a client capability, not the wire protocol
    // selector used by other adapters.
    protocols.insert(QWEN_CODE_PROVIDER_ID.to_string(), json!("openai"));
    root.insert("providerProtocol".to_string(), Value::Object(protocols));
    root.insert("model".to_string(), json!({ "name": preferred }));
    Ok(format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(root))?
    ))
}

fn qwen_code_import_status() -> AIProviderImportStatus {
    let path = qwen_code_settings_path();
    let client_detected = path.is_file()
        || user_home().join(".qwen").is_dir()
        || env::var_os("QWEN_CODE_HOME").is_some();
    let models = read_qwen_code_himind_models(&path).unwrap_or_default();
    let imported = !models.is_empty() || qwen_code_himind_provider_present(&path);
    AIProviderImportStatus {
        target: "qwen-code".to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported && models.is_empty() {
            "检测到 Qwen Code 已配置 HiMind 供应商，但缺少模型条目，请重新导入".to_string()
        } else if imported {
            format!(
                "已写入 {} 个 HiMind 模型；重启 Qwen Code 后可在 /model 选择",
                models.len()
            )
        } else if client_detected {
            "已检测到 Qwen Code，尚未导入 HiMind AI".to_string()
        } else {
            "未检测到 Qwen Code 配置目录，请先运行一次 qwen".to_string()
        },
        config_path: path.to_string_lossy().to_string(),
        models,
        synced_at: String::new(),
        service: String::new(),
        ..Default::default()
    }
}

fn qwen_code_himind_provider_present(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .is_some_and(|root| {
            root.get("modelProviders")
                .and_then(|value| value.get(QWEN_CODE_PROVIDER_ID))
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        })
}

fn read_qwen_code_himind_models(path: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let content = fs::read_to_string(path)?;
    let root: Value = serde_json::from_str(&content)?;
    Ok(root
        .get("modelProviders")
        .and_then(|value| value.get(QWEN_CODE_PROVIDER_ID))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect())
}

/// 读取配置文件全文（`{"settings": "<原文>"}`）作为导入前快照，用于取消时还原被
/// 导入覆盖的、属于用户的键（如默认模型）。Qwen Code / Kimi Code 共用同一形状。
fn settings_file_snapshot(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    Some(json!({ "settings": text }))
}

/// Qwen Code 的导入会覆盖用户既有的默认模型 `model`，取消时必须还原。
fn qwen_code_owned_snapshot() -> Option<Value> {
    settings_file_snapshot(&qwen_code_settings_path())
}

/// Kimi Code 的导入会覆盖用户既有的 `default_model`，取消时必须还原。
fn kimi_code_owned_snapshot() -> Option<Value> {
    settings_file_snapshot(&kimi_code_config_path())
}

fn cancel_qwen_code(
    restore: Option<&Value>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let path = qwen_code_settings_path();
    let client_detected = path.is_file();
    let original = if path.is_file() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let previous = restore
        .and_then(|value| value.get("settings"))
        .and_then(Value::as_str);
    let (updated, removed) = strip_qwen_code_himind(&original, previous)?;
    let backup = if removed {
        backup_and_write(&path, updated.as_bytes())?
    } else {
        None
    };
    Ok(AIProviderImportCancelResult {
        ok: true,
        target: "qwen-code".to_string(),
        status: if removed { "cancelled" } else { "not_imported" }.to_string(),
        changed: removed,
        client_detected,
        detail: if removed {
            "已从 Qwen Code 移除 HiMind 模型供应商与凭据".to_string()
        } else {
            "Qwen Code 当前没有 HiMind 导入记录".to_string()
        },
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
    })
}

// 只移除 HiMind 明确写入的字段（env.HIMIND_API_KEY、modelProviders.himind、
// providerProtocol.himind、model.name 若指向 HiMind 模型），用户其他配置原样保留。
fn strip_qwen_code_himind(
    original: &str,
    previous: Option<&str>,
) -> Result<(String, bool), Box<dyn Error>> {
    if original.trim().is_empty() {
        return Ok((String::new(), false));
    }
    let mut root = serde_json::from_str::<Value>(original)
        .map_err(|_| "Qwen Code settings.json 格式无效，已停止取消导入且未覆盖原文件")?;
    let object = root
        .as_object_mut()
        .ok_or("Qwen Code settings.json 顶层必须是 JSON 对象")?;
    let mut changed = false;
    if let Some(env) = object.get_mut("env").and_then(Value::as_object_mut) {
        if env.remove(QWEN_CODE_ENV_KEY).is_some() {
            changed = true;
        }
    }
    // 导入时我们写入了 modelProviders.himind；它的存在即代表默认模型 `model`
    // 也是被我们覆盖的，取消时按快照还原，而不是按模型名去猜（写入的是裸模型名，
    // 不带 himind 前缀，按前缀判定永远命中不了，会留下悬空默认模型）。
    let had_himind_provider = object
        .get_mut("modelProviders")
        .and_then(Value::as_object_mut)
        .is_some_and(|providers| providers.remove(QWEN_CODE_PROVIDER_ID).is_some());
    if had_himind_provider {
        changed = true;
    }
    if let Some(protocols) = object
        .get_mut("providerProtocol")
        .and_then(Value::as_object_mut)
    {
        if protocols.remove(QWEN_CODE_PROVIDER_ID).is_some() {
            changed = true;
        }
    }
    if had_himind_provider {
        let previous_model = previous
            .filter(|text| !text.trim().is_empty())
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .and_then(|restore| restore.get("model").cloned());
        match previous_model {
            Some(model) if object.get("model") != Some(&model) => {
                object.insert("model".to_string(), model);
                changed = true;
            }
            Some(_) => {}
            None => {
                if object.remove("model").is_some() {
                    changed = true;
                }
            }
        }
    }
    Ok((
        format!("{}\n", serde_json::to_string_pretty(&root)?),
        changed,
    ))
}

// ---- Claude Code / Claude Desktop ----
// 两者共用 Anthropic 协议 env 注入：settings.json 的 env 块写入
// ANTHROPIC_BASE_URL（网关 base，SDK 自动追加 /v1/messages）、
// ANTHROPIC_AUTH_TOKEN（网关 Bearer 认证）、ANTHROPIC_MODEL 与
// ANTHROPIC_CUSTOM_MODEL_OPTION。Anthropic SDK 会在 base_url 后追加
// /v1/messages，因此这里把网关 URL 末尾的 /v1 剥掉再写入。
// 采用保留式合并，取消时只剥离 HiMind 写入的 ANTHROPIC_* 键。
fn anthropic_base_url(value: &str) -> Result<String, Box<dyn Error>> {
    let base = normalized_base_url(value)?;
    Ok(crate::store::ai_services::anthropic_api_root(&base))
}

fn claude_code_settings_path() -> PathBuf {
    if let Some(dir) = env::var_os("CLAUDE_CONFIG_DIR") {
        return PathBuf::from(dir).join("settings.json");
    }
    user_home().join(".claude").join("settings.json")
}

// Claude Desktop 的推理接入走「第三方档案」（3P）配置库，而不是 1P 时代的 env 块：
//
// * 档案目录：`CLAUDE_USER_DATA_DIR` 优先；Windows 为 `%LOCALAPPDATA%\Claude-3p`
//   （Electron 的 userData 在 Windows 上取自 LOCALAPPDATA；`%APPDATA%\Claude-3p`
//   只是旧版迁移源，写在那里不会被读取）；macOS/Linux 是 1P 目录名追加 `-3p`。
// * 目录里的 `claude_desktop_config.json` 用顶层 `deploymentMode: "3p"` 标记当前档案；
// * `configLibrary/_meta.json` 记录 `appliedId` 与条目列表，真正生效的配置是
//   `configLibrary/<appliedId>.json`；条目用扁平键（`inferenceProvider`、
//   `inferenceGatewayBaseUrl`、`inferenceGatewayApiKey`、`inferenceGatewayAuthScheme`、
//   `inferenceCredentialKind`）。
// * 客户端启动判据：生效条目带 `inference`/`bootstrap`/`selfHosted` 且 `deploymentMode`
//   不为 `1p` 时切到 3P（见 `claude_desktop_third_party_enabled`）。
//
// 3P 模式会把 Claude Desktop 的 userData 指向 3P 目录，`mcpServers` 也随之落在这个
// 目录的 `claude_desktop_config.json`（见 `claude_desktop_app_config_path`），
// 因此 MCP 注册不能只写 1P 的 `%APPDATA%\Claude`。
const CLAUDE_DESKTOP_CONFIG_FILE: &str = "claude_desktop_config.json";
const CLAUDE_DESKTOP_CONFIG_LIBRARY_DIR: &str = "configLibrary";
const CLAUDE_DESKTOP_LIBRARY_META_FILE: &str = "_meta.json";
const CLAUDE_DESKTOP_ENTRY_NAME: &str = "HiMind";
// `note` 是 Claude Desktop 配置库条目的自由字段，用它标记归属，避免误删用户条目。
const CLAUDE_DESKTOP_ENTRY_NOTE: &str = "himind-agent";
const CLAUDE_DESKTOP_DEPLOYMENT_MODE_KEY: &str = "deploymentMode";
const CLAUDE_DESKTOP_FIRST_PARTY_MODE: &str = "1p";
const CLAUDE_DESKTOP_THIRD_PARTY_MODE: &str = "3p";
const CLAUDE_DESKTOP_THIRD_PARTY_SUFFIX: &str = "-3p";
// 3P 条目带的来源标记头（`inferenceCustomHeaders`）。网关据此只对 Claude Desktop
// 表面返回 Anthropic 形态的路由名，其它客户端继续拿到规范模型名。
const CLAUDE_DESKTOP_SURFACE_HEADER: &str = "X-Himind-Surface";
const CLAUDE_DESKTOP_SURFACE_VALUE: &str = "claude-desktop";

/// Electron 的 `appData` 根：Windows 是 `%APPDATA%`，macOS/Linux 是 1P 档案所在的根。
fn claude_desktop_app_data_root() -> PathBuf {
    if cfg!(windows) {
        env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home().join("AppData").join("Roaming"))
    } else if cfg!(target_os = "macos") {
        user_home().join("Library").join("Application Support")
    } else {
        user_home().join(".config")
    }
}

/// Electron 的 `appData`/本地根：Windows 上 3P 档案落在 `%LOCALAPPDATA%`，其余平台同根。
fn claude_desktop_local_root() -> PathBuf {
    if cfg!(windows) {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home().join("AppData").join("Local"))
    } else {
        claude_desktop_app_data_root()
    }
}

fn claude_desktop_first_party_dir() -> PathBuf {
    claude_desktop_app_data_root().join("Claude")
}

/// 3P 档案目录。导入本身就是「启用 3P」的动作，所以这里不判断当前是否已启用。
///
/// 路径必须与客户端 `Tu()` 一致：Windows 用 `%LOCALAPPDATA%\Claude-3p`（Electron 的
/// `userData` 在 Windows 上取自 LOCALAPPDATA）；`%APPDATA%\Claude-3p` 只是旧版迁移源，
/// 写在那里不会被读取。
fn claude_desktop_third_party_dir() -> PathBuf {
    if let Some(dir) = env::var_os("CLAUDE_USER_DATA_DIR") {
        let dir = PathBuf::from(dir);
        if !dir.as_os_str().is_empty() {
            return dir;
        }
    }
    if cfg!(windows) {
        return claude_desktop_local_root()
            .join(format!("Claude{CLAUDE_DESKTOP_THIRD_PARTY_SUFFIX}"));
    }
    claude_desktop_first_party_dir()
        .with_file_name(format!("Claude{CLAUDE_DESKTOP_THIRD_PARTY_SUFFIX}"))
}

/// Claude Desktop 当前真正使用的档案目录：3P 已启用时是 3P 目录，否则是 1P 默认目录。
fn claude_desktop_active_dir() -> PathBuf {
    let third_party = claude_desktop_third_party_dir();
    if env::var_os("CLAUDE_USER_DATA_DIR").map_or(false, |dir| !dir.is_empty()) {
        // 环境变量覆盖时，Electron 两种模式都用这个目录。
        return third_party;
    }
    if claude_desktop_third_party_enabled() {
        return third_party;
    }
    claude_desktop_first_party_dir()
}

/// 客户端启动时把「生效配置里带 `inference`/`bootstrap`/`selfHosted`」且
/// 「已持久化 deploymentMode 不为 `1p`」判定为 3P（`claude_desktop_third_party_dir`
/// 下的 `claude_desktop_config.json` 与 `configLibrary/`）。这里复刻同一条判据，
/// 以免 MCP 注册写到客户端不会读取的目录。
fn claude_desktop_third_party_enabled() -> bool {
    let env_override = env::var_os("CLAUDE_USER_DATA_DIR").map_or(false, |dir| !dir.is_empty());
    claude_desktop_third_party_enabled_in(&claude_desktop_third_party_dir(), env_override)
}

/// 判据本体。参数化目录与「是否被 `CLAUDE_USER_DATA_DIR` 覆盖」，便于单测直接构造档案，
/// 不必改动进程级环境变量（`CLAUDE_USER_DATA_DIR` 一旦存在，Electron 两种模式都用它，
/// 因此它本身就等价于「不是 1P」）。
fn claude_desktop_third_party_enabled_in(dir: &Path, env_override: bool) -> bool {
    let persisted = env_override
        || !claude_desktop_persisted_deployment_mode(dir).is_some_and(|mode| {
            mode.trim()
                .eq_ignore_ascii_case(CLAUDE_DESKTOP_FIRST_PARTY_MODE)
        });
    if !persisted {
        return false;
    }
    claude_desktop_applied_entry(dir)
        .ok()
        .flatten()
        .is_some_and(|entry| claude_desktop_entry_enables_third_party(&entry))
}

fn claude_desktop_persisted_deployment_mode(dir: &Path) -> Option<String> {
    read_json_object(&dir.join(CLAUDE_DESKTOP_CONFIG_FILE))
        .ok()
        .flatten()
        .and_then(|root| {
            root.get(CLAUDE_DESKTOP_DEPLOYMENT_MODE_KEY)
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

/// 3P 目录里当前生效的配置库条目（`_meta.json` 的 `appliedId` 指向的文件）。
fn claude_desktop_applied_entry(
    dir: &Path,
) -> Result<Option<serde_json::Map<String, Value>>, Box<dyn Error>> {
    let meta_path = dir
        .join(CLAUDE_DESKTOP_CONFIG_LIBRARY_DIR)
        .join(CLAUDE_DESKTOP_LIBRARY_META_FILE);
    let Some(meta) = read_json_object(&meta_path)? else {
        return Ok(None);
    };
    // `hybridPointer` 等价于一条只带 `bootstrapUrl` 的条目，同样会启用 3P。
    if meta
        .get("hybridPointer")
        .and_then(Value::as_str)
        .is_some_and(|url| !url.trim().is_empty())
    {
        let mut entry = serde_json::Map::new();
        entry.insert("bootstrapUrl".to_string(), json!("hybrid"));
        return Ok(Some(entry));
    }
    let Some(applied_id) = meta.get("appliedId").and_then(Value::as_str) else {
        return Ok(None);
    };
    if !is_claude_config_library_id(applied_id) {
        return Ok(None);
    }
    read_json_object(
        &dir.join(CLAUDE_DESKTOP_CONFIG_LIBRARY_DIR)
            .join(format!("{applied_id}.json")),
    )
}

/// 客户端只认 `inference`（网关/厂商自带）、`bootstrapUrl`、`selfHosted` 三类开关。
fn claude_desktop_entry_enables_third_party(entry: &serde_json::Map<String, Value>) -> bool {
    ["inferenceProvider", "bootstrapUrl", "selfHosted"]
        .iter()
        .any(|key| entry.contains_key(*key))
}

fn claude_desktop_config_path() -> PathBuf {
    claude_desktop_third_party_dir().join(CLAUDE_DESKTOP_CONFIG_FILE)
}

fn claude_desktop_library_dir() -> PathBuf {
    claude_desktop_third_party_dir().join(CLAUDE_DESKTOP_CONFIG_LIBRARY_DIR)
}

fn claude_desktop_library_meta_path() -> PathBuf {
    claude_desktop_library_dir().join(CLAUDE_DESKTOP_LIBRARY_META_FILE)
}

/// Claude Desktop 应用配置（含 `mcpServers`）的真实路径，供 MCP 注册复用。
pub(crate) fn claude_desktop_app_config_path() -> PathBuf {
    claude_desktop_active_dir().join(CLAUDE_DESKTOP_CONFIG_FILE)
}

/// MCP 目标的探测目录：1P 与 3P 都要认，避免只装了其中一种档案时漏检。
pub(crate) fn claude_desktop_detect_dirs() -> Vec<PathBuf> {
    vec![
        claude_desktop_first_party_dir(),
        claude_desktop_third_party_dir(),
    ]
}

fn read_json_object(path: &Path) -> Result<Option<serde_json::Map<String, Value>>, Box<dyn Error>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if text.trim().is_empty() {
        return Ok(Some(serde_json::Map::new()));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("{} 格式无效：{error}", path.display()))?;
    match value.as_object().cloned() {
        Some(object) => Ok(Some(object)),
        None => Err(format!("{} 顶层必须是 JSON 对象", path.display()).into()),
    }
}

/// Claude Desktop 配置库要求条目 id 是 uuid（`/^[a-f0-9-]{36}$/`）。
fn is_claude_config_library_id(value: &str) -> bool {
    value.len() == 36
        && value
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-')
}

fn new_claude_config_library_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

fn claude_env_keys() -> [&'static str; 5] {
    [
        CLAUDE_BASE_URL_ENV,
        CLAUDE_AUTH_TOKEN_ENV,
        CLAUDE_MODEL_ENV,
        CLAUDE_CUSTOM_MODEL_OPTION,
        CLAUDE_CONTEXT_TOKENS_ENV,
    ]
}

fn import_claude_code(
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let path = claude_code_settings_path();
    let client_detected = path.is_file() || user_home().join(".claude").is_dir();
    let credential = resolve_credential(options, expected_user_id, "claude-code-import", service)?;
    ensure_anthropic_compatible(&credential, "Claude Code")?;
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    let original = if path.is_file() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let updated =
        build_claude_settings(&original, &credential, &models, &preferred, "Claude Code")?;
    let backup = backup_and_write(&path, updated.as_bytes())?;
    Ok(AIProviderImportResult {
        ok: true,
        target: "claude-code".to_string(),
        status: "configured".to_string(),
        model_count: models.len(),
        model: preferred,
        config_path: path.to_string_lossy().to_string(),
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
        client_detected,
        ..Default::default()
    })
}

fn import_claude_desktop(
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let credential =
        resolve_credential(options, expected_user_id, "claude-desktop-import", service)?;
    ensure_anthropic_compatible(&credential, "Claude Desktop")?;
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    let base = anthropic_base_url(&credential.access.base_url)?;
    let user_data = claude_desktop_third_party_dir();
    let config_path = claude_desktop_config_path();
    let meta_path = claude_desktop_library_meta_path();
    let client_detected =
        config_path.is_file() || claude_desktop_first_party_dir().is_dir() || user_data.is_dir();

    // 先写条目文件，再让 `_meta.json` 引用它：任何一步失败都不会留下指向空条目的档案。
    let mut meta = claude_desktop_library_meta(&meta_path)?;
    let entry_id =
        claude_desktop_owned_entry_id(&meta).unwrap_or_else(new_claude_config_library_id);
    let entry_path = claude_desktop_library_dir().join(format!("{entry_id}.json"));
    let entry_backup = backup_and_write(
        &entry_path,
        claude_desktop_gateway_entry(&base, &credential, &models)?.as_bytes(),
    )?;

    // 保留用户已有条目，只替换/新增 HiMind 那一条，并让它成为当前生效档案。
    upsert_claude_desktop_entry(&mut meta, &entry_id);
    let meta_backup = backup_and_write(
        &meta_path,
        format!("{}\n", serde_json::to_string_pretty(&Value::Object(meta))?).as_bytes(),
    )?;

    let config_backup = write_claude_desktop_deployment_mode()?;
    Ok(AIProviderImportResult {
        ok: true,
        target: "claude-desktop".to_string(),
        status: "configured".to_string(),
        model_count: models.len(),
        model: preferred,
        config_path: config_path.to_string_lossy().to_string(),
        backup_path: config_backup
            .or(meta_backup)
            .or(entry_backup)
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
        client_detected,
        ..Default::default()
    })
}

/// 读取（或初始化）Claude Desktop 配置库的 `_meta.json`。
///
/// 结构由 Claude Desktop 自己校验：`appliedId` 必须是已存在的条目 id，`entries`
/// 里的每条都要有字符串 `id`/`name`。这里宁可报错也不写坏——写坏了 Claude Desktop
/// 会认为整个本地配置不可用，用户此前的档案也会打不开。
fn claude_desktop_library_meta(
    meta_path: &Path,
) -> Result<serde_json::Map<String, Value>, Box<dyn Error>> {
    let mut meta = read_json_object(meta_path)?.unwrap_or_else(serde_json::Map::new);
    match meta.get("entries") {
        None => {
            meta.insert("entries".to_string(), Value::Array(Vec::new()));
        }
        Some(Value::Array(entries)) => {
            let valid = entries.iter().all(|entry| {
                entry.as_object().is_some_and(|object| {
                    object.get("id").and_then(Value::as_str).is_some()
                        && object.get("name").and_then(Value::as_str).is_some()
                })
            });
            if !valid {
                return Err(format!(
                    "{} 的 entries 结构异常，已停止写入；请在 Claude Desktop 中确认该档案正常后重试",
                    meta_path.display()
                )
                .into());
            }
        }
        Some(_) => {
            return Err(format!(
                "{} 的 entries 不是数组，已停止写入；请在 Claude Desktop 中确认该档案正常后重试",
                meta_path.display()
            )
            .into())
        }
    }
    if !meta.get("appliedId").is_some_and(Value::is_string) {
        meta.insert("appliedId".to_string(), json!(""));
    }
    if !meta.get("isManaged").is_some_and(Value::is_boolean) {
        meta.insert("isManaged".to_string(), json!(false));
    }
    let platform = meta
        .get("platform")
        .and_then(Value::as_str)
        .map(str::to_string);
    if !platform.is_some_and(|value| matches!(value.as_str(), "win32" | "darwin" | "linux")) {
        meta.insert("platform".to_string(), json!(claude_desktop_platform()));
    }
    Ok(meta)
}

fn claude_desktop_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

fn claude_desktop_owned_entry_id(meta: &serde_json::Map<String, Value>) -> Option<String> {
    meta.get("entries")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|entry| {
            let object = entry.as_object()?;
            if object.get("note").and_then(Value::as_str) != Some(CLAUDE_DESKTOP_ENTRY_NOTE) {
                return None;
            }
            let id = object.get("id").and_then(Value::as_str)?.trim();
            is_claude_config_library_id(id).then(|| id.to_string())
        })
}

fn upsert_claude_desktop_entry(meta: &mut serde_json::Map<String, Value>, entry_id: &str) {
    let mut entries = meta
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ours = json!({
        "id": entry_id,
        "name": CLAUDE_DESKTOP_ENTRY_NAME,
        "provider": "gateway",
        "note": CLAUDE_DESKTOP_ENTRY_NOTE,
    });
    match entries
        .iter_mut()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(entry_id))
    {
        Some(slot) => *slot = ours,
        None => entries.push(ours),
    }
    meta.insert("entries".to_string(), Value::Array(entries));
    meta.insert("appliedId".to_string(), json!(entry_id));
}

/// 3P 条目的内容。模型列表交给 Claude Desktop 的自动发现（`GET /v1/models`）：
/// 条目里的 `inferenceModels` 只接受 Anthropic 命名的条目，网关侧的
/// `deepseek-*` / `glm-*` 之类会被丢弃，写进去等于声明了一堆用不了的模型。
///
/// `inferenceCustomHeaders` 带一个来源标记，网关据此只对 Claude Desktop 表面返回
/// Anthropic 形态的路由名（`claude-<档位>-himind-<序号>`，展示名仍是真实模型名）：
/// 客户端的选择器只保留「看起来像 Anthropic」的模型名，其它厂商名会被直接丢弃，
/// 表现为「能发现但选择器为空」。标记让其它客户端继续拿到规范模型名。
fn claude_desktop_gateway_entry(
    base_url: &str,
    credential: &AIClientCredential,
    models: &[String],
) -> Result<String, Box<dyn Error>> {
    // Claude Desktop 的上下文上限不是从 `/v1/models.context_window` 读取；它按
    // 发现到的模型名标记 supports1m，再由 `modelPrefer1mContext` 决定是否采用 1M。
    // 只有本次暴露的全部模型都确实具备 1M 上下文时才打开，避免把 200k 模型放大。
    let prefer_1m = !models.is_empty()
        && models.iter().all(|model| {
            credential
                .model_metadata
                .get(model)
                .and_then(|metadata| metadata.context_window)
                .is_some_and(|context_window| context_window >= 1_000_000)
        });
    let entry = json!({
        "inferenceProvider": "gateway",
        "inferenceGatewayBaseUrl": base_url,
        "inferenceGatewayApiKey": credential.api_key,
        "inferenceGatewayAuthScheme": "bearer",
        "inferenceCredentialKind": "static",
        "modelDiscoveryEnabled": true,
        "modelPrefer1mContext": prefer_1m,
        "inferenceCustomHeaders": { CLAUDE_DESKTOP_SURFACE_HEADER: CLAUDE_DESKTOP_SURFACE_VALUE },
    });
    Ok(format!("{}\n", serde_json::to_string_pretty(&entry)?))
}

/// 把 `deploymentMode` 标记为 3p，并顺手把 1P 档案里的 `mcpServers` 带过去。
///
/// 切换 3P 会让 Claude Desktop 换用 3P 档案目录，用户原有的 MCP 注册如果留在
/// `%APPDATA%\Claude` 就会静默失效，所以这里做一次「只补不覆盖」的搬运。
fn write_claude_desktop_deployment_mode() -> Result<Option<PathBuf>, Box<dyn Error>> {
    let config_path = claude_desktop_config_path();
    let mut root = read_json_object(&config_path)?.unwrap_or_else(serde_json::Map::new);
    root.insert(
        CLAUDE_DESKTOP_DEPLOYMENT_MODE_KEY.to_string(),
        json!(CLAUDE_DESKTOP_THIRD_PARTY_MODE),
    );
    let first_party_dir = claude_desktop_first_party_dir();
    if first_party_dir != claude_desktop_third_party_dir() {
        let first_party = read_json_object(&first_party_dir.join(CLAUDE_DESKTOP_CONFIG_FILE))?
            .and_then(|object| object.get("mcpServers").cloned());
        if let Some(mcp_servers) = first_party {
            let third_party = root
                .entry("mcpServers".to_string())
                .or_insert_with(|| json!({}));
            if let Some(target) = third_party.as_object_mut() {
                if let Some(source) = mcp_servers.as_object() {
                    for (name, value) in source {
                        target.entry(name.clone()).or_insert_with(|| value.clone());
                    }
                }
            }
        }
    }
    backup_and_write(
        &config_path,
        format!("{}\n", serde_json::to_string_pretty(&Value::Object(root))?).as_bytes(),
    )
}

fn build_claude_settings(
    original: &str,
    credential: &AIClientCredential,
    _models: &[String],
    preferred: &str,
    client_name: &str,
) -> Result<String, Box<dyn Error>> {
    let base = anthropic_base_url(&credential.access.base_url)?;
    let mut root = if original.trim().is_empty() {
        serde_json::Map::new()
    } else {
        serde_json::from_str::<Value>(original)
            .map_err(|error| format!("{client_name} settings.json 格式无效：{error}"))?
            .as_object()
            .cloned()
            .ok_or(format!("{client_name} settings.json 顶层必须是 JSON 对象"))?
    };
    let mut env = root
        .entry("env")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or(format!("{client_name} settings.json 的 env 必须是对象"))?
        .clone();
    env.insert(CLAUDE_BASE_URL_ENV.to_string(), json!(base));
    env.insert(CLAUDE_AUTH_TOKEN_ENV.to_string(), json!(credential.api_key));
    env.insert(CLAUDE_MODEL_ENV.to_string(), json!(preferred));
    env.insert(CLAUDE_CUSTOM_MODEL_OPTION.to_string(), json!(preferred));
    let context_tokens = credential_model_metadata(credential, preferred)
        .and_then(|metadata| metadata.context_window)
        .unwrap_or(200_000);
    env.insert(
        CLAUDE_CONTEXT_TOKENS_ENV.to_string(),
        json!(context_tokens.to_string()),
    );
    root.insert("env".to_string(), Value::Object(env));
    Ok(format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(root))?
    ))
}

/// Claude Code 的托管面是 `settings.json` 的 `env` 块里 HiMind 写入的那五个键。
///
/// `env` 里还有用户自己的键（代理、调试开关等），它们不在本清单内，因此用户
/// 新增或修改自己的环境变量不会被判定为漂移。
fn claude_code_managed_fields() -> Option<ManagedFields> {
    current_claude_code_managed_fields().ok().flatten()
}

fn current_claude_code_managed_fields() -> Result<Option<ManagedFields>, ManagedFieldsError> {
    let path = claude_code_settings_path();
    read_claude_env_managed_fields(&path)
}

/// 从 Claude 系客户端的 `env` 块读出 HiMind 托管的键。
fn read_claude_env_managed_fields(
    path: &Path,
) -> Result<Option<ManagedFields>, ManagedFieldsError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ManagedFieldsError::Unparseable(error.to_string())),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let root: Value = serde_json::from_str(&text)
        .map_err(|error| ManagedFieldsError::Unparseable(error.to_string()))?;
    let Some(env) = root.get("env").and_then(Value::as_object) else {
        // 没有 env 块 = 我们写的东西不在了。返回空清单而非 None，
        // 让比对得出「托管字段消失」而不是「文件不可读」。
        return Ok(Some(ManagedFields::default().with_segment("env")));
    };
    let mut fields = ManagedFields::default().with_segment("env");
    for key in claude_env_keys() {
        let Some(value) = env.get(key) else {
            continue;
        };
        if key == CLAUDE_AUTH_TOKEN_ENV {
            fields = fields.with_key(format!("env.{key}"), secret_placeholder());
        } else {
            // `CLAUDE_CODE_MAX_CONTEXT_TOKENS` 写入时是字符串，但用户手工改过的
            // 文件里可能是数字；两种都要能比较。
            let text = value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string());
            fields = fields.with_key(format!("env.{key}"), text);
        }
    }
    Ok(Some(fields))
}

/// Claude Desktop 的托管面是 3P 配置库里的**条目文件**，不是 `_meta.json`——
/// 用户可以在客户端里改档案名或排序，那些都不影响接线是否还指向 HiMind。
fn claude_desktop_managed_fields() -> Option<ManagedFields> {
    claude_desktop_entry_managed_fields().ok().flatten()
}

fn current_claude_desktop_managed_fields() -> Result<Option<ManagedFields>, ManagedFieldsError> {
    claude_desktop_entry_managed_fields()
}

fn claude_desktop_entry_managed_fields() -> Result<Option<ManagedFields>, ManagedFieldsError> {
    let meta_path = claude_desktop_library_meta_path();
    let meta = match read_json_object(&meta_path) {
        Ok(Some(meta)) => meta,
        Ok(None) => return Ok(None),
        Err(error) => return Err(ManagedFieldsError::Unparseable(error.to_string())),
    };
    // 条目 id 由 `_meta.json` 的 note 标记定位：客户端用户重命名档案不影响它。
    let Some(entry_id) = claude_desktop_owned_entry_id(&meta) else {
        return Ok(Some(
            ManagedFields::default().with_segment("configLibrary.entry"),
        ));
    };
    let entry_path = claude_desktop_library_dir().join(format!("{entry_id}.json"));
    let entry = match read_json_object(&entry_path) {
        Ok(Some(entry)) => entry,
        Ok(None) => {
            return Ok(Some(
                ManagedFields::default().with_segment("configLibrary.entry"),
            ))
        }
        Err(error) => return Err(ManagedFieldsError::Unparseable(error.to_string())),
    };
    let mut fields = ManagedFields::default()
        .with_segment("configLibrary.entry")
        .with_key("entry.id", entry_id);
    for key in [
        "inferenceProvider",
        "inferenceGatewayBaseUrl",
        "inferenceGatewayAuthScheme",
        "inferenceCredentialKind",
        "modelDiscoveryEnabled",
        "modelPrefer1mContext",
    ] {
        if let Some(value) = entry.get(key) {
            let text = value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string());
            fields = fields.with_key(format!("entry.{key}"), text);
        }
    }
    if entry.contains_key("inferenceGatewayApiKey") {
        fields = fields.with_key("entry.inferenceGatewayApiKey", secret_placeholder());
    }
    if let Some(headers) = entry
        .get("inferenceCustomHeaders")
        .and_then(Value::as_object)
    {
        if let Some(surface) = headers.get(CLAUDE_DESKTOP_SURFACE_HEADER) {
            fields = fields.with_key(
                "entry.inferenceCustomHeaders.surface",
                surface.as_str().unwrap_or_default().to_string(),
            );
        }
    }
    Ok(Some(fields))
}

fn claude_import_status(path: &Path, target: &str, client_name: &str) -> AIProviderImportStatus {
    let client_detected = path.is_file();
    let models = read_claude_himind_models(path, target).unwrap_or_default();
    let imported = claude_himind_env_present(path);
    AIProviderImportStatus {
        target: target.to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported && models.is_empty() {
            format!("检测到 {client_name} 已配置 HiMind 网关，但缺少模型声明，请重新导入")
        } else if imported {
            format!(
                "已写入 HiMind 网关端点与模型；重启 {client_name} 后生效（模型：{}）",
                models.join(", ")
            )
        } else if client_detected {
            format!("已检测到 {client_name}，尚未导入 HiMind AI")
        } else {
            format!("未检测到 {client_name} 配置，请先安装并启动一次")
        },
        config_path: path.to_string_lossy().to_string(),
        models,
        synced_at: String::new(),
        service: String::new(),
        ..Default::default()
    }
}

fn claude_code_import_status() -> AIProviderImportStatus {
    claude_import_status(&claude_code_settings_path(), "claude-code", "Claude Code")
}

fn claude_desktop_import_status() -> AIProviderImportStatus {
    claude_desktop_status_in(
        &claude_desktop_third_party_dir(),
        &claude_desktop_first_party_dir(),
        claude_desktop_third_party_enabled(),
    )
}

/// Claude Desktop 的导入状态以 3P 配置库为准：条目里有网关地址与凭据即视为已导入，
/// 不再读 1P 时代的 `env.ANTHROPIC_*`（3P 档案下那些键根本不会被读取）。
fn claude_desktop_status_in(
    third_dir: &Path,
    first_dir: &Path,
    active: bool,
) -> AIProviderImportStatus {
    let config_path = third_dir.join(CLAUDE_DESKTOP_CONFIG_FILE);
    let client_detected = first_dir.is_dir() || third_dir.is_dir() || config_path.is_file();
    let library_dir = claude_desktop_library_dir_in(third_dir);
    let entry = read_json_object(&library_dir.join(CLAUDE_DESKTOP_LIBRARY_META_FILE))
        .ok()
        .flatten()
        .and_then(|meta| claude_desktop_owned_entry_id(&meta))
        .and_then(|id| {
            read_json_object(&library_dir.join(format!("{id}.json")))
                .ok()
                .flatten()
        });
    let imported = entry.as_ref().is_some_and(|entry| {
        claude_desktop_entry_text(entry, "inferenceGatewayBaseUrl").is_some()
            && claude_desktop_entry_text(entry, "inferenceGatewayApiKey").is_some()
    });
    let models = entry
        .as_ref()
        .map(claude_desktop_entry_models)
        .unwrap_or_default();
    // 自检：条目存在但结构不完整 / 缺来源标记 / 声明了客户端不认的模型时，
    // 主动报出可读修复建议，避免「看起来已注册、实际选择器为空」的静默失败。
    let warning = if imported {
        entry
            .as_ref()
            .and_then(|entry| claude_desktop_entry_health(entry).warning())
            .unwrap_or_default()
    } else {
        String::new()
    };
    AIProviderImportStatus {
        target: "claude-desktop".to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported && !active {
            "已写入 HiMind 网关档案，但 Claude Desktop 尚未切换到第三方档案；\
             请完全退出（含托盘）后重新启动 Claude Desktop"
                .to_string()
        } else if imported {
            "已写入 HiMind 网关档案；模型由网关自动发现，改动需完全退出（含托盘）\
             后重新启动 Claude Desktop 才生效"
                .to_string()
        } else if client_detected {
            "已检测到 Claude Desktop，尚未导入 HiMind AI".to_string()
        } else {
            "未检测到 Claude Desktop 配置，请先安装并启动一次".to_string()
        },
        config_path: config_path.to_string_lossy().to_string(),
        models,
        synced_at: String::new(),
        service: String::new(),
        warning,
        ..Default::default()
    }
}

fn claude_desktop_library_dir_in(third_dir: &Path) -> PathBuf {
    third_dir.join(CLAUDE_DESKTOP_CONFIG_LIBRARY_DIR)
}

fn claude_desktop_entry_text(entry: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// 条目里的 `inferenceModels` 只接受 Anthropic 命名的条目，因此 HiMind 条目通常不带它，
/// 模型交给网关的 `GET /v1/models` 自动发现；这里只做只读回显。
fn claude_desktop_entry_models(entry: &serde_json::Map<String, Value>) -> Vec<String> {
    entry
        .get("inferenceModels")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item {
                    Value::String(name) => Some(name.trim().to_string()),
                    Value::Object(object) => object
                        .get("name")
                        .and_then(Value::as_str)
                        .map(|name| name.trim().to_string()),
                    _ => None,
                })
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// 生效 3P 条目的自检结论。对齐 cc-switch 对网关类条目做的 expected/actual 与
/// stale 检查：注册动作本身正确，但条目可能被其它工具改写、或由旧版本 Agent 写入，
/// 于是出现「状态看起来已注册、实际会失败」的配置。
///
/// 最典型的是漏掉来源标记头（`X-Himind-Surface`）：网关会回规范模型名
/// （`deepseek-*`），而 Claude Desktop 的选择器只保留 Anthropic 形态的名字，
/// 表现为「能发现模型但选择器为空」。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ClaudeDesktopEntryHealth {
    provider_ok: bool,
    base_url_ok: bool,
    api_key_ok: bool,
    auth_ok: bool,
    surface_ok: bool,
    stale_models: bool,
}

impl ClaudeDesktopEntryHealth {
    fn is_healthy(&self) -> bool {
        self.provider_ok
            && self.base_url_ok
            && self.api_key_ok
            && self.auth_ok
            && self.surface_ok
            && !self.stale_models
    }

    /// 首个问题的用户可读修复建议；自检通过时返回 `None`。
    fn warning(&self) -> Option<String> {
        if !(self.provider_ok && self.base_url_ok && self.api_key_ok && self.auth_ok) {
            return Some(
                "HiMind 网关档案字段不完整（缺少提供方/网关地址/凭据/认证方式），\
                 可能已被其它工具改写；请在 Claude Desktop 停止使用该档案后重新注册"
                    .to_string(),
            );
        }
        if !self.surface_ok {
            return Some(
                "HiMind 网关档案缺少来源标记（X-Himind-Surface），网关会回规范模型名，\
                 Claude Desktop 的模型选择器可能为空；请重新注册 Claude Desktop"
                    .to_string(),
            );
        }
        if self.stale_models {
            return Some(
                "HiMind 网关档案声明了非 Anthropic 形态的模型名，客户端可能整组拒收；\
                 请重新注册 Claude Desktop"
                    .to_string(),
            );
        }
        None
    }
}

fn claude_desktop_entry_health(entry: &serde_json::Map<String, Value>) -> ClaudeDesktopEntryHealth {
    let surface_ok = entry
        .get("inferenceCustomHeaders")
        .and_then(Value::as_object)
        .is_some_and(|headers| {
            headers.iter().any(|(key, value)| {
                key.eq_ignore_ascii_case(CLAUDE_DESKTOP_SURFACE_HEADER)
                    && value.as_str().map(str::trim) == Some(CLAUDE_DESKTOP_SURFACE_VALUE)
            })
        });
    let stale_models = entry
        .get("inferenceModels")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(|item| !claude_desktop_model_is_safe(item)));
    ClaudeDesktopEntryHealth {
        provider_ok: entry.get("inferenceProvider").and_then(Value::as_str) == Some("gateway"),
        base_url_ok: claude_desktop_entry_text(entry, "inferenceGatewayBaseUrl").is_some(),
        api_key_ok: claude_desktop_entry_text(entry, "inferenceGatewayApiKey").is_some(),
        auth_ok: entry
            .get("inferenceGatewayAuthScheme")
            .and_then(Value::as_str)
            == Some("bearer"),
        surface_ok,
        stale_models,
    }
}

/// 条目声明的模型名只有 Anthropic 形态才不会被 Claude Desktop 的校验器丢弃或拒收。
/// 与 [cc-switch] 的 `is_claude_safe_model_id` 同口径：`claude-<角色>-<标识>`，角色限
/// sonnet/opus/haiku/fable（客户端 fail-all 校验器的角色白名单）。
fn claude_desktop_model_is_safe(item: &Value) -> bool {
    let name = match item {
        Value::String(name) => name.as_str(),
        Value::Object(object) => object.get("name").and_then(Value::as_str).unwrap_or(""),
        _ => "",
    };
    let normalized = name.trim().to_ascii_lowercase();
    let Some(tail) = normalized
        .strip_prefix("anthropic/claude-")
        .or_else(|| normalized.strip_prefix("claude-"))
    else {
        return false;
    };
    ["sonnet-", "opus-", "haiku-", "fable-"]
        .iter()
        .any(|role| tail.strip_prefix(role).is_some_and(|rest| !rest.is_empty()))
}

fn claude_himind_env_present(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .is_some_and(|root| {
            root.get("env")
                .and_then(|value| value.get(CLAUDE_BASE_URL_ENV))
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty())
                && root
                    .get("env")
                    .and_then(|value| value.get(CLAUDE_AUTH_TOKEN_ENV))
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.trim().is_empty())
        })
}

fn read_claude_himind_models(path: &Path, _target: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let content = fs::read_to_string(path)?;
    let root: Value = serde_json::from_str(&content)?;
    let mut models = Vec::new();
    if let Some(model) = root
        .get("env")
        .and_then(|value| value.get(CLAUDE_MODEL_ENV))
        .and_then(Value::as_str)
    {
        if !model.trim().is_empty() {
            models.push(model.trim().to_string());
        }
    }
    Ok(models)
}

/// Claude Code 的导入会接管 env 下的 4 个 ANTHROPIC_* 键与上下文窗口键。用户原本就配过这些键时，
/// 取消导入必须还原原值，而不是直接删除。
fn claude_owned_snapshot(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    Some(json!({ "settings": text }))
}

/// Claude Desktop 的导入只改配置库里的 HiMind 条目与 `_meta.json`，快照留给取消时
/// 原样还原；`deploymentMode` 与用户的其它条目、`mcpServers` 都不在快照范围内，
/// 因为它们本就不该被导入动作改写。
fn claude_desktop_owned_snapshot() -> Option<Value> {
    let meta_path = claude_desktop_library_meta_path();
    let meta_text = fs::read_to_string(&meta_path).ok()?;
    let entry_id = read_json_object(&meta_path)
        .ok()
        .flatten()
        .and_then(|meta| claude_desktop_owned_entry_id(&meta));
    let entry_text = entry_id.as_ref().and_then(|id| {
        fs::read_to_string(claude_desktop_library_dir().join(format!("{id}.json"))).ok()
    });
    Some(json!({
        "meta": meta_text,
        "entry_id": entry_id,
        "entry": entry_text,
    }))
}

fn cancel_claude_code(
    restore: Option<&Value>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    cancel_claude_settings(
        &claude_code_settings_path(),
        "claude-code",
        "Claude Code",
        restore,
    )
}

/// 取消 Claude Desktop 导入：只做减法，移除 HiMind 自己的配置库条目并修正 `appliedId`，
/// 其余条目、`deploymentMode` 与 `mcpServers` 保持用户原样。
fn cancel_claude_desktop(
    restore: Option<&Value>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    cancel_claude_desktop_in(
        &claude_desktop_third_party_dir(),
        &claude_desktop_first_party_dir(),
        restore,
    )
}

fn cancel_claude_desktop_in(
    third_dir: &Path,
    first_dir: &Path,
    restore: Option<&Value>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let meta_path = third_dir
        .join(CLAUDE_DESKTOP_CONFIG_LIBRARY_DIR)
        .join(CLAUDE_DESKTOP_LIBRARY_META_FILE);
    let library_dir = claude_desktop_library_dir_in(third_dir);
    let config_path = third_dir.join(CLAUDE_DESKTOP_CONFIG_FILE);
    let client_detected = config_path.is_file() || third_dir.is_dir() || first_dir.is_dir();
    let not_imported = |client_detected: bool| AIProviderImportCancelResult {
        ok: true,
        target: "claude-desktop".to_string(),
        status: "not_imported".to_string(),
        changed: false,
        client_detected,
        detail: "Claude Desktop 当前没有 HiMind 导入记录".to_string(),
        backup_path: String::new(),
    };

    let Some(mut meta) = read_json_object(&meta_path)? else {
        return Ok(not_imported(client_detected));
    };
    let owned_id = claude_desktop_owned_entry_id(&meta);
    let snapshot_meta = restore
        .and_then(|value| value.get("meta"))
        .and_then(Value::as_str);
    let mut backup: Option<PathBuf> = None;
    let mut changed = false;

    if let Some(original) = snapshot_meta {
        // 有快照：还原 `_meta.json`，并还原（或删除）快照记录的那条条目文件。
        let restored_id = restore
            .and_then(|value| value.get("entry_id"))
            .and_then(Value::as_str)
            .filter(|id| is_claude_config_library_id(id));
        if let Some(id) = restored_id {
            let entry_path = library_dir.join(format!("{id}.json"));
            match restore
                .and_then(|value| value.get("entry"))
                .and_then(Value::as_str)
            {
                Some(text) => {
                    backup = backup_and_write(&entry_path, text.as_bytes())?;
                    changed = true;
                }
                None if entry_path.is_file() => {
                    remove_client_file(&entry_path)?;
                    changed = true;
                }
                None => {}
            }
        }
        if fs::read_to_string(&meta_path).ok().as_deref() != Some(original) {
            backup = backup_and_write(&meta_path, original.as_bytes())?;
            changed = true;
        }
    } else if let Some(id) = owned_id {
        let entries = meta
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let remaining: Vec<Value> = entries
            .iter()
            .filter(|entry| {
                entry.get("note").and_then(Value::as_str) != Some(CLAUDE_DESKTOP_ENTRY_NOTE)
            })
            .cloned()
            .collect();
        let applied_points_to_us =
            meta.get("appliedId").and_then(Value::as_str) == Some(id.as_str());
        if remaining.len() != entries.len() || applied_points_to_us {
            if applied_points_to_us {
                let next = remaining
                    .first()
                    .and_then(|entry| entry.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                meta.insert("appliedId".to_string(), json!(next));
            }
            meta.insert("entries".to_string(), Value::Array(remaining));
            backup = backup_and_write(
                &meta_path,
                format!("{}\n", serde_json::to_string_pretty(&Value::Object(meta))?).as_bytes(),
            )?;
            changed = true;
        }
        let entry_path = library_dir.join(format!("{id}.json"));
        if entry_path.is_file() {
            remove_client_file(&entry_path)?;
            changed = true;
        }
    } else {
        return Ok(not_imported(client_detected));
    }

    Ok(AIProviderImportCancelResult {
        ok: true,
        target: "claude-desktop".to_string(),
        status: if changed { "cancelled" } else { "not_imported" }.to_string(),
        changed,
        client_detected,
        detail: if changed {
            "已从 Claude Desktop 移除 HiMind 网关档案；完全退出（含托盘）后重新启动生效".to_string()
        } else {
            "Claude Desktop 当前没有 HiMind 导入记录".to_string()
        },
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
    })
}

fn cancel_claude_settings(
    path: &Path,
    target: &str,
    client_name: &str,
    restore: Option<&Value>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let client_detected = path.is_file();
    let original = if path.is_file() {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    let previous = restore
        .and_then(|value| value.get("settings"))
        .and_then(Value::as_str);
    let (updated, removed) = strip_claude_himind(&original, client_name, previous)?;
    let backup = if removed {
        backup_and_write(path, updated.as_bytes())?
    } else {
        None
    };
    Ok(AIProviderImportCancelResult {
        ok: true,
        target: target.to_string(),
        status: if removed { "cancelled" } else { "not_imported" }.to_string(),
        changed: removed,
        client_detected,
        detail: if removed {
            format!("已从 {client_name} 移除 HiMind 网关端点与凭据")
        } else {
            format!("{client_name} 当前没有 HiMind 导入记录")
        },
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
    })
}

// 移除 HiMind 写入的 ANTHROPIC_* 键：有快照时还原用户原值，没有快照（旧簿记）
// 时按原行为删除；用户其他配置原样保留。
fn strip_claude_himind(
    original: &str,
    client_name: &str,
    previous: Option<&str>,
) -> Result<(String, bool), Box<dyn Error>> {
    if original.trim().is_empty() {
        return Ok((String::new(), false));
    }
    let mut root = serde_json::from_str::<Value>(original).map_err(|_| {
        format!("{client_name} settings.json 格式无效，已停止取消导入且未覆盖原文件")
    })?;
    let previous_root = previous
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let object = root
        .as_object_mut()
        .ok_or(format!("{client_name} settings.json 顶层必须是 JSON 对象"))?;
    let mut changed = false;
    if let Some(env) = object.get_mut("env").and_then(Value::as_object_mut) {
        let previous_env = previous_root
            .as_ref()
            .and_then(|root| root.get("env"))
            .and_then(Value::as_object);
        for key in claude_env_keys() {
            match previous_env.and_then(|env| env.get(key)) {
                Some(original_value) => {
                    if env.get(key) == Some(original_value) {
                        continue;
                    }
                    env.insert(key.to_string(), original_value.clone());
                    changed = true;
                }
                None => {
                    if env.remove(key).is_some() {
                        changed = true;
                    }
                }
            }
        }
        if env.is_empty() {
            object.remove("env");
        }
    }
    Ok((
        format!("{}\n", serde_json::to_string_pretty(&root)?),
        changed,
    ))
}

// ---- OpenCode ----
// OpenCode 全局配置为 ~/.config/opencode/opencode.json（OPENCODE_CONFIG 可指定自定义
// 配置文件）。自定义供应商写在 provider.<id>：npm 指定 AI SDK 适配包、options 携带
// apiKey/baseURL、models 声明模型目录。配置分层合并（全局 + 项目），因此这里只接管
// provider.himind，mcp、permission、theme 等用户配置原样保留。OpenCode 官方支持
// JSON 与 JSONC，读取时容忍注释与尾随逗号，写回为等价的标准 JSON（写入前必有备份）。
fn opencode_config_path() -> PathBuf {
    if let Some(path) = env::var_os("OPENCODE_CONFIG") {
        return PathBuf::from(path);
    }
    opencode_config_dir().join("opencode.json")
}

fn opencode_config_dir() -> PathBuf {
    user_home().join(".config").join("opencode")
}

fn opencode_client_detected(path: &Path) -> bool {
    path.is_file() || opencode_config_dir().is_dir() || env::var_os("OPENCODE_CONFIG").is_some()
}

fn opencode_npm_for_protocol(protocol: &str) -> Result<&'static str, Box<dyn Error>> {
    match protocol.trim() {
        "openai-chat" => Ok(OPENCODE_NPM_OPENAI_COMPATIBLE),
        "anthropic" => Ok(OPENCODE_NPM_ANTHROPIC),
        // 与 resolve_credential 的默认协议保持一致：空值与未知值按 Responses 处理。
        _ => Ok(OPENCODE_NPM_OPENAI_RESPONSES),
    }
}

/// AI SDK 的 Anthropic Provider 默认 `baseURL` 是 `https://api.anthropic.com/v1`，
/// 请求路径为 `{baseURL}/messages`；而 Claude Code / DSH 用的是 Anthropic SDK 约定
/// （`baseURL` 后自动追加 `/v1/messages`）。同一份服务地址写入 OpenCode 前必须补上
/// `/v1`，否则请求会落到 `/messages`。
fn opencode_anthropic_base_url(value: &str) -> Result<String, Box<dyn Error>> {
    let base = normalized_base_url(value)?;
    let base = base
        .strip_suffix("/messages")
        .map(str::to_string)
        .unwrap_or(base);
    let root = crate::store::ai_services::anthropic_api_root(&base);
    Ok(format!("{root}/v1"))
}

fn import_opencode(
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let path = opencode_config_path();
    let client_detected = opencode_client_detected(&path);
    let credential = resolve_credential(options, expected_user_id, "opencode-import", service)?;
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    let original = if path.is_file() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let updated = build_opencode_config(&original, &credential, &models)?;
    let backup = backup_and_write(&path, updated.as_bytes())?;
    Ok(AIProviderImportResult {
        ok: true,
        target: "opencode".to_string(),
        status: "configured".to_string(),
        model_count: models.len(),
        model: preferred,
        config_path: path.to_string_lossy().to_string(),
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
        client_detected,
        ..Default::default()
    })
}

fn build_opencode_config(
    original: &str,
    credential: &AIClientCredential,
    models: &[String],
) -> Result<String, Box<dyn Error>> {
    let protocol = credential.access.protocol.trim();
    let npm = opencode_npm_for_protocol(protocol)?;
    let endpoint = if protocol == "anthropic" {
        opencode_anthropic_base_url(&credential.access.base_url)?
    } else {
        normalized_base_url(&credential.access.base_url)?
    };
    let mut root = if original.trim().is_empty() {
        serde_json::Map::new()
    } else {
        serde_json::from_str::<Value>(&crate::app::mcp_targets::strip_jsonc_comments(original))
            .map_err(|error| format!("OpenCode opencode.json 格式无效：{error}"))?
            .as_object()
            .cloned()
            .ok_or("OpenCode opencode.json 顶层必须是 JSON 对象")?
    };
    let mut providers = match root.remove("provider") {
        Some(value) => value
            .as_object()
            .cloned()
            .ok_or("OpenCode opencode.json 的 provider 必须是对象")?,
        None => serde_json::Map::new(),
    };
    let catalog = models
        .iter()
        .map(|model| {
            let metadata = model_metadata_or_known(credential, model);
            // OpenCode 2.2.2 遇到“带 `/` 的网关模型 ID + limit”时会静默丢弃
            // 整个 provider。模型 key 必须保持网关暴露 ID 原样，否则请求会带
            // 本地别名发送并被网关拒绝为 unknown_model；因此只保留 ID/名称与
            // capabilities，不在 OpenCode 侧声明上下文 limit。
            let mut entry = json!({ "name": model });
            if !metadata.input_modalities.is_empty() {
                entry["capabilities"] = json!({
                    "input": metadata.input_modalities,
                    "output": ["text"],
                });
            }
            (model.clone(), entry)
        })
        .collect::<serde_json::Map<String, Value>>();
    providers.insert(
        OPENCODE_PROVIDER_ID.to_string(),
        json!({
            "name": MANAGED_VENDOR,
            "npm": npm,
            "options": {
                "baseURL": endpoint,
                "apiKey": credential.api_key,
            },
            "models": Value::Object(catalog),
        }),
    );
    root.insert("provider".to_string(), Value::Object(providers));
    Ok(format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(root))?
    ))
}

fn read_opencode_config(path: &Path) -> Option<Value> {
    let content = fs::read_to_string(path).ok()?;
    if content.trim().is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(&crate::app::mcp_targets::strip_jsonc_comments(&content)).ok()
}

fn opencode_himind_provider_present(path: &Path) -> bool {
    read_opencode_config(path).is_some_and(|root| {
        root.get("provider")
            .and_then(|value| value.get(OPENCODE_PROVIDER_ID))
            .is_some()
    })
}

fn read_opencode_himind_models(path: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let root = read_opencode_config(path).ok_or("OpenCode opencode.json 无法解析")?;
    Ok(root
        .get("provider")
        .and_then(|value| value.get(OPENCODE_PROVIDER_ID))
        .and_then(|value| value.get("models"))
        .and_then(Value::as_object)
        .map(|models| models.keys().cloned().collect())
        .unwrap_or_default())
}

/// OpenCode 的托管面只有 `provider.himind` 这一段：npm 包（决定讲哪套协议）、
/// 端点、凭据和模型目录。`mcp`、`permission`、`theme` 等用户配置不在清单内。
fn opencode_current_managed_fields() -> Result<Option<ManagedFields>, ManagedFieldsError> {
    let path = opencode_config_path();
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ManagedFieldsError::Unparseable(error.to_string())),
    };
    if content.trim().is_empty() {
        return Ok(None);
    }
    let root: Value =
        serde_json::from_str(&crate::app::mcp_targets::strip_jsonc_comments(&content))
            .map_err(|error| ManagedFieldsError::Unparseable(error.to_string()))?;
    let Some(provider) = root
        .get("provider")
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(OPENCODE_PROVIDER_ID))
        .and_then(Value::as_object)
    else {
        // provider 段还在、只有 himind 没了，也算托管段消失。
        return Ok(Some(
            ManagedFields::default().with_segment("provider.himind"),
        ));
    };
    let mut fields = ManagedFields::default().with_segment("provider.himind");
    if let Some(npm) = provider.get("npm").and_then(Value::as_str) {
        fields = fields.with_key("provider.himind.npm", npm);
    }
    if let Some(options) = provider.get("options").and_then(Value::as_object) {
        if let Some(base_url) = options.get("baseURL").and_then(Value::as_str) {
            fields = fields.with_key("provider.himind.options.baseURL", base_url);
        }
        if options.contains_key("apiKey") {
            fields = fields.with_key("provider.himind.options.apiKey", secret_placeholder());
        }
    }
    let models = provider
        .get("models")
        .and_then(Value::as_object)
        .map(|models| {
            let mut names = models.keys().cloned().collect::<Vec<_>>();
            names.sort();
            names
        })
        .unwrap_or_default();
    fields = fields.with_key("provider.himind.models", models.join(","));
    Ok(Some(fields))
}

fn opencode_import_status() -> AIProviderImportStatus {
    let path = opencode_config_path();
    let client_detected = opencode_client_detected(&path);
    let models = read_opencode_himind_models(&path).unwrap_or_default();
    let imported = !models.is_empty() || opencode_himind_provider_present(&path);
    AIProviderImportStatus {
        target: "opencode".to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported && models.is_empty() {
            "检测到 OpenCode 已配置 HiMind 供应商，但缺少模型条目，请重新导入".to_string()
        } else if imported {
            format!(
                "已写入 {} 个 HiMind 模型；重启 OpenCode 后可在 /models 选择",
                models.len()
            )
        } else if client_detected {
            "已检测到 OpenCode，尚未导入 HiMind AI".to_string()
        } else {
            "未检测到 OpenCode 配置目录，请先运行一次 opencode".to_string()
        },
        config_path: path.to_string_lossy().to_string(),
        models,
        synced_at: String::new(),
        service: String::new(),
        ..Default::default()
    }
}

fn cancel_opencode(
    restore: Option<&Value>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let path = opencode_config_path();
    let client_detected = opencode_client_detected(&path);
    let original = if path.is_file() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let (updated, removed) = strip_opencode_himind_with_restore(&original, restore)?;
    let backup = if removed {
        backup_and_write(&path, updated.as_bytes())?
    } else {
        None
    };
    Ok(AIProviderImportCancelResult {
        ok: true,
        target: "opencode".to_string(),
        status: if removed { "cancelled" } else { "not_imported" }.to_string(),
        changed: removed,
        client_detected,
        detail: if removed {
            "已从 OpenCode 移除 HiMind 供应商配置".to_string()
        } else {
            "OpenCode 当前没有 HiMind 导入记录".to_string()
        },
        backup_path: backup
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default(),
    })
}

fn strip_opencode_himind_with_restore(
    original: &str,
    restore: Option<&Value>,
) -> Result<(String, bool), Box<dyn Error>> {
    let (mut updated, mut removed) = strip_opencode_himind(original)?;
    if !updated.trim().is_empty() {
        let mut root: Value = serde_json::from_str(&updated)?;
        if root
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| model.starts_with("himind/"))
        {
            match restore
                .and_then(|value| value.get("model"))
                .filter(|value| !value.is_null())
            {
                Some(model) => {
                    root["model"] = model.clone();
                }
                None => {
                    root.as_object_mut().unwrap().remove("model");
                }
            }
            updated = format!("{}\n", serde_json::to_string_pretty(&root)?);
            removed = true;
        }
    }
    Ok((updated, removed))
}

// 只移除 HiMind 明确写入的 provider.himind，其他供应商与用户配置原样保留。
fn strip_opencode_himind(original: &str) -> Result<(String, bool), Box<dyn Error>> {
    if original.trim().is_empty() {
        return Ok((String::new(), false));
    }
    let mut root =
        serde_json::from_str::<Value>(&crate::app::mcp_targets::strip_jsonc_comments(original))
            .map_err(|_| "OpenCode opencode.json 格式无效，已停止取消导入且未覆盖原文件")?;
    let object = root
        .as_object_mut()
        .ok_or("OpenCode opencode.json 顶层必须是 JSON 对象")?;
    let mut changed = false;
    if let Some(providers) = object.get_mut("provider").and_then(Value::as_object_mut) {
        if providers.remove(OPENCODE_PROVIDER_ID).is_some() {
            changed = true;
        }
        if providers.is_empty() {
            object.remove("provider");
        }
    }
    Ok((
        format!("{}\n", serde_json::to_string_pretty(&root)?),
        changed,
    ))
}

// ---- 声明式适配表：JSON/YAML 文本配置文件 ----
//
// 与 MCP 侧的 mcp_targets::json_target_definitions() 同构：只要客户端把
// 「端点 + 令牌 + 模型列表」放在自己的文本配置里，接入就只是数据行，
// 检测、保留式合并、备份、状态与卸载复用同一套实现。
//
// 边界（不在本表内，继续保留手写适配器）：
// - 配置不是 JSON/YAML 文本（Codex 的 TOML、CC Switch 的 SQLite）；
// - 密钥不进配置文件，只能走系统钥匙串或环境变量：Goose 的 config.yaml
//   明确忽略 provider key（官方文档：a key placed there is ignored），声明式
//   provider 也只有 api_key_env / auth.command 两种取钥方式；Zed 的
//   language_models 里没有密钥字段；
// - 客户端把 provider / model / 密钥存在自己的状态快照里，且优先级高于配置文件
//   （Cline 的 VS Code 扩展读 globalState.json 与 secrets.json，配置文件只在
//   CLI 与首次启动时被读）。
const CONTINUE_GLOBAL_DIR_ENV: &str = "CONTINUE_GLOBAL_DIR";
const CONTINUE_CONFIG_OVERRIDE_ENV: &str = "HIMIND_CONTINUE_CONFIG";
const CONTINUE_HIMIND_PREFIX: &str = "himind/";
const AIDER_CONFIG_OVERRIDE_ENV: &str = "HIMIND_AIDER_CONFIG";
const AIDER_HIMIND_PREFIX: &str = "himind/";
const AIDER_OPENAI_BASE_KEY: &str = "openai-api-base";
const AIDER_OPENAI_KEY_KEY: &str = "openai-api-key";
const AIDER_MODEL_KEY: &str = "model";
const AIDER_ALIAS_KEY: &str = "alias";
const CRUSH_CONFIG_OVERRIDE_ENV: &str = "HIMIND_CRUSH_CONFIG";
const QODER_CONFIG_OVERRIDE_ENV: &str = "HIMIND_QODER_CONFIG";
const QODER_CN_CONFIG_OVERRIDE_ENV: &str = "HIMIND_QODERCN_CONFIG";
const ZCODE_CONFIG_OVERRIDE_ENV: &str = "HIMIND_ZCODE_CONFIG";
const ZCODE_PROVIDER_CONFIG_OVERRIDE_ENV: &str = "HIMIND_ZCODE_PROVIDER_CONFIG";
/// 声明式客户端统一以 `himind` 作为 provider id / 目录名，卸载按它判定归属。
const DECLARATIVE_PROVIDER_ID: &str = "himind";
/// Qoder 选择自定义模型用 `<provider>/<model>` 形式，与 Continue / Aider 共用前缀。
const DECLARATIVE_MODEL_PREFIX: &str = "himind/";
/// Crush 的模型条目要填上下文窗口，HiMind 凭据只下发模型 id，没有元数据可查；
/// 缺省值取 200000，与 magpie 对未标注模型的兜底一致。窗口偏大只会推迟客户端
/// 的自动压缩，偏小会提前截断上下文，因此宁可取客户端常见上限。
const DECLARATIVE_MODEL_CONTEXT_WINDOW: u64 = 200_000;
/// Crush 的 `default_max_tokens` 是每次回复的默认上限，magpie 固定写 16384。
const CRUSH_DEFAULT_MAX_TOKENS: u64 = 16_384;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProviderConfigFormat {
    Json,
    Yaml,
}

/// 一个目标要写的配置文件。
///
/// 列表顺序即写入顺序，**第 0 项是主配置**：状态、模型列表与卸载判定只认它，
/// 其余文件随主配置同步写入与清理（例如 ZCode 的 provider 规则文件）。
#[derive(Clone)]
struct ProviderConfigFile {
    path: PathBuf,
    layout: ProviderConfigLayout,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProviderConfigLayout {
    /// Continue：models[] 数组，条目为 {name, provider, model, apiBase, apiKey, roles}。
    ContinueModels,
    /// Aider：顶层 openai-api-base / openai-api-key / model 标量，加 alias[] 列表。
    AiderConf,
    /// Crush：providers.<id> 的 provider 对象，加 models.large / models.small 槽位。
    CrushConfig,
    /// Qoder：providers.<id> 的 provider 对象，加 model.name 的 `<id>/<model>` 选择。
    QoderSettings,
    /// ZCode 主配置：provider.<id> 的 provider 对象（kind 为 anthropic）。
    ZCodeConfig,
    /// ZCode 规则文件：providerConfigRules / modelConfigRules 里的按 id 归组规则。
    ZCodeProviderRules,
}

/// 客户端配置面能吃下的线格式。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProviderProtocolSupport {
    /// 只有 chat / responses 两种线格式，导入 Anthropic 服务前必须拦下。
    OpenAiOnly,
    /// 只有 Anthropic Messages（ZCode 的 provider kind 固定为 anthropic）。
    AnthropicOnly,
    /// 两种都吃得下（Continue 按协议切 provider）。
    Both,
}

struct AiProviderTargetDefinition {
    id: &'static str,
    display_name: &'static str,
    /// 该目标要写的全部配置文件；第 0 项是主配置，不存在时返回将要创建的路径。
    config_files: fn() -> Vec<ProviderConfigFile>,
    /// 客户端自身的安装/初始化探测，用于 client_detected。
    detected: fn() -> bool,
    /// 该客户端配置面支持的线格式。
    protocol_support: ProviderProtocolSupport,
    not_detected_hint: &'static str,
    import_summary: &'static str,
    remove_summary: &'static str,
}

static CONTINUE_TARGET: AiProviderTargetDefinition = AiProviderTargetDefinition {
    id: "continue",
    display_name: "Continue",
    config_files: continue_config_files,
    detected: continue_client_detected,
    protocol_support: ProviderProtocolSupport::Both,
    not_detected_hint: "未检测到 Continue 配置目录，请先安装 Continue 扩展并运行一次",
    import_summary: "写入 Continue config 的 models 中 himind/* 模型",
    remove_summary: "移除 Continue config 中的 himind/* 模型",
};

static AIDER_TARGET: AiProviderTargetDefinition = AiProviderTargetDefinition {
    id: "aider",
    display_name: "Aider",
    config_files: aider_config_files,
    detected: aider_client_detected,
    protocol_support: ProviderProtocolSupport::OpenAiOnly,
    // Aider 的 Anthropic 端点只能走环境变量，配置文件里没有对应的基址键。
    not_detected_hint: "未检测到 Aider，请先安装 aider 并运行一次",
    import_summary: "写入 Aider .aider.conf.yml 的端点、密钥与 himind/* 别名",
    remove_summary: "移除 Aider .aider.conf.yml 的端点、密钥与 himind/* 别名",
};

static CRUSH_TARGET: AiProviderTargetDefinition = AiProviderTargetDefinition {
    id: "crush",
    display_name: "Crush",
    config_files: crush_config_files,
    detected: crush_client_detected,
    protocol_support: ProviderProtocolSupport::OpenAiOnly,
    not_detected_hint: "未检测到 Crush 配置目录，请先安装 Crush 并运行一次",
    import_summary: "写入 Crush crush.json 的 providers.himind 与 large/small 模型槽位",
    remove_summary: "移除 Crush crush.json 的 providers.himind 与 large/small 槽位",
};

static QODER_TARGET: AiProviderTargetDefinition = AiProviderTargetDefinition {
    id: "qoder",
    display_name: "Qoder",
    config_files: qoder_config_files,
    detected: qoder_client_detected,
    protocol_support: ProviderProtocolSupport::OpenAiOnly,
    not_detected_hint: "未检测到 Qoder 配置目录，请先安装 Qoder CLI 并运行一次",
    import_summary: "写入 Qoder settings.json 的 providers.himind 与默认模型",
    remove_summary: "移除 Qoder settings.json 的 providers.himind 与 himind/* 默认模型",
};

static QODER_CN_TARGET: AiProviderTargetDefinition = AiProviderTargetDefinition {
    id: "qoder-cn",
    display_name: "Qoder CN",
    config_files: qoder_cn_config_files,
    detected: qoder_cn_client_detected,
    protocol_support: ProviderProtocolSupport::OpenAiOnly,
    not_detected_hint: "未检测到 Qoder CN 配置目录，请先安装 Qoder CN CLI 并运行一次",
    import_summary: "写入 Qoder CN settings.json 的 providers.himind 与默认模型",
    remove_summary: "移除 Qoder CN settings.json 的 providers.himind 与 himind/* 默认模型",
};

static ZCODE_TARGET: AiProviderTargetDefinition = AiProviderTargetDefinition {
    id: "zcode",
    display_name: "ZCode",
    config_files: zcode_config_files,
    detected: zcode_client_detected,
    // ZCode 自定义 provider 的 kind 只有 anthropic 一种，端点按 /v1/messages 请求。
    protocol_support: ProviderProtocolSupport::AnthropicOnly,
    not_detected_hint: "未检测到 ZCode 配置目录，请先安装 ZCode 并运行一次",
    import_summary: "写入 ZCode config.json 与 provider_config.json 的 himind provider",
    remove_summary: "移除 ZCode config.json 与 provider_config.json 中的 himind provider",
};

static PROVIDER_TARGETS: &[&AiProviderTargetDefinition] = &[
    &CONTINUE_TARGET,
    &AIDER_TARGET,
    &CRUSH_TARGET,
    &QODER_TARGET,
    &QODER_CN_TARGET,
    &ZCODE_TARGET,
];

static CONTINUE_ADAPTER: ProviderConfigAdapter = ProviderConfigAdapter(&CONTINUE_TARGET);
static AIDER_ADAPTER: ProviderConfigAdapter = ProviderConfigAdapter(&AIDER_TARGET);
static CRUSH_ADAPTER: ProviderConfigAdapter = ProviderConfigAdapter(&CRUSH_TARGET);
static QODER_ADAPTER: ProviderConfigAdapter = ProviderConfigAdapter(&QODER_TARGET);
static QODER_CN_ADAPTER: ProviderConfigAdapter = ProviderConfigAdapter(&QODER_CN_TARGET);
static ZCODE_ADAPTER: ProviderConfigAdapter = ProviderConfigAdapter(&ZCODE_TARGET);

/// 声明式适配表的适配器：定义即行为，不承载客户端专有逻辑。
struct ProviderConfigAdapter(&'static AiProviderTargetDefinition);

fn declarative_provider_adapters() -> Vec<&'static dyn AIClientAdapter> {
    vec![
        &CONTINUE_ADAPTER,
        &AIDER_ADAPTER,
        &CRUSH_ADAPTER,
        &QODER_ADAPTER,
        &QODER_CN_ADAPTER,
        &ZCODE_ADAPTER,
    ]
}

fn provider_target_definition(id: &str) -> Option<&'static AiProviderTargetDefinition> {
    PROVIDER_TARGETS
        .iter()
        .copied()
        .find(|definition| definition.id == id.trim())
}

// Continue 1.0 以 ~/.continue/config.yaml 为主配置；config.json 仍在读取范围内，
// 只有 config.yaml 不存在时才会回落到它，因此两份都在时写 config.yaml 会顶掉旧配置。
fn continue_config_dir() -> PathBuf {
    if let Some(dir) = env::var_os(CONTINUE_GLOBAL_DIR_ENV) {
        return PathBuf::from(dir);
    }
    user_home().join(".continue")
}

fn continue_config_path() -> PathBuf {
    if let Some(path) = env::var_os(CONTINUE_CONFIG_OVERRIDE_ENV) {
        return PathBuf::from(path);
    }
    let dir = continue_config_dir();
    let yaml = dir.join("config.yaml");
    if yaml.is_file() {
        return yaml;
    }
    let json = dir.join("config.json");
    if json.is_file() {
        return json;
    }
    yaml
}

fn continue_client_detected() -> bool {
    continue_config_path().is_file()
        || continue_config_dir().is_dir()
        || env::var_os(CONTINUE_CONFIG_OVERRIDE_ENV).is_some()
}

fn continue_config_files() -> Vec<ProviderConfigFile> {
    vec![ProviderConfigFile {
        path: continue_config_path(),
        layout: ProviderConfigLayout::ContinueModels,
    }]
}

fn aider_config_path() -> PathBuf {
    if let Some(path) = env::var_os(AIDER_CONFIG_OVERRIDE_ENV) {
        return PathBuf::from(path);
    }
    user_home().join(".aider.conf.yml")
}

fn aider_config_files() -> Vec<ProviderConfigFile> {
    vec![ProviderConfigFile {
        path: aider_config_path(),
        layout: ProviderConfigLayout::AiderConf,
    }]
}

// Aider 不会自动生成配置文件，只装了 CLI、还没导入过的机器上只能靠 PATH 判断。
fn aider_client_detected() -> bool {
    aider_config_path().is_file() || aider_executable_on_path()
}

fn aider_executable_on_path() -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|dir| {
        ["aider", "aider.exe", "aider.cmd", "aider.bat"]
            .iter()
            .any(|name| dir.join(name).is_file())
    })
}

// ---- Crush ----
// Charm 的 Crush 在 Windows 用 %LOCALAPPDATA%\crush\crush.json，其它平台是
// $XDG_CONFIG_HOME/crush/crush.json（缺省 ~/.config）。provider 是 OpenCode
// 系的形状，多出 models.large / models.small 两个用途槽位。
fn crush_config_path() -> PathBuf {
    if let Some(path) = env::var_os(CRUSH_CONFIG_OVERRIDE_ENV) {
        return PathBuf::from(path);
    }
    if cfg!(windows) {
        if let Some(app_data) = env::var_os("LOCALAPPDATA") {
            return PathBuf::from(app_data).join("crush").join("crush.json");
        }
    }
    user_home().join(".config").join("crush").join("crush.json")
}

fn crush_config_files() -> Vec<ProviderConfigFile> {
    vec![ProviderConfigFile {
        path: crush_config_path(),
        layout: ProviderConfigLayout::CrushConfig,
    }]
}

fn crush_client_detected() -> bool {
    let path = crush_config_path();
    path.is_file() || path.parent().is_some_and(|dir| dir.is_dir())
}

// ---- Qoder / Qoder CN ----
// Qoder CLI 的 settings.json 在 $QODER_CONFIG_DIR（缺省 ~/.qoder）；Qoder CN 是
// 同一份 CLI 的中国站点版本，目录 $QODERCN_CONFIG_DIR（缺省 ~/.qoder-cn）。
fn qoder_settings_dir(env_name: &str, home_dir: &str) -> PathBuf {
    if let Some(dir) = env::var_os(env_name) {
        return PathBuf::from(dir);
    }
    user_home().join(home_dir)
}

fn qoder_config_path() -> PathBuf {
    if let Some(path) = env::var_os(QODER_CONFIG_OVERRIDE_ENV) {
        return PathBuf::from(path);
    }
    qoder_settings_dir("QODER_CONFIG_DIR", ".qoder").join("settings.json")
}

fn qoder_cn_config_path() -> PathBuf {
    if let Some(path) = env::var_os(QODER_CN_CONFIG_OVERRIDE_ENV) {
        return PathBuf::from(path);
    }
    qoder_settings_dir("QODERCN_CONFIG_DIR", ".qoder-cn").join("settings.json")
}

fn qoder_config_files() -> Vec<ProviderConfigFile> {
    vec![ProviderConfigFile {
        path: qoder_config_path(),
        layout: ProviderConfigLayout::QoderSettings,
    }]
}

fn qoder_cn_config_files() -> Vec<ProviderConfigFile> {
    vec![ProviderConfigFile {
        path: qoder_cn_config_path(),
        layout: ProviderConfigLayout::QoderSettings,
    }]
}

fn qoder_client_detected() -> bool {
    qoder_config_path().is_file() || qoder_settings_dir("QODER_CONFIG_DIR", ".qoder").is_dir()
}

fn qoder_cn_client_detected() -> bool {
    qoder_cn_config_path().is_file()
        || qoder_settings_dir("QODERCN_CONFIG_DIR", ".qoder-cn").is_dir()
}

// ---- ZCode ----
// ZCode 3.14 起 provider 的事实源是 ~/.zcode/v2/provider_config.json，config.json
// 只在启动时被读一次做导入，因此两份都写：旧版 ZCode 读 config.json，新版读规则。
fn zcode_dir() -> PathBuf {
    user_home().join(".zcode").join("v2")
}

fn zcode_config_path() -> PathBuf {
    if let Some(path) = env::var_os(ZCODE_CONFIG_OVERRIDE_ENV) {
        return PathBuf::from(path);
    }
    zcode_dir().join("config.json")
}

fn zcode_provider_config_path() -> PathBuf {
    if let Some(path) = env::var_os(ZCODE_PROVIDER_CONFIG_OVERRIDE_ENV) {
        return PathBuf::from(path);
    }
    // 两份配置同目录，主配置被重定位时规则文件跟着走，避免写进真实用户目录。
    if let Some(main) = env::var_os(ZCODE_CONFIG_OVERRIDE_ENV) {
        return PathBuf::from(main).with_file_name("provider_config.json");
    }
    zcode_dir().join("provider_config.json")
}

fn zcode_config_files() -> Vec<ProviderConfigFile> {
    vec![
        ProviderConfigFile {
            path: zcode_config_path(),
            layout: ProviderConfigLayout::ZCodeConfig,
        },
        ProviderConfigFile {
            path: zcode_provider_config_path(),
            layout: ProviderConfigLayout::ZCodeProviderRules,
        },
    ]
}

fn zcode_client_detected() -> bool {
    zcode_config_path().is_file() || zcode_dir().is_dir()
}

fn provider_config_file_primary(definition: &AiProviderTargetDefinition) -> ProviderConfigFile {
    let mut files = (definition.config_files)();
    files.remove(0)
}

/// 目标要写的文件路径列表；will_write / will_backup 与写入编排共用一份来源。
fn provider_config_file_paths(definition: &AiProviderTargetDefinition) -> Vec<PathBuf> {
    (definition.config_files)()
        .into_iter()
        .map(|file| file.path)
        .collect()
}

fn provider_config_format(path: &Path) -> ProviderConfigFormat {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("json") => ProviderConfigFormat::Json,
        // Continue 与 Aider 主配置都是 YAML，按扩展名兜底即可。
        _ => ProviderConfigFormat::Yaml,
    }
}

fn parse_provider_config(
    original: &str,
    format: ProviderConfigFormat,
    label: &str,
) -> Result<Option<Value>, Box<dyn Error>> {
    if original.trim().is_empty() {
        return Ok(None);
    }
    let value = match format {
        ProviderConfigFormat::Json => {
            serde_json::from_str::<Value>(&crate::app::mcp_targets::strip_jsonc_comments(original))
                .map_err(|error| format!("{label} 格式无效：{error}"))?
        }
        ProviderConfigFormat::Yaml => serde_yaml::from_str::<Value>(original)
            .map_err(|error| format!("{label} 格式无效：{error}"))?,
    };
    Ok(Some(value))
}

fn provider_config_object(
    original: &str,
    format: ProviderConfigFormat,
    label: &str,
) -> Result<serde_json::Map<String, Value>, Box<dyn Error>> {
    match parse_provider_config(original, format, label)? {
        None => Ok(serde_json::Map::new()),
        Some(Value::Object(map)) => Ok(map),
        Some(_) => Err(format!("{label} 顶层必须是键值映射").into()),
    }
}

/// 取（必要时建）`key` 下的子对象；客户端配置里这些段必须是对象，
/// 是标量或数组时说明文件已被改成别的形状，报错比覆盖更安全。
fn json_object_at<'a>(
    owner: &'a mut serde_json::Map<String, Value>,
    key: &str,
    label: &str,
) -> Result<&'a mut serde_json::Map<String, Value>, Box<dyn Error>> {
    owner
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()))
        .as_object_mut()
        .ok_or_else(|| format!("{label} 的 {key} 必须是对象").into())
}

fn render_provider_config(
    root: &Value,
    format: ProviderConfigFormat,
    label: &str,
) -> Result<String, Box<dyn Error>> {
    match format {
        ProviderConfigFormat::Json => Ok(format!("{}\n", serde_json::to_string_pretty(root)?)),
        ProviderConfigFormat::Yaml => serde_yaml::to_string(root)
            .map_err(|error| Box::<dyn Error>::from(format!("{label} 序列化失败：{error}"))),
    }
}

fn continue_himind_entry_model(entry: &Value) -> Option<String> {
    let name = entry.get("name")?.as_str()?;
    name.strip_prefix(CONTINUE_HIMIND_PREFIX)?;
    Some(
        entry
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(name)
            .to_string(),
    )
}

fn continue_himind_models(root: &Value) -> Vec<String> {
    root.get("models")
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(continue_himind_entry_model)
                .collect()
        })
        .unwrap_or_default()
}

/// Continue 条目结构对齐 config-yaml 的 modelSchema：name/provider/model/apiBase/apiKey。
/// apiBase 直接写服务地址，openai provider 会自行追加 /chat/completions 或 /responses；
/// Anthropic 协议改用 anthropic provider，基址需要不带 /v1（Anthropic SDK 自己追加）。
fn build_continue_config(
    original: &str,
    format: ProviderConfigFormat,
    credential: &AIClientCredential,
    models: &[String],
    preferred: &str,
) -> Result<String, Box<dyn Error>> {
    let label = "Continue config";
    let anthropic = credential.access.protocol.trim() == "anthropic";
    let endpoint = if anthropic {
        anthropic_base_url(&credential.access.base_url)?
    } else {
        normalized_base_url(&credential.access.base_url)?
    };
    let mut root = provider_config_object(original, format, label)?;
    if original.trim().is_empty() {
        // name/version 是 config.yaml 的必填字段，缺省会让 Continue 判定配置无效。
        root.insert("name".to_string(), json!("Main Config"));
        root.insert("version".to_string(), json!("0.0.1"));
        root.insert("schema".to_string(), json!("v1"));
    }
    let mut entries = match root.remove("models") {
        None => Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(format!("{label} 的 models 必须是列表").into()),
    };
    entries.retain(|entry| continue_himind_entry_model(entry).is_none());
    let default_index = models
        .iter()
        .position(|model| model == preferred)
        .unwrap_or(0);
    let use_responses_api = !anthropic && credential.access.protocol.trim() != "openai-chat";
    for (index, model) in models.iter().enumerate() {
        let mut entry = json!({
            "name": format!("{CONTINUE_HIMIND_PREFIX}{model}"),
            "provider": if anthropic { "anthropic" } else { "openai" },
            "model": model,
            "apiBase": endpoint,
            "apiKey": credential.api_key,
            "capabilities": ["tool_use"],
            "roles": if index == default_index {
                json!(["chat", "edit", "apply"])
            } else {
                json!(["chat"])
            },
        });
        if use_responses_api {
            entry["useResponsesApi"] = json!(true);
        }
        entries.push(entry);
    }
    root.insert("models".to_string(), Value::Array(entries));
    render_provider_config(&Value::Object(root), format, label)
}

/// Aider 只认顶层标量：端点、密钥、默认模型与 himind/<model> 别名。
/// 别名用 `name:model` 形式（aider --alias 的格式），卸载时按 himind/ 前缀判定归属。
fn build_aider_config(
    original: &str,
    format: ProviderConfigFormat,
    credential: &AIClientCredential,
    models: &[String],
    preferred: &str,
) -> Result<String, Box<dyn Error>> {
    let label = "Aider .aider.conf.yml";
    let endpoint = normalized_base_url(&credential.access.base_url)?;
    let mut root = provider_config_object(original, format, label)?;
    let mut aliases = match root.remove(AIDER_ALIAS_KEY) {
        None => Vec::new(),
        // aider 允许单个标量，也允许列表。
        Some(Value::String(single)) => vec![Value::String(single)],
        Some(Value::Array(items)) => items,
        Some(_) => return Err(format!("{label} 的 alias 必须是列表").into()),
    };
    aliases.retain(|alias| {
        !alias
            .as_str()
            .is_some_and(|value| value.starts_with(AIDER_HIMIND_PREFIX))
    });
    for model in models {
        aliases.push(json!(format!(
            "{AIDER_HIMIND_PREFIX}{model}:openai/{model}"
        )));
    }
    root.insert(AIDER_OPENAI_BASE_KEY.to_string(), json!(endpoint));
    root.insert(AIDER_OPENAI_KEY_KEY.to_string(), json!(credential.api_key));
    root.insert(
        AIDER_MODEL_KEY.to_string(),
        json!(format!("{AIDER_HIMIND_PREFIX}{preferred}")),
    );
    root.insert(AIDER_ALIAS_KEY.to_string(), Value::Array(aliases));
    render_provider_config(&Value::Object(root), format, label)
}

// ---- Crush ----
// providers.<id> 是 OpenCode 系的 provider 形状（type/name/base_url/api_key/models），
// 外加 models.large / models.small 两个用途槽位。导入即让 Crush 用上 HiMind：
// 两个槽位都指向 himind/<首选模型>，与 Aider 写默认模型的取舍一致。
// 推理档位（models.large.reasoning_effort）留在用户侧，导入不覆盖也不清理。
fn build_crush_config(
    original: &str,
    format: ProviderConfigFormat,
    credential: &AIClientCredential,
    models: &[String],
    preferred: &str,
) -> Result<String, Box<dyn Error>> {
    let label = "Crush crush.json";
    let endpoint = normalized_base_url(&credential.access.base_url)?;
    let mut root = provider_config_object(original, format, label)?;
    let entries = models
        .iter()
        .map(|model| {
            let metadata = model_metadata_or_known(credential, model);
            json!({
                "id": model,
                "name": model,
                "context_window": metadata
                    .context_window
                    .unwrap_or(DECLARATIVE_MODEL_CONTEXT_WINDOW),
                "default_max_tokens": metadata
                    .max_output_tokens
                    .unwrap_or(CRUSH_DEFAULT_MAX_TOKENS),
            })
        })
        .collect::<Vec<_>>();
    json_object_at(&mut root, "providers", label)?.insert(
        DECLARATIVE_PROVIDER_ID.to_string(),
        json!({
            "type": "openai",
            "name": DECLARATIVE_PROVIDER_ID,
            "base_url": endpoint,
            "api_key": credential.api_key,
            "models": entries,
        }),
    );
    // 只在槽位对象上覆写 provider / model，保留用户自己设的推理档位等字段。
    // 取消导入时按快照把槽位整体还原（见 strip_crush_himind），所以这里即使
    // 覆写也必须在导入前留快照，不能把用户的 reasoning_effort 冲掉。
    let slots = json_object_at(&mut root, "models", label)?;
    for slot in ["large", "small"] {
        let mut entry = slots
            .get(slot)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        entry.insert("provider".to_string(), json!(DECLARATIVE_PROVIDER_ID));
        entry.insert("model".to_string(), json!(preferred));
        slots.insert(slot.to_string(), Value::Object(entry));
    }
    render_provider_config(&Value::Object(root), format, label)
}

// ---- Qoder / Qoder CN ----
// providers.<id> 写端点、密钥与模型清单，model.name 用 `<id>/<model>` 选中它。
// Qoder 的模型推理档位是每个模型自己的 model.preferences，导入不触碰用户既有档位，
// 只把默认模型切到 himind。
fn build_qoder_config(
    original: &str,
    format: ProviderConfigFormat,
    credential: &AIClientCredential,
    models: &[String],
    preferred: &str,
) -> Result<String, Box<dyn Error>> {
    let label = "Qoder settings.json";
    let endpoint = normalized_base_url(&credential.access.base_url)?;
    let mut root = provider_config_object(original, format, label)?;
    let entries = models
        .iter()
        .map(|model| {
            json!({
                "model": model,
                "displayName": model,
                "capabilities": { "tools": true },
            })
        })
        .collect::<Vec<_>>();
    json_object_at(&mut root, "providers", label)?.insert(
        DECLARATIVE_PROVIDER_ID.to_string(),
        json!({
            "displayName": DECLARATIVE_PROVIDER_ID,
            "protocol": "openai",
            "baseUrl": endpoint,
            "apiKey": credential.api_key,
            "model": preferred,
            "models": entries,
        }),
    );
    json_object_at(&mut root, "model", label)?.insert(
        "name".to_string(),
        json!(format!("{DECLARATIVE_MODEL_PREFIX}{preferred}")),
    );
    render_provider_config(&Value::Object(root), format, label)
}

// ---- ZCode ----
// config.json 的 provider.<id> 是 OpenCode 形状加自定义 kind：kind 固定 anthropic，
// 端点按 baseURL + /v1/messages 请求，故 baseURL 不带 /v1。
// 模型条目的 limit.output 留空：HiMind 凭据没有各模型的输出上限，写死一个上限
// （ZCode 自身缺省是 32000）一旦超过上游限制会让请求直接报错，宁可交给客户端缺省。
// 用户在 ZCode 里关掉的 provider 保持关闭，不因重新导入被打开。
fn build_zcode_config(
    original: &str,
    format: ProviderConfigFormat,
    credential: &AIClientCredential,
    models: &[String],
) -> Result<String, Box<dyn Error>> {
    let label = "ZCode config.json";
    let endpoint = anthropic_base_url(&credential.access.base_url)?;
    let mut root = provider_config_object(original, format, label)?;
    let enabled = zcode_provider_enabled(&root, DECLARATIVE_PROVIDER_ID).unwrap_or(true);
    let mut entries = serde_json::Map::new();
    for model in models {
        let metadata = model_metadata_or_known(credential, model);
        let input = if metadata.input_modalities.is_empty() {
            vec!["text".to_string()]
        } else {
            metadata.input_modalities
        };
        entries.insert(
            model.clone(),
            json!({
                "name": model,
                "limit": {
                    "context": metadata
                        .context_window
                        .unwrap_or(DECLARATIVE_MODEL_CONTEXT_WINDOW)
                },
                "modalities": { "input": input, "output": ["text"] },
            }),
        );
    }
    json_object_at(&mut root, "provider", label)?.insert(
        DECLARATIVE_PROVIDER_ID.to_string(),
        json!({
            "name": DECLARATIVE_PROVIDER_ID,
            "kind": "anthropic",
            "enabled": enabled,
            "source": "custom",
            "options": { "apiKey": credential.api_key, "baseURL": endpoint },
            "models": Value::Object(entries),
        }),
    );
    render_provider_config(&Value::Object(root), format, label)
}

// ZCode 3.14 起 provider 的事实源是这份规则文件：providerRule 声明 provider 与
// 访问方式，providerModelRules 声明每个模型的窗口与输入形态。旧版 ZCode 读的
// config.json 由 build_zcode_config 一并写。这里按 providerId 归组，其他规则与
// 用户的 manualProviderModelRules 原样保留；用户手工设过的模型（manual 规则）
// 不覆盖，也不因重新导入被重置。
fn build_zcode_provider_rules(
    original: &str,
    format: ProviderConfigFormat,
    credential: &AIClientCredential,
    models: &[String],
) -> Result<String, Box<dyn Error>> {
    let label = "ZCode provider_config.json";
    let endpoint = anthropic_base_url(&credential.access.base_url)?;
    let mut root = provider_config_object(original, format, label)?;
    root.entry("schemaVersion".to_string()).or_insert(json!(1));
    let config = json_object_at(&mut root, "config", label)?;
    let provider_rules = json_object_at(config, "providerConfigRules", label)?;
    let mut rule = json!({
        "providerId": DECLARATIVE_PROVIDER_ID,
        "providerName": DECLARATIVE_PROVIDER_ID,
        "enabled": true,
        "config": {
            "group": "standard-personal",
            "access": { "type": "api-key", "apiKey": credential.api_key },
            "api": { "type": "anthropic-messages", "baseUrl": endpoint },
            "personalModelIds": models,
            "modelOrder": models,
        },
    });
    if let Some(enabled) = provider_rules
        .get("providerRules")
        .and_then(Value::as_array)
        .and_then(|rules| zcode_rule_enabled(rules, DECLARATIVE_PROVIDER_ID))
    {
        rule["enabled"] = json!(enabled);
    }
    zcode_rules_replace(
        provider_rules,
        "providerRules",
        DECLARATIVE_PROVIDER_ID,
        vec![rule],
    );
    let model_rules = json_object_at(config, "modelConfigRules", label)?;
    let entries = models
        .iter()
        .map(|model| {
            let metadata = model_metadata_or_known(credential, model);
            json!({
                "providerId": DECLARATIVE_PROVIDER_ID,
                "modelId": model,
                "config": {
                    "properties": {
                        "contextWindow": metadata
                            .context_window
                            .unwrap_or(DECLARATIVE_MODEL_CONTEXT_WINDOW),
                        "inputFormat": { "supportsImage": metadata.supports_image() },
                    },
                },
            })
        })
        .collect::<Vec<_>>();
    zcode_rules_replace(
        model_rules,
        "providerModelRules",
        DECLARATIVE_PROVIDER_ID,
        entries,
    );
    // 用户手工设过的模型规则不覆盖，但 HiMind 自己的残留要清掉。
    zcode_rules_replace(
        model_rules,
        "manualProviderModelRules",
        DECLARATIVE_PROVIDER_ID,
        Vec::new(),
    );
    render_provider_config(&Value::Object(root), format, label)
}

/// 读 config.json 里 HiMind provider 的启用开关；没有记录时返回 None（按启用处理）。
fn zcode_provider_enabled(
    root: &serde_json::Map<String, Value>,
    provider_id: &str,
) -> Option<bool> {
    root.get("provider")?
        .get(provider_id)?
        .get("enabled")?
        .as_bool()
}

/// 读 providerRules 里 HiMind 那条规则的 enabled；没有记录时返回 None。
fn zcode_rule_enabled(rules: &[Value], provider_id: &str) -> Option<bool> {
    rules
        .iter()
        .find(|rule| rule.get("providerId").and_then(Value::as_str) == Some(provider_id))?
        .get("enabled")?
        .as_bool()
}

/// 把规则数组里的 HiMind 条目换成 `entries`，其他条目按原顺序保留。
fn zcode_rules_replace(
    owner: &mut serde_json::Map<String, Value>,
    key: &str,
    provider_id: &str,
    entries: Vec<Value>,
) {
    let existing = match owner.get_mut(key) {
        Some(Value::Array(items)) => std::mem::take(items),
        _ => Vec::new(),
    };
    let mut merged = existing
        .into_iter()
        .filter(|rule| rule.get("providerId").and_then(Value::as_str) != Some(provider_id))
        .collect::<Vec<_>>();
    merged.extend(entries);
    owner.insert(key.to_string(), Value::Array(merged));
}

/// 按文件自己的布局渲染写入内容；文件列表由目标定义给出，主配置与附属文件各写各的形状。
fn build_provider_config_file(
    file: &ProviderConfigFile,
    original: &str,
    format: ProviderConfigFormat,
    credential: &AIClientCredential,
    models: &[String],
    preferred: &str,
) -> Result<String, Box<dyn Error>> {
    match file.layout {
        ProviderConfigLayout::ContinueModels => {
            build_continue_config(original, format, credential, models, preferred)
        }
        ProviderConfigLayout::AiderConf => {
            build_aider_config(original, format, credential, models, preferred)
        }
        ProviderConfigLayout::CrushConfig => {
            build_crush_config(original, format, credential, models, preferred)
        }
        ProviderConfigLayout::QoderSettings => {
            build_qoder_config(original, format, credential, models, preferred)
        }
        ProviderConfigLayout::ZCodeConfig => {
            build_zcode_config(original, format, credential, models)
        }
        ProviderConfigLayout::ZCodeProviderRules => {
            build_zcode_provider_rules(original, format, credential, models)
        }
    }
}

/// aider 的 alias 既可能是单标量，也可能是列表；这里只取 HiMind 写进去的部分。
fn himind_aliases(value: Option<&Value>) -> Vec<String> {
    let mut aliases = match value {
        Some(Value::String(single)) => vec![single.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    aliases.retain(|alias| alias.starts_with(AIDER_HIMIND_PREFIX));
    aliases
}

fn aider_himind_models(root: &Value) -> Vec<String> {
    let mut models = Vec::new();
    if let Some(model) = root
        .get(AIDER_MODEL_KEY)
        .and_then(Value::as_str)
        .and_then(|value| value.strip_prefix(AIDER_HIMIND_PREFIX))
    {
        models.push(model.to_string());
    }
    for alias in himind_aliases(root.get(AIDER_ALIAS_KEY)) {
        let Some((name, _)) = alias.split_once(':') else {
            continue;
        };
        let Some(model) = name.strip_prefix(AIDER_HIMIND_PREFIX) else {
            continue;
        };
        if !models.iter().any(|existing| existing == model) {
            models.push(model.to_string());
        }
    }
    models
}

fn read_provider_config_models(
    definition: &AiProviderTargetDefinition,
    path: &Path,
    format: ProviderConfigFormat,
) -> Result<Vec<String>, Box<dyn Error>> {
    let Ok(content) = fs::read_to_string(path) else {
        return Ok(Vec::new());
    };
    let Some(root) = parse_provider_config(&content, format, definition.id)? else {
        return Ok(Vec::new());
    };
    Ok(himind_models_in(
        provider_config_file_primary(definition).layout,
        &root,
    ))
}

/// 按主配置布局读出 HiMind 写进去的模型列表；列表非空即视为已导入。
fn himind_models_in(layout: ProviderConfigLayout, root: &Value) -> Vec<String> {
    match layout {
        ProviderConfigLayout::ContinueModels => continue_himind_models(root),
        ProviderConfigLayout::AiderConf => aider_himind_models(root),
        ProviderConfigLayout::CrushConfig => crush_himind_models(root),
        ProviderConfigLayout::QoderSettings => qoder_himind_models(root),
        ProviderConfigLayout::ZCodeConfig => zcode_himind_models(root),
        ProviderConfigLayout::ZCodeProviderRules => zcode_rule_himind_models(root),
    }
}

/// Crush：providers.himind.models[].id。
fn crush_himind_models(root: &Value) -> Vec<String> {
    root.get("providers")
        .and_then(|providers| providers.get(DECLARATIVE_PROVIDER_ID))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|model| model.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Qoder：providers.himind.models[].model；模型清单缺失时回落到默认模型。
fn qoder_himind_models(root: &Value) -> Vec<String> {
    let listed = root
        .get("providers")
        .and_then(|providers| providers.get(DECLARATIVE_PROVIDER_ID))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|model| model.get("model").and_then(Value::as_str))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !listed.is_empty() {
        return listed;
    }
    qoder_selected_model(root).into_iter().collect()
}

/// Qoder 当前选中的 HiMind 模型（model.name 去掉 `<id>/` 前缀）。
fn qoder_selected_model(root: &Value) -> Option<String> {
    root.get("model")?
        .get("name")?
        .as_str()?
        .strip_prefix(DECLARATIVE_MODEL_PREFIX)
        .map(str::to_string)
}

/// ZCode config.json：provider.himind.models 的键就是模型 id。
fn zcode_himind_models(root: &Value) -> Vec<String> {
    root.get("provider")
        .and_then(|provider| provider.get(DECLARATIVE_PROVIDER_ID))
        .and_then(|entry| entry.get("models"))
        .and_then(Value::as_object)
        .map(|models| models.keys().cloned().collect())
        .unwrap_or_default()
}

/// ZCode provider_config.json：模型来自 HiMind 的 providerModelRules。
fn zcode_rule_himind_models(root: &Value) -> Vec<String> {
    root.get("config")
        .and_then(|config| config.get("modelConfigRules"))
        .and_then(|rules| rules.get("providerModelRules"))
        .and_then(Value::as_array)
        .map(|rules| {
            rules
                .iter()
                .filter(|rule| {
                    rule.get("providerId").and_then(Value::as_str) == Some(DECLARATIVE_PROVIDER_ID)
                })
                .filter_map(|rule| rule.get("modelId").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn strip_continue_himind(
    original: &str,
    format: ProviderConfigFormat,
) -> Result<(String, bool), Box<dyn Error>> {
    let label = "Continue config";
    let mut root = provider_config_object(original, format, label)?;
    let Some(Value::Array(entries)) = root.get_mut("models") else {
        return Ok((original.to_string(), false));
    };
    let before = entries.len();
    entries.retain(|entry| continue_himind_entry_model(entry).is_none());
    if entries.len() == before {
        return Ok((original.to_string(), false));
    }
    Ok((
        render_provider_config(&Value::Object(root), format, label)?,
        true,
    ))
}

// 该文件不支持多来源并存：只要还存在 himind/* 标记，端点、密钥与默认模型就是本次写入的。
// 有导入快照时以快照为准：导入前存在的键写回原值，导入前不存在才删除。
fn strip_aider_himind(
    original: &str,
    format: ProviderConfigFormat,
    previous: Option<&str>,
) -> Result<(String, bool), Box<dyn Error>> {
    let label = "Aider .aider.conf.yml";
    let mut root = provider_config_object(original, format, label)?;
    let previous_root = previous
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| provider_config_object(text, format, label))
        .transpose()
        .ok()
        .flatten();
    let has_marker = root
        .get(AIDER_MODEL_KEY)
        .and_then(Value::as_str)
        .is_some_and(|value| value.starts_with(AIDER_HIMIND_PREFIX))
        || !himind_aliases(root.get(AIDER_ALIAS_KEY)).is_empty();
    if previous_root.is_none() && !has_marker {
        return Ok((original.to_string(), false));
    }
    let mut changed = false;
    for key in [AIDER_OPENAI_BASE_KEY, AIDER_OPENAI_KEY_KEY] {
        match previous_root
            .as_ref()
            .and_then(|root| root.get(key))
            .cloned()
        {
            Some(original_value) => {
                if root.get(key) != Some(&original_value) {
                    root.insert(key.to_string(), original_value);
                    changed = true;
                }
            }
            None => {
                if root.remove(key).is_some() {
                    changed = true;
                }
            }
        }
    }
    let had_himind_model = root
        .get(AIDER_MODEL_KEY)
        .and_then(Value::as_str)
        .is_some_and(|value| value.starts_with(AIDER_HIMIND_PREFIX));
    match previous_root
        .as_ref()
        .and_then(|root| root.get(AIDER_MODEL_KEY))
        .cloned()
    {
        Some(original_value) => {
            if root.get(AIDER_MODEL_KEY) != Some(&original_value) {
                root.insert(AIDER_MODEL_KEY.to_string(), original_value);
                changed = true;
            }
        }
        None => {
            if had_himind_model {
                root.remove(AIDER_MODEL_KEY);
                changed = true;
            }
        }
    }
    let mut aliases = match root.remove(AIDER_ALIAS_KEY) {
        Some(Value::String(single)) => vec![Value::String(single)],
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    let aliases_before = aliases.len();
    aliases.retain(|alias| {
        !alias
            .as_str()
            .is_some_and(|value| value.starts_with(AIDER_HIMIND_PREFIX))
    });
    changed |= aliases.len() != aliases_before;
    if !aliases.is_empty() {
        root.insert(AIDER_ALIAS_KEY.to_string(), Value::Array(aliases));
    }
    if !changed {
        return Ok((original.to_string(), false));
    }
    Ok((
        render_provider_config(&Value::Object(root), format, label)?,
        true,
    ))
}

/// 按文件布局剥离 HiMind 写入的内容；返回 (内容, 是否有改动)。
/// `previous` 为该文件的导入前快照，仅有需要的布局会用到（目前是 Aider）。
fn strip_provider_config_file(
    layout: ProviderConfigLayout,
    original: &str,
    format: ProviderConfigFormat,
    previous: Option<&str>,
) -> Result<(String, bool), Box<dyn Error>> {
    if original.trim().is_empty() {
        return Ok((String::new(), false));
    }
    match layout {
        ProviderConfigLayout::ContinueModels => strip_continue_himind(original, format),
        ProviderConfigLayout::AiderConf => strip_aider_himind(original, format, previous),
        ProviderConfigLayout::CrushConfig => strip_crush_himind(original, format, previous),
        ProviderConfigLayout::QoderSettings => strip_qoder_himind(original, format, previous),
        ProviderConfigLayout::ZCodeConfig => strip_zcode_himind(original, format),
        ProviderConfigLayout::ZCodeProviderRules => strip_zcode_rules_himind(original, format),
    }
}

/// Crush：移除 providers.himind，并把 large/small 槽位还原到导入前的原值；
/// 没有快照（旧簿记）时才退化为「只在仍指向 HiMind 时清掉槽位」。
fn strip_crush_himind(
    original: &str,
    format: ProviderConfigFormat,
    previous: Option<&str>,
) -> Result<(String, bool), Box<dyn Error>> {
    let label = "Crush crush.json";
    let mut root = provider_config_object(original, format, label)?;
    let mut changed = root
        .get_mut("providers")
        .and_then(Value::as_object_mut)
        .is_some_and(|providers| providers.remove(DECLARATIVE_PROVIDER_ID).is_some());
    let restore_root = previous
        .filter(|text| !text.trim().is_empty())
        .and_then(|text| parse_provider_config(text, format, label).ok().flatten());
    let mut drop_slots = false;
    if let Some(slots) = root.get_mut("models").and_then(Value::as_object_mut) {
        for slot in ["large", "small"] {
            let points_at_himind = slots.get(slot).is_some_and(is_crush_himind_slot);
            if !points_at_himind {
                continue;
            }
            match restore_root
                .as_ref()
                .and_then(|restore| restore.get("models"))
                .and_then(Value::as_object)
                .and_then(|models| models.get(slot))
                .cloned()
            {
                Some(original_slot) => {
                    if slots.get(slot) != Some(&original_slot) {
                        slots.insert(slot.to_string(), original_slot);
                        changed = true;
                    }
                }
                None => {
                    slots.remove(slot);
                    changed = true;
                }
            }
        }
        drop_slots = slots.is_empty();
    }
    if drop_slots {
        root.remove("models");
    }
    if !changed {
        return Ok((original.to_string(), false));
    }
    Ok((
        render_provider_config(&Value::Object(root), format, label)?,
        true,
    ))
}

fn is_crush_himind_slot(entry: &Value) -> bool {
    entry.get("provider").and_then(Value::as_str) == Some(DECLARATIVE_PROVIDER_ID)
}

/// Qoder：移除 providers.himind，并把 model.name 还原到导入前的原值；
/// 没有快照时才退化为「只在仍指向 HiMind 时清掉 model.name」。
fn strip_qoder_himind(
    original: &str,
    format: ProviderConfigFormat,
    previous: Option<&str>,
) -> Result<(String, bool), Box<dyn Error>> {
    let label = "Qoder settings.json";
    let mut root = provider_config_object(original, format, label)?;
    let mut changed = root
        .get_mut("providers")
        .and_then(Value::as_object_mut)
        .is_some_and(|providers| providers.remove(DECLARATIVE_PROVIDER_ID).is_some());
    let previous_name = previous
        .filter(|text| !text.trim().is_empty())
        .and_then(|text| parse_provider_config(text, format, label).ok().flatten())
        .and_then(|restore| {
            restore
                .get("model")
                .and_then(|model| model.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let mut drop_model = false;
    if let Some(model) = root.get_mut("model").and_then(Value::as_object_mut) {
        let points_at_himind = model
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.starts_with(DECLARATIVE_MODEL_PREFIX));
        if points_at_himind {
            match previous_name {
                Some(name) if model.get("name").and_then(Value::as_str) != Some(name.as_str()) => {
                    model.insert("name".to_string(), json!(name));
                    changed = true;
                }
                None => {
                    model.remove("name");
                    changed = true;
                }
                // 快照原值就是当前值：无需改动。
                Some(_) => {}
            }
        }
        drop_model = model.is_empty();
    }
    if drop_model {
        root.remove("model");
    }
    if !changed {
        return Ok((original.to_string(), false));
    }
    Ok((
        render_provider_config(&Value::Object(root), format, label)?,
        true,
    ))
}

/// ZCode config.json：移除 provider.himind。
fn strip_zcode_himind(
    original: &str,
    format: ProviderConfigFormat,
) -> Result<(String, bool), Box<dyn Error>> {
    let label = "ZCode config.json";
    let mut root = provider_config_object(original, format, label)?;
    let changed = root
        .get_mut("provider")
        .and_then(Value::as_object_mut)
        .is_some_and(|providers| providers.remove(DECLARATIVE_PROVIDER_ID).is_some());
    if changed && root.get("provider").is_some_and(Value::is_object) {
        // 只剩空对象时一并移除，避免留下一个空壳段。
        if root
            .get("provider")
            .and_then(Value::as_object)
            .is_some_and(serde_json::Map::is_empty)
        {
            root.remove("provider");
        }
    }
    if !changed {
        return Ok((original.to_string(), false));
    }
    Ok((
        render_provider_config(&Value::Object(root), format, label)?,
        true,
    ))
}

/// ZCode provider_config.json：按 providerId 过滤掉 HiMind 的 provider 规则与模型规则，
/// 其他 provider 的规则与用户手工规则原样保留。
fn strip_zcode_rules_himind(
    original: &str,
    format: ProviderConfigFormat,
) -> Result<(String, bool), Box<dyn Error>> {
    let label = "ZCode provider_config.json";
    let mut root = provider_config_object(original, format, label)?;
    let mut changed = false;
    if let Some(config) = root.get_mut("config").and_then(Value::as_object_mut) {
        for (section, list) in [
            ("providerConfigRules", "providerRules"),
            ("modelConfigRules", "providerModelRules"),
            ("modelConfigRules", "manualProviderModelRules"),
        ] {
            let Some(entries) = config
                .get_mut(section)
                .and_then(Value::as_object_mut)
                .and_then(|owner| owner.get_mut(list))
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            let before = entries.len();
            entries.retain(|rule| {
                rule.get("providerId").and_then(Value::as_str) != Some(DECLARATIVE_PROVIDER_ID)
            });
            changed |= entries.len() != before;
        }
    }
    if !changed {
        return Ok((original.to_string(), false));
    }
    Ok((
        render_provider_config(&Value::Object(root), format, label)?,
        true,
    ))
}

fn aider_imported_detail(path: &Path, format: ProviderConfigFormat, models: &[String]) -> String {
    let default_model = fs::read_to_string(path)
        .ok()
        .and_then(|content| {
            parse_provider_config(&content, format, "Aider .aider.conf.yml")
                .ok()
                .flatten()
        })
        .and_then(|root| {
            root.get(AIDER_MODEL_KEY)
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    match default_model {
        Some(model) if model.starts_with(AIDER_HIMIND_PREFIX) => {
            format!(
                "已写入 {} 个 HiMind 模型；aider 默认使用 {model}",
                models.len()
            )
        }
        _ => format!(
            "已写入 {} 个 HiMind 模型；用 aider --model himind/{} 调用",
            models.len(),
            models.first().cloned().unwrap_or_default()
        ),
    }
}

fn provider_config_status(definition: &AiProviderTargetDefinition) -> AIProviderImportStatus {
    let path = provider_config_file_primary(definition).path;
    let format = provider_config_format(&path);
    let client_detected = (definition.detected)();
    let models = read_provider_config_models(definition, &path, format).unwrap_or_default();
    let imported = !models.is_empty();
    AIProviderImportStatus {
        target: definition.id.to_string(),
        state: if imported { "imported" } else { "not_imported" }.to_string(),
        client_detected,
        detail: if imported {
            match provider_config_file_primary(definition).layout {
                ProviderConfigLayout::ContinueModels => format!(
                    "已写入 {} 个 HiMind 模型；在 Continue 模型列表中选择",
                    models.len()
                ),
                ProviderConfigLayout::AiderConf => aider_imported_detail(&path, format, &models),
                ProviderConfigLayout::CrushConfig => format!(
                    "已写入 {} 个 HiMind 模型；Crush 的 large/small 已切到 himind",
                    models.len()
                ),
                ProviderConfigLayout::QoderSettings => format!(
                    "已写入 {} 个 HiMind 模型；Qoder 默认模型为 himind/{}",
                    models.len(),
                    models.first().cloned().unwrap_or_default()
                ),
                ProviderConfigLayout::ZCodeConfig => format!(
                    "已写入 {} 个 HiMind 模型；重启 ZCode 后可在模型选择器中看到",
                    models.len()
                ),
                ProviderConfigLayout::ZCodeProviderRules => {
                    format!("已写入 {} 个 HiMind 模型规则", models.len())
                }
            }
        } else if client_detected {
            format!("已检测到 {}，尚未导入 HiMind AI", definition.display_name)
        } else {
            definition.not_detected_hint.to_string()
        },
        config_path: path.to_string_lossy().to_string(),
        models,
        synced_at: String::new(),
        service: String::new(),
        ..Default::default()
    }
}

fn import_provider_config(
    definition: &AiProviderTargetDefinition,
    options: &Options,
    expected_user_id: &str,
    service: &str,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    let files = (definition.config_files)();
    let primary = provider_config_file_primary(definition);
    let client_detected = (definition.detected)();
    let client_id = format!("{}-import", definition.id);
    let credential = resolve_credential(options, expected_user_id, &client_id, service)?;
    // 服务声明了两族端点时，凭据已经按本客户端挑好端点；此时族内没有可选项
    // 才是真问题，直接给出「补一条端点」的修复建议，而不是让探针把它误判成
    // 网络不可达。
    if let Some(family) = required_protocol_family(definition.id) {
        if let Some((custom, _)) = custom_service_for_source(service) {
            if !service_family_available(&custom, family) {
                return Err(missing_family_hint(definition.display_name, family).into());
            }
        }
    }
    match definition.protocol_support {
        ProviderProtocolSupport::OpenAiOnly => {
            ensure_openai_compatible(&credential, definition.display_name)?
        }
        ProviderProtocolSupport::AnthropicOnly => {
            ensure_anthropic_compatible(&credential, definition.display_name)?
        }
        ProviderProtocolSupport::Both => {}
    }
    let models = available_models(&credential)?;
    let preferred = preferred_model(&credential)?;
    // 主配置与附属文件逐个读写：为每个文件单独写备份，避免一个文件失败后
    // 其他文件停在半写状态（失败会直接向上抛出，已写的文件保持可回滚）。
    let mut backup_path = String::new();
    for file in &files {
        let format = provider_config_format(&file.path);
        let original = if file.path.is_file() {
            fs::read_to_string(&file.path)?
        } else {
            String::new()
        };
        let updated =
            build_provider_config_file(file, &original, format, &credential, &models, &preferred)?;
        let backup = backup_and_write(&file.path, updated.as_bytes())?;
        if file.path == primary.path {
            backup_path = backup
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_default();
        }
    }
    Ok(AIProviderImportResult {
        ok: true,
        target: definition.id.to_string(),
        status: "configured".to_string(),
        model_count: models.len(),
        model: preferred,
        config_path: primary.path.to_string_lossy().to_string(),
        backup_path,
        client_detected,
        ..Default::default()
    })
}

fn cancel_provider_config(
    definition: &AiProviderTargetDefinition,
    restore: Option<&Value>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let files = (definition.config_files)();
    let primary = provider_config_file_primary(definition);
    let client_detected = (definition.detected)();
    let mut removed = false;
    let mut backup_path = String::new();
    let previous_files = restore
        .and_then(|value| value.get("files"))
        .and_then(Value::as_object);
    for file in &files {
        let format = provider_config_format(&file.path);
        let original = if file.path.is_file() {
            fs::read_to_string(&file.path)?
        } else {
            String::new()
        };
        let previous = previous_files
            .and_then(|files| files.get(&file.path.to_string_lossy().to_string()))
            .and_then(Value::as_str);
        let (updated, changed) =
            strip_provider_config_file(file.layout, &original, format, previous)?;
        if !changed {
            continue;
        }
        removed = true;
        let backup = backup_and_write(&file.path, updated.as_bytes())?;
        if file.path == primary.path {
            backup_path = backup
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_default();
        }
    }
    Ok(AIProviderImportCancelResult {
        ok: true,
        target: definition.id.to_string(),
        status: if removed { "cancelled" } else { "not_imported" }.to_string(),
        changed: removed,
        client_detected,
        detail: if removed {
            format!("已移除 {} 中的 HiMind 配置", definition.display_name)
        } else {
            format!("{} 当前没有 HiMind 导入记录", definition.display_name)
        },
        backup_path,
    })
}

impl AIClientAdapter for ProviderConfigAdapter {
    fn id(&self) -> &'static str {
        self.0.id
    }
    fn display_name(&self) -> &'static str {
        self.0.display_name
    }
    fn status(&self, _options: &Options) -> AIProviderImportStatus {
        provider_config_status(self.0)
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        plan_for(self.0.id, action, status)
    }
    fn import(
        &self,
        options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_provider_config(self.0, options, user_id, service)
    }
    fn owned_snapshot(&self, _options: &Options) -> Option<Value> {
        provider_config_owned_snapshot(self.0)
    }
    fn cancel(
        &self,
        _options: &Options,
        restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_provider_config(self.0, restore)
    }
    fn managed_fields(&self, _options: &Options) -> Option<ManagedFields> {
        // 声明式表的漂移检测按布局分派：只有 ZCode 有双文件结构，其余布局的
        // 托管段是单对象，提取规则尚未逐个验证，暂不参与比对。
        provider_config_managed_fields(self.0).ok().flatten()
    }
    fn current_managed_fields(
        &self,
        _options: &Options,
    ) -> Result<Option<ManagedFields>, ManagedFieldsError> {
        provider_config_managed_fields(self.0)
    }
}

/// 声明式客户端的托管字段提取。当前只实现 ZCode：它的写入面是两份文件、三个
/// 规则数组，是六个声明式客户端里结构最复杂、也最容易在重新导入时被写坏的一个。
///
/// 其余布局（Continue、Aider、Crush、Qoder）返回 `None` → `Unknown`，行为与引入
/// 漂移检测之前一致，避免在未逐个核实字段语义前误报。
fn provider_config_managed_fields(
    definition: &AiProviderTargetDefinition,
) -> Result<Option<ManagedFields>, ManagedFieldsError> {
    if definition.id != "zcode" {
        return Err(ManagedFieldsError::Unsupported);
    }
    let mut merged = ManagedFields::default();
    let mut found_any = false;
    for file in (definition.config_files)() {
        let text = match fs::read_to_string(&file.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(ManagedFieldsError::Unparseable(error.to_string())),
        };
        found_any = true;
        let parsed = parse_provider_config(&text, provider_config_format(&file.path), "ZCode")
            .map_err(|error| ManagedFieldsError::Unparseable(error.to_string()))?;
        let Some(Value::Object(root)) = parsed else {
            continue;
        };
        match file.layout {
            ProviderConfigLayout::ZCodeConfig => {
                merged = merged.with_segment("zcode.provider.himind");
                let provider = root
                    .get("provider")
                    .and_then(Value::as_object)
                    .and_then(|providers| providers.get(DECLARATIVE_PROVIDER_ID))
                    .and_then(Value::as_object);
                let Some(provider) = provider else { continue };
                for key in ["kind", "enabled", "source"] {
                    if let Some(value) = provider.get(key) {
                        merged = merged.with_key(
                            format!("zcode.provider.himind.{key}"),
                            value
                                .as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| value.to_string()),
                        );
                    }
                }
                if let Some(options) = provider.get("options").and_then(Value::as_object) {
                    if let Some(base_url) = options.get("baseURL").and_then(Value::as_str) {
                        merged = merged.with_key("zcode.provider.himind.baseURL", base_url);
                    }
                    if options.contains_key("apiKey") {
                        merged =
                            merged.with_key("zcode.provider.himind.apiKey", secret_placeholder());
                    }
                }
                let models = provider
                    .get("models")
                    .and_then(Value::as_object)
                    .map(|models| {
                        let mut names = models.keys().cloned().collect::<Vec<_>>();
                        names.sort();
                        names.join(",")
                    })
                    .unwrap_or_default();
                merged = merged.with_key("zcode.provider.himind.models", models);
            }
            ProviderConfigLayout::ZCodeProviderRules => {
                merged = merged.with_segment("zcode.providerRules");
                let config = root.get("config").and_then(Value::as_object);
                let rules = config
                    .and_then(|config| config.get("providerConfigRules"))
                    .and_then(Value::as_object);
                let rule = rules
                    .and_then(|rules| rules.get("providerRules"))
                    .and_then(Value::as_array)
                    .and_then(|rules| {
                        rules.iter().find(|rule| {
                            rule.get("providerId").and_then(Value::as_str)
                                == Some(DECLARATIVE_PROVIDER_ID)
                        })
                    });
                let Some(rule) = rule else { continue };
                merged = merged.with_key(
                    "zcode.providerRules.enabled",
                    rule.get("enabled")
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                );
                let api = rule
                    .get("config")
                    .and_then(Value::as_object)
                    .and_then(|config| config.get("api"))
                    .and_then(Value::as_object);
                if let Some(api) = api {
                    for key in ["type", "baseUrl"] {
                        if let Some(value) = api.get(key).and_then(Value::as_str) {
                            merged =
                                merged.with_key(format!("zcode.providerRules.api.{key}"), value);
                        }
                    }
                }
                let model_ids = rule
                    .get("config")
                    .and_then(Value::as_object)
                    .and_then(|config| config.get("personalModelIds"))
                    .and_then(Value::as_array)
                    .map(|ids| {
                        let mut names = ids
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect::<Vec<_>>();
                        names.sort();
                        names.join(",")
                    })
                    .unwrap_or_default();
                merged = merged.with_key("zcode.providerRules.models", model_ids);
            }
            _ => {}
        }
    }
    Ok(found_any.then_some(merged))
}

/// 布局在导入时会覆盖用户既有键时（Aider、Crush 的槽位、Qoder 的默认模型），
/// 导入前留存原文件用于还原；只做新增式合并的布局也会留存，取消逻辑忽略即可。
fn provider_config_owned_snapshot(definition: &AiProviderTargetDefinition) -> Option<Value> {
    let files = (definition.config_files)();
    let mut snapshot = serde_json::Map::new();
    for file in files {
        if let Ok(text) = fs::read_to_string(&file.path) {
            snapshot.insert(file.path.to_string_lossy().to_string(), Value::String(text));
        }
    }
    if snapshot.is_empty() {
        None
    } else {
        Some(json!({ "files": Value::Object(snapshot) }))
    }
}

// cc-switch v3.16+ 以供应商 settings_config.modelCatalog 为模型列表唯一事实源：
// 启用供应商时生成 ~/.codex/cc-switch-model-catalog.json 并注入 model_catalog_json，
// Codex 重启后 /model 才能列出第三方模型；官方 deep link 协议无法携带该字段。
// config.toml 采用保留式合并：HiMind 只接管 auth、默认模型、provider 端点与模型目录，
// notify、mcp_servers 等用户在 cc-switch 中回填的自定义段原样保留。
fn build_cc_switch_provider_settings(
    credential: &AIClientCredential,
    models: &[String],
    preferred: &str,
    existing: Option<&Value>,
) -> Result<String, Box<dyn Error>> {
    let endpoint = normalized_base_url(&credential.access.base_url)?;
    let mut document =
        match existing.and_then(|settings| settings.get("config").and_then(Value::as_str)) {
            Some(text) => text
                .parse::<DocumentMut>()
                .map_err(|error| format!("CC Switch 既有 config.toml 格式无效：{error}"))?,
            None => DocumentMut::default(),
        };
    document["model_provider"] = value("custom");
    document["model"] = value(preferred);
    if document.get("model_reasoning_effort").is_none() {
        document["model_reasoning_effort"] = value("high");
    }
    if document.get("disable_response_storage").is_none() {
        document["disable_response_storage"] = value(true);
    }
    let providers = document
        .as_table_mut()
        .entry("model_providers")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .ok_or("CC Switch 既有 config 的 model_providers 不是表")?;
    let provider = providers
        .entry("custom")
        .or_insert(Item::Table(Table::new()))
        .as_table_mut()
        .ok_or("CC Switch 既有 config 的 model_providers.custom 不是表")?;
    provider["name"] = value(MANAGED_VENDOR);
    provider["base_url"] = value(endpoint.as_str());
    provider["wire_api"] = value(openai_wire_api(credential));
    provider["requires_openai_auth"] = value(true);

    let previous_entries = existing
        .and_then(|settings| settings.pointer("/modelCatalog/models"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let catalog = models
        .iter()
        .map(|model| {
            previous_entries
                .iter()
                .find(|entry| entry.get("model").and_then(Value::as_str) == Some(model.as_str()))
                .cloned()
                .unwrap_or_else(|| json!({ "model": model, "displayName": model }))
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "auth": { "OPENAI_API_KEY": credential.api_key },
        "config": document.to_string(),
        "modelCatalog": { "models": catalog },
    })
    .to_string())
}

// CC Switch 是长驻 GUI 且持有数据库连接，外部写库需等待其释放锁，否则 SQLITE_BUSY 立即失败。
fn open_cc_switch_database(path: &Path) -> Result<Connection, Box<dyn Error>> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(15))?;
    Ok(connection)
}

#[cfg(test)]
fn write_cc_switch_provider(
    path: &Path,
    settings: &str,
    website: &str,
) -> Result<PathBuf, Box<dyn Error>> {
    write_cc_switch_provider_with(path, website, |_| Ok(settings.to_string()))
}

fn write_cc_switch_provider_with(
    path: &Path,
    website: &str,
    build: impl FnOnce(&Connection) -> Result<String, Box<dyn Error>>,
) -> Result<PathBuf, Box<dyn Error>> {
    let _registry = crate::store::ai_registry::lock()?;
    let mut connection = open_cc_switch_database(path)?;
    let has_table: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='providers')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Err("CC Switch 数据库结构未就绪，请先打开一次 CC Switch".into());
    }
    let backup = backup_sqlite_database(&connection, path)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = client_sqlite::snapshot(&transaction)?;
    let settings = build(&transaction)?;
    let was_current: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM providers WHERE app_type = 'codex' AND id LIKE 'himind-%' AND is_current = 1)",
        [],
        |row| row.get(0),
    )?;
    // CC Switch 是长驻 GUI，其内存供应商列表仍引用既有 HiMind 行的 id；复用该 id
    // （优先 current 行）可避免“供应商不存在”的悬空引用，仅当没有历史行时才新建。
    let target_id: String = transaction
        .query_row(
            "SELECT id FROM providers WHERE app_type = 'codex' AND id LIKE 'himind-%'
             ORDER BY CASE WHEN is_current = 1 THEN 0 ELSE 1 END,
                      CASE WHEN id = ?1 THEN 0 ELSE 1 END, id LIMIT 1",
            params![CC_SWITCH_PROVIDER_ID],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_else(|| CC_SWITCH_PROVIDER_ID.to_string());
    transaction.execute(
        "DELETE FROM provider_endpoints WHERE app_type = 'codex' AND provider_id IN (SELECT id FROM providers WHERE app_type = 'codex' AND id LIKE 'himind-%' AND id <> ?1)",
        params![target_id],
    )?;
    transaction.execute(
        "DELETE FROM providers WHERE app_type = 'codex' AND id LIKE 'himind-%' AND id <> ?1",
        params![target_id],
    )?;
    transaction.execute(
        "INSERT INTO providers (id, app_type, name, settings_config, website_url, created_at, is_current)
         VALUES (?1, 'codex', ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id, app_type) DO UPDATE SET
           name = excluded.name,
           settings_config = excluded.settings_config,
           website_url = excluded.website_url",
        params![
            target_id,
            MANAGED_VENDOR,
            settings,
            website,
            unix_now_millis() as i64,
            was_current
        ],
    )?;
    let after = client_sqlite::snapshot(&transaction)?;
    client_transaction::record_sqlite(path, &before, &after)?;
    transaction.commit()?;
    #[cfg(test)]
    crate::store::atomic_file::interruption_point("client_sqlite_committed");
    Ok(backup)
}

fn read_cc_switch_managed_settings(path: &Path) -> Result<Option<Value>, Box<dyn Error>> {
    let connection = open_cc_switch_database(path)?;
    read_cc_switch_settings_from(&connection)
}

fn read_cc_switch_settings_from(connection: &Connection) -> Result<Option<Value>, Box<dyn Error>> {
    let has_table: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='providers')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(None);
    }
    let settings: Option<String> = connection
        .query_row(
            "SELECT settings_config FROM providers WHERE app_type = 'codex' AND id LIKE 'himind-%' ORDER BY CASE WHEN is_current = 1 THEN 0 ELSE 1 END, CASE WHEN id = 'himind-codex' THEN 0 ELSE 1 END, id LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match settings {
        Some(text) => Ok(Some(
            serde_json::from_str(&text).map_err(|_| "CC Switch 中的 HiMind 供应商配置无法解析")?,
        )),
        None => Ok(None),
    }
}

fn read_cc_switch_managed_models(path: &Path) -> Result<Option<Vec<String>>, Box<dyn Error>> {
    let settings = read_cc_switch_managed_settings(path)?;
    Ok(Some(
        settings
            .as_ref()
            .and_then(|value| value.pointer("/modelCatalog/models"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("model").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    ))
}

/// 解析 WorkBuddy models.json，并把两种根形态归一到对象。
///
/// WorkBuddy 自己会把空配置写成顶层数组 `[]`（更早还写过 0 字节文件），而 HiMind
/// 写入的是对象 `{ models, availableModels }`。两者都必须能读：顶层数组按「模型列表」
/// 包成对象，并返回 `true`，让调用方按原形态写回——不擅自替 WorkBuddy 改变表示法。
/// 其它根类型继续报错。
fn workbuddy_root_value(content: &str, action: &str) -> Result<(Value, bool), Box<dyn Error>> {
    if content.trim().is_empty() {
        return Ok((json!({}), false));
    }
    let root = serde_json::from_str::<Value>(content)
        .map_err(|_| format!("WorkBuddy models.json 格式无效，已停止{action}且未覆盖原文件"))?;
    if root.is_array() {
        return Ok((json!({ "models": root }), true));
    }
    if !root.is_object() {
        return Err("WorkBuddy models.json 根节点必须是 JSON 对象或数组".into());
    }
    Ok((root, false))
}

/// 按 root 的原形态写回：顶层数组根重新序列化成数组，对象根保持对象。
fn workbuddy_serialize(root: &Value, array_root: bool) -> Result<String, Box<dyn Error>> {
    let value = if array_root {
        root.get("models").cloned().unwrap_or_else(|| json!([]))
    } else {
        root.clone()
    };
    Ok(format!("{}\n", serde_json::to_string_pretty(&value)?))
}

fn merge_workbuddy_models(
    content: &str,
    credential: &AIClientCredential,
) -> Result<(String, usize), Box<dyn Error>> {
    let (mut root, array_root) = workbuddy_root_value(content, "导入")?;
    let object = root
        .as_object_mut()
        .ok_or("WorkBuddy models.json 根节点必须是 JSON 对象")?;
    let models = object
        .entry("models")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or("WorkBuddy models.json 的 models 必须是数组")?;

    let previous_managed_ids = models
        .iter()
        .filter(|item| is_managed_workbuddy_model(item))
        .filter_map(|item| item.get("id").and_then(Value::as_str).map(str::to_string))
        .collect::<HashSet<_>>();
    models.retain(|item| !is_managed_workbuddy_model(item));

    let aliases = available_models(credential)?;
    // WorkBuddy's models.json contract is fixed to Chat Completions; retain
    // that client-specific capability even when the service supports Responses.
    let endpoint = chat_completions_url(&credential.access.base_url)?;
    let mut generated_id_set = HashSet::new();
    let mut generated_ids = Vec::new();
    for alias in &aliases {
        let mut id = workbuddy_model_id(alias);
        if !generated_id_set.insert(id.clone()) {
            id = format!("{}-{}", id, generated_id_set.len() + 1);
            generated_id_set.insert(id.clone());
        }
        generated_ids.push(id.clone());
        models.push(json!({
            "id": id,
            // WorkBuddy renders custom models as `<name>: <id>`, so keep the
            // configured name brand-only to avoid repeating the model alias.
            "name": MANAGED_VENDOR,
            "vendor": MANAGED_VENDOR,
            "apiKey": credential.api_key,
            "url": endpoint,
            "supportsToolCall": true,
            "supportsImages": false
        }));
    }

    let available = object
        .entry("availableModels")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or("WorkBuddy models.json 的 availableModels 必须是数组")?;
    available.retain(|item| {
        item.as_str()
            .map(|id| !previous_managed_ids.contains(id))
            .unwrap_or(true)
    });
    let mut existing = available
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<HashSet<_>>();
    for id in generated_ids {
        if existing.insert(id.clone()) {
            available.push(Value::String(id));
        }
    }
    Ok((workbuddy_serialize(&root, array_root)?, aliases.len()))
}

fn available_models(credential: &AIClientCredential) -> Result<Vec<String>, Box<dyn Error>> {
    let mut seen = HashSet::new();
    let mut models = credential
        .access
        .models
        .iter()
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
        .filter(|item| seen.insert((*item).to_string()))
        .map(str::to_string)
        .collect::<Vec<_>>();
    if models.is_empty() {
        models.push(preferred_model(credential)?);
    }
    Ok(models)
}

fn is_managed_workbuddy_model(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.get("vendor").and_then(Value::as_str) == Some(MANAGED_VENDOR)
}

fn workbuddy_model_id(alias: &str) -> String {
    // WorkBuddy adds its own `custom-local:` namespace in the UI and removes it
    // before sending a request. The remaining ID must therefore stay equal to
    // the model alias authorized by the HiMind gateway.
    alias.trim().to_string()
}

fn legacy_workbuddy_model_id(alias: &str) -> String {
    let mut normalized = String::new();
    let mut pending_separator = false;
    for character in alias.trim().chars() {
        if character.is_ascii_alphanumeric() {
            if pending_separator && !normalized.is_empty() {
                normalized.push('-');
            }
            normalized.push(character.to_ascii_lowercase());
            pending_separator = false;
        } else {
            pending_separator = !normalized.is_empty();
        }
    }
    format!("himind-{normalized}")
}

fn legacy_workbuddy_model_mappings(aliases: &[String]) -> Vec<(String, String)> {
    let mut mappings = HashMap::new();
    for alias in aliases {
        let current = workbuddy_model_id(alias);
        let legacy = legacy_workbuddy_model_id(alias);
        if !current.is_empty() && legacy != current {
            mappings.insert(legacy, current);
        }
    }
    mappings.into_iter().collect()
}

fn migrate_workbuddy_sessions(
    models_path: &Path,
    aliases: &[String],
) -> Result<usize, Box<dyn Error>> {
    let mappings = legacy_workbuddy_model_mappings(aliases);
    if mappings.is_empty() {
        return Ok(0);
    }
    let Some(config_directory) = models_path.parent() else {
        return Ok(0);
    };
    let database_path = config_directory.join("workbuddy.db");
    match fs::metadata(&database_path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err("client_workbuddy_database_not_file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(_) => return Err("client_workbuddy_database_unavailable".into()),
    }

    // Never create a replacement if the client removes its database after stat.
    let mut connection =
        Connection::open_with_flags(&database_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|_| "client_workbuddy_database_unavailable")?;
    let has_sessions_table: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sessions')",
        [],
        |row| row.get(0),
    )?;
    if !has_sessions_table {
        return Ok(0);
    }

    let stale_count = mappings.iter().try_fold(0usize, |total, (legacy, _)| {
        let namespaced = format!("custom-local:{legacy}");
        let count: usize = connection.query_row(
            "SELECT COUNT(*) FROM sessions WHERE model = ?1 OR model = ?2",
            params![legacy, namespaced],
            |row| row.get(0),
        )?;
        Ok::<usize, rusqlite::Error>(total + count)
    })?;
    if stale_count == 0 {
        return Ok(0);
    }

    backup_workbuddy_database(&connection, &database_path)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = client_sqlite::snapshot_workbuddy(&transaction, &mappings)?;
    let mut migrated = 0usize;
    for (legacy, current) in mappings {
        migrated += transaction.execute(
            "UPDATE sessions SET model = CASE WHEN model = ?1 THEN ?2 ELSE ?3 END WHERE model = ?1 OR model = ?4",
            params![
                legacy,
                current,
                format!("custom-local:{current}"),
                format!("custom-local:{legacy}")
            ],
        )?;
    }
    let after = client_sqlite::reread_workbuddy(&transaction, &before)?;
    client_transaction::record_sqlite(&database_path, &before, &after)?;
    transaction.commit()?;
    #[cfg(test)]
    crate::store::atomic_file::interruption_point("workbuddy_sqlite_committed");
    Ok(migrated)
}

fn backup_workbuddy_database(
    connection: &Connection,
    database_path: &Path,
) -> Result<PathBuf, Box<dyn Error>> {
    let file_name = database_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("workbuddy.db");
    let backup_path = database_path.with_file_name(format!(
        "{file_name}.himind-backup-{}.bak",
        unix_now_millis()
    ));
    let mut destination = Connection::open(&backup_path)?;
    let backup = Backup::new(connection, &mut destination)?;
    backup.run_to_completion(8, Duration::from_millis(25), None)?;
    drop(backup);
    destination.close().map_err(|(_, error)| error)?;
    Ok(backup_path)
}

fn unix_now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub(crate) fn unix_now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn normalized_base_url(value: &str) -> Result<String, Box<dyn Error>> {
    let mut url = Url::parse(value.trim()).map_err(|_| "AI Base URL 无效")?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("AI Base URL 仅支持 http 或 https".into());
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_string();
    url.set_path(if path.is_empty() { "/" } else { &path });
    Ok(url.to_string().trim_end_matches('/').to_string())
}

fn chat_completions_url(value: &str) -> Result<String, Box<dyn Error>> {
    let base = normalized_base_url(value)?;
    if base.ends_with("/chat/completions") {
        Ok(base)
    } else {
        Ok(format!("{base}/chat/completions"))
    }
}

fn openai_protocol_is_chat(credential: &AIClientCredential) -> bool {
    credential.access.protocol.trim() == "openai-chat"
}

fn openai_wire_api(credential: &AIClientCredential) -> &'static str {
    if openai_protocol_is_chat(credential) {
        "chat"
    } else {
        "responses"
    }
}

fn openai_provider_type(credential: &AIClientCredential) -> &'static str {
    if openai_protocol_is_chat(credential) {
        "openai"
    } else {
        "openai_responses"
    }
}

/// 入口协议兼容性判定：先看服务的 `protocol` 标签，标签不匹配时**再探测端点**
/// 是否真的支持目标协议（能力判定），而不是只凭标签拒绝。
///
/// 起因：HiMind 云端网关同时讲 Anthropic 与 OpenAI，但服务记录只标了
/// `openai-responses`；标签判定会误拦这类「标签单一、端点多协议」的服务，
/// 例如把可用的网关服务导入 Claude Desktop。探测确认可达即放行，探测不了
/// 或明确不支持，才回落到原有的清晰报错。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RequiredProtocol {
    Anthropic,
    OpenAi,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ProbeVerdict {
    Supported,
    Unsupported,
    Unavailable,
}

#[cfg(not(test))]
fn protocol_probe(credential: &AIClientCredential, required: RequiredProtocol) -> ProbeVerdict {
    probe_endpoint_protocol(credential, required)
}

#[cfg(test)]
fn protocol_probe(_credential: &AIClientCredential, _required: RequiredProtocol) -> ProbeVerdict {
    // 单测不打网络：回落到标签判定，行为与历史一致。
    ProbeVerdict::Unavailable
}

/// 标签是否已经满足目标协议。`openai-chat` / `openai-responses` 都算 OpenAI 兼容。
fn label_satisfies_protocol(credential: &AIClientCredential, required: RequiredProtocol) -> bool {
    match required {
        RequiredProtocol::Anthropic => credential.access.protocol.trim() == "anthropic",
        RequiredProtocol::OpenAi => credential.access.protocol.trim() != "anthropic",
    }
}

/// 纯判定：标签满足即放行；否则看探测结论。
fn protocol_gate(label_ok: bool, verdict: ProbeVerdict) -> bool {
    label_ok || verdict == ProbeVerdict::Supported
}

#[cfg(not(test))]
fn probe_endpoint_protocol(
    credential: &AIClientCredential,
    required: RequiredProtocol,
) -> ProbeVerdict {
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
    else {
        return ProbeVerdict::Unavailable;
    };
    match required {
        RequiredProtocol::Anthropic => {
            let Ok(root) = anthropic_api_root_checked(&credential.access.base_url) else {
                return ProbeVerdict::Unavailable;
            };
            let model = preferred_model(credential).unwrap_or_default();
            let body = json!({
                "model": model,
                "max_tokens": 1,
                "messages": [{ "role": "user", "content": "ping" }],
            });
            let Ok(response) = client
                .post(format!("{root}/v1/messages"))
                .header("x-api-key", &credential.api_key)
                .header("anthropic-version", "2023-06-01")
                .header("content-type", "application/json")
                .json(&body)
                .send()
            else {
                return ProbeVerdict::Unavailable;
            };
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .keys()
                .map(|name| name.as_str().to_string())
                .collect::<Vec<_>>();
            let body = response.text().unwrap_or_default();
            classify_anthropic_probe(status, &headers, &body)
        }
        RequiredProtocol::OpenAi => {
            let Ok(base) = normalized_base_url(&credential.access.base_url) else {
                return ProbeVerdict::Unavailable;
            };
            let Ok(response) = client
                .get(format!("{base}/models"))
                .bearer_auth(&credential.api_key)
                .send()
            else {
                return ProbeVerdict::Unavailable;
            };
            let status = response.status().as_u16();
            let body = response.text().unwrap_or_default();
            classify_openai_probe(status, &body)
        }
    }
}

/// Anthropic 探针判读：2xx 直接成立；4xx 里 Anthropic 的错误信封
/// （`{"type":"error","error":{...}}`）或 `anthropic-*` 响应头也足以证明端点讲该协议；
/// 404 说明没有该路由，判为不支持。
fn classify_anthropic_probe(status: u16, header_names: &[String], body: &str) -> ProbeVerdict {
    if (200..300).contains(&status) {
        return ProbeVerdict::Supported;
    }
    if status == 404 {
        return ProbeVerdict::Unsupported;
    }
    if header_names
        .iter()
        .any(|name| name.to_ascii_lowercase().starts_with("anthropic-"))
    {
        return ProbeVerdict::Supported;
    }
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if value.get("type").and_then(Value::as_str) == Some("error")
            && value.get("error").is_some_and(Value::is_object)
        {
            return ProbeVerdict::Supported;
        }
    }
    ProbeVerdict::Unsupported
}

/// OpenAI 探针判读：`/models` 2xx 且带 `data`/`object:list` 才成立；
/// 其余（含 401/404）一律判为不支持，避免把不可用端点误放行。
fn classify_openai_probe(status: u16, body: &str) -> ProbeVerdict {
    if !(200..300).contains(&status) {
        return ProbeVerdict::Unsupported;
    }
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if value.get("data").is_some_and(Value::is_array)
            || value.get("object").and_then(Value::as_str) == Some("list")
        {
            return ProbeVerdict::Supported;
        }
    }
    ProbeVerdict::Unsupported
}

/// 只支持 OpenAI 兼容协议的客户端必须显式拒绝 Anthropic 服务。
///
/// 这些客户端的配置里只有 `chat`/`responses` 两种线格式，把 Anthropic 端点按
/// Responses 写进去会得到一个能保存、但一发请求就失败的配置。这里提前报错并给出
/// 可用去处，比让用户在客户端里排查一个 404 更清楚。
///
/// 标签为 Anthropic 时，先探测端点是否其实也讲 OpenAI（标签单一、端点多协议），
/// 探测确认为不支持才拒绝。
/// 只吃 OpenAI 兼容协议的客户端不得拿到 Anthropic 服务。
///
/// 多端点服务在 `resolve_credential` 里已经按客户端挑好端点：只要服务声明了
/// OpenAI 兼容端点，凭据的 `protocol` 就已经是 OpenAI 系列，标签判定直接放行，
/// 不会再走探针。走到探针分支意味着服务确实没有这一族端点——此时探测只用于
/// 放行「标签单一、端点多协议」的老服务。
fn ensure_openai_compatible(
    credential: &AIClientCredential,
    client_label: &str,
) -> Result<(), Box<dyn Error>> {
    if !label_satisfies_protocol(credential, RequiredProtocol::OpenAi) {
        let verdict = protocol_probe(credential, RequiredProtocol::OpenAi);
        if !protocol_gate(false, verdict) {
            return Err(format!(
                "{client_label} 只支持 OpenAI 兼容的 AI 服务，当前服务使用 Anthropic 协议。\
                 请改用 HiMind AI 或选择 OpenAI Chat / OpenAI Responses 的服务；\
                 Anthropic 服务可以导入到 Claude Code、OpenCode 等支持该协议的客户端。"
            )
            .into());
        }
    }
    Ok(())
}

/// 只吃 Anthropic Messages 的客户端（ZCode 的自定义 provider 固定 kind=anthropic）
/// 遇到 OpenAI 兼容服务时同样提前拦下：写进去只能保存、一发请求就失败。
///
/// 标签不是 Anthropic 时，先探测端点是否其实也讲 Anthropic（同一端点两种协议的服务
/// 很常见，例如 HiMind 网关），探测确认支持即放行。
fn ensure_anthropic_compatible(
    credential: &AIClientCredential,
    client_label: &str,
) -> Result<(), Box<dyn Error>> {
    if !label_satisfies_protocol(credential, RequiredProtocol::Anthropic) {
        let verdict = protocol_probe(credential, RequiredProtocol::Anthropic);
        if !protocol_gate(false, verdict) {
            return Err(format!(
                "{client_label} 的自定义 AI 服务只支持 Anthropic 协议，当前服务使用 OpenAI 兼容协议。\
                 请改用 Anthropic 协议的服务；OpenAI 兼容服务可以导入到 Continue、Crush、Qoder 等客户端。"
            )
            .into());
        }
    }
    Ok(())
}

/// 探针用的 Anthropic 根地址（剥掉末尾 `/v1`），失败时不 panic。
#[cfg(not(test))]
fn anthropic_api_root_checked(value: &str) -> Result<String, Box<dyn Error>> {
    anthropic_base_url(value)
}

fn workbuddy_models_path() -> PathBuf {
    if let Some(path) = env::var_os("HIMIND_WORKBUDDY_MODELS_CONFIG") {
        return PathBuf::from(path);
    }
    workbuddy_models_path_in(&user_home())
}

fn workbuddy_models_path_in(home: &Path) -> PathBuf {
    // WorkBuddy Desktop uses its own runtime directory. `.codebuddy` belongs to
    // the standalone CodeBuddy CLI and is not observed by the desktop client.
    home.join(".workbuddy").join("models.json")
}

fn vscode_import_status_path(options: &Options) -> PathBuf {
    options
        .state_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(VSCODE_IMPORT_STATUS_FILE)
}

fn cc_switch_database_path() -> PathBuf {
    if let Some(path) = env::var_os("HIMIND_CC_SWITCH_DATABASE") {
        return PathBuf::from(path);
    }
    user_home().join(".cc-switch").join("cc-switch.db")
}

fn cc_switch_managed_provider_count(path: &Path) -> Result<usize, Box<dyn Error>> {
    let connection = open_cc_switch_database(path)?;
    let has_table: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='providers')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(0);
    }
    let count: usize = connection.query_row(
        "SELECT COUNT(*) FROM providers WHERE app_type = 'codex' AND name = 'HiMind' AND id LIKE 'himind-%'",
        [],
        |row| row.get(0),
    )?;
    Ok(count)
}

fn cancel_cc_switch() -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    let _registry = crate::store::ai_registry::lock()?;
    let path = cc_switch_database_path();
    let client_detected =
        cc_switch_protocol_registered() || running_cc_switch_executable().is_some();
    if !path.is_file() {
        return Ok(AIProviderImportCancelResult {
            ok: true,
            target: "cc-switch".to_string(),
            status: "not_imported".to_string(),
            changed: false,
            client_detected,
            detail: "CC Switch 当前没有 HiMind 导入记录".to_string(),
            backup_path: String::new(),
        });
    }
    let count = cc_switch_managed_provider_count(&path)?;
    if count == 0 {
        return Ok(AIProviderImportCancelResult {
            ok: true,
            target: "cc-switch".to_string(),
            status: "not_imported".to_string(),
            changed: false,
            client_detected,
            detail: "CC Switch 当前没有 HiMind 导入记录".to_string(),
            backup_path: String::new(),
        });
    }
    let mut connection = open_cc_switch_database(&path)?;
    let backup = backup_sqlite_database(&connection, &path)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = client_sqlite::snapshot(&transaction)?;
    transaction.execute(
        "DELETE FROM provider_endpoints WHERE app_type = 'codex' AND provider_id IN (SELECT id FROM providers WHERE app_type = 'codex' AND name = 'HiMind' AND id LIKE 'himind-%')",
        [],
    )?;
    let removed = transaction.execute(
        "DELETE FROM providers WHERE app_type = 'codex' AND name = 'HiMind' AND id LIKE 'himind-%'",
        [],
    )?;
    let after = client_sqlite::snapshot(&transaction)?;
    client_transaction::record_sqlite(&path, &before, &after)?;
    transaction.commit()?;
    #[cfg(test)]
    crate::store::atomic_file::interruption_point("client_sqlite_committed");
    Ok(AIProviderImportCancelResult {
        ok: true,
        target: "cc-switch".to_string(),
        status: "cancelled".to_string(),
        changed: removed > 0,
        client_detected,
        detail: format!("已从 CC Switch 移除 {removed} 个 HiMind 供应商"),
        backup_path: backup.to_string_lossy().to_string(),
    })
}

fn backup_sqlite_database(
    connection: &Connection,
    database_path: &Path,
) -> Result<PathBuf, Box<dyn Error>> {
    let file_name = database_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("cc-switch.db");
    let backup_path = database_path.with_file_name(format!(
        "{file_name}.himind-backup-{}.bak",
        unix_now_millis()
    ));
    let mut destination = Connection::open(&backup_path)?;
    let backup = Backup::new(connection, &mut destination)?;
    backup.run_to_completion(8, Duration::from_millis(25), None)?;
    drop(backup);
    destination.close().map_err(|(_, error)| error)?;
    Ok(backup_path)
}

fn user_home() -> PathBuf {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[derive(Deserialize)]
struct VSCodeExtensionManifest {
    name: String,
    publisher: String,
    version: String,
}

fn ensure_vscode_extension() -> Result<PathBuf, Box<dyn Error>> {
    let _lock = VSCODE_EXTENSION_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| "VS Code 导入锁不可用")?;
    let cli = locate_vscode_cli()
        .ok_or("未检测到 VS Code，请先安装；便携版可配置 HIMIND_VSCODE_CLI 指向 bin\\code.cmd")?;
    ensure_supported_vscode_version(&cli)?;
    let vsix = bundled_vscode_vsix_path()?;
    let bundled_version = read_vscode_vsix_version(&vsix)?;
    let installed_version = installed_vscode_extension_version(&cli)?;
    let install_required =
        vscode_extension_install_required(installed_version.as_deref(), &bundled_version)?;
    if install_required {
        install_vscode_extension(&cli, &vsix)?;
        let installed = wait_for_vscode_extension_version(&cli)?
            .ok_or("VS Code CLI 已返回安装成功，但未检测到 HiMind AI 扩展")?;
        if compare_extension_versions(&installed, &bundled_version)? == Ordering::Less {
            return Err(format!(
                "HiMind AI 扩展安装校验失败：当前版本 {installed}，内置版本 {bundled_version}"
            )
            .into());
        }
    }
    // The stable @himind participant remains usable when a system-wide VS
    // Code install prevents a normal user from editing product.json. The
    // proposed model picker is an enhancement, not a reason to fail the
    // complete installation and enrollment flow.
    if let Err(error) = ensure_vscode_chat_provider_allowlist(&cli) {
        eprintln!("VS Code chatProvider allowlist skipped: {error}");
    }
    Ok(cli)
}

/// Reconcile a previously imported VS Code installation after Agent startup.
/// VS Code updates install a new version directory and replace product.json;
/// repairing here keeps the provider available after ordinary upgrades without
/// requiring the user to repeat the import flow.
pub(crate) fn reconcile_vscode_import(options: &Options) {
    crate::store::ai_services::diagnose_startup();
    if !vscode_import_status_path(options).is_file() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("himind-vscode-reconcile".to_string())
        .spawn(|| match ensure_vscode_extension() {
            Ok(_) => {}
            Err(error) => eprintln!("VS Code HiMind import reconciliation skipped: {error}"),
        });
}

/// The Language Model Chat Provider API is still a VS Code proposal. Unlike a
/// launch flag, the product allowlist survives ordinary desktop launches and
/// window restarts. Keep the change local to the installed VS Code version and
/// retain a timestamped backup so an update or uninstall can restore the file.
fn ensure_vscode_chat_provider_allowlist(cli: &Path) -> Result<(), Box<dyn Error>> {
    let install_root = cli
        .parent()
        .and_then(Path::parent)
        .ok_or("无法定位 VS Code 安装目录")?;
    let mut product_paths = Vec::new();
    let direct = install_root.join("resources/app/product.json");
    if direct.is_file() {
        product_paths.push(direct);
    }
    if let Ok(entries) = fs::read_dir(install_root) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("resources/app/product.json");
            if candidate.is_file() {
                product_paths.push(candidate);
            }
        }
    }
    product_paths.sort();
    product_paths.dedup();
    if product_paths.is_empty() {
        return Err("无法找到 VS Code product.json，无法持久启用 HiMind 模型 Provider".into());
    }
    for product_path in product_paths {
        let original = fs::read(&product_path)?;
        let mut product: Value = serde_json::from_slice(&original)
            .map_err(|error| format!("VS Code product.json 格式无效：{error}"))?;
        if !product
            .get("extensionEnabledApiProposals")
            .is_some_and(Value::is_object)
        {
            product["extensionEnabledApiProposals"] = json!({});
        }
        let proposals = product
            .get_mut("extensionEnabledApiProposals")
            .and_then(Value::as_object_mut)
            .ok_or("VS Code product.json 的 extensionEnabledApiProposals 格式无效")?;
        let entry = proposals
            .entry(VSCODE_EXTENSION_ID.to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        let list = entry
            .as_array_mut()
            .ok_or("VS Code product.json 的 HiMind API 白名单格式无效")?;
        if list
            .iter()
            .any(|item| item.as_str() == Some(VSCODE_CHAT_PROVIDER_PROPOSAL))
        {
            continue;
        }
        list.push(Value::String(VSCODE_CHAT_PROVIDER_PROPOSAL.to_string()));

        let backup = product_path.with_file_name(format!(
            "product.json.himind-backup-{}.json",
            unix_now_millis()
        ));
        crate::store::atomic_file::write_without_backup(&backup, &original)?;
        if let Err(error) = crate::store::atomic_file::write_without_backup(
            &product_path,
            &serde_json::to_vec_pretty(&product)?,
        ) {
            return Err(format!(
                "无法更新 VS Code product.json（备份位于 {}）：{error}",
                backup.display()
            )
            .into());
        }
    }
    Ok(())
}

fn locate_vscode_cli() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(value) = env::var_os("HIMIND_VSCODE_CLI") {
        candidates.push(PathBuf::from(value));
    }
    candidates.extend(vscode_running_process_candidates());
    candidates.extend(vscode_registry_candidates());
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        let root = PathBuf::from(local_app_data).join("Programs");
        candidates.push(root.join("Microsoft VS Code/bin/code.cmd"));
        candidates.push(root.join("Microsoft VS Code Insiders/bin/code-insiders.cmd"));
    }
    for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(program_files) = env::var_os(variable) {
            let root = PathBuf::from(program_files);
            candidates.push(root.join("Microsoft VS Code/bin/code.cmd"));
            candidates.push(root.join("Microsoft VS Code Insiders/bin/code-insiders.cmd"));
        }
    }
    if cfg!(windows) {
        candidates.push(PathBuf::from(r"C:\Programs\Microsoft VS Code\bin\code.cmd"));
        candidates.push(PathBuf::from(
            r"C:\Programs\Microsoft VS Code Insiders\bin\code-insiders.cmd",
        ));
    }
    candidates.extend(vscode_path_candidates());
    candidates.push(PathBuf::from("code"));
    candidates.push(PathBuf::from("code-insiders"));

    let mut seen = HashSet::new();
    candidates.into_iter().find_map(|candidate| {
        let key = candidate.to_string_lossy().to_ascii_lowercase();
        if !seen.insert(key) {
            return None;
        }
        resolve_vscode_cli_candidate(&candidate)
    })
}

fn locate_vscode_cli_for_status() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(value) = env::var_os("HIMIND_VSCODE_CLI") {
        candidates.push(PathBuf::from(value));
    }
    candidates.extend(vscode_registry_candidates());
    candidates.extend(vscode_path_candidates());
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            candidates.push(directory.join("code.cmd"));
            candidates.push(directory.join("code-insiders.cmd"));
            candidates.push(directory.join("code"));
            candidates.push(directory.join("code-insiders"));
        }
    }
    let mut seen = HashSet::new();
    candidates.into_iter().find(|candidate| {
        let key = candidate.to_string_lossy().to_ascii_lowercase();
        seen.insert(key) && candidate.is_file()
    })
}

fn resolve_vscode_cli_candidate(candidate: &Path) -> Option<PathBuf> {
    if candidate.components().count() == 1 {
        return vscode_path_command(candidate);
    }
    vscode_cli_available(candidate).then(|| candidate.to_path_buf())
}

#[cfg(windows)]
fn vscode_path_command(command: &Path) -> Option<PathBuf> {
    let output = Command::new("where.exe")
        .arg(command)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .find(|path| vscode_cli_available(path))
}

#[cfg(not(windows))]
fn vscode_path_command(command: &Path) -> Option<PathBuf> {
    vscode_cli_available(command).then(|| command.to_path_buf())
}

fn vscode_path_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for root in [
        "LOCALAPPDATA",
        "USERPROFILE",
        "ProgramFiles",
        "ProgramFiles(x86)",
    ] {
        let Some(root) = env::var_os(root).map(PathBuf::from) else {
            continue;
        };
        for relative in [
            "Microsoft VS Code/bin/code.cmd",
            "Microsoft VS Code Insiders/bin/code-insiders.cmd",
            "scoop/apps/vscode/current/bin/code.cmd",
            "scoop/apps/vscode-insiders/current/bin/code-insiders.cmd",
        ] {
            candidates.push(root.join(relative));
        }
    }
    candidates
}

#[cfg(windows)]
fn vscode_running_process_candidates() -> Vec<PathBuf> {
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-CimInstance Win32_Process | Where-Object { $_.Name -in @('Code.exe','Code - Insiders.exe') -and $_.ExecutablePath } | Select-Object -ExpandProperty ExecutablePath",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter_map(|value| vscode_cli_from_executable(Path::new(value)))
        .collect()
}

#[cfg(not(windows))]
fn vscode_running_process_candidates() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(windows)]
fn vscode_registry_candidates() -> Vec<PathBuf> {
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };
    use winreg::RegKey;

    let mut candidates = Vec::new();
    for (root, key_path) in [
        (
            RegKey::predef(HKEY_CURRENT_USER),
            r"Software\Microsoft\Windows\CurrentVersion\App Paths",
        ),
        (
            RegKey::predef(HKEY_LOCAL_MACHINE),
            r"Software\Microsoft\Windows\CurrentVersion\App Paths",
        ),
    ] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            for executable in ["Code.exe", "code-insiders.exe"] {
                if let Ok(key) = root
                    .open_subkey_with_flags(format!(r"{key_path}\{executable}"), KEY_READ | view)
                {
                    if let Ok(value) = key.get_value::<String, _>("") {
                        push_vscode_registry_value(&mut candidates, &value);
                    }
                }
            }
        }
    }
    for (root, key_path) in [
        (
            RegKey::predef(HKEY_CURRENT_USER),
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            RegKey::predef(HKEY_LOCAL_MACHINE),
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
    ] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let Ok(uninstall) = root.open_subkey_with_flags(key_path, KEY_READ | view) else {
                continue;
            };
            for child_name in uninstall.enum_keys().flatten() {
                let Ok(child) = uninstall.open_subkey_with_flags(&child_name, KEY_READ | view)
                else {
                    continue;
                };
                let display_name = child
                    .get_value::<String, _>("DisplayName")
                    .unwrap_or_default();
                if !display_name
                    .to_ascii_lowercase()
                    .contains("visual studio code")
                {
                    continue;
                }
                for value_name in ["InstallLocation", "DisplayIcon", "UninstallString"] {
                    if let Ok(value) = child.get_value::<String, _>(value_name) {
                        push_vscode_registry_value(&mut candidates, &value);
                    }
                }
            }
        }
    }
    candidates
}

#[cfg(not(windows))]
fn vscode_registry_candidates() -> Vec<PathBuf> {
    Vec::new()
}

fn push_vscode_registry_value(candidates: &mut Vec<PathBuf>, value: &str) {
    let trimmed = value.trim().trim_matches('"');
    let path = if let Some(end) = trimmed.to_ascii_lowercase().find(".exe") {
        PathBuf::from(trimmed[..end + 4].trim_matches('"'))
    } else {
        PathBuf::from(trimmed)
    };
    let looks_like_executable = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("exe"));
    if path.is_dir() || !looks_like_executable {
        candidates.push(path.join("bin/code.cmd"));
        candidates.push(path.join("bin/code-insiders.cmd"));
    } else if let Some(cli) = vscode_cli_from_executable(&path) {
        candidates.push(cli);
    }
}

fn vscode_cli_from_executable(path: &Path) -> Option<PathBuf> {
    let name = path.file_name().and_then(|value| value.to_str())?;
    let cli = if name.eq_ignore_ascii_case("code.exe") {
        "code.cmd"
    } else if name.eq_ignore_ascii_case("code-insiders.exe")
        || name.eq_ignore_ascii_case("code - insiders.exe")
    {
        "code-insiders.cmd"
    } else {
        return None;
    };
    Some(path.parent()?.join("bin").join(cli))
}

fn vscode_cli_available(cli: &Path) -> bool {
    run_vscode_command(vscode_command(cli).arg("--version"), Duration::from_secs(3))
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn ensure_supported_vscode_version(cli: &Path) -> Result<(), Box<dyn Error>> {
    let output = run_vscode_command(vscode_command(cli).arg("--version"), Duration::from_secs(5))?;
    if !output.status.success() {
        return Err(format!(
            "无法读取 VS Code 版本：{}",
            command_error_detail(&output.stdout, &output.stderr)
        )
        .into());
    }
    let version_text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let version = parse_vscode_cli_version(&version_text)?;
    let minimum = Version::parse(MIN_SUPPORTED_VSCODE_VERSION)?;
    if version < minimum {
        return Err(format!(
            "当前 VS Code 版本为 {version}，HiMind AI 扩展要求 VS Code >= {minimum}"
        )
        .into());
    }
    Ok(())
}

fn parse_vscode_cli_version(output: &str) -> Result<Version, Box<dyn Error>> {
    output
        .lines()
        .map(str::trim)
        .find_map(|line| Version::parse(line).ok())
        .ok_or_else(|| "无法解析 VS Code 版本，请升级到支持的稳定版本".into())
}

fn installed_vscode_extension_version(cli: &Path) -> Result<Option<String>, Box<dyn Error>> {
    let output = run_vscode_command(
        vscode_command(cli).args(["--list-extensions", "--show-versions"]),
        Duration::from_secs(8),
    )?;
    if !output.status.success() {
        return Err(format!(
            "无法检查 VS Code 扩展：{}",
            command_error_detail(&output.stdout, &output.stderr)
        )
        .into());
    }
    // Depending on the VS Code build and locale, extension listing output can
    // be written to stdout or stderr. Parse both streams before falling back
    // to the on-disk extension directory (portable VS Code does not always
    // refresh the CLI index immediately after installation).
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if let Some(version) = parse_vscode_extension_version(&combined)? {
        return Ok(Some(version));
    }
    find_vscode_extension_version(&vscode_extension_roots(cli))
}

fn vscode_extension_roots(cli: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let insiders = cli
        .file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.to_ascii_lowercase().contains("insiders"));
    let profile_dir = if insiders {
        ".vscode-insiders"
    } else {
        ".vscode"
    };
    roots.push(user_home().join(profile_dir).join("extensions"));

    // Portable VS Code keeps extensions below the product root rather than
    // under the user's profile. The CLI path is <root>/bin/code(.cmd).
    if let Some(root) = cli.parent().and_then(Path::parent) {
        roots.push(root.join("data/extensions"));
    }
    roots
}

fn vscode_extension_roots_for_status(cli: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = vec![
        user_home().join(".vscode").join("extensions"),
        user_home().join(".vscode-insiders").join("extensions"),
    ];
    if let Some(cli) = cli {
        roots.extend(vscode_extension_roots(cli));
    }
    let mut seen = HashSet::new();
    roots
        .into_iter()
        .filter(|root| seen.insert(root.to_string_lossy().to_ascii_lowercase()))
        .collect()
}

fn find_vscode_extension_version(roots: &[PathBuf]) -> Result<Option<String>, Box<dyn Error>> {
    let mut best: Option<String> = None;
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let manifest_path = path.join("package.json");
            let Ok(content) = fs::read_to_string(manifest_path) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_str::<VSCodeExtensionManifest>(&content) else {
                continue;
            };
            if !format!("{}.{}", manifest.publisher, manifest.name)
                .eq_ignore_ascii_case(VSCODE_EXTENSION_ID)
            {
                continue;
            }
            if Version::parse(manifest.version.trim()).is_err() {
                continue;
            }
            let replace = best.as_deref().is_none_or(|current| {
                compare_extension_versions(&manifest.version, current)
                    .map(|ordering| ordering == Ordering::Greater)
                    .unwrap_or(false)
            });
            if replace {
                best = Some(manifest.version.trim().to_string());
            }
        }
    }
    Ok(best)
}

fn wait_for_vscode_extension_version(cli: &Path) -> Result<Option<String>, Box<dyn Error>> {
    // VS Code returns from --install-extension before its extension index is
    // immediately visible to a second CLI invocation on slower machines.
    // Keep polling long enough for portable and first-run installations.
    for attempt in 0..20 {
        if let Some(version) = installed_vscode_extension_version(cli)? {
            return Ok(Some(version));
        }
        if attempt < 19 {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    Ok(None)
}

fn parse_vscode_extension_version(output: &str) -> Result<Option<String>, String> {
    for line in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if let Some((extension_id, version)) = line.rsplit_once('@') {
            if extension_id.eq_ignore_ascii_case(VSCODE_EXTENSION_ID) {
                if version.trim().is_empty() {
                    return Err("VS Code 返回了空的 HiMind AI 扩展版本".to_string());
                }
                return Ok(Some(version.trim().to_string()));
            }
        } else if line.eq_ignore_ascii_case(VSCODE_EXTENSION_ID) {
            return Err("VS Code 未返回 HiMind AI 扩展版本".to_string());
        }
    }
    Ok(None)
}

fn compare_extension_versions(left: &str, right: &str) -> Result<Ordering, Box<dyn Error>> {
    let left_version =
        Version::parse(left.trim()).map_err(|_| format!("HiMind AI 扩展版本格式无效：{left}"))?;
    let right_version = Version::parse(right.trim())
        .map_err(|_| format!("内置 HiMind AI 扩展版本格式无效：{right}"))?;
    Ok(left_version.cmp(&right_version))
}

fn vscode_extension_install_required(
    installed: Option<&str>,
    bundled: &str,
) -> Result<bool, Box<dyn Error>> {
    match installed {
        None => Ok(true),
        Some(version) => Ok(compare_extension_versions(version, bundled)? == Ordering::Less),
    }
}

fn bundled_vscode_vsix_path() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(value) = env::var_os("HIMIND_VSCODE_EXTENSION_VSIX") {
        let path = PathBuf::from(value);
        return path
            .is_file()
            .then_some(path)
            .ok_or_else(|| "HIMIND_VSCODE_EXTENSION_VSIX 指向的 VSIX 文件不存在".into());
    }
    let executable = env::current_exe()?;
    let repository_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent();
    bundled_vscode_vsix_candidates(&executable, repository_root)
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| "HiMind Agent 安装资源不完整：缺少内置 HiMind AI VSIX".into())
}

fn bundled_vscode_vsix_candidates(
    executable: &Path,
    repository_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(directory) = executable.parent() {
        if directory
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("current"))
        {
            if let Some(install_root) = directory.parent() {
                candidates.push(install_root.join("resources/vscode/himind-ai.vsix"));
            }
        }
        if directory
            .parent()
            .and_then(Path::file_name)
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("versions"))
        {
            if let Some(install_root) = directory.parent().and_then(Path::parent) {
                candidates.push(install_root.join("resources/vscode/himind-ai.vsix"));
            }
        }
        candidates.push(directory.join("resources/vscode/himind-ai.vsix"));
    }
    if let Some(root) = repository_root {
        // The monorepo keeps the extension under official-extensions; the
        // standalone Agent repository keeps the legacy integrations path.
        candidates.push(root.join("official-extensions/vscode-himind-ai/dist/himind-ai.vsix"));
        candidates.push(root.join("integrations/vscode-himind-ai/dist/himind-ai.vsix"));
    }
    candidates
}

fn read_vscode_vsix_version(path: &Path) -> Result<String, Box<dyn Error>> {
    let file =
        fs::File::open(path).map_err(|error| format!("无法读取内置 HiMind AI VSIX：{error}"))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| format!("内置 HiMind AI VSIX 已损坏：{error}"))?;
    let mut manifest_file = archive
        .by_name("extension/package.json")
        .map_err(|_| "内置 HiMind AI VSIX 缺少 extension/package.json")?;
    let mut content = String::new();
    manifest_file.read_to_string(&mut content)?;
    let manifest: VSCodeExtensionManifest = serde_json::from_str(&content)
        .map_err(|error| format!("内置 HiMind AI VSIX 清单无效：{error}"))?;
    let extension_id = format!("{}.{}", manifest.publisher, manifest.name);
    if !extension_id.eq_ignore_ascii_case(VSCODE_EXTENSION_ID) {
        return Err(
            format!("内置 VSIX 身份无效：预期 {VSCODE_EXTENSION_ID}，实际 {extension_id}").into(),
        );
    }
    Version::parse(manifest.version.trim())
        .map_err(|_| format!("内置 HiMind AI 扩展版本格式无效：{}", manifest.version))?;
    Ok(manifest.version)
}

fn install_vscode_extension(cli: &Path, vsix: &Path) -> Result<(), Box<dyn Error>> {
    let output = run_vscode_command(
        vscode_command(cli)
            .arg("--install-extension")
            .arg(vsix)
            .arg("--force"),
        Duration::from_secs(30),
    )?;
    if !output.status.success() {
        return Err(format!(
            "HiMind AI 扩展安装失败：{}",
            command_error_detail(&output.stdout, &output.stderr)
        )
        .into());
    }
    Ok(())
}

fn command_error_detail(stdout: &[u8], stderr: &[u8]) -> String {
    let detail = format!(
        "{} {}",
        String::from_utf8_lossy(stderr).trim(),
        String::from_utf8_lossy(stdout).trim()
    );
    let detail = detail.trim();
    if detail.is_empty() {
        "VS Code CLI 未返回错误详情".to_string()
    } else {
        detail.chars().take(500).collect()
    }
}

fn run_vscode_command(command: &mut Command, timeout: Duration) -> Result<Output, Box<dyn Error>> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("VS Code CLI 执行超时（{} 秒）", timeout.as_secs()).into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn vscode_command(cli: &Path) -> Command {
    let mut command = Command::new(cli);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(windows)]
fn launch_vscode(cli: &Path, enrollment_url: &str) -> Result<(), Box<dyn Error>> {
    let output = run_vscode_command(
        vscode_command(cli).args(["--reuse-window", "--open-url", enrollment_url]),
        Duration::from_secs(15),
    )?;
    if !output.status.success() {
        return Err(format!(
            "无法唤起 VS Code 完成 HiMind 授权：{}",
            command_error_detail(&output.stdout, &output.stderr)
        )
        .into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn launch_vscode(cli: &Path, enrollment_url: &str) -> Result<(), Box<dyn Error>> {
    let output = run_vscode_command(
        vscode_command(cli).args(["--reuse-window", "--open-url", enrollment_url]),
        Duration::from_secs(15),
    )?;
    if !output.status.success() {
        return Err(format!(
            "无法唤起 VS Code 完成 HiMind 授权：{}",
            command_error_detail(&output.stdout, &output.stderr)
        )
        .into());
    }
    Ok(())
}

#[cfg(windows)]
fn cc_switch_protocol_registered() -> bool {
    Command::new("reg.exe")
        .args(["query", r"HKCR\ccswitch", "/ve"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn running_cc_switch_executable() -> Option<PathBuf> {
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-Process -Name 'cc-switch' -ErrorAction SilentlyContinue | Where-Object { $_.Path } | Select-Object -First 1 -ExpandProperty Path",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let valid_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("cc-switch.exe"));
    (valid_name && path.is_file()).then_some(path)
}

#[cfg(not(windows))]
fn running_cc_switch_executable() -> Option<PathBuf> {
    None
}

#[cfg(not(windows))]
fn cc_switch_protocol_registered() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::{
        adapter_for, aider_himind_models, anthropic_base_url, build_aider_config,
        build_cc_switch_provider_settings, build_claude_settings, build_codex_config_toml,
        build_codex_models_json, build_continue_config, build_crush_config, build_kimi_code_config,
        build_opencode_config, build_qoder_config, build_qwen_code_settings,
        build_vscode_enrollment_url, build_zcode_config, build_zcode_provider_rules,
        bundled_vscode_vsix_candidates, chat_completions_url, classify_anthropic_probe,
        classify_openai_probe, codex_catalog_models, codex_managed_catalog_configured,
        compare_extension_versions, consume_vscode_enrollment, continue_himind_models,
        create_vscode_enrollment, crush_himind_models, ensure_anthropic_compatible,
        ensure_openai_compatible, ensure_vscode_chat_provider_allowlist,
        find_vscode_extension_version, is_codex_native_model, known_adapters,
        label_satisfies_protocol, legacy_workbuddy_model_id, managed_workbuddy_model_ids,
        merge_workbuddy_models, migrate_workbuddy_sessions, opencode_anthropic_base_url,
        opencode_npm_for_protocol, parse_vscode_cli_version, parse_vscode_extension_version,
        parse_vscode_import_status, protocol_gate, push_vscode_registry_value, qoder_himind_models,
        read_cc_switch_managed_models, read_cc_switch_managed_settings, read_codex_model_catalog,
        remove_workbuddy_models, strip_aider_himind, strip_claude_himind, strip_codex_himind,
        strip_continue_himind, strip_crush_himind, strip_kimi_code_himind, strip_opencode_himind,
        strip_qoder_himind, strip_qwen_code_himind, strip_zcode_himind, strip_zcode_rules_himind,
        vscode_extension_install_required, workbuddy_model_id, workbuddy_models_path_in,
        write_cc_switch_provider, zcode_himind_models, AIClientCredential, AIProviderImportRequest,
        ProbeVerdict, ProviderConfigFormat, CLAUDE_BASE_URL_ENV, CLAUDE_CONTEXT_TOKENS_ENV,
        CLAUDE_CUSTOM_MODEL_OPTION, PROVIDER_TARGETS, VSCODE_CHAT_PROVIDER_PROPOSAL,
        VSCODE_EXTENSION_ID,
    };
    use crate::api::ai::{AIModelMetadata, AIUserCredential};
    use semver::Version;
    use serde_json::{json, Value};
    use std::cmp::Ordering;
    use std::path::{Path, PathBuf};

    #[test]
    fn adapters_register_unique_ids_with_display_names() {
        let adapters = known_adapters();
        let mut ids = std::collections::HashSet::new();
        for adapter in &adapters {
            let id = adapter.id();
            assert!(!id.trim().is_empty());
            assert!(ids.insert(id), "duplicate adapter id: {id}");
            assert!(!adapter.display_name().trim().is_empty());
        }
        assert_eq!(adapters.len(), 17);
        for target in [
            "vscode",
            "cc-switch",
            "codex",
            "workbuddy",
            "kimi-code",
            "qwen-code",
            "claude-code",
            "claude-desktop",
            "opencode",
            "antigravity",
            "deepseek-harness",
            "continue",
            "aider",
            "crush",
            "qoder",
            "qoder-cn",
            "zcode",
        ] {
            assert!(adapter_for(target).is_some(), "missing adapter: {target}");
        }
        assert!(adapter_for("gemini-cli").is_none());
    }

    #[test]
    fn plan_returns_read_only_preview_without_writing() {
        for adapter in known_adapters() {
            let status = adapter.status(&crate::Options::from_env());
            for action in ["import", "remove"] {
                let plan = adapter.plan(action, &status);
                assert_eq!(plan.target, adapter.id());
                assert_eq!(plan.action, action);
                assert!(
                    !plan.will_write.is_empty() || !plan.will_backup.is_empty(),
                    "plan for {} ({action}) must describe at least one change",
                    adapter.id()
                );
            }
        }
    }

    /// 删除守卫只拦「簿记里绑定到该服务」的客户端。
    ///
    /// 回归用例：曾经只要机器上存在任意一个来源不明的注册，所有自定义服务都删不掉；
    /// 来源不明的注册没有归属，不该阻止删除无关服务。
    #[test]
    fn service_removal_guard_only_blocks_bound_services() {
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var("HIMIND_AGENT_HOME").ok();
        let root = std::env::temp_dir().join(format!(
            "himind-ai-binding-guard-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::env::set_var("HIMIND_AGENT_HOME", &root);

        let options = crate::Options::from_env();
        assert!(super::ensure_service_not_in_use(&options, "free").is_ok());

        let mut bindings = super::AIProviderImportBindings::default();
        bindings.clients.insert(
            "opencode".to_string(),
            super::AIProviderImportBinding {
                service: "custom:taken".to_string(),
                mode: String::new(),
                gateway: None,
                updated_at: String::new(),
                restore: None,
                verification_status: String::new(),
                service_revision: String::new(),
                ..Default::default()
            },
        );
        super::save_import_bindings(&options, &bindings).unwrap();

        let error = super::ensure_service_not_in_use(&options, "taken")
            .expect_err("bound service must not be removable");
        assert!(
            error.to_string().contains("opencode"),
            "blocking reason must name the bound client: {error}"
        );
        // 注册来源不明的客户端没有指向这个服务，不阻止删除。
        assert!(super::ensure_service_not_in_use(&options, "free").is_ok());

        let _ = std::fs::remove_dir_all(&root);
        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
    }

    #[test]
    fn gateway_upstream_endpoint_follows_the_client_entry_protocol() {
        use crate::store::ai_services::{
            AIServiceEndpoint, AIServiceProtocol, AIServiceProtocolFamily, CustomAIService,
        };

        let service = crate::store::ai_services::test_service_with_endpoints(
            "moonshot",
            vec![
                AIServiceEndpoint::new(
                    AIServiceProtocol::OpenaiResponses,
                    "https://api.moonshot.cn/v1",
                ),
                AIServiceEndpoint::new(
                    AIServiceProtocol::Anthropic,
                    "https://api.moonshot.cn/anthropic",
                ),
            ],
            "https://api.moonshot.cn/v1",
            AIServiceProtocol::OpenaiResponses,
        );

        // Anthropic 入口必须打到 /anthropic，而不是主端点 /v1。
        assert_eq!(
            super::gateway_upstream_base_url(&service, &AIServiceProtocol::Anthropic),
            "https://api.moonshot.cn/anthropic"
        );
        assert_eq!(
            super::gateway_upstream_protocol(&service, &AIServiceProtocol::Anthropic),
            "anthropic"
        );
        // OpenAI 入口仍然走 /v1，并保留服务声明的 Responses 写法。
        assert_eq!(
            super::gateway_upstream_base_url(&service, &AIServiceProtocol::OpenaiResponses),
            "https://api.moonshot.cn/v1"
        );
        assert!(super::service_family_available(
            &service,
            AIServiceProtocolFamily::Anthropic
        ));
        assert!(super::service_family_available(
            &service,
            AIServiceProtocolFamily::OpenAi
        ));

        // 只有 OpenAi 端点的服务：Anthropic 入口回落到主端点，由网关互译。
        let openai_only = crate::store::ai_services::test_service_with_endpoints(
            "openai-only",
            vec![AIServiceEndpoint::new(
                AIServiceProtocol::OpenaiResponses,
                "https://api.example.com/v1",
            )],
            "https://api.example.com/v1",
            AIServiceProtocol::OpenaiResponses,
        );
        assert_eq!(
            super::gateway_upstream_base_url(&openai_only, &AIServiceProtocol::Anthropic),
            "https://api.example.com/v1"
        );
        assert!(!super::service_family_available(
            &openai_only,
            AIServiceProtocolFamily::Anthropic
        ));
    }

    #[test]
    fn missing_family_hint_names_the_missing_endpoint() {
        use crate::store::ai_services::AIServiceProtocolFamily;
        assert!(
            super::missing_family_hint("Claude Desktop", AIServiceProtocolFamily::Anthropic)
                .contains("anthropic")
        );
        assert!(
            super::missing_family_hint("Codex", AIServiceProtocolFamily::OpenAi).contains("openai")
        );
    }

    #[test]
    fn required_protocol_family_maps_the_line_format_clients() {
        use crate::store::ai_services::AIServiceProtocolFamily;
        assert_eq!(
            super::required_protocol_family("codex"),
            Some(AIServiceProtocolFamily::OpenAi)
        );
        assert_eq!(
            super::required_protocol_family("claude-desktop"),
            Some(AIServiceProtocolFamily::Anthropic)
        );
        assert_eq!(
            super::required_protocol_family("claude-code"),
            Some(AIServiceProtocolFamily::Anthropic)
        );
        assert_eq!(super::required_protocol_family("opencode"), None);
    }

    /// 同一服务声明两族端点后，客户端各自的凭据取到自己那一条地址。
    #[test]
    fn rebase_credential_picks_the_endpoint_of_the_client_family() {
        use crate::store::ai_services::{
            AIServiceEndpoint, AIServiceProtocol, AIServiceProtocolFamily, CustomAIService,
        };

        let service = crate::store::ai_services::test_service_with_endpoints(
            "moonshot",
            vec![
                AIServiceEndpoint::new(
                    AIServiceProtocol::OpenaiResponses,
                    "https://api.moonshot.cn/v1",
                ),
                AIServiceEndpoint::new(
                    AIServiceProtocol::Anthropic,
                    "https://api.moonshot.cn/anthropic",
                ),
            ],
            "https://api.moonshot.cn/v1",
            AIServiceProtocol::OpenaiResponses,
        );

        let base = credential(&["kimi-k2"]);
        let anthropic =
            super::rebase_credential_to_family(&base, &service, AIServiceProtocolFamily::Anthropic);
        assert_eq!(
            anthropic.access.base_url,
            "https://api.moonshot.cn/anthropic"
        );
        assert_eq!(anthropic.access.protocol, "anthropic");
        // 账号事实不变：Key 与模型目录仍只有一份。
        assert_eq!(anthropic.api_key, base.api_key);
        assert_eq!(anthropic.access.models, base.access.models);

        let openai =
            super::rebase_credential_to_family(&base, &service, AIServiceProtocolFamily::OpenAi);
        assert_eq!(openai.access.base_url, "https://api.moonshot.cn/v1");
        assert_eq!(openai.access.protocol, "openai-responses");
    }

    #[test]
    fn legacy_binding_json_defaults_sync_metadata() {
        let binding: super::AIProviderImportBinding = serde_json::from_value(json!({
            "service": "managed",
            "mode": "gateway",
            "gateway": {
                "token_protected": "opaque-token",
                "profile_id": "coding",
                "protocol": "openai-responses",
                "models": ["model-a"],
                "default_model": "model-a"
            }
        }))
        .unwrap();
        assert!(binding.desired_revision.is_empty());
        assert!(binding.applied_revision.is_empty());
        assert!(binding.sync_state.is_empty());
        assert!(binding.sync_reason_codes.is_empty());
        assert!(!binding.restart_required);
        let gateway = binding.gateway.unwrap();
        assert!(gateway.gateway_endpoint.is_empty());
        assert!(gateway.profile_revision.is_empty());
    }

    #[test]
    fn profile_projection_revision_ignores_name_but_tracks_routes() {
        use crate::store::ai_services::AIServiceProtocol;
        use crate::store::gateway_profiles::{GatewayModelRoute, GatewayProfile};
        use std::collections::BTreeMap;
        let mut profile = GatewayProfile {
            revision: String::new(),
            id: "coding".to_string(),
            name: "编码入口".to_string(),
            entry_protocol: AIServiceProtocol::OpenaiResponses,
            entry_protocols: vec![AIServiceProtocol::OpenaiResponses],
            default_model: "service/model-a".to_string(),
            enabled: true,
            routes: vec![GatewayModelRoute {
                exposed_model: "service/model-a".to_string(),
                service_id: "service".to_string(),
                upstream_model: "model-a".to_string(),
                enabled: true,
            }],
            created_at: "1".to_string(),
            updated_at: "1".to_string(),
        };
        let services =
            BTreeMap::from([("service".to_string(), AIServiceProtocol::OpenaiResponses)]);
        let first = super::profile_projection_revision(
            &profile,
            &AIServiceProtocol::OpenaiResponses,
            &services,
        )
        .0;
        profile.name = "改名不触发同步".to_string();
        let renamed = super::profile_projection_revision(
            &profile,
            &AIServiceProtocol::OpenaiResponses,
            &services,
        )
        .0;
        assert_eq!(first, renamed);
        profile.routes[0].upstream_model = "model-b".to_string();
        let changed = super::profile_projection_revision(
            &profile,
            &AIServiceProtocol::OpenaiResponses,
            &services,
        )
        .0;
        assert_ne!(first, changed);
    }

    #[test]
    fn profile_update_guard_and_stale_plan_detect_bound_clients() {
        use crate::store::ai_services::{AIServiceProtocol, CustomAIServiceInput};
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var("HIMIND_AGENT_HOME").ok();
        let root = std::env::temp_dir().join(format!(
            "himind-ai-sync-guard-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let options = crate::Options::from_env();
        crate::store::ai_services::upsert(CustomAIServiceInput {
            id: "service".to_string(),
            display_name: "服务".to_string(),
            base_url: "https://example.com/v1".to_string(),
            protocol: AIServiceProtocol::OpenaiResponses,
            model: "model-a".to_string(),
            models: vec!["model-a".to_string()],
            image_model: String::new(),
            image_adapter: String::new(),
            media: Default::default(),
            api_key: "sk-test".to_string(),
            endpoints: Vec::new(),
        })
        .unwrap();
        let profile = crate::store::gateway_profiles::save(
            crate::store::gateway_profiles::GatewayProfileInput {
                expected_revision: String::new(),
                id: "coding".to_string(),
                name: "编码入口".to_string(),
                entry_protocol: "openai-responses".to_string(),
                entry_protocols: vec!["openai-responses".to_string()],
                default_model: "service/model-a".to_string(),
                enabled: true,
                routes: vec![crate::store::gateway_profiles::GatewayModelRouteInput {
                    exposed_model: "service/model-a".to_string(),
                    service_id: "service".to_string(),
                    upstream_model: "model-a".to_string(),
                    enabled: true,
                }],
            },
        )
        .unwrap();
        let mut binding = super::AIProviderImportBinding {
            service: "custom:service".to_string(),
            mode: super::BINDING_MODE_GATEWAY.to_string(),
            gateway: Some(super::AIProviderGatewayBinding {
                token_protected: "opaque-token".to_string(),
                profile_id: profile.id.clone(),
                base_url: String::new(),
                api_key_protected: String::new(),
                protocol: "openai-responses".to_string(),
                models: vec!["service/model-a".to_string()],
                default_model: "service/model-a".to_string(),
                gateway_endpoint: super::configured_gateway_endpoint(&options),
                profile_revision: String::new(),
            }),
            ..Default::default()
        };
        let desired = super::desired_state_for_binding(&options, "codex", &binding);
        super::mark_binding_applied(&mut binding, &desired);
        let mut bindings = super::AIProviderImportBindings::default();
        bindings
            .clients
            .insert("codex".to_string(), binding.clone());
        super::save_import_bindings(&options, &bindings).unwrap();

        let mut disabled = crate::store::gateway_profiles::GatewayProfileInput {
            expected_revision: String::new(),
            id: profile.id.clone(),
            name: profile.name.clone(),
            entry_protocol: "openai-responses".to_string(),
            entry_protocols: vec!["openai-responses".to_string()],
            default_model: profile.default_model.clone(),
            enabled: false,
            routes: vec![crate::store::gateway_profiles::GatewayModelRouteInput {
                exposed_model: "service/model-a".to_string(),
                service_id: "service".to_string(),
                upstream_model: "model-a".to_string(),
                enabled: true,
            }],
        };
        assert!(super::validate_profile_update_for_bound_clients(&options, &disabled).is_err());
        disabled.enabled = true;
        disabled.entry_protocols = vec!["openai-chat".to_string()];
        disabled.entry_protocol = "openai-chat".to_string();
        assert!(super::validate_profile_update_for_bound_clients(&options, &disabled).is_err());

        crate::store::ai_services::upsert(CustomAIServiceInput {
            id: "service".to_string(),
            display_name: "服务".to_string(),
            base_url: "https://example.com/v1".to_string(),
            protocol: AIServiceProtocol::OpenaiResponses,
            model: "model-a".to_string(),
            models: vec!["model-a".to_string(), "model-b".to_string()],
            image_model: String::new(),
            image_adapter: String::new(),
            media: Default::default(),
            api_key: "sk-test".to_string(),
            endpoints: Vec::new(),
        })
        .unwrap();
        let changed_profile = crate::store::gateway_profiles::save(
            crate::store::gateway_profiles::GatewayProfileInput {
                expected_revision: profile.revision.clone(),
                id: profile.id.clone(),
                name: profile.name.clone(),
                entry_protocol: "openai-responses".to_string(),
                entry_protocols: vec!["openai-responses".to_string()],
                default_model: "service/model-b".to_string(),
                enabled: true,
                routes: vec![crate::store::gateway_profiles::GatewayModelRouteInput {
                    exposed_model: "service/model-b".to_string(),
                    service_id: "service".to_string(),
                    upstream_model: "model-b".to_string(),
                    enabled: true,
                }],
            },
        )
        .unwrap();
        assert_eq!(changed_profile.id, profile.id);
        let current = super::load_import_bindings(&options)
            .unwrap()
            .clients
            .get("codex")
            .cloned()
            .unwrap();
        let drift = super::desired_state_for_binding(&options, "codex", &current);
        assert_eq!(drift.sync_state, super::SYNC_STATE_NEEDS_UPDATE);
        assert!(drift
            .reason_codes
            .iter()
            .any(|reason| reason == super::SYNC_REASON_PROFILE_CHANGED));

        let error = super::sync_binding(&options, "", "codex", Some("stale-revision"))
            .expect_err("stale sync plan must be rejected");
        assert!(error.to_string().contains("计划已过期"));

        let _ = std::fs::remove_dir_all(&root);
        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
    }

    #[test]
    fn sync_all_skips_unregistered_clients() {
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var("HIMIND_AGENT_HOME").ok();
        let root = std::env::temp_dir().join(format!(
            "himind-ai-sync-all-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let options = crate::Options::from_env();
        let result = super::sync_all(&options, "");
        assert!(result.ok);
        assert!(result.synced.is_empty());
        assert!(result.failed.is_empty());
        let _ = std::fs::remove_dir_all(&root);
        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
    }

    #[test]
    fn legacy_gateway_binding_still_expands_declared_models() {
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var("HIMIND_AGENT_HOME").ok();
        let root = std::env::temp_dir().join(format!(
            "himind-gateway-legacy-binding-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let options = crate::Options::from_env();
        let token = "legacy-token";
        let mut bindings = super::AIProviderImportBindings::default();
        bindings.clients.insert(
            "codex".to_string(),
            super::AIProviderImportBinding {
                service: "custom:legacy".to_string(),
                mode: super::BINDING_MODE_GATEWAY.to_string(),
                gateway: Some(super::AIProviderGatewayBinding {
                    token_protected: crate::store::credentials::protect_secret_for_current_user(
                        token,
                    )
                    .unwrap(),
                    profile_id: String::new(),
                    base_url: "https://example.com/v1".to_string(),
                    api_key_protected: crate::store::credentials::protect_secret_for_current_user(
                        "sk-legacy",
                    )
                    .unwrap(),
                    protocol: "openai-responses".to_string(),
                    models: vec!["model-a".to_string(), "model-b".to_string()],
                    default_model: "model-b".to_string(),
                    ..Default::default()
                }),
                updated_at: String::new(),
                restore: None,
                verification_status: String::new(),
                service_revision: String::new(),
                ..Default::default()
            },
        );
        super::save_import_bindings(&options, &bindings).unwrap();

        let routes = super::gateway_bindings(&options).unwrap();
        assert_eq!(routes.len(), 2);
        assert!(routes.iter().all(|route| route.profile_id.is_empty()));
        assert!(routes
            .iter()
            .all(|route| route.upstream_model == route.exposed_model));
        assert!(
            routes
                .iter()
                .find(|route| route.exposed_model == "model-b")
                .unwrap()
                .is_default
        );

        let _ = std::fs::remove_dir_all(&root);
        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
    }
    #[test]
    fn gateway_binding_probe_runs_outside_the_registry_lease() {
        use crate::store::ai_services::{AIServiceProtocol, CustomAIServiceInput};

        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var_os("HIMIND_AGENT_HOME");
        let previous_codex = std::env::var_os("CODEX_HOME");
        let previous_port = std::env::var_os(crate::app::inference_gateway::GATEWAY_PORT_ENV);
        let root = std::env::temp_dir().join(format!(
            "himind-gateway-lock-order-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("codex")).unwrap();
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        std::env::set_var("CODEX_HOME", root.join("codex"));
        std::env::remove_var(crate::app::inference_gateway::GATEWAY_PORT_ENV);
        // 确保走“进程外网关”的兜底探测，而不是进程内单例。
        crate::app::inference_gateway::stop();

        let mut options = crate::Options::from_env();
        options.state_path = root.join("data").join("agent-state.json");
        let gateway = LockingGateway::start(&options);
        assert_eq!(
            crate::app::inference_gateway::configured_port(&options.state_path),
            gateway.port,
            "the lock-order probe must read the isolated fixture port",
        );
        crate::store::ai_services::upsert(CustomAIServiceInput {
            id: "lock-order".to_string(),
            display_name: "锁顺序夹具".to_string(),
            base_url: "https://fixture.example/v1".to_string(),
            protocol: AIServiceProtocol::OpenaiResponses,
            model: "fixture-a".to_string(),
            models: vec!["fixture-a".to_string(), "fixture-b".to_string()],
            image_model: String::new(),
            image_adapter: String::new(),
            media: Default::default(),
            api_key: "sk-fixture".to_string(),
            endpoints: Vec::new(),
        })
        .unwrap();

        // 修复前：enable_gateway_binding 先拿 ai_registry 租约再探测网关；夹具网关
        // 解析请求时也要拿同一把锁，于是探测在 2 秒后超时并误报“网关未启动”。
        let result = super::enable_gateway_binding(&options, "", "codex", "custom:lock-order");
        let result = result.unwrap_or_else(|error| panic!("网关绑定失败：{error}"));

        assert!(result.ok);
        assert_eq!(result.model, "fixture-a");
        assert_eq!(result.model_count, 2);
        let config = std::fs::read_to_string(root.join("codex").join("config.toml")).unwrap();
        assert!(config.contains("model_provider = \"himind\""));
        assert!(config.contains(&format!("base_url = \"{}\"", gateway.url())));
        assert!(!config.contains("forced_login_method"));
        assert!(!config.contains("preferred_auth_method"));
        assert!(super::load_import_bindings(&options)
            .unwrap()
            .clients
            .get("codex")
            .is_some_and(|binding| binding.mode == super::BINDING_MODE_GATEWAY));

        drop(gateway);
        let _ = std::fs::remove_dir_all(&root);
        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        match previous_codex {
            Some(value) => std::env::set_var("CODEX_HOME", value),
            None => std::env::remove_var("CODEX_HOME"),
        }
        match previous_port {
            Some(value) => {
                std::env::set_var(crate::app::inference_gateway::GATEWAY_PORT_ENV, value)
            }
            None => std::env::remove_var(crate::app::inference_gateway::GATEWAY_PORT_ENV),
        }
    }

    /// 模拟生产网关：每个请求先申请 `ai_registry` 租约来解析绑定，再回答。
    /// 这样只要调用方持锁探测，就会稳定复现探测超时。
    struct LockingGateway {
        port: u16,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl LockingGateway {
        fn start(options: &crate::Options) -> Self {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            crate::app::inference_gateway::set_configured_port(&options.state_path, port).unwrap();
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_thread = stop.clone();
            let handle = std::thread::spawn(move || {
                while !stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => Self::serve(&mut stream),
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(2))
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                port,
                stop,
                handle: Some(handle),
            }
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        fn serve(stream: &mut std::net::TcpStream) {
            use std::io::{Read, Write};
            // Windows can inherit the nonblocking flag from the listener.
            // Wait for the HTTP headers on each accepted socket.
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                    Err(_) => return,
                }
            }
            let text = String::from_utf8_lossy(&request);
            let token = text.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("authorization")
                    .then(|| value.trim().strip_prefix("Bearer ").map(str::to_string))
                    .flatten()
            });
            // 生产网关在解析路由时会反向申请注册表锁；夹具照做。
            let _registry = crate::store::ai_registry::lock().unwrap();
            let (status, body) = if token.as_deref() == Some("himind-binding-probe") {
                (
                    401,
                    r#"{"type":"error","error":{"code":"himind_gateway_unknown_token"}}"#,
                )
            } else if text.starts_with("GET /v1/models") {
                (200, r#"{"data":[{"id":"fixture-a"},{"id":"fixture-b"}]}"#)
            } else {
                (404, "{}")
            };
            drop(_registry);
            let response = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    }

    impl Drop for LockingGateway {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn client_entry_filters_models_before_registration() {
        use crate::store::ai_services::AIServiceProtocol;
        use crate::store::gateway_profiles::{GatewayModelRoute, GatewayProfile};

        let profile = GatewayProfile {
            revision: String::new(),
            id: "mixed".to_string(),
            name: "混合入口".to_string(),
            entry_protocol: AIServiceProtocol::OpenaiChat,
            entry_protocols: vec![
                AIServiceProtocol::OpenaiChat,
                AIServiceProtocol::OpenaiResponses,
                AIServiceProtocol::Anthropic,
            ],
            default_model: "chat/model-chat".to_string(),
            enabled: true,
            routes: vec![
                GatewayModelRoute {
                    exposed_model: "chat/model-chat".to_string(),
                    service_id: "chat".to_string(),
                    upstream_model: "model-chat".to_string(),
                    enabled: true,
                },
                GatewayModelRoute {
                    exposed_model: "responses/model-responses".to_string(),
                    service_id: "responses".to_string(),
                    upstream_model: "model-responses".to_string(),
                    enabled: true,
                },
                GatewayModelRoute {
                    exposed_model: "anthropic/model-anthropic".to_string(),
                    service_id: "anthropic".to_string(),
                    upstream_model: "model-anthropic".to_string(),
                    enabled: true,
                },
            ],
            created_at: String::new(),
            updated_at: String::new(),
        };
        let protocols = std::collections::BTreeMap::from([
            ("chat".to_string(), AIServiceProtocol::OpenaiChat),
            ("responses".to_string(), AIServiceProtocol::OpenaiResponses),
            ("anthropic".to_string(), AIServiceProtocol::Anthropic),
        ]);
        let models = |entry| {
            super::enabled_profile_routes_for_entry(&profile, &entry, &protocols)
                .into_iter()
                .map(|route| route.exposed_model.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            models(AIServiceProtocol::OpenaiChat),
            vec!["chat/model-chat", "responses/model-responses"]
        );
        assert_eq!(
            models(AIServiceProtocol::OpenaiResponses),
            vec!["chat/model-chat", "responses/model-responses"]
        );
        assert_eq!(
            models(AIServiceProtocol::Anthropic),
            vec![
                "chat/model-chat",
                "responses/model-responses",
                "anthropic/model-anthropic"
            ]
        );
    }

    #[test]
    fn profile_binding_expands_to_one_gateway_route_per_exposed_model() {
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var("HIMIND_AGENT_HOME").ok();
        let root = std::env::temp_dir().join(format!(
            "himind-gateway-profile-binding-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let options = crate::Options::from_env();

        for (id, protocol, model) in [
            (
                "service-a",
                crate::store::ai_services::AIServiceProtocol::OpenaiResponses,
                "model-a",
            ),
            (
                "service-b",
                crate::store::ai_services::AIServiceProtocol::OpenaiChat,
                "model-b",
            ),
            (
                "service-c",
                crate::store::ai_services::AIServiceProtocol::Anthropic,
                "model-c",
            ),
        ] {
            crate::store::ai_services::upsert(crate::store::ai_services::CustomAIServiceInput {
                id: id.to_string(),
                display_name: id.to_string(),
                base_url: "https://example.com/v1".to_string(),
                protocol,
                model: model.to_string(),
                models: vec![model.to_string()],
                image_model: String::new(),
                image_adapter: String::new(),
                media: Default::default(),
                api_key: format!("sk-{id}"),
                endpoints: Vec::new(),
            })
            .unwrap();
        }
        let profile = crate::store::gateway_profiles::save(
            crate::store::gateway_profiles::GatewayProfileInput {
                expected_revision: String::new(),
                id: "coding".to_string(),
                name: "编码聚合".to_string(),
                entry_protocol: "openai-responses".to_string(),
                entry_protocols: vec![
                    "openai-responses".to_string(),
                    "openai-chat".to_string(),
                    "anthropic".to_string(),
                ],
                default_model: "service-a/model-a".to_string(),
                enabled: true,
                routes: vec![
                    crate::store::gateway_profiles::GatewayModelRouteInput {
                        exposed_model: "service-a/model-a".to_string(),
                        service_id: "service-a".to_string(),
                        upstream_model: "model-a".to_string(),
                        enabled: true,
                    },
                    crate::store::gateway_profiles::GatewayModelRouteInput {
                        exposed_model: "service-b/model-b".to_string(),
                        service_id: "service-b".to_string(),
                        upstream_model: "model-b".to_string(),
                        enabled: true,
                    },
                    crate::store::gateway_profiles::GatewayModelRouteInput {
                        exposed_model: "service-c/model-c".to_string(),
                        service_id: "service-c".to_string(),
                        upstream_model: "model-c".to_string(),
                        enabled: true,
                    },
                ],
            },
        )
        .unwrap();
        let make_binding = |token: &str, protocol: &str, models: Vec<&str>, default: &str| {
            super::AIProviderImportBinding {
                service: "custom:service-a".to_string(),
                mode: super::BINDING_MODE_GATEWAY.to_string(),
                gateway: Some(super::AIProviderGatewayBinding {
                    token_protected: crate::store::credentials::protect_secret_for_current_user(
                        token,
                    )
                    .unwrap(),
                    profile_id: profile.id.clone(),
                    base_url: String::new(),
                    api_key_protected: String::new(),
                    protocol: protocol.to_string(),
                    models: models.into_iter().map(str::to_string).collect(),
                    default_model: default.to_string(),
                    ..Default::default()
                }),
                updated_at: String::new(),
                restore: None,
                verification_status: String::new(),
                service_revision: String::new(),
                ..Default::default()
            }
        };
        let codex_token = "codex-profile-token";
        let claude_token = "claude-profile-token";
        let opencode_token = "opencode-profile-token";
        let mut bindings = super::AIProviderImportBindings::default();
        bindings.clients.insert(
            "codex".to_string(),
            make_binding(
                codex_token,
                "openai-responses",
                vec!["service-a/model-a", "service-b/model-b"],
                "service-a/model-a",
            ),
        );
        bindings.clients.insert(
            "claude-desktop".to_string(),
            make_binding(
                claude_token,
                "anthropic",
                vec![
                    "service-a/model-a",
                    "service-b/model-b",
                    "service-c/model-c",
                ],
                "service-a/model-a",
            ),
        );
        bindings.clients.insert(
            "opencode".to_string(),
            make_binding(
                opencode_token,
                "openai-chat",
                vec!["service-b/model-b"],
                "service-b/model-b",
            ),
        );
        super::save_import_bindings(&options, &bindings).unwrap();

        let routes = super::gateway_bindings(&options).unwrap();
        assert_eq!(routes.len(), 7);
        assert!(routes.iter().all(|route| route.profile_id == "coding"));
        let codex_routes = routes
            .iter()
            .filter(|route| route.client == "codex")
            .collect::<Vec<_>>();
        let claude_routes = routes
            .iter()
            .filter(|route| route.client == "claude-desktop")
            .collect::<Vec<_>>();
        let opencode_routes = routes
            .iter()
            .filter(|route| route.client == "opencode")
            .collect::<Vec<_>>();
        assert_eq!(codex_routes.len(), 2);
        assert_eq!(claude_routes.len(), 3);
        assert_eq!(opencode_routes.len(), 2);
        assert!(codex_routes.iter().all(|route| route.token == codex_token));
        assert!(claude_routes
            .iter()
            .all(|route| route.token == claude_token));
        assert!(opencode_routes
            .iter()
            .all(|route| route.token == opencode_token));
        assert!(codex_routes
            .iter()
            .all(|route| matches!(route.protocol.as_str(), "openai-responses" | "openai-chat")));
        assert!(claude_routes
            .iter()
            .any(|route| route.protocol == "anthropic"));
        assert!(claude_routes
            .iter()
            .any(|route| route.protocol == "openai-responses"));
        assert_eq!(opencode_routes[0].exposed_model, "service-a/model-a");
        assert_eq!(opencode_routes[0].protocol, "openai-responses");
        assert!(opencode_routes[0].is_default);
        let opencode_chat = opencode_routes
            .iter()
            .find(|route| route.exposed_model == "service-b/model-b")
            .unwrap();
        assert!(!opencode_chat.is_default);
        assert_eq!(opencode_chat.protocol, "openai-chat");
        assert_eq!(
            codex_routes
                .iter()
                .find(|route| route.exposed_model == "service-a/model-a")
                .unwrap()
                .upstream_model,
            "model-a"
        );

        let _ = std::fs::remove_dir_all(&root);
        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
    }
    /// ADR 0118 P1b：心跳上报的客户端注册事实必须是「只读投影」——按 target 排序、
    /// 剔除空 target、携带 service/mode/verification_status/service_revision/synced_at，
    /// 且绝不包含任何凭据字段。
    #[test]
    fn heartbeat_ai_client_bindings_projects_registry_without_secrets() {
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var("HIMIND_AGENT_HOME").ok();
        let root = std::env::temp_dir().join(format!(
            "himind-ai-heartbeat-bindings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::env::set_var("HIMIND_AGENT_HOME", &root);

        let options = crate::Options::from_env();
        let mut bindings = super::AIProviderImportBindings::default();
        bindings.clients.insert(
            "codex".to_string(),
            super::AIProviderImportBinding {
                service: "managed".to_string(),
                mode: "gateway".to_string(),
                gateway: Some(super::AIProviderGatewayBinding {
                    token_protected: "opaque-token".to_string(),
                    profile_id: String::new(),
                    base_url: "http://127.0.0.1:18150".to_string(),
                    api_key_protected: "opaque-key".to_string(),
                    protocol: "openai-chat".to_string(),
                    models: vec!["himind-gateway".to_string()],
                    default_model: "himind-gateway".to_string(),
                    ..Default::default()
                }),
                updated_at: "2026-10-10T00:00:00Z".to_string(),
                restore: None,
                verification_status: "client_load_verified".to_string(),
                service_revision: "2026-10-09T00:00:00Z|".to_string(),
                ..Default::default()
            },
        );
        bindings.clients.insert(
            "aider".to_string(),
            super::AIProviderImportBinding {
                service: "custom:local".to_string(),
                mode: String::new(),
                gateway: None,
                updated_at: "2026-10-08T00:00:00Z".to_string(),
                restore: None,
                verification_status: "file_verified".to_string(),
                service_revision: "2026-10-08T00:00:00Z".to_string(),
                ..Default::default()
            },
        );
        // 空 target 不应出现在上报里。
        bindings
            .clients
            .insert("  ".to_string(), super::AIProviderImportBinding::default());
        super::save_import_bindings(&options, &bindings).unwrap();

        let report = super::heartbeat_ai_client_bindings(&options);
        let array = report.as_array().expect("report must be a JSON array");
        assert_eq!(array.len(), 2, "empty target must be dropped: {report}");
        assert_eq!(array[0]["target"], "aider");
        assert_eq!(array[0]["service"], "custom:local");
        assert_eq!(array[0]["verification_status"], "file_verified");
        assert_eq!(array[0]["service_revision"], "2026-10-08T00:00:00Z");
        assert_eq!(array[1]["target"], "codex");
        assert_eq!(array[1]["mode"], "gateway");
        assert_eq!(array[1]["service_revision"], "2026-10-09T00:00:00Z|");
        assert_eq!(array[1]["synced_at"], "2026-10-10T00:00:00Z");
        let rendered = report.to_string();
        assert!(
            !rendered.contains("opaque-token")
                && !rendered.contains("opaque-key")
                && !rendered.contains("base_url"),
            "heartbeat projection must never leak gateway credentials: {rendered}"
        );

        let _ = std::fs::remove_dir_all(&root);
        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
    }

    fn credential(models: &[&str]) -> AIClientCredential {
        AIClientCredential {
            access: AIUserCredential {
                active_entitlement_id: "ent-1".to_string(),
                active_personal_connection_id: String::new(),
                status: "active".to_string(),
                created_at: String::new(),
                updated_at: String::new(),
                rotated_at: String::new(),
                base_url: "https://ai.example.com/v1/".to_string(),
                model: models.first().copied().unwrap_or("default").to_string(),
                models: models.iter().map(|value| value.to_string()).collect(),
                protocol: "openai-responses".to_string(),
                model_metadata: std::collections::BTreeMap::new(),
            },
            api_key: "test-secret-key".to_string(),
            model_metadata: std::collections::BTreeMap::new(),
        }
    }

    /// 3P 档案目录里 `_meta.json` 指向的 HiMind 条目就是导入状态的唯一来源。
    /// 模型列表默认留空（交给网关 `/v1/models` 自动发现），因此这里断言为空。
    #[test]
    fn claude_desktop_status_reads_third_party_profile_entry() {
        let root = claude_temp_root("status");
        let third = root.join("Claude-3p");
        let first = root.join("Claude");
        std::fs::create_dir_all(third.join("configLibrary")).unwrap();
        let entry_id = "11111111-2222-3333-4444-555555555555";
        std::fs::write(
            third.join("configLibrary/_meta.json"),
            format!(
                r#"{{"appliedId":"{entry_id}","entries":[{{"id":"{entry_id}","name":"HiMind","provider":"gateway","note":"himind-agent"}}],"isManaged":false,"platform":"win32"}}"#
            ),
        )
        .unwrap();
        std::fs::write(
            third.join("configLibrary").join(format!("{entry_id}.json")),
            r#"{"inferenceProvider":"gateway","inferenceGatewayBaseUrl":"https://ai.internal","inferenceGatewayApiKey":"secret","inferenceGatewayAuthScheme":"bearer","inferenceCredentialKind":"static","inferenceCustomHeaders":{"X-Himind-Surface":"claude-desktop"}}"#,
        )
        .unwrap();

        let active = super::claude_desktop_status_in(&third, &first, true);
        assert_eq!(active.state, "imported");
        assert!(active.client_detected);
        assert!(
            active.models.is_empty(),
            "models come from /v1/models discovery"
        );
        assert!(active.detail.contains("自动发现"), "{}", active.detail);
        assert!(active.config_path.ends_with("claude_desktop_config.json"));
        // 本 Agent 写入的条目带来源标记，自检应通过（无告警）。
        assert!(active.warning.is_empty(), "{}", active.warning);

        // 已写入但客户端未切到 3P：仍算已导入，只是提示需要完整重启。
        let inactive = super::claude_desktop_status_in(&third, &first, false);
        assert_eq!(inactive.state, "imported");
        assert!(inactive.detail.contains("尚未切换"), "{}", inactive.detail);

        // 没有归属条目时不是「已导入」，但目录存在仍算检测到客户端。
        std::fs::write(
            third.join("configLibrary/_meta.json"),
            r#"{"appliedId":"","entries":[],"platform":"win32"}"#,
        )
        .unwrap();
        let empty = super::claude_desktop_status_in(&third, &first, false);
        assert_eq!(empty.state, "not_imported");
        assert!(empty.client_detected);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 3P 条目必须带来源标记头。客户端的选择器只保留「看起来像 Anthropic」的模型名，
    /// 网关靠这个头才把规范模型名换成 Anthropic 形态的路由名；漏掉就会「能发现但选择器为空」。
    #[test]
    fn claude_desktop_gateway_entry_marks_its_surface() {
        let mut source = credential(&["deepseek-v4-pro"]);
        source.model_metadata.insert(
            "deepseek-v4-pro".to_string(),
            AIModelMetadata {
                context_window: Some(1_000_000),
                ..Default::default()
            },
        );
        let body = super::claude_desktop_gateway_entry(
            "http://127.0.0.1:18090/gateway",
            &source,
            &["deepseek-v4-pro".to_string()],
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["inferenceProvider"], "gateway");
        assert_eq!(parsed["inferenceGatewayAuthScheme"], "bearer");
        assert_eq!(parsed["inferenceCredentialKind"], "static");
        assert_eq!(parsed["modelDiscoveryEnabled"], true);
        assert_eq!(parsed["modelPrefer1mContext"], true);
        assert_eq!(
            parsed["inferenceCustomHeaders"][super::CLAUDE_DESKTOP_SURFACE_HEADER],
            super::CLAUDE_DESKTOP_SURFACE_VALUE
        );
        assert!(
            parsed.get("inferenceModels").is_none(),
            "模型列表交给 /v1/models 自动发现"
        );
    }

    /// 条目结构完整、带来源标记且不声明非 Anthropic 模型时，自检通过。
    #[test]
    fn claude_desktop_entry_health_passes_for_native_entry() {
        let entry: serde_json::Map<String, Value> = serde_json::from_str(
            r#"{"inferenceProvider":"gateway","inferenceGatewayBaseUrl":"https://ai.internal","inferenceGatewayApiKey":"secret","inferenceGatewayAuthScheme":"bearer","inferenceCredentialKind":"static","inferenceCustomHeaders":{"x-himind-surface":"claude-desktop"},"inferenceModels":[{"name":"claude-haiku-himind-1"}]}"#,
        )
        .unwrap();
        let health = super::claude_desktop_entry_health(&entry);
        assert!(health.is_healthy());
        assert_eq!(health.warning(), None);
    }

    /// 漏掉来源标记头 = 选择器会空；声明非 Anthropic 模型 = 客户端可能整组拒收。
    /// 两种情况都必须自检出来并给出修复建议，而不是静默报「已注册」。
    #[test]
    fn claude_desktop_entry_health_flags_surface_and_stale_models() {
        let missing_surface: serde_json::Map<String, Value> = serde_json::from_str(
            r#"{"inferenceProvider":"gateway","inferenceGatewayBaseUrl":"https://ai.internal","inferenceGatewayApiKey":"secret","inferenceGatewayAuthScheme":"bearer"}"#,
        )
        .unwrap();
        let health = super::claude_desktop_entry_health(&missing_surface);
        assert!(!health.is_healthy());
        assert!(health.warning().unwrap().contains("来源标记"));

        let stale: serde_json::Map<String, Value> = serde_json::from_str(
            r#"{"inferenceProvider":"gateway","inferenceGatewayBaseUrl":"https://ai.internal","inferenceGatewayApiKey":"secret","inferenceGatewayAuthScheme":"bearer","inferenceCustomHeaders":{"X-Himind-Surface":"claude-desktop"},"inferenceModels":["deepseek-v4-pro"]}"#,
        )
        .unwrap();
        let health = super::claude_desktop_entry_health(&stale);
        assert!(health.stale_models);
        assert!(health.warning().unwrap().contains("非 Anthropic"));
    }

    /// 已注册但条目缺来源标记时，状态要带上告警（`state` 仍是 imported）。
    #[test]
    fn claude_desktop_status_warns_on_entry_missing_surface_header() {
        let root = claude_temp_root("status-warn");
        let third = root.join("Claude-3p");
        let first = root.join("Claude");
        std::fs::create_dir_all(third.join("configLibrary")).unwrap();
        let entry_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        std::fs::write(
            third.join("configLibrary/_meta.json"),
            format!(
                r#"{{"appliedId":"{entry_id}","entries":[{{"id":"{entry_id}","name":"HiMind","provider":"gateway","note":"himind-agent"}}],"isManaged":false,"platform":"win32"}}"#
            ),
        )
        .unwrap();
        std::fs::write(
            third.join("configLibrary").join(format!("{entry_id}.json")),
            r#"{"inferenceProvider":"gateway","inferenceGatewayBaseUrl":"https://ai.internal","inferenceGatewayApiKey":"secret","inferenceGatewayAuthScheme":"bearer"}"#,
        )
        .unwrap();

        let status = super::claude_desktop_status_in(&third, &first, true);
        assert_eq!(status.state, "imported");
        assert!(status.warning.contains("来源标记"), "{}", status.warning);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 复刻客户端判据：生效条目要带 `inference`/`bootstrap`/`selfHosted` 开关，
    /// 且持久化的 `deploymentMode` 不是 `1p`。
    #[test]
    fn claude_desktop_third_party_enabled_requires_gateway_entry_outside_1p_mode() {
        let root = claude_temp_root("enabled");
        let third = root.join("Claude-3p");
        std::fs::create_dir_all(third.join("configLibrary")).unwrap();
        let entry_id = "aaaaaaaa-1111-2222-3333-444444444444";
        std::fs::write(
            third.join("configLibrary/_meta.json"),
            format!(
                r#"{{"appliedId":"{entry_id}","entries":[{{"id":"{entry_id}","name":"HiMind","note":"himind-agent"}}]}}"#
            ),
        )
        .unwrap();
        std::fs::write(
            third.join("configLibrary").join(format!("{entry_id}.json")),
            r#"{"inferenceProvider":"gateway","inferenceGatewayBaseUrl":"https://ai.internal"}"#,
        )
        .unwrap();

        // 没有 config / 没有 deploymentMode 等价于 `!== "1p"`，3P 生效。
        assert!(super::claude_desktop_third_party_enabled_in(&third, false));

        // 用户把手动档案切回 1P：客户端按 1P 启动，判据为否。
        std::fs::write(
            third.join("claude_desktop_config.json"),
            r#"{"deploymentMode":"1p"}"#,
        )
        .unwrap();
        assert!(!super::claude_desktop_third_party_enabled_in(&third, false));

        // `CLAUDE_USER_DATA_DIR` 覆盖时 Electron 两个模式都用该目录，等价于非 1P。
        assert!(super::claude_desktop_third_party_enabled_in(&third, true));

        // 条目里没有三类开关时不算 3P，即使档案目录与条目都存在。
        std::fs::write(third.join("claude_desktop_config.json"), "{}").unwrap();
        std::fs::write(
            third.join("configLibrary").join(format!("{entry_id}.json")),
            r#"{"inferenceGatewayBaseUrl":"https://ai.internal"}"#,
        )
        .unwrap();
        assert!(!super::claude_desktop_third_party_enabled_in(&third, false));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 无快照的取消只做减法：删掉自己的条目、`appliedId` 回退到剩余条目，
    /// 用户自己的档案、`deploymentMode` 与 `mcpServers` 一律不动。
    #[test]
    fn cancelling_claude_desktop_without_snapshot_keeps_user_entries() {
        let root = claude_temp_root("cancel");
        let third = root.join("Claude-3p");
        let first = root.join("Claude");
        std::fs::create_dir_all(third.join("configLibrary")).unwrap();
        let ours = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let theirs = "99999999-8888-7777-6666-555555555555";
        std::fs::write(
            third.join("configLibrary/_meta.json"),
            format!(
                r#"{{"appliedId":"{ours}","entries":[{{"id":"{ours}","name":"HiMind","provider":"gateway","note":"himind-agent"}},{{"id":"{theirs}","name":"用户自有","provider":"bedrock"}}],"platform":"win32"}}"#
            ),
        )
        .unwrap();
        std::fs::write(
            third.join("configLibrary").join(format!("{ours}.json")),
            r#"{"inferenceProvider":"gateway","inferenceGatewayBaseUrl":"https://ai.internal","inferenceGatewayApiKey":"secret"}"#,
        )
        .unwrap();
        std::fs::write(
            third.join("configLibrary").join(format!("{theirs}.json")),
            r#"{"bootstrapUrl":"https://user.example"}"#,
        )
        .unwrap();
        std::fs::write(
            third.join("claude_desktop_config.json"),
            r#"{"deploymentMode":"3p","mcpServers":{"himind-agent":{"command":"himind-agent"}}}"#,
        )
        .unwrap();

        let result = super::cancel_claude_desktop_in(&third, &first, None).unwrap();
        assert!(result.changed);
        assert_eq!(result.status, "cancelled");

        let meta: Value = serde_json::from_str(
            &std::fs::read_to_string(third.join("configLibrary/_meta.json")).unwrap(),
        )
        .unwrap();
        let entries = meta.get("entries").and_then(Value::as_array).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].get("id").and_then(Value::as_str), Some(theirs));
        assert_eq!(
            meta.get("appliedId").and_then(Value::as_str),
            Some(theirs),
            "appliedId 必须回退到剩余条目"
        );
        assert!(!third
            .join("configLibrary")
            .join(format!("{ours}.json"))
            .exists());
        assert!(third
            .join("configLibrary")
            .join(format!("{theirs}.json"))
            .exists());

        let config: Value = serde_json::from_str(
            &std::fs::read_to_string(third.join("claude_desktop_config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            config.get("deploymentMode").and_then(Value::as_str),
            Some("3p")
        );
        assert!(config
            .get("mcpServers")
            .and_then(|value| value.get("himind-agent"))
            .is_some());

        // 再取消一次：已无归属条目，应报 not_imported 且不报错。
        let again = super::cancel_claude_desktop_in(&third, &first, None).unwrap();
        assert!(!again.changed);
        assert_eq!(again.status, "not_imported");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 测试用临时目录：名字带进程 id 与毫秒，避免并行用例互相踩。
    fn claude_temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "himind-claude3p-{label}-{}-{}",
            std::process::id(),
            super::unix_now_millis()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn anthropic_clients_can_use_anthropic_gateway_upstream() {
        assert_eq!(
            super::gateway_proxy_protocol("claude-desktop", "anthropic").unwrap(),
            "anthropic"
        );
        assert_eq!(
            super::gateway_proxy_protocol("claude-upstream", "anthropic").unwrap_or("unsupported"),
            "unsupported"
        );
        assert_eq!(
            super::gateway_proxy_protocol("claude-desktop", "openai-chat").unwrap(),
            "anthropic"
        );
    }

    #[test]
    fn normalizes_chat_completions_url() {
        assert_eq!(
            chat_completions_url("https://ai.example.com/v1/").unwrap(),
            "https://ai.example.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://ai.example.com/v1/chat/completions").unwrap(),
            "https://ai.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn builds_codex_models_catalog_with_per_model_context_and_modalities() {
        let mut metadata = std::collections::BTreeMap::new();
        metadata.insert(
            "deepseek-v4.1-flash".to_string(),
            AIModelMetadata {
                context_window: Some(1_000_000),
                max_output_tokens: Some(64_000),
                input_modalities: vec!["text".to_string(), "image".to_string()],
                reasoning_efforts: vec![
                    "low".to_string(),
                    "medium".to_string(),
                    "high".to_string(),
                    "xhigh".to_string(),
                    "max".to_string(),
                ],
                default_reasoning_effort: "medium".to_string(),
            },
        );
        metadata.insert(
            "deepseek-v4-pro".to_string(),
            AIModelMetadata {
                context_window: Some(1_000_000),
                max_output_tokens: None,
                input_modalities: vec!["text".to_string()],
                ..Default::default()
            },
        );
        let catalog = build_codex_models_json(
            &[
                "deepseek-v4.1-flash".to_string(),
                "deepseek-v4-pro".to_string(),
            ],
            &metadata,
        )
        .unwrap();
        let root: Value = serde_json::from_str(&catalog).unwrap();
        let models = root.get("models").and_then(Value::as_array).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(
            models[0].get("slug").and_then(Value::as_str),
            Some("deepseek-v4.1-flash")
        );
        assert_eq!(models[0].get("priority").and_then(Value::as_i64), Some(1));
        assert_eq!(models[1].get("priority").and_then(Value::as_i64), Some(2));
        assert_eq!(
            models[0].get("context_window").and_then(Value::as_i64),
            Some(1_000_000)
        );
        assert_eq!(
            models[0]
                .get("input_modalities")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>()),
            Some(vec!["text", "image"])
        );
        assert_eq!(
            models[0]
                .get("supports_image_detail_original")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            models[1]
                .get("input_modalities")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>()),
            Some(vec!["text", "image"])
        );
        assert_eq!(
            models[1]
                .get("supports_image_detail_original")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            models[0].get("visibility").and_then(Value::as_str),
            Some("list")
        );
        assert_eq!(
            models[0]
                .get("default_reasoning_level")
                .and_then(Value::as_str),
            Some("medium")
        );
        // 上游声明了 max，但 Codex 目录解析器只认到 xhigh；写进去会让整份目录失效，
        // 所以契约把它滤掉，保留 xhigh 作为「最高推理」。
        assert_eq!(
            models[0]["supported_reasoning_levels"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|level| level.get("effort").and_then(Value::as_str))
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            models[1]
                .get("default_reasoning_level")
                .and_then(Value::as_str),
            Some("high")
        );
        assert_eq!(
            models[1]["supported_reasoning_levels"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|level| level.get("effort").and_then(Value::as_str))
                .collect::<Vec<_>>(),
            vec!["low", "high"]
        );
        // cc-switch 原生 /responses 模板的必需品：缺 `base_instructions` 或
        // `experimental_supported_tools` 会让 Codex 0.150 拒绝整份目录、客户端起不来。
        for model in models {
            assert!(
                model
                    .get("base_instructions")
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.trim().is_empty()),
                "each entry needs a non-empty base_instructions"
            );
            assert!(
                model
                    .get("experimental_supported_tools")
                    .and_then(Value::as_array)
                    .is_some(),
                "each entry needs experimental_supported_tools"
            );
            assert_eq!(
                model
                    .get("supports_reasoning_summaries")
                    .and_then(Value::as_bool),
                Some(true)
            );
            assert_eq!(
                model
                    .get("supports_parallel_tool_calls")
                    .and_then(Value::as_bool),
                Some(false)
            );
            assert_eq!(
                model.get("shell_type").and_then(Value::as_str),
                Some("shell_command")
            );
            // 原生网关可能拒收 freeform apply_patch，故不声明自由格式工具键。
            assert!(model.get("apply_patch_tool_type").is_none());
            assert!(model.get("web_search_tool_type").is_none());
            assert!(model.get("model_messages").is_none());
        }
    }

    #[test]
    fn recognizes_codex_native_models() {
        for slug in [
            "gpt-6.1-sol",
            "gpt-5.5",
            "gpt-daybreak-blue-latest",
            "codex-auto-review",
            "o3",
            "o4-mini",
        ] {
            assert!(is_codex_native_model(slug), "{slug} 应视为 Codex 内置模型");
        }
        for slug in [
            "deepseek-v4-flash",
            "glm-5.3",
            "qwen3.5-397b-a17b",
            "kimi-k3",
        ] {
            assert!(
                !is_codex_native_model(slug),
                "{slug} 不应视为 Codex 内置模型"
            );
        }
        // 聚合别名按字面量注册，`gpt-` 只出现在服务命名空间里，不代表内置模型族。
        for slug in ["gpt-yundu/gpt-6.1-sol", "gpt-yundu/gpt-6-astra"] {
            assert!(
                !is_codex_native_model(slug),
                "{slug} 是聚合别名，不应视为 Codex 内置模型"
            );
        }
    }

    /// 目录是整体替换语义：官方 slug 一旦进入自建目录，内置能力（图像输入、xhigh/ultra
    /// 档位、思考摘要等）就会被遮蔽，因此必须过滤掉。
    #[test]
    fn codex_catalog_models_excludes_native_models() {
        let models = vec![
            "gpt-6.1-sol".to_string(),
            "deepseek-v4-flash".to_string(),
            "gpt-5.5".to_string(),
            "glm-5.3".to_string(),
        ];
        assert_eq!(
            codex_catalog_models(&models),
            vec!["deepseek-v4-flash".to_string(), "glm-5.3".to_string()]
        );
        // 全为官方模型时不生成目录。
        assert!(codex_catalog_models(&["gpt-6.1-sol".to_string()]).is_empty());
        // 命名空间别名的模型族前缀不代表内置模型，必须进目录，否则 picker 里看不到。
        assert_eq!(
            codex_catalog_models(&[
                "himind_hd/deepseek-v4.1-flash".to_string(),
                "gpt-yundu/gpt-6.1-sol".to_string(),
            ]),
            vec![
                "himind_hd/deepseek-v4.1-flash".to_string(),
                "gpt-yundu/gpt-6.1-sol".to_string()
            ]
        );
    }

    /// 官方模型供应商（如云渡）沿用 Codex 内置目录：不写 model_catalog_json，
    /// 并清掉历史遗留的自建目录引用，同时保留用户已选好的推理档位。
    #[test]
    fn codex_config_drops_catalog_for_native_models() {
        let original = r#"model_catalog_json = "C:/Users/Admin/.codex/himind-models.json"
model_reasoning_effort = "xhigh"
"#;
        let config =
            build_codex_config_toml(original, &credential(&["gpt-6.1-sol"]), None, "gpt-6.1-sol")
                .unwrap();
        assert!(config.contains("model = \"gpt-6.1-sol\""));
        assert!(config.contains("model_provider = \"himind\""));
        assert!(config.contains("model_reasoning_effort = \"xhigh\""));
        assert!(
            !config.contains("model_catalog_json"),
            "内置模型不得携带自建目录引用：{config}"
        );
    }

    #[test]
    fn codex_managed_catalog_reference_is_detected() {
        let stamp = format!("{}-{}", std::process::id(), super::unix_now_millis());
        let dir = std::env::temp_dir().join(format!("himind-codex-catalog-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let config_file = dir.join("config.toml");
        let models_path = dir.join("himind-models.json");

        std::fs::write(
            &config_file,
            "model_catalog_json = \"../himind-models.json\"\n",
        )
        .unwrap();
        assert!(!codex_managed_catalog_configured(
            &config_file,
            &models_path
        ));

        let normalized = models_path.to_string_lossy().replace('\\', "/");
        std::fs::write(
            &config_file,
            format!("model_catalog_json = \"{normalized}\"\n"),
        )
        .unwrap();
        assert!(codex_managed_catalog_configured(&config_file, &models_path));

        std::fs::write(&config_file, "model = \"gpt-6.1-sol\"\n").unwrap();
        assert!(!codex_managed_catalog_configured(
            &config_file,
            &models_path
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_config_merge_preserves_user_sections() {
        let original = r#"model_reasoning_effort = "medium"

notify = ["codex-notify.exe", "turn-ended"]

[mcp_servers.unityMCP]
type = "stdio"
command = "uvx.exe"

[model_providers.deepseek]
name = "deepseek"
base_url = "https://api.deepseek.com/"
wire_api = "responses"
"#;
        let config = build_codex_config_toml(
            original,
            &credential(&["deepseek-v4-flash"]),
            Some(Path::new(r"C:\Users\Admin\.codex\himind-models.json")),
            "deepseek-v4-flash",
        )
        .unwrap();
        assert!(config.contains("model_provider = \"himind\""));
        assert!(config.contains("model = \"deepseek-v4-flash\""));
        // Codex 0.171 起 preferred_auth_method 不被识别；强制 api 登录会让 CLI
        // 在已有 ChatGPT 凭据时登出。导入只写 provider/模型，不再写登录方式。
        assert!(!config.contains("preferred_auth_method"));
        assert!(!config.contains("forced_login_method"));
        assert!(
            config.contains("model_catalog_json = \"C:/Users/Admin/.codex/himind-models.json\"")
        );
        assert!(config.contains("[model_providers.himind]"));
        assert!(config.contains("experimental_bearer_token = \"test-secret-key\""));
        assert!(config.contains("base_url = \"https://ai.example.com/v1\""));
        // 用户已选好的推理档位必须保留（对齐 cc-switch：只在缺失时补默认值）。
        assert!(config.contains("model_reasoning_effort = \"medium\""));
        assert!(config.contains("notify = [\"codex-notify.exe\", \"turn-ended\"]"));
        assert!(config.contains("[mcp_servers.unityMCP]"));
        assert!(config.contains("[model_providers.deepseek]"));
        assert!(config.contains("base_url = \"https://api.deepseek.com/\""));
    }

    #[test]
    fn codex_import_clears_legacy_forced_login_but_keeps_user_choice() {
        let legacy = r#"model_provider = "himind"
preferred_auth_method = "apikey"
forced_login_method = "api"
"#;
        let cleaned = build_codex_config_toml(
            legacy,
            &credential(&["deepseek-v4-flash"]),
            None,
            "deepseek-v4-flash",
        )
        .unwrap();
        assert!(!cleaned.contains("preferred_auth_method"));
        assert!(!cleaned.contains("forced_login_method"));

        // 用户自己选的登录方式不是 HiMind 写的，导入必须保留。
        let user_choice = r#"forced_login_method = "chatgpt"
preferred_auth_method = "chatgpt"
"#;
        let kept = build_codex_config_toml(
            user_choice,
            &credential(&["deepseek-v4-flash"]),
            None,
            "deepseek-v4-flash",
        )
        .unwrap();
        assert!(kept.contains("forced_login_method = \"chatgpt\""));
        assert!(kept.contains("preferred_auth_method = \"chatgpt\""));
    }

    #[test]
    fn codex_restore_snapshot_drops_legacy_forced_login() {
        let legacy = r#"model = "gpt-5"
preferred_auth_method = "apikey"
forced_login_method = "api"
"#;
        let snapshot = super::sanitize_codex_restore_config(legacy);
        assert!(snapshot.contains("model = \"gpt-5\""));
        assert!(!snapshot.contains("preferred_auth_method"));
        assert!(!snapshot.contains("forced_login_method"));

        let user_choice = r#"model = "gpt-5"
forced_login_method = "chatgpt"
"#;
        let snapshot = super::sanitize_codex_restore_config(user_choice);
        assert!(snapshot.contains("forced_login_method = \"chatgpt\""));

        // 旧簿记里已存在的快照也可能带着这对键：取消导入同样不能写回。
        let previous = r#"model = "gpt-5"
preferred_auth_method = "apikey"
forced_login_method = "api"
"#;
        let imported = r#"model = "himind-model"
model_provider = "himind"
preferred_auth_method = "apikey"
forced_login_method = "api"
"#;
        let (updated, _) = super::strip_codex_himind(
            imported,
            Path::new(r"C:\Users\Admin\.codex\himind-models.json"),
            Some(previous),
        )
        .unwrap();
        assert!(updated.contains("model = \"gpt-5\""));
        assert!(!updated.contains("preferred_auth_method"));
        assert!(!updated.contains("forced_login_method"));
    }

    #[test]
    fn codex_config_merge_rejects_invalid_existing_toml() {
        let error = build_codex_config_toml(
            "model = [",
            &credential(&["deepseek-v4-flash"]),
            Some(Path::new(r"C:\Users\Admin\.codex\himind-models.json")),
            "deepseek-v4-flash",
        )
        .unwrap_err();
        assert!(error.to_string().contains("Codex config.toml 格式无效"));
    }

    #[test]
    fn chat_protocol_is_forwarded_to_openai_compatible_adapters() {
        let mut chat = credential(&["model-a"]);
        chat.access.protocol = "openai-chat".to_string();
        let codex = build_codex_config_toml(
            "",
            &chat,
            Some(Path::new(r"C:\Users\Admin\.codex\himind-models.json")),
            "model-a",
        )
        .unwrap();
        assert!(codex.contains("wire_api = \"chat\""));
        let kimi = build_kimi_code_config("", &chat, &["model-a".to_string()], "model-a").unwrap();
        assert!(kimi.contains("type = \"openai\""));
        let cc_switch =
            build_cc_switch_provider_settings(&chat, &["model-a".to_string()], "model-a", None)
                .unwrap();
        let cc_switch_config: Value = serde_json::from_str(&cc_switch).unwrap();
        assert!(cc_switch_config["config"]
            .as_str()
            .is_some_and(|value| value.contains("wire_api = \"chat\"")));
    }

    #[test]
    fn codex_strip_only_removes_himind_owned_fields() {
        let original = r#"model = "deepseek-v4-flash"
model_provider = "himind"
preferred_auth_method = "apikey"
forced_login_method = "api"
model_catalog_json = "C:/Users/Admin/.codex/himind-models.json"

notify = ["codex-notify.exe"]

[model_providers.himind]
name = "HiMind"
base_url = "https://himind.andcrane.com/gateway/v1"
wire_api = "responses"
experimental_bearer_token = "sk-x"

[mcp_servers.unityMCP]
command = "uvx.exe"
"#;
        let (updated, changed) = strip_codex_himind(
            original,
            Path::new(r"C:\Users\Admin\.codex\himind-models.json"),
            None,
        )
        .unwrap();
        assert!(changed);
        assert!(!updated.contains("model_provider"));
        assert!(!updated.contains("model_catalog_json"));
        assert!(!updated.contains("[model_providers.himind]"));
        assert!(!updated.contains("experimental_bearer_token"));
        assert!(updated.contains("model = \"deepseek-v4-flash\""));
        assert!(!updated.contains("preferred_auth_method"));
        assert!(!updated.contains("forced_login_method"));
        assert!(updated.contains("notify = [\"codex-notify.exe\"]"));
        assert!(updated.contains("[mcp_servers.unityMCP]"));
    }

    /// 有导入快照时，取消导入必须把用户原有的模型与推理档位写回，并补回被覆盖的
    /// model_provider（这里是 cc-switch 的 custom），而不是留下 HiMind 的默认值。
    #[test]
    fn codex_strip_restores_user_values_from_snapshot() {
        let previous = r#"model_provider = "custom"
model = "deepseek-v4.1-flash"
model_catalog_json = "cc-switch-model-catalog.json"
model_reasoning_effort = "medium"

notify = ["codex-notify.exe"]

[mcp_servers.unityMCP]
command = "uvx.exe"
"#;
        let imported = r#"model = "himind-model"
model_provider = "himind"
preferred_auth_method = "apikey"
forced_login_method = "api"
model_reasoning_effort = "high"
model_catalog_json = "C:/Users/Admin/.codex/himind-models.json"

notify = ["codex-notify.exe"]

[model_providers.himind]
name = "HiMind"
base_url = "https://himind.andcrane.com/gateway/v1"
wire_api = "responses"

[mcp_servers.unityMCP]
command = "uvx.exe"
"#;
        let (updated, changed) = strip_codex_himind(
            imported,
            Path::new(r"C:\Users\Admin\.codex\himind-models.json"),
            Some(previous),
        )
        .unwrap();
        assert!(changed);
        assert!(updated.contains("model = \"deepseek-v4.1-flash\""));
        assert!(updated.contains("model_provider = \"custom\""));
        assert!(updated.contains("model_reasoning_effort = \"medium\""));
        assert!(updated.contains("model_catalog_json = \"cc-switch-model-catalog.json\""));
        assert!(!updated.contains("preferred_auth_method"));
        assert!(!updated.contains("forced_login_method"));
        assert!(!updated.contains("[model_providers.himind]"));
        assert!(updated.contains("[mcp_servers.unityMCP]"));
        // 还原后再次清理应幂等：没有任何改动。
        let (_, again) = strip_codex_himind(
            &updated,
            Path::new(r"C:\Users\Admin\.codex\himind-models.json"),
            Some(previous),
        )
        .unwrap();
        assert!(!again);
    }

    #[test]
    fn builds_cc_switch_settings_with_full_model_catalog() {
        let value = build_cc_switch_provider_settings(
            &credential(&["deepseek-v4-flash", "deepseek-v4-pro"]),
            &[
                "deepseek-v4-flash".to_string(),
                "deepseek-v4-pro".to_string(),
            ],
            "deepseek-v4-flash",
            None,
        )
        .unwrap();
        let settings: Value = serde_json::from_str(&value).unwrap();
        assert_eq!(
            settings
                .pointer("/auth/OPENAI_API_KEY")
                .and_then(Value::as_str),
            Some("test-secret-key")
        );
        let config = settings.get("config").and_then(Value::as_str).unwrap();
        assert!(config.contains("model_provider = \"custom\""));
        assert!(config.contains("model = \"deepseek-v4-flash\""));
        assert!(config.contains("base_url = \"https://ai.example.com/v1\""));
        assert!(config.contains("wire_api = \"responses\""));
        let models = settings
            .pointer("/modelCatalog/models")
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(
            models[1].get("model").and_then(Value::as_str),
            Some("deepseek-v4-pro")
        );
    }

    #[test]
    fn cc_switch_merge_rejects_invalid_existing_toml() {
        let existing = json!({"config": "model = ["});
        let error = build_cc_switch_provider_settings(
            &credential(&["deepseek-v4-flash"]),
            &["deepseek-v4-flash".to_string()],
            "deepseek-v4-flash",
            Some(&existing),
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("CC Switch 既有 config.toml 格式无效"));
    }

    #[test]
    fn propagates_model_metadata_to_opencode_and_zcode() {
        let mut credential = credential(&["deepseek-v4.1-flash"]);
        credential.model_metadata.insert(
            "deepseek-v4.1-flash".to_string(),
            AIModelMetadata {
                context_window: Some(1_000_000),
                max_output_tokens: Some(64_000),
                input_modalities: vec!["text".to_string(), "image".to_string()],
                ..Default::default()
            },
        );
        let opencode =
            build_opencode_config("", &credential, &["deepseek-v4.1-flash".to_string()]).unwrap();
        let opencode: Value = serde_json::from_str(&opencode).unwrap();
        let model = &opencode["provider"]["himind"]["models"]["deepseek-v4.1-flash"];
        assert!(model.get("limit").is_none());
        assert_eq!(model["capabilities"]["input"], json!(["text", "image"]));

        let rules = build_zcode_provider_rules(
            "",
            ProviderConfigFormat::Json,
            &credential,
            &["deepseek-v4.1-flash".to_string()],
        )
        .unwrap();
        let rules: Value = serde_json::from_str(&rules).unwrap();
        let rule =
            &rules["config"]["modelConfigRules"]["providerModelRules"][0]["config"]["properties"];
        assert_eq!(rule["contextWindow"], 1_000_000);
        assert_eq!(rule["inputFormat"]["supportsImage"], true);
    }

    #[test]
    fn parses_provider_model_metadata_without_guessing_context() {
        let parsed = super::parse_provider_model_metadata(&json!({
            "data": [
                {
                    "id": "deepseek-v4.1-flash",
                    "max_input_tokens": 1_000_000,
                    "input_modalities": ["text", "image"],
                    "reasoningEfforts": ["high", "medium", "xhigh", "low"],
                    "defaultReasoningLevel": "medium"
                },
                {
                    "id": "text-only",
                    "context_window": "131072",
                    "capabilities": {"toolCalling": true, "imageInput": false}
                },
                {
                    "id": "unknown"
                }
            ]
        }));
        let multimodal = parsed.get("deepseek-v4.1-flash").unwrap();
        assert_eq!(multimodal.context_window, Some(1_000_000));
        assert!(multimodal.supports_image());
        assert_eq!(
            multimodal.reasoning_efforts,
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(multimodal.default_reasoning_effort, "medium");
        let text_only = parsed.get("text-only").unwrap();
        assert_eq!(text_only.context_window, Some(131_072));
        assert!(!text_only.supports_image());
        assert_eq!(parsed.get("unknown").unwrap().context_window, None);
    }

    #[test]
    fn known_model_metadata_fills_multimodal_fallback_but_not_unknown_windows() {
        let mut metadata = AIModelMetadata::default();
        crate::api::ai::merge_known_model_metadata("deepseek-v4.1-flash", &mut metadata);
        assert_eq!(metadata.context_window, Some(1_000_000));
        assert!(metadata.supports_image());
        assert_eq!(
            metadata.reasoning_efforts,
            vec!["none", "low", "high", "max"]
        );
        assert_eq!(metadata.default_reasoning_effort, "high");
        let mut unknown = AIModelMetadata::default();
        crate::api::ai::merge_known_model_metadata("custom-model", &mut unknown);
        assert_eq!(unknown.context_window, None);
        assert_eq!(unknown.input_modalities, vec!["text"]);
        assert!(unknown.reasoning_efforts.is_empty());
    }

    #[test]
    fn codex_projection_schema_forces_catalog_rebuild() {
        assert_eq!(super::adapter_projection_schema("codex"), "codex:3");
        assert_eq!(super::adapter_projection_schema("claude"), "claude:1");
    }

    #[test]
    fn gateway_metadata_fills_models_from_non_default_routes() {
        let models = vec![
            "vector-tide/deepseek-v4.1-flash-1017".to_string(),
            "deepseek/deepseek-flash".to_string(),
            "opencode-go/deepseek-v4.1-flash".to_string(),
        ];
        let mut metadata = std::collections::BTreeMap::new();
        super::fill_known_model_metadata(&models, &mut metadata);
        assert_eq!(
            metadata["vector-tide/deepseek-v4.1-flash-1017"].reasoning_efforts,
            vec!["none", "low", "high", "max"]
        );
        assert_eq!(
            metadata["deepseek/deepseek-flash"].reasoning_efforts,
            vec!["none", "low", "high", "max"]
        );
        assert_eq!(
            metadata["opencode-go/deepseek-v4.1-flash"].reasoning_efforts,
            vec!["none", "low", "high", "max"]
        );
    }

    #[test]
    fn attach_metadata_prefers_dashboard_contract_then_known_fallback() {
        let mut explicit = credential(&["gpt-yundu/gpt-6-astra"]);
        explicit.access.model_metadata.insert(
            "gpt-yundu/gpt-6-astra".to_string(),
            AIModelMetadata {
                reasoning_efforts: vec!["low".to_string(), "high".to_string()],
                default_reasoning_effort: "high".to_string(),
                ..Default::default()
            },
        );
        super::attach_model_metadata(&mut explicit);
        let explicit_metadata = &explicit.model_metadata["gpt-yundu/gpt-6-astra"];
        assert_eq!(explicit_metadata.reasoning_efforts, vec!["low", "high"]);

        let mut fallback = credential(&["gpt-yundu/gpt-6-astra"]);
        super::attach_model_metadata(&mut fallback);
        let fallback_metadata = &fallback.model_metadata["gpt-yundu/gpt-6-astra"];
        assert_eq!(
            fallback_metadata.reasoning_efforts,
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(fallback_metadata.default_reasoning_effort, "medium");
    }

    #[test]
    fn known_namespaced_models_keep_full_reasoning_contracts() {
        let gpt = crate::api::ai::known_model_metadata("gpt-yundu/gpt-6-astra");
        assert_eq!(
            gpt.reasoning_efforts,
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(gpt.default_reasoning_effort, "medium");

        let luna = crate::api::ai::known_model_metadata("opencode-go/gpt-6-luna");
        assert_eq!(
            luna.reasoning_efforts,
            vec!["none", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(luna.default_reasoning_effort, "medium");

        let deepseek = crate::api::ai::known_model_metadata("opencode-go/deepseek-v4.1-flash");
        assert_eq!(
            deepseek.reasoning_efforts,
            vec!["none", "low", "high", "max"]
        );
        assert_eq!(deepseek.default_reasoning_effort, "high");
    }

    #[test]
    fn codex_model_catalog_can_be_read_without_config() {
        let path = std::env::temp_dir().join(format!(
            "himind-codex-models-test-{}-{}.json",
            std::process::id(),
            super::unix_now_millis()
        ));
        std::fs::write(
            &path,
            r#"{"models":[{"slug":"deepseek-v4-flash"},{"slug":"deepseek-v4-pro"}]}"#,
        )
        .unwrap();
        let models = read_codex_model_catalog(&path).unwrap();
        assert_eq!(
            models,
            vec![
                "deepseek-v4-flash".to_string(),
                "deepseek-v4-pro".to_string()
            ]
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn cc_switch_merge_preserves_user_config_and_catalog_metadata() {
        let existing = json!({
            "auth": { "OPENAI_API_KEY": "stale-key" },
            "config": "model_provider = \"custom\"\nmodel = \"old-model\"\nmodel_reasoning_effort = \"medium\"\ndisable_response_storage = true\n\nnotify = [\"codex-notify.exe\", \"turn-ended\"]\n\n[model_providers.custom]\nname = \"HiMind\"\nbase_url = \"https://old.example/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n\n[mcp_servers.unityMCP]\ntype = \"stdio\"\ncommand = \"uvx.exe\"\n",
            "modelCatalog": {
                "models": [
                    { "model": "deepseek-v4-flash", "displayName": "Flash 自定义名", "contextWindow": 131072 }
                ]
            }
        });
        let value = build_cc_switch_provider_settings(
            &credential(&["deepseek-v4-flash", "deepseek-v4-pro"]),
            &[
                "deepseek-v4-flash".to_string(),
                "deepseek-v4-pro".to_string(),
            ],
            "deepseek-v4-flash",
            Some(&existing),
        )
        .unwrap();
        let settings: Value = serde_json::from_str(&value).unwrap();
        assert_eq!(
            settings
                .pointer("/auth/OPENAI_API_KEY")
                .and_then(Value::as_str),
            Some("test-secret-key")
        );
        let config = settings.get("config").and_then(Value::as_str).unwrap();
        assert!(config.contains("model = \"deepseek-v4-flash\""));
        assert!(config.contains("base_url = \"https://ai.example.com/v1\""));
        assert!(config.contains("model_reasoning_effort = \"medium\""));
        assert!(config.contains("notify = [\"codex-notify.exe\", \"turn-ended\"]"));
        assert!(config.contains("[mcp_servers.unityMCP]"));
        let models = settings
            .pointer("/modelCatalog/models")
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(
            models[0].get("displayName").and_then(Value::as_str),
            Some("Flash 自定义名")
        );
        assert_eq!(
            models[0].get("contextWindow").and_then(Value::as_i64),
            Some(131072)
        );
        assert_eq!(
            models[1].get("displayName").and_then(Value::as_str),
            Some("deepseek-v4-pro")
        );
    }

    #[test]
    fn cc_switch_upsert_reuses_legacy_id_and_keeps_current_flag() {
        let directory = std::env::temp_dir().join(format!(
            "himind-cc-switch-test-{}-{}",
            std::process::id(),
            super::unix_now_millis()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("cc-switch.db");
        {
            let connection = super::Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE providers (id TEXT NOT NULL, app_type TEXT NOT NULL, name TEXT NOT NULL, settings_config TEXT NOT NULL, website_url TEXT, category TEXT, created_at INTEGER, sort_index INTEGER, notes TEXT, icon TEXT, icon_color TEXT, meta TEXT NOT NULL DEFAULT '{}', is_current BOOLEAN NOT NULL DEFAULT 0, in_failover_queue BOOLEAN NOT NULL DEFAULT 0, cost_multiplier TEXT NOT NULL DEFAULT '1.0', limit_daily_usd TEXT, limit_monthly_usd TEXT, provider_type TEXT, PRIMARY KEY (id, app_type));
                     CREATE TABLE provider_endpoints (app_type TEXT NOT NULL, provider_id TEXT NOT NULL, url TEXT NOT NULL);",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO providers (id, app_type, name, settings_config, is_current) VALUES ('himind-legacy', 'codex', 'HiMind', '{}', 1)",
                    [],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO provider_endpoints (app_type, provider_id, url) VALUES ('codex', 'himind-legacy', 'https://legacy.example')",
                    [],
                )
                .unwrap();
        }
        let settings = build_cc_switch_provider_settings(
            &credential(&["deepseek-v4-flash"]),
            &["deepseek-v4-flash".to_string()],
            "deepseek-v4-flash",
            None,
        )
        .unwrap();
        let backup = write_cc_switch_provider(&path, &settings, "https://ai.example.com").unwrap();
        assert!(backup.is_file());

        let models = read_cc_switch_managed_models(&path).unwrap().unwrap();
        assert_eq!(models, vec!["deepseek-v4-flash".to_string()]);
        assert!(read_cc_switch_managed_settings(&path).unwrap().is_some());

        let connection = super::Connection::open(&path).unwrap();
        // 复用既有 himind-% 行的 id，避免 CC Switch 内存引用悬空
        let (id, name, website, is_current): (String, String, String, i64) = connection
            .query_row(
                "SELECT id, name, website_url, is_current FROM providers WHERE app_type = 'codex' AND id LIKE 'himind-%'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(id, "himind-legacy");
        assert_eq!(name, "HiMind");
        assert_eq!(website, "https://ai.example.com");
        assert_eq!(is_current, 1);

        write_cc_switch_provider(&path, &settings, "https://ai.example.com").unwrap();
        let (managed_count, still_current): (i64, i64) = connection
            .query_row(
                "SELECT COUNT(*), MAX(is_current) FROM providers WHERE app_type = 'codex' AND id LIKE 'himind-%'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(managed_count, 1);
        assert_eq!(still_current, 1);

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn vscode_enrollment_is_single_use_and_keeps_key_out_of_uri() {
        let code = create_vscode_enrollment(
            credential(&["glm-5.1", "deepseek-v4-flash"]),
            "glm-5.1".to_string(),
            vec!["glm-5.1".to_string(), "deepseek-v4-flash".to_string()],
            r"C:\HiMindAgent\profiles\development\data\vscode-import-status.json".to_string(),
        )
        .unwrap();
        let enrollment_url = build_vscode_enrollment_url(18181, &code).unwrap();
        assert!(enrollment_url.starts_with("vscode://himind.himind-ai/enroll/18181/"));
        assert!(enrollment_url.contains(&code));
        assert!(!enrollment_url.contains('?'));
        assert!(!enrollment_url.contains('&'));
        assert!(!enrollment_url.contains("test-secret-key"));

        let exchanged = consume_vscode_enrollment(&code).unwrap();
        assert_eq!(exchanged.api_key, "test-secret-key");
        assert_eq!(exchanged.model, "glm-5.1");
        assert_eq!(exchanged.models.len(), 2);
        assert_eq!(
            exchanged.import_status_path,
            r"C:\HiMindAgent\profiles\development\data\vscode-import-status.json"
        );
        assert!(consume_vscode_enrollment(&code).is_err());
    }

    struct HandoffFixture {
        root: std::path::PathBuf,
        options: crate::Options,
    }

    impl HandoffFixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "vscode-commit-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let mut options = crate::Options::from_env();
            options.state_path = root.join("state.json");
            Self { root, options }
        }

        fn code(&self) -> String {
            super::create_vscode_enrollment(
                credential(&["fixture-model"]),
                "fixture-model".into(),
                vec!["fixture-model".into()],
                super::vscode_import_status_path(&self.options)
                    .to_string_lossy()
                    .into_owned(),
            )
            .unwrap()
        }

        fn bind(&self) {
            let mut bindings = super::load_import_bindings(&self.options).unwrap();
            bindings.clients.insert(
                "vscode".into(),
                super::AIProviderImportBinding {
                    service: "custom:vscode-fixture".into(),
                    verification_status: super::CLIENT_LOAD_UNVERIFIED.into(),
                    ..Default::default()
                },
            );
            super::save_import_bindings(&self.options, &bindings).unwrap();
        }

        fn published(&self) -> std::path::PathBuf {
            self.root.join(super::VSCODE_ENROLLMENT_HANDOFF_FILE)
        }
        fn staged(&self) -> std::path::PathBuf {
            self.root.join("vscode-enrollment-prepared.json")
        }
        fn bindings(&self) -> std::path::PathBuf {
            super::import_bindings_path(&self.options)
        }
    }

    impl Drop for HandoffFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn vscode_handoff_is_private_until_commit_and_launch_failure_keeps_prepared_state() {
        let f = HandoffFixture::new();
        let mut committed_code = String::new();
        let result = super::client_transaction::run(&f.bindings(), || {
            let code = f.code();
            committed_code = code.clone();
            assert!(super::consume_vscode_enrollment(&code).is_err());
            let handoff = super::write_vscode_enrollment_handoff(&f.options, &code)?;
            assert!(f.staged().is_file());
            assert!(!f.published().exists());
            f.bind();
            super::client_transaction::after_commit("vscode", move || {
                handoff.publish()?;
                Err("private-cli-error-with-credential".into())
            })
        });
        let message = result.unwrap_err().to_string();
        assert!(message.contains("配置已提交") && message.contains("尚未验证"));
        assert!(!message.contains("private-cli-error"));
        assert!(f.published().is_file());
        assert!(!f.staged().exists());
        assert!(super::load_import_bindings(&f.options)
            .unwrap()
            .clients
            .contains_key("vscode"));
        assert!(super::consume_vscode_enrollment(&committed_code).is_ok());
    }

    #[test]
    fn vscode_rollback_never_publishes_or_activates_the_pending_enrollment() {
        let f = HandoffFixture::new();
        std::fs::write(f.published(), b"previous-committed-handoff").unwrap();
        let mut pending_code = String::new();
        let result: Result<(), Box<dyn std::error::Error>> =
            super::client_transaction::run(&f.bindings(), || {
                let code = f.code();
                pending_code = code.clone();
                let handoff = super::write_vscode_enrollment_handoff(&f.options, &code)?;
                super::client_transaction::after_commit("vscode", move || handoff.publish())?;
                f.bind();
                Err("fixture-rollback".into())
            });
        assert!(result.is_err());
        assert_eq!(
            std::fs::read(f.published()).unwrap(),
            b"previous-committed-handoff"
        );
        assert!(!f.staged().exists());
        assert!(super::consume_vscode_enrollment(&pending_code).is_err());
        assert!(!super::load_import_bindings(&f.options)
            .unwrap()
            .clients
            .contains_key("vscode"));
    }

    #[test]
    fn vscode_handoff_crash_process_helper() {
        let Ok(root) = std::env::var("HIMIND_VSCODE_COMMIT_ROOT") else {
            return;
        };
        let mut f = HandoffFixture::new();
        let disposable = f.root.clone();
        f.root = root.into();
        f.options.state_path = f.root.join("state.json");
        std::fs::remove_dir_all(disposable).unwrap();
        // The parent owns this directory even when this child exits normally.
        let f = std::mem::ManuallyDrop::new(f);
        super::client_transaction::run(&f.bindings(), || {
            let code = f.code();
            let handoff = super::write_vscode_enrollment_handoff(&f.options, &code)?;
            f.bind();
            let marker = f.root.join("external-launch");
            super::client_transaction::after_commit("vscode", move || {
                handoff.publish()?;
                std::fs::write(marker, b"launched")?;
                Ok(())
            })
        })
        .unwrap();
    }

    #[test]
    fn vscode_restart_boundaries_never_launch_uncommitted_authorization_and_allow_retry() {
        for point in [
            "vscode_handoff_staged",
            "client_binding_written",
            "client_before_commit",
            "client_after_commit",
        ] {
            let f = HandoffFixture::new();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app::ai_provider_import::tests::vscode_handoff_crash_process_helper",
                    "--test-threads=1",
                ])
                .env("HIMIND_VSCODE_COMMIT_ROOT", &f.root)
                .env("HIMIND_AGENT_HOME", &f.root)
                .env("HIMIND_CONFIG_INTERRUPT", point)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(86));
            assert!(!f.published().exists());
            assert!(!f.root.join("external-launch").exists());
            let bindings = super::load_import_bindings(&f.options).unwrap();
            assert_eq!(
                bindings.clients.contains_key("vscode"),
                point == "client_after_commit"
            );
            if point == "client_after_commit" {
                let stale: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(f.staged()).unwrap()).unwrap();
                // Codes live only in the old process, so restart cannot replay them.
                assert!(super::consume_vscode_enrollment(stale["code"].as_str().unwrap()).is_err());
            } else {
                assert!(!f.staged().exists());
            }
            let code = super::client_transaction::run(&f.bindings(), || {
                let code = f.code();
                let handoff = super::write_vscode_enrollment_handoff(&f.options, &code)?;
                f.bind();
                super::client_transaction::after_commit("vscode", move || handoff.publish())?;
                Ok(code)
            })
            .unwrap();
            assert!(f.published().exists());
            assert!(super::consume_vscode_enrollment(&code).is_ok());
        }
    }

    #[test]
    fn parses_vscode_extension_versions() {
        let output = "other.publisher@2.0.0\nhimind.himind-ai@0.1.8\n";
        assert_eq!(
            parse_vscode_extension_version(output).unwrap().as_deref(),
            Some("0.1.8")
        );
        assert_eq!(
            parse_vscode_extension_version("other.publisher@2.0.0").unwrap(),
            None
        );
        assert!(parse_vscode_extension_version("himind.himind-ai").is_err());
    }

    #[test]
    fn parses_vscode_cli_version_from_multiline_output() {
        assert_eq!(
            parse_vscode_cli_version("1.120.2\ncommit-hash\nx64").unwrap(),
            Version::parse("1.120.2").unwrap()
        );
        assert!(parse_vscode_cli_version("commit-hash\nx64").is_err());
    }

    #[test]
    fn finds_vscode_extension_from_portable_extension_directory() {
        let root = std::env::temp_dir().join(format!(
            "himind-vscode-extensions-{}-{}",
            std::process::id(),
            super::unix_now_millis()
        ));
        let extension = root.join("himind.himind-ai-0.1.15");
        std::fs::create_dir_all(&extension).unwrap();
        std::fs::write(
            extension.join("package.json"),
            br#"{"name":"himind-ai","publisher":"himind","version":"0.1.15"}"#,
        )
        .unwrap();
        assert_eq!(
            find_vscode_extension_version(&[root.clone()]).unwrap(),
            Some("0.1.15".to_string())
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn compares_vscode_extension_versions_without_downgrading() {
        assert_eq!(
            compare_extension_versions("0.1.7", "0.1.8").unwrap(),
            Ordering::Less
        );
        assert!(vscode_extension_install_required(Some("0.1.7"), "0.1.8").unwrap());
        assert!(!vscode_extension_install_required(Some("0.1.8"), "0.1.8").unwrap());
        assert!(!vscode_extension_install_required(Some("0.2.0"), "0.1.8").unwrap());
        assert!(vscode_extension_install_required(None, "0.1.8").unwrap());
    }

    #[test]
    fn persists_chat_provider_allowlist_for_an_installed_vscode_version() {
        let root = std::env::temp_dir().join(format!(
            "himind-vscode-product-{}-{}",
            std::process::id(),
            super::unix_now_millis()
        ));
        let product_path = root.join("version/resources/app/product.json");
        let cli = root.join("bin/code.cmd");
        std::fs::create_dir_all(product_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        std::fs::write(
            &product_path,
            serde_json::to_vec(&serde_json::json!({
                "extensionEnabledApiProposals": {"GitHub.copilot-chat": ["chatProvider"]}
            }))
            .unwrap(),
        )
        .unwrap();

        ensure_vscode_chat_provider_allowlist(&cli).unwrap();
        let product: Value =
            serde_json::from_slice(&std::fs::read(&product_path).unwrap()).unwrap();
        assert_eq!(
            product["extensionEnabledApiProposals"][VSCODE_EXTENSION_ID],
            serde_json::json!([VSCODE_CHAT_PROVIDER_PROPOSAL])
        );
        assert!(std::fs::read_dir(product_path.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("product.json.himind-backup-")));
        ensure_vscode_chat_provider_allowlist(&cli).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn creates_chat_provider_allowlist_when_product_field_is_missing() {
        let root = std::env::temp_dir().join(format!(
            "himind-vscode-product-missing-{}-{}",
            std::process::id(),
            super::unix_now_millis()
        ));
        let product_path = root.join("resources/app/product.json");
        let cli = root.join("bin/code.cmd");
        std::fs::create_dir_all(product_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        std::fs::write(&product_path, br#"{"quality":"stable"}"#).unwrap();

        ensure_vscode_chat_provider_allowlist(&cli).unwrap();
        let product: Value =
            serde_json::from_slice(&std::fs::read(&product_path).unwrap()).unwrap();
        assert_eq!(
            product["extensionEnabledApiProposals"][VSCODE_EXTENSION_ID],
            serde_json::json!([VSCODE_CHAT_PROVIDER_PROPOSAL])
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn vscode_product_replace_failure_preserves_original_bytes_and_backup() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = HandoffFixture::new();
        let product = f.root.join("resources/app/product.json");
        let cli = f.root.join("bin/code.cmd");
        std::fs::create_dir_all(product.parent().unwrap()).unwrap();
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        let original = br#"{"quality":"stable","unrelated":{"keep":true}}"#;
        std::fs::write(&product, original).unwrap();
        let lease = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&product)
            .unwrap();
        assert!(ensure_vscode_chat_provider_allowlist(&cli).is_err());
        assert_eq!(std::fs::read(&product).unwrap(), original);
        let backups = std::fs::read_dir(product.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("product.json.himind-backup-")
            })
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), original);
        drop(lease);
    }

    #[test]
    fn derives_cli_candidates_from_registry_install_values() {
        let mut candidates = Vec::new();
        push_vscode_registry_value(
            &mut candidates,
            r#"C:\Users\example\AppData\Local\Programs\Microsoft VS Code\Code.exe"#,
        );
        assert!(candidates
            .iter()
            .any(|path| path.ends_with(r"bin\code.cmd")));

        candidates.clear();
        push_vscode_registry_value(
            &mut candidates,
            r#"C:\Users\example\AppData\Local\Programs\Microsoft VS Code"#,
        );
        assert!(candidates
            .iter()
            .any(|path| path.ends_with(r"bin\code.cmd")));
    }

    #[test]
    fn resolves_installed_and_development_vscode_vsix_candidates() {
        let executable =
            Path::new(r"C:\Users\example\AppData\Local\HiMindAgent\current\himind-agent.exe");
        let repository = Path::new(r"F:\workspace\himind");
        let candidates = bundled_vscode_vsix_candidates(executable, Some(repository));
        assert_eq!(
            candidates[0],
            PathBuf::from(
                r"C:\Users\example\AppData\Local\HiMindAgent\resources\vscode\himind-ai.vsix"
            )
        );
        assert_eq!(
            candidates.last().unwrap(),
            &PathBuf::from(
                r"F:\workspace\himind\integrations\vscode-himind-ai\dist\himind-ai.vsix"
            )
        );
    }

    #[test]
    fn preserves_gateway_model_aliases_for_workbuddy_ids() {
        assert_eq!(workbuddy_model_id(" glm-5.2 "), "glm-5.2");
        assert_eq!(workbuddy_model_id("qwen-3.5-35b-a3b"), "qwen-3.5-35b-a3b");
        assert_eq!(legacy_workbuddy_model_id(" glm-5.2 "), "himind-glm-5-2");
    }

    #[test]
    fn reads_vscode_synced_model_status() {
        let status = parse_vscode_import_status(
            r#"{"imported_at":"2026-08-17T01:00:00Z","synced_at":"2026-08-17T02:00:00Z","models":["glm-5.2","deepseek-v4"]}"#,
        )
        .unwrap();
        assert_eq!(status.models, vec!["glm-5.2", "deepseek-v4"]);
        assert_eq!(status.synced_at, "2026-08-17T02:00:00Z");

        let legacy =
            parse_vscode_import_status(r#"{"imported_at":"2026-08-16T01:00:00Z"}"#).unwrap();
        assert!(legacy.models.is_empty());
        assert!(legacy.synced_at.is_empty());
    }

    #[test]
    fn extracts_only_himind_workbuddy_models() {
        let root = serde_json::json!({
            "models": [
                {"id": "personal", "vendor": "Other"},
                {"id": "glm-5.2", "vendor": "HiMind"},
                {"id": " deepseek-v4 ", "vendor": "HiMind"},
                {"id": "glm-5.2", "vendor": "HiMind"}
            ]
        });
        assert_eq!(
            managed_workbuddy_model_ids(&root),
            vec!["glm-5.2", "deepseek-v4"]
        );
    }

    #[test]
    fn migrates_legacy_workbuddy_session_models() {
        let root = std::env::temp_dir().join(format!(
            "himind-workbuddy-session-migration-{}-{}",
            std::process::id(),
            super::unix_now_millis()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let database_path = root.join("workbuddy.db");
        let connection = rusqlite::Connection::open(&database_path).unwrap();
        connection
            .execute(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO sessions (id, model) VALUES ('legacy', 'custom-local:himind-glm-5-2'), ('personal', 'custom-local:personal')",
                [],
            )
            .unwrap();
        drop(connection);

        let migrated =
            migrate_workbuddy_sessions(&root.join("models.json"), &["glm-5.2".into()]).unwrap();
        assert_eq!(migrated, 1);
        let connection = rusqlite::Connection::open(&database_path).unwrap();
        let legacy_model: String = connection
            .query_row("SELECT model FROM sessions WHERE id='legacy'", [], |row| {
                row.get(0)
            })
            .unwrap();
        let personal_model: String = connection
            .query_row(
                "SELECT model FROM sessions WHERE id='personal'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(legacy_model, "custom-local:glm-5.2");
        assert_eq!(personal_model, "custom-local:personal");
        assert!(std::fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .contains("himind-backup")));
        drop(connection);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn uses_workbuddy_desktop_models_path_by_default() {
        assert_eq!(
            workbuddy_models_path_in(Path::new(r"C:\\Users\\example")),
            PathBuf::from(r"C:\\Users\\example\\.workbuddy\\models.json")
        );
    }

    #[test]
    fn merges_models_without_removing_user_configuration() {
        let source = r#"{
          "models": [
            {"id":"personal","vendor":"Other","apiKey":"keep"},
            {"id":"himind-old","vendor":"HiMind","apiKey":"replace"}
          ],
          "availableModels": ["personal", "himind-old"],
          "theme": "dark"
        }"#;
        let (updated, count) =
            merge_workbuddy_models(source, &credential(&["gpt-4.1", "o3"])).unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(count, 2);
        assert_eq!(root["theme"], "dark");
        assert!(root["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "personal"));
        assert!(!root["availableModels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "himind-old"));
        assert!(root["availableModels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "gpt-4.1"));
        assert!(root["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "gpt-4.1" && item["name"] == "HiMind"));
    }

    #[test]
    fn removes_only_himind_workbuddy_models_and_available_ids() {
        let source = r#"{
          "models": [
            {"id":"personal","vendor":"Other","apiKey":"keep"},
            {"id":"gpt-4.1","vendor":"HiMind","apiKey":"remove"}
          ],
          "availableModels": ["personal", "gpt-4.1"],
          "theme": "dark"
        }"#;
        let (updated, removed) = remove_workbuddy_models(source).unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(removed, 1);
        assert_eq!(root["theme"], "dark");
        assert_eq!(root["models"].as_array().unwrap().len(), 1);
        assert_eq!(root["models"][0]["vendor"], "Other");
        assert_eq!(root["availableModels"], serde_json::json!(["personal"]));
    }

    #[test]
    fn rejects_invalid_json_without_rebuilding_it() {
        let error = merge_workbuddy_models("{broken", &credential(&["gpt-4.1"]))
            .unwrap_err()
            .to_string();
        assert!(error.contains("未覆盖原文件"));
    }

    /// WorkBuddy 自己会把空配置写成顶层数组 `[]`；导入不能因为根是数组就失败。
    #[test]
    fn merge_accepts_top_level_array_and_writes_it_back() {
        let (updated, count) = merge_workbuddy_models("[]", &credential(&["gpt-4.1"])).unwrap();
        assert_eq!(count, 1);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root.is_array(), "数组根要按数组写回，不擅自改成对象");
        assert_eq!(root.as_array().unwrap().len(), 1);
        assert_eq!(root[0]["id"], "gpt-4.1");
    }

    #[test]
    fn merge_keeps_existing_entries_in_array_root() {
        let source = r#"[{"id":"personal","vendor":"Other","apiKey":"keep"}]"#;
        let (updated, _) = merge_workbuddy_models(source, &credential(&["gpt-4.1"])).unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root.is_array());
        assert!(root
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "personal"));
        assert!(root
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "gpt-4.1"));
    }

    #[test]
    fn remove_accepts_top_level_array_and_prunes_managed_entries() {
        let source = r#"[{"id":"personal","vendor":"Other"},{"id":"gpt-4.1","vendor":"HiMind"}]"#;
        let (updated, removed) = remove_workbuddy_models(source).unwrap();
        assert_eq!(removed, 1);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root.is_array());
        assert_eq!(root.as_array().unwrap().len(), 1);
        assert_eq!(root[0]["id"], "personal");
    }

    #[test]
    fn managed_ids_read_top_level_array_root() {
        let empty: Value = serde_json::from_str("[]").unwrap();
        assert!(managed_workbuddy_model_ids(&empty).is_empty());
        let wired: Value = serde_json::from_str(r#"[{"id":"gpt-4.1","vendor":"HiMind"}]"#).unwrap();
        assert_eq!(
            managed_workbuddy_model_ids(&wired),
            vec!["gpt-4.1".to_string()]
        );
    }

    #[test]
    fn resolves_service_source_from_import_request() {
        let managed = AIProviderImportRequest {
            target: "codex".to_string(),
            service: String::new(),
            replace: false,
        };
        assert_eq!(managed.service_source(), "managed");

        let explicit_managed = AIProviderImportRequest {
            target: "codex".to_string(),
            service: "managed".to_string(),
            replace: false,
        };
        assert_eq!(explicit_managed.service_source(), "managed");

        let custom = AIProviderImportRequest {
            target: "codex".to_string(),
            service: "custom:my-gateway".to_string(),
            replace: false,
        };
        assert_eq!(custom.service_source(), "custom:my-gateway");
    }

    #[test]
    fn builds_kimi_code_config_with_himind_provider_and_models() {
        let credential = credential(&["kimi-k3", "kimi-for-coding"]);
        let models = ["kimi-k3".to_string(), "kimi-for-coding".to_string()];
        let updated = build_kimi_code_config("", &credential, &models, "kimi-k3").unwrap();
        assert!(updated.contains("[providers.himind]"));
        assert!(updated.contains("type = \"openai_responses\""));
        assert!(updated.contains("api_key = \"test-secret-key\""));
        assert!(updated.contains("base_url = \"https://ai.example.com/v1\""));
        assert!(updated.contains("[models.\"himind/kimi-k3\"]"));
        assert!(updated.contains("[models.\"himind/kimi-for-coding\"]"));
        assert!(updated.contains("default_model = \"himind/kimi-k3\""));
    }

    #[test]
    fn kimi_code_config_merge_preserves_existing_tables() {
        let original = "default_model = \"existing/model\"\n[hooks]\nenabled = true\n";
        let models = ["kimi-k3".to_string()];
        let updated =
            build_kimi_code_config(original, &credential(&["kimi-k3"]), &models, "kimi-k3")
                .unwrap();
        assert!(updated.contains("[hooks]"));
        assert!(updated.contains("enabled = true"));
        assert!(updated.contains("[providers.himind]"));
        assert!(updated.contains("[models.\"himind/kimi-k3\"]"));
        assert!(updated.contains("default_model = \"himind/kimi-k3\""));
    }

    #[test]
    fn strip_kimi_code_only_removes_himind_fields() {
        let original = "default_model = \"himind/kimi-k3\"\n[providers.himind]\ntype = \"openai_responses\"\n[providers.other]\ntype = \"openai\"\n[models.\"himind/kimi-k3\"]\nprovider = \"himind\"\n[models.\"local/m1\"]\nprovider = \"other\"\n";
        let (updated, changed) = strip_kimi_code_himind(original, None).unwrap();
        assert!(changed);
        assert!(!updated.contains("himind"));
        assert!(updated.contains("[providers.other]"));
        assert!(updated.contains("[models.\"local/m1\"]"));
        assert!(!updated.contains("default_model"));
    }

    // Kimi Code 的取消：有导入前快照时，用户的 default_model 应还原，而不是被清空。
    #[test]
    fn strip_kimi_code_restores_previous_default_model() {
        let original = "default_model = \"existing/model\"\n[hooks]\nenabled = true\n";
        let updated = build_kimi_code_config(
            original,
            &credential(&["kimi-k3"]),
            &["kimi-k3".to_string()],
            "kimi-k3",
        )
        .unwrap();
        assert!(updated.contains("default_model = \"himind/kimi-k3\""));
        let (restored, changed) = strip_kimi_code_himind(&updated, Some(original)).unwrap();
        assert!(changed);
        assert!(restored.contains("default_model = \"existing/model\""));
        assert!(!restored.contains("himind"));
        assert!(restored.contains("[hooks]"));
    }

    #[test]
    fn builds_qwen_code_settings_with_provider_catalog_and_env() {
        let credential = credential(&["qwen3-coder-plus"]);
        let models = ["qwen3-coder-plus".to_string()];
        let updated =
            build_qwen_code_settings("", &credential, &models, "qwen3-coder-plus").unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(root["env"]["HIMIND_API_KEY"], "test-secret-key");
        assert_eq!(root["providerProtocol"]["himind"], "openai");
        assert_eq!(
            root["modelProviders"]["himind"][0]["id"],
            "qwen3-coder-plus"
        );
        assert_eq!(
            root["modelProviders"]["himind"][0]["envKey"],
            "HIMIND_API_KEY"
        );
        assert_eq!(root["model"]["name"], "qwen3-coder-plus");
    }

    #[test]
    fn qwen_code_settings_merge_preserves_existing_keys() {
        let original = r#"{"mcpServers":{"github":{"command":"npx"}},"ui":{"theme":"dark"}}"#;
        let models = ["qwen3-coder-plus".to_string()];
        let updated = build_qwen_code_settings(
            original,
            &credential(&["qwen3-coder-plus"]),
            &models,
            "qwen3-coder-plus",
        )
        .unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(root["mcpServers"]["github"]["command"], "npx");
        assert_eq!(root["ui"]["theme"], "dark");
        assert!(root["modelProviders"]["himind"].is_array());
        assert!(root["providerProtocol"]["himind"].is_string());
    }

    #[test]
    fn strip_qwen_code_only_removes_himind_fields() {
        let original = r#"{"env":{"HIMIND_API_KEY":"sk-1","OTHER":"v"},"modelProviders":{"himind":[{"id":"qwen3-coder-plus"}],"local":[{"id":"m1"}]},"providerProtocol":{"himind":"openai","local":"openai"},"mcpServers":{"s":{"command":"x"}}}"#;
        let (updated, changed) = strip_qwen_code_himind(original, None).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root["env"].get("HIMIND_API_KEY").is_none());
        assert_eq!(root["env"]["OTHER"], "v");
        assert!(root["modelProviders"].get("himind").is_none());
        assert!(root["modelProviders"]["local"].is_array());
        assert!(root["providerProtocol"].get("himind").is_none());
        assert_eq!(root["providerProtocol"]["local"], "openai");
        assert!(root["mcpServers"]["s"].is_object());
    }

    // Qwen Code：导入写了裸模型名，取消时按快照还原默认模型，而不是留下悬空 model。
    #[test]
    fn strip_qwen_code_restores_previous_default_model() {
        let original = r#"{"model":{"name":"qwen3-max"},"mcpServers":{"s":{"command":"x"}}}"#;
        let updated = build_qwen_code_settings(
            original,
            &credential(&["qwen3-coder-plus"]),
            &["qwen3-coder-plus".to_string()],
            "qwen3-coder-plus",
        )
        .unwrap();
        let imported: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(imported["model"]["name"], "qwen3-coder-plus");
        let (restored, changed) = strip_qwen_code_himind(&updated, Some(original)).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&restored).unwrap();
        assert!(root["modelProviders"].get("himind").is_none());
        assert!(root["env"].get("HIMIND_API_KEY").is_none());
        assert!(root["providerProtocol"].get("himind").is_none());
        assert_eq!(root["model"]["name"], "qwen3-max");
        assert_eq!(root["mcpServers"]["s"]["command"], "x");
    }

    // 没有快照（旧簿记）时，取消仍要清掉我们写入的默认模型，避免悬空引用。
    #[test]
    fn strip_qwen_code_removes_default_model_without_snapshot() {
        let updated = build_qwen_code_settings(
            "",
            &credential(&["qwen3-coder-plus"]),
            &["qwen3-coder-plus".to_string()],
            "qwen3-coder-plus",
        )
        .unwrap();
        let (restored, changed) = strip_qwen_code_himind(&updated, None).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&restored).unwrap();
        assert!(root.get("model").is_none());
        assert!(root["modelProviders"].get("himind").is_none());
    }

    #[test]
    fn builds_opencode_config_with_provider_endpoint_and_models() {
        let credential = credential(&["deepseek-v4-flash", "deepseek-v4-pro"]);
        let models = [
            "deepseek-v4-flash".to_string(),
            "deepseek-v4-pro".to_string(),
        ];
        let updated = build_opencode_config("", &credential, &models).unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        let provider = &root["provider"]["himind"];
        assert_eq!(provider["name"], "HiMind");
        assert_eq!(provider["npm"], "@ai-sdk/openai");
        assert_eq!(provider["options"]["baseURL"], "https://ai.example.com/v1");
        assert_eq!(provider["options"]["apiKey"], "test-secret-key");
        assert_eq!(
            provider["models"]["deepseek-v4-flash"]["name"],
            "deepseek-v4-flash"
        );
        assert_eq!(
            provider["models"]["deepseek-v4-pro"]["name"],
            "deepseek-v4-pro"
        );
    }

    #[test]
    fn opencode_namespaced_models_keep_gateway_id_without_limit() {
        let models = vec![
            "himind_hd/deepseek-v4.1-flash".to_string(),
            "gpt-yundu/gpt-6-astra".to_string(),
        ];
        let mut credential =
            credential(&["himind_hd/deepseek-v4.1-flash", "gpt-yundu/gpt-6-astra"]);
        credential.model_metadata.insert(
            "himind_hd/deepseek-v4.1-flash".to_string(),
            AIModelMetadata {
                context_window: Some(1_000_000),
                max_output_tokens: Some(64_000),
                input_modalities: vec!["text".to_string(), "image".to_string()],
                ..Default::default()
            },
        );
        let updated = build_opencode_config("", &credential, &models).unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        let catalog = &root["provider"]["himind"]["models"];
        let flash = &catalog["himind_hd/deepseek-v4.1-flash"];
        assert_eq!(flash["name"], "himind_hd/deepseek-v4.1-flash");
        assert!(flash.get("modelID").is_none());
        assert!(flash.get("limit").is_none());
        assert_eq!(flash["capabilities"]["input"], json!(["text", "image"]));
        assert_eq!(
            catalog["gpt-yundu/gpt-6-astra"]["name"],
            "gpt-yundu/gpt-6-astra"
        );
    }

    #[test]
    fn opencode_config_merge_preserves_existing_providers_and_mcp() {
        let original = r#"{
  // 用户自己的 OpenCode 配置
  "mcp": { "pencil": { "type": "local", "command": ["pencil", "mcp"] } },
  "provider": {
    "ark-codingplan": {
      "npm": "@ai-sdk/openai-compatible",
      "options": { "apiKey": "ark-key", "baseURL": "https://ark.example/api/coding" },
      "models": { "glm-5.2": { "name": "glm-5.2" } }
    }
  },
}"#;
        let credential = credential(&["himind/kimi-k3"]);
        let models = ["himind/kimi-k3".to_string()];
        let updated = build_opencode_config(original, &credential, &models).unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(
            root["provider"]["ark-codingplan"]["options"]["apiKey"],
            "ark-key"
        );
        assert_eq!(root["mcp"]["pencil"]["type"], "local");
        assert_eq!(
            root["provider"]["himind"]["models"]["himind/kimi-k3"]["name"],
            "himind/kimi-k3"
        );
    }

    #[test]
    fn opencode_config_rejects_invalid_json_and_non_object_root() {
        let credential = credential(&["deepseek-v4-flash"]);
        let models = ["deepseek-v4-flash".to_string()];
        let error = build_opencode_config("{ not json", &credential, &models).unwrap_err();
        assert!(error
            .to_string()
            .contains("OpenCode opencode.json 格式无效"));
        let error = build_opencode_config("[1,2,3]", &credential, &models).unwrap_err();
        assert!(error.to_string().contains("顶层必须是 JSON 对象"));
        // 既有 provider 的同级供应商配置可被正常合并。
        assert!(
            build_opencode_config(r#"{"provider":{"ark":{"npm":"x"}}}"#, &credential, &models)
                .is_ok()
        );
    }

    #[test]
    fn opencode_npm_follows_protocols() {
        assert_eq!(
            opencode_npm_for_protocol("openai-chat").unwrap(),
            "@ai-sdk/openai-compatible"
        );
        assert_eq!(
            opencode_npm_for_protocol("openai-responses").unwrap(),
            "@ai-sdk/openai"
        );
        assert_eq!(
            opencode_npm_for_protocol("anthropic").unwrap(),
            "@ai-sdk/anthropic"
        );
        assert_eq!(opencode_npm_for_protocol("").unwrap(), "@ai-sdk/openai");
    }

    #[test]
    fn opencode_anthropic_provider_keeps_v1_suffix() {
        let mut credential = credential(&["claude-sonnet-4-5"]);
        credential.access.protocol = "anthropic".to_string();
        credential.access.base_url = "https://api.moonshot.cn/anthropic".to_string();
        let models = ["claude-sonnet-4-5".to_string()];
        let updated = build_opencode_config("", &credential, &models).unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        let provider = &root["provider"]["himind"];
        assert_eq!(provider["npm"], "@ai-sdk/anthropic");
        assert_eq!(
            provider["options"]["baseURL"],
            "https://api.moonshot.cn/anthropic/v1"
        );

        // 网关已给出带 /v1 的地址时不再叠加；带 /messages 的地址回到根地址。
        assert_eq!(
            opencode_anthropic_base_url("https://gateway.example/anthropic/v1").unwrap(),
            "https://gateway.example/anthropic/v1"
        );
        assert_eq!(
            opencode_anthropic_base_url("https://gateway.example/anthropic/v1/messages").unwrap(),
            "https://gateway.example/anthropic/v1"
        );
    }

    #[test]
    fn strip_opencode_only_removes_himind_provider() {
        let original =
            r#"{"provider":{"himind":{"npm":"@ai-sdk/openai"},"ark":{"npm":"x"}},"mcp":{"s":{}}}"#;
        let (updated, changed) = strip_opencode_himind(original).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root["provider"].get("himind").is_none());
        assert_eq!(root["provider"]["ark"]["npm"], "x");
        assert!(root["mcp"]["s"].is_object());
        // 二次调用无 HiMind 条目，保持幂等且不再改写文件。
        let (_, changed_again) = strip_opencode_himind(&updated).unwrap();
        assert!(!changed_again);
        // provider 只含 HiMind 时整体移除空对象。
        let (emptied, removed) =
            strip_opencode_himind(r#"{"provider":{"himind":{"npm":"@ai-sdk/openai"}}}"#).unwrap();
        assert!(removed);
        assert!(serde_json::from_str::<Value>(&emptied)
            .unwrap()
            .get("provider")
            .is_none());
    }

    #[test]
    fn opencode_status_reads_himind_model_ids() {
        let path = std::env::temp_dir().join(format!(
            "himind-opencode-status-test-{}-{}.json",
            std::process::id(),
            super::unix_now_millis()
        ));
        std::fs::write(
            &path,
            r#"{"provider":{"himind":{"npm":"@ai-sdk/openai","models":{"deepseek-v4-flash":{"name":"deepseek-v4-flash"},"kimi-k3":{"name":"kimi-k3"}}}}}"#,
        )
        .unwrap();
        let mut models = super::read_opencode_himind_models(&path).unwrap();
        models.sort();
        assert_eq!(
            models.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["deepseek-v4-flash", "kimi-k3"]
        );
        assert!(super::opencode_himind_provider_present(&path));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn strips_gateway_v1_suffix_for_anthropic_base_url() {
        assert_eq!(
            anthropic_base_url("https://himind.example.com/gateway/v1").unwrap(),
            "https://himind.example.com/gateway"
        );
        assert_eq!(
            anthropic_base_url("https://himind.example.com/gateway").unwrap(),
            "https://himind.example.com/gateway"
        );
        assert_eq!(
            anthropic_base_url("http://127.0.0.1:18090/gateway/v1/").unwrap(),
            "http://127.0.0.1:18090/gateway"
        );
    }

    #[test]
    fn builds_claude_settings_env_with_anthropic_gateway() {
        let credential = credential(&["claude-sonnet-5"]);
        let models = ["claude-sonnet-5".to_string()];
        let updated =
            build_claude_settings("", &credential, &models, "claude-sonnet-5", "Claude Code")
                .unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        // credential(helpers) 使用 base_url "https://ai.example.com/v1/"；anthropic 剥掉 /v1
        assert_eq!(root["env"][CLAUDE_BASE_URL_ENV], "https://ai.example.com");
        assert_eq!(root["env"][CLAUDE_CUSTOM_MODEL_OPTION], "claude-sonnet-5");
        assert_eq!(root["env"][CLAUDE_CONTEXT_TOKENS_ENV], "200000");
    }

    #[test]
    fn claude_settings_merge_preserves_existing_keys() {
        let original =
            r#"{"env":{"OTHER_VAR":"keep"},"permissions":{"allow":["Bash(npm test *)"]}}"#;
        let credential = credential(&["claude-sonnet-5"]);
        let models = ["claude-sonnet-5".to_string()];
        let updated = build_claude_settings(
            original,
            &credential,
            &models,
            "claude-sonnet-5",
            "Claude Code",
        )
        .unwrap();
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(root["env"]["OTHER_VAR"], "keep");
        assert_eq!(root["permissions"]["allow"][0], "Bash(npm test *)");
        assert!(root["env"][CLAUDE_BASE_URL_ENV].is_string());
    }

    #[test]
    fn strip_claude_only_removes_himind_env_keys() {
        let original = r#"{"env":{"ANTHROPIC_BASE_URL":"https://himind.example.com/gateway","ANTHROPIC_AUTH_TOKEN":"sk-1","ANTHROPIC_MODEL":"claude-sonnet-5","OTHER":"v"},"permissions":{"allow":["Bash(npm test *)"]}}"#;
        let (updated, changed) = strip_claude_himind(original, "Claude Code", None).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root["env"].get(CLAUDE_BASE_URL_ENV).is_none());
        assert!(root["env"].get("ANTHROPIC_AUTH_TOKEN").is_none());
        assert!(root["env"].get("ANTHROPIC_MODEL").is_none());
        assert_eq!(root["env"]["OTHER"], "v");
        assert_eq!(root["permissions"]["allow"][0], "Bash(npm test *)");
    }

    /// 用户本来就配过 ANTHROPIC_* 时，取消导入必须还原原值，未配过的键才删除。
    #[test]
    fn strip_claude_restores_user_env_from_snapshot() {
        let previous = r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"user-token","OTHER":"v"}}"#;
        let imported = r#"{"env":{"ANTHROPIC_BASE_URL":"https://himind.example.com/gateway","ANTHROPIC_AUTH_TOKEN":"sk-1","ANTHROPIC_MODEL":"claude-sonnet-5","ANTHROPIC_CUSTOM_MODEL_OPTION":"claude-sonnet-5","OTHER":"v"}}"#;
        let (updated, changed) =
            strip_claude_himind(imported, "Claude Code", Some(previous)).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(root["env"]["ANTHROPIC_AUTH_TOKEN"], "user-token");
        assert_eq!(root["env"]["OTHER"], "v");
        assert!(root["env"].get(CLAUDE_BASE_URL_ENV).is_none());
        assert!(root["env"].get("ANTHROPIC_MODEL").is_none());
        let (_, again) = strip_claude_himind(&updated, "Claude Code", Some(previous)).unwrap();
        assert!(!again);
    }

    // Continue：首次在空文件上生成 config.yaml 时，name/version/schema 是必填字段，
    // 且 models 条目要对齐 config-yaml 的 modelSchema 形状。
    #[test]
    fn builds_continue_config_from_empty_file() {
        let cred = credential(&["model-a", "model-b"]);
        let content = build_continue_config(
            "",
            ProviderConfigFormat::Yaml,
            &cred,
            &["model-a".to_string(), "model-b".to_string()],
            "model-a",
        )
        .unwrap();
        let root: Value = serde_yaml::from_str(&content).unwrap();
        assert_eq!(root["name"], "Main Config");
        assert_eq!(root["schema"], "v1");
        let models = root["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["name"], "himind/model-a");
        assert_eq!(models[0]["provider"], "openai");
        assert_eq!(models[0]["model"], "model-a");
        assert_eq!(models[0]["apiBase"], "https://ai.example.com/v1");
        assert_eq!(models[0]["apiKey"], "test-secret-key");
        assert_eq!(models[0]["useResponsesApi"], true);
        assert_eq!(models[0]["roles"], json!(["chat", "edit", "apply"]));
        // 非首选模型只挂 chat 角色，避免多个模型同时被选为默认编辑器。
        assert_eq!(models[1]["roles"], json!(["chat"]));
    }

    // anthropic 协议走 anthropic provider，基址剥掉 /v1 且不带 responses 开关。
    #[test]
    fn continue_anthropic_protocol_uses_anthropic_provider() {
        let mut cred = credential(&["claude-x"]);
        cred.access.protocol = "anthropic".to_string();
        let content = build_continue_config(
            "",
            ProviderConfigFormat::Yaml,
            &cred,
            &["claude-x".to_string()],
            "claude-x",
        )
        .unwrap();
        let root: Value = serde_yaml::from_str(&content).unwrap();
        let entry = &root["models"][0];
        assert_eq!(entry["provider"], "anthropic");
        assert_eq!(entry["apiBase"], "https://ai.example.com");
        assert!(entry.get("useResponsesApi").is_none());
    }

    // 保留式合并：既有非 himind 模型与其它顶层键必须原样保留，重复导入不产生重复条目。
    #[test]
    fn continue_build_preserves_existing_models_and_is_idempotent() {
        let original = "name: Main Config\nversion: 0.0.1\nschema: v1\nextras:\n  keep: true\nmodels:\n  - name: gpt-4o\n    provider: openai\n    model: gpt-4o\n";
        let cred = credential(&["model-a"]);
        let updated = build_continue_config(
            original,
            ProviderConfigFormat::Yaml,
            &cred,
            &["model-a".to_string()],
            "model-a",
        )
        .unwrap();
        let root: Value = serde_yaml::from_str(&updated).unwrap();
        assert_eq!(root["extras"]["keep"], true);
        let models = root["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        assert!(models.iter().any(|entry| entry["name"] == "gpt-4o"));
        assert!(models.iter().any(|entry| entry["name"] == "himind/model-a"));

        let rerun = build_continue_config(
            &updated,
            ProviderConfigFormat::Yaml,
            &cred,
            &["model-a".to_string()],
            "model-a",
        )
        .unwrap();
        let again: Value = serde_yaml::from_str(&rerun).unwrap();
        assert_eq!(again["models"].as_array().unwrap().len(), 2);
        assert_eq!(continue_himind_models(&again), vec!["model-a".to_string()]);
    }

    #[test]
    fn strips_only_himind_entries_from_continue_config() {
        let original = "name: Main Config\nversion: 0.0.1\nschema: v1\nmodels:\n  - name: gpt-4o\n    provider: openai\n    model: gpt-4o\n  - name: himind/model-a\n    provider: openai\n    model: model-a\n";
        let (updated, changed) =
            strip_continue_himind(original, ProviderConfigFormat::Yaml).unwrap();
        assert!(changed);
        let root: Value = serde_yaml::from_str(&updated).unwrap();
        let models = root["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["name"], "gpt-4o");
        // 幂等：没有 himind 条目时不改写文件。
        let (_, again) = strip_continue_himind(&updated, ProviderConfigFormat::Yaml).unwrap();
        assert!(!again);
    }

    // Aider：顶层标量端点/密钥/默认模型，加 himind/<model>:openai/<model> 别名。
    #[test]
    fn builds_aider_conf_with_endpoint_and_alias() {
        let cred = credential(&["model-a", "model-b"]);
        let content = build_aider_config(
            "",
            ProviderConfigFormat::Yaml,
            &cred,
            &["model-a".to_string(), "model-b".to_string()],
            "model-b",
        )
        .unwrap();
        let root: Value = serde_yaml::from_str(&content).unwrap();
        assert_eq!(root["openai-api-base"], "https://ai.example.com/v1");
        assert_eq!(root["openai-api-key"], "test-secret-key");
        assert_eq!(root["model"], "himind/model-b");
        let aliases = root["alias"].as_array().unwrap();
        assert!(aliases
            .iter()
            .any(|item| item.as_str() == Some("himind/model-a:openai/model-a")));
        assert!(aliases
            .iter()
            .any(|item| item.as_str() == Some("himind/model-b:openai/model-b")));
        // 默认模型来自 model 标量，别名补齐其余模型。
        assert_eq!(
            aider_himind_models(&root),
            vec!["model-b".to_string(), "model-a".to_string()]
        );
    }

    #[test]
    fn strips_aider_himind_entries_and_preserves_user_keys() {
        let original = "openai-api-base: https://ai.example.com/v1\nopenai-api-key: test-secret-key\nmodel: himind/model-a\nalias:\n  - himind/model-a:openai/model-a\n  - fast:gpt-4o\nweak-model: gpt-4o\n";
        let (updated, changed) =
            strip_aider_himind(original, ProviderConfigFormat::Yaml, None).unwrap();
        assert!(changed);
        let root: Value = serde_yaml::from_str(&updated).unwrap();
        assert!(root.get("openai-api-base").is_none());
        assert!(root.get("openai-api-key").is_none());
        assert!(root.get("model").is_none());
        assert_eq!(root["weak-model"], "gpt-4o");
        let aliases = root["alias"].as_array().unwrap();
        assert_eq!(aliases.len(), 1);
        assert_eq!(aliases[0], "fast:gpt-4o");
        let (_, again) = strip_aider_himind(&updated, ProviderConfigFormat::Yaml, None).unwrap();
        assert!(!again);
    }

    /// Aider 只支持单来源：有快照时取消导入应把用户原来的端点、密钥与默认模型
    /// 写回，而不是删除。
    #[test]
    fn strips_aider_restores_user_values_from_snapshot() {
        let previous =
            "openai-api-base: https://user.example/v1\nopenai-api-key: user-key\nmodel: gpt-4o\n";
        let imported = "openai-api-base: https://ai.example.com/v1\nopenai-api-key: test-secret-key\nmodel: himind/model-a\nalias:\n  - himind/model-a:openai/model-a\nweak-model: gpt-4o\n";
        let (updated, changed) =
            strip_aider_himind(imported, ProviderConfigFormat::Yaml, Some(previous)).unwrap();
        assert!(changed);
        let root: Value = serde_yaml::from_str(&updated).unwrap();
        assert_eq!(root["openai-api-base"], "https://user.example/v1");
        assert_eq!(root["openai-api-key"], "user-key");
        assert_eq!(root["model"], "gpt-4o");
        assert_eq!(root["weak-model"], "gpt-4o");
        assert!(root.get("alias").is_none());
        let (_, again) =
            strip_aider_himind(&updated, ProviderConfigFormat::Yaml, Some(previous)).unwrap();
        assert!(!again);
    }

    // 每个声明式目标都必须给出主配置，状态与卸载判定都按第 0 项走。
    #[test]
    fn declarative_targets_declare_a_primary_config_file() {
        for definition in PROVIDER_TARGETS {
            assert!(
                !(definition.config_files)().is_empty(),
                "{} 未声明配置文件",
                definition.id
            );
        }
        // ZCode 是唯一写两份配置的目标：config.json 给旧版，规则文件给 3.14+。
        assert_eq!((PROVIDER_TARGETS[5].config_files)().len(), 2);
    }

    // Crush：providers.himind 带端点与密钥，模型清单填 id 与窗口兜底，
    // large/small 两个用途槽位都指向 himind 的首选模型。
    #[test]
    fn builds_crush_config_with_provider_and_model_slots() {
        let cred = credential(&["model-a", "model-b"]);
        let models = vec!["model-a".to_string(), "model-b".to_string()];
        let content =
            build_crush_config("", ProviderConfigFormat::Json, &cred, &models, "model-b").unwrap();
        let root: Value = serde_json::from_str(&content).unwrap();
        let provider = &root["providers"]["himind"];
        assert_eq!(provider["type"], "openai");
        assert_eq!(provider["base_url"], "https://ai.example.com/v1");
        assert_eq!(provider["api_key"], "test-secret-key");
        assert_eq!(provider["models"][0]["id"], "model-a");
        assert_eq!(provider["models"][0]["name"], "model-a");
        assert_eq!(provider["models"][0]["context_window"], 200000);
        assert_eq!(provider["models"][0]["default_max_tokens"], 16384);
        assert_eq!(root["models"]["large"]["provider"], "himind");
        assert_eq!(root["models"]["large"]["model"], "model-b");
        assert_eq!(root["models"]["small"]["provider"], "himind");
        assert_eq!(
            crush_himind_models(&root),
            vec!["model-a".to_string(), "model-b".to_string()]
        );
    }

    // Crush 的取消：只清 HiMind 的 provider 与仍指向它的槽位，别人的模型不动。
    // 导入前被槽位占用的模型不还原，回到导入前的状态要看备份文件。
    #[test]
    fn strips_crush_himind_and_keeps_other_providers() {
        let original = r#"{"providers":{"anthropic":{"type":"anthropic","name":"anthropic"}},"models":{"large":{"provider":"anthropic","model":"claude"}}}"#;
        let cred = credential(&["model-a"]);
        let content = build_crush_config(
            original,
            ProviderConfigFormat::Json,
            &cred,
            &["model-a".to_string()],
            "model-a",
        )
        .unwrap();
        let root: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(root["providers"]["anthropic"]["name"], "anthropic");
        let (updated, changed) =
            strip_crush_himind(&content, ProviderConfigFormat::Json, None).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root["providers"].get("himind").is_none());
        assert_eq!(root["providers"]["anthropic"]["name"], "anthropic");
        assert!(root["models"].get("large").is_none());
    }

    #[test]
    fn strips_crush_himind_keeps_slots_pointing_elsewhere() {
        let original = r#"{"providers":{"himind":{"type":"openai"}},"models":{"large":{"provider":"anthropic","model":"claude"},"small":{"provider":"himind","model":"model-a"}}}"#;
        let (updated, changed) =
            strip_crush_himind(original, ProviderConfigFormat::Json, None).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(root["models"]["large"]["provider"], "anthropic");
        assert!(root["models"].get("small").is_none());
        let (_, again) = strip_crush_himind(&updated, ProviderConfigFormat::Json, None).unwrap();
        assert!(!again);
    }

    // Crush 的取消：有导入前快照时，large/small 槽位连同用户自己的推理档位一起还原，
    // 不再把用户原有槽位永久丢失。
    #[test]
    fn strips_crush_himind_restores_previous_slot_snapshot() {
        let original = r#"{"providers":{"anthropic":{"type":"anthropic"}},"models":{"large":{"provider":"anthropic","model":"claude-sonnet","reasoning_effort":"high"},"small":{"provider":"anthropic","model":"claude-haiku"}}}"#;
        let content = build_crush_config(
            original,
            ProviderConfigFormat::Json,
            &credential(&["model-a"]),
            &["model-a".to_string()],
            "model-a",
        )
        .unwrap();
        let imported: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(imported["models"]["large"]["provider"], "himind");
        assert_eq!(imported["models"]["large"]["reasoning_effort"], "high");
        let (updated, changed) =
            strip_crush_himind(&content, ProviderConfigFormat::Json, Some(original)).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root["providers"].get("himind").is_none());
        assert_eq!(root["models"]["large"]["provider"], "anthropic");
        assert_eq!(root["models"]["large"]["model"], "claude-sonnet");
        assert_eq!(root["models"]["large"]["reasoning_effort"], "high");
        assert_eq!(root["models"]["small"]["model"], "claude-haiku");
    }

    // Qoder：providers.himind 走 openai 协议，默认模型写成 `<id>/<model>`。
    #[test]
    fn builds_qoder_config_with_default_model() {
        let cred = credential(&["model-a", "model-b"]);
        let models = vec!["model-a".to_string(), "model-b".to_string()];
        let content =
            build_qoder_config("", ProviderConfigFormat::Json, &cred, &models, "model-b").unwrap();
        let root: Value = serde_json::from_str(&content).unwrap();
        let provider = &root["providers"]["himind"];
        assert_eq!(provider["protocol"], "openai");
        assert_eq!(provider["baseUrl"], "https://ai.example.com/v1");
        assert_eq!(provider["apiKey"], "test-secret-key");
        assert_eq!(provider["model"], "model-b");
        assert_eq!(provider["models"][0]["model"], "model-a");
        assert_eq!(provider["models"][0]["capabilities"]["tools"], true);
        assert_eq!(root["model"]["name"], "himind/model-b");
        assert_eq!(
            qoder_himind_models(&root),
            vec!["model-a".to_string(), "model-b".to_string()]
        );
    }

    // Qoder 的取消：清 HiMind 的 provider 与默认模型，用户自己的推理档位保持原样。
    #[test]
    fn strips_qoder_himind_and_keeps_reasoning_effort() {
        let original = r#"{"model":{"name":"himind/model-a","reasoningEffort":"high"},"providers":{"himind":{"protocol":"openai"},"other":{"protocol":"openai"}}}"#;
        let (updated, changed) =
            strip_qoder_himind(original, ProviderConfigFormat::Json, None).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root["providers"].get("himind").is_none());
        assert_eq!(root["providers"]["other"]["protocol"], "openai");
        assert!(root["model"].get("name").is_none());
        assert_eq!(root["model"]["reasoningEffort"], "high");
    }

    #[test]
    fn strips_qoder_himind_keeps_foreign_default_model() {
        let original = r#"{"model":{"name":"other/model"},"providers":{"himind":{}}}"#;
        let (updated, changed) =
            strip_qoder_himind(original, ProviderConfigFormat::Json, None).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(root["model"]["name"], "other/model");
        assert!(root["providers"].get("himind").is_none());
    }

    // Qoder 的取消：有导入前快照时，默认模型还原到用户原值，而不是清成空。
    #[test]
    fn strips_qoder_himind_restores_previous_default_model() {
        let original = r#"{"model":{"name":"other/model","reasoningEffort":"high"},"providers":{"other":{"protocol":"openai"}}}"#;
        let content = build_qoder_config(
            original,
            ProviderConfigFormat::Json,
            &credential(&["model-a"]),
            &["model-a".to_string()],
            "model-a",
        )
        .unwrap();
        let (updated, changed) =
            strip_qoder_himind(&content, ProviderConfigFormat::Json, Some(original)).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root["providers"].get("himind").is_none());
        assert_eq!(root["model"]["name"], "other/model");
        assert_eq!(root["model"]["reasoningEffort"], "high");
    }

    // ZCode：config.json 的 provider kind 固定 anthropic，baseURL 不带 /v1；
    // provider_config.json 里的 provider 规则与模型规则按 providerId 归组。
    #[test]
    fn builds_zcode_provider_and_rules() {
        let mut cred = credential(&["claude-x"]);
        cred.access.protocol = "anthropic".to_string();
        let models = vec!["claude-x".to_string()];
        let config = build_zcode_config("", ProviderConfigFormat::Json, &cred, &models).unwrap();
        let root: Value = serde_json::from_str(&config).unwrap();
        let provider = &root["provider"]["himind"];
        assert_eq!(provider["kind"], "anthropic");
        assert_eq!(provider["enabled"], true);
        assert_eq!(provider["source"], "custom");
        assert_eq!(provider["options"]["baseURL"], "https://ai.example.com");
        assert_eq!(provider["options"]["apiKey"], "test-secret-key");
        assert_eq!(provider["models"]["claude-x"]["limit"]["context"], 200000);
        // 输出上限没有可信来源，留空由 ZCode 按缺省处理。
        assert!(provider["models"]["claude-x"]["limit"]
            .get("output")
            .is_none());
        assert_eq!(zcode_himind_models(&root), models);

        let rules =
            build_zcode_provider_rules("", ProviderConfigFormat::Json, &cred, &models).unwrap();
        let root: Value = serde_json::from_str(&rules).unwrap();
        assert_eq!(root["schemaVersion"], 1);
        let rule = &root["config"]["providerConfigRules"]["providerRules"][0];
        assert_eq!(rule["providerId"], "himind");
        assert_eq!(rule["providerName"], "himind");
        assert_eq!(rule["enabled"], true);
        assert_eq!(rule["config"]["group"], "standard-personal");
        assert_eq!(rule["config"]["access"]["type"], "api-key");
        assert_eq!(rule["config"]["access"]["apiKey"], "test-secret-key");
        assert_eq!(rule["config"]["api"]["type"], "anthropic-messages");
        assert_eq!(rule["config"]["api"]["baseUrl"], "https://ai.example.com");
        assert_eq!(rule["config"]["personalModelIds"], json!(["claude-x"]));
        assert_eq!(rule["config"]["modelOrder"], json!(["claude-x"]));
        let model_rule = &root["config"]["modelConfigRules"]["providerModelRules"][0];
        assert_eq!(model_rule["providerId"], "himind");
        assert_eq!(model_rule["modelId"], "claude-x");
        assert_eq!(model_rule["config"]["properties"]["contextWindow"], 200000);
        assert_eq!(
            model_rule["config"]["properties"]["inputFormat"]["supportsImage"],
            false
        );
    }

    // 重新导入要保留其他 provider 的规则，也不覆盖用户在 ZCode 里手工设过的模型；
    // 用户在 ZCode 里关掉的 provider 不被重新打开。
    #[test]
    fn zcode_rules_preserve_other_providers_and_manual_models() {
        let original = r#"{"schemaVersion":1,"config":{"providerConfigRules":{"providerRules":[{"providerId":"other"},{"providerId":"himind","enabled":false}]},"modelConfigRules":{"providerModelRules":[{"providerId":"other","modelId":"x"}],"manualProviderModelRules":[{"providerId":"other","modelId":"y"}]}}}"#;
        let mut cred = credential(&["claude-x"]);
        cred.access.protocol = "anthropic".to_string();
        let content = build_zcode_provider_rules(
            original,
            ProviderConfigFormat::Json,
            &cred,
            &["claude-x".to_string()],
        )
        .unwrap();
        let root: Value = serde_json::from_str(&content).unwrap();
        let rules = root["config"]["providerConfigRules"]["providerRules"]
            .as_array()
            .unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0]["providerId"], "other");
        assert_eq!(rules[1]["providerId"], "himind");
        assert_eq!(rules[1]["enabled"], false);
        let model_rules = root["config"]["modelConfigRules"]["providerModelRules"]
            .as_array()
            .unwrap();
        assert_eq!(model_rules.len(), 2);
        assert_eq!(model_rules[0]["providerId"], "other");
        assert_eq!(model_rules[1]["modelId"], "claude-x");
        let manual = root["config"]["modelConfigRules"]["manualProviderModelRules"]
            .as_array()
            .unwrap();
        assert_eq!(manual.len(), 1);
        assert_eq!(manual[0]["providerId"], "other");
    }

    #[test]
    fn strips_zcode_rules_and_keeps_other_providers() {
        let original = r#"{"schemaVersion":1,"config":{"providerConfigRules":{"providerRules":[{"providerId":"himind"},{"providerId":"other"}]},"modelConfigRules":{"providerModelRules":[{"providerId":"himind","modelId":"claude-x"},{"providerId":"other","modelId":"x"}],"manualProviderModelRules":[]}}}"#;
        let (updated, changed) =
            strip_zcode_rules_himind(original, ProviderConfigFormat::Json).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        let rules = root["config"]["providerConfigRules"]["providerRules"]
            .as_array()
            .unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["providerId"], "other");
        let model_rules = root["config"]["modelConfigRules"]["providerModelRules"]
            .as_array()
            .unwrap();
        assert_eq!(model_rules.len(), 1);
        assert_eq!(model_rules[0]["providerId"], "other");
        let (_, again) = strip_zcode_rules_himind(&updated, ProviderConfigFormat::Json).unwrap();
        assert!(!again);
    }

    #[test]
    fn strips_zcode_provider_from_config_json() {
        let original = r#"{"provider":{"himind":{"kind":"anthropic"},"other":{"kind":"openai"}},"theme":"dark"}"#;
        let (updated, changed) = strip_zcode_himind(original, ProviderConfigFormat::Json).unwrap();
        assert!(changed);
        let root: Value = serde_json::from_str(&updated).unwrap();
        assert!(root["provider"].get("himind").is_none());
        assert_eq!(root["provider"]["other"]["kind"], "openai");
        assert_eq!(root["theme"], "dark");
        let (_, again) = strip_zcode_himind(&updated, ProviderConfigFormat::Json).unwrap();
        assert!(!again);
    }

    // 重复导入同一来源时配置逐字节不变，应判定为 file_unchanged（备份=写前内容）。
    #[test]
    fn import_noop_detected_when_backup_matches_written_file() {
        let root = std::env::temp_dir().join(format!(
            "himind-noop-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let config = root.join("config.json");
        let backup = root.join("config.json.himind-backup-1.bak");
        std::fs::write(&config, b"{\"a\":1}\n").unwrap();
        std::fs::write(&backup, b"{\"a\":1}\n").unwrap();
        let result = super::AIProviderImportResult {
            config_path: config.to_string_lossy().to_string(),
            backup_path: backup.to_string_lossy().to_string(),
            ..Default::default()
        };
        assert!(super::import_was_noop(&result));
        std::fs::write(&config, b"{\"a\":2}\n").unwrap();
        assert!(!super::import_was_noop(&result));
        let _ = std::fs::remove_dir_all(&root);
    }

    // 线格式守卫：ZCode 只吃 Anthropic，Continue/Aider/Crush/Qoder 只吃 OpenAI 兼容。
    #[test]
    fn protocol_guards_match_each_client_wire_format() {
        let openai = credential(&["model-a"]);
        let mut anthropic = credential(&["claude-x"]);
        anthropic.access.protocol = "anthropic".to_string();
        assert!(ensure_anthropic_compatible(&openai, "ZCode").is_err());
        assert!(ensure_anthropic_compatible(&anthropic, "ZCode").is_ok());
        assert!(ensure_openai_compatible(&anthropic, "Crush").is_err());
        assert!(ensure_openai_compatible(&openai, "Crush").is_ok());
    }

    // 能力判定：标签不匹配时，探针确认端点支持目标协议即放行。
    #[test]
    fn protocol_gate_allows_when_probe_confirms_capability() {
        assert!(protocol_gate(true, ProbeVerdict::Unavailable));
        assert!(protocol_gate(true, ProbeVerdict::Unsupported));
        assert!(protocol_gate(false, ProbeVerdict::Supported));
        assert!(!protocol_gate(false, ProbeVerdict::Unsupported));
        assert!(!protocol_gate(false, ProbeVerdict::Unavailable));
    }

    #[test]
    fn label_satisfies_protocol_treats_both_openai_wire_formats_as_openai() {
        let mut credential = credential(&["model-a"]);
        credential.access.protocol = "openai-chat".to_string();
        assert!(label_satisfies_protocol(
            &credential,
            super::RequiredProtocol::OpenAi
        ));
        assert!(!label_satisfies_protocol(
            &credential,
            super::RequiredProtocol::Anthropic
        ));
        credential.access.protocol = "openai-responses".to_string();
        assert!(label_satisfies_protocol(
            &credential,
            super::RequiredProtocol::OpenAi
        ));
        credential.access.protocol = "anthropic".to_string();
        assert!(label_satisfies_protocol(
            &credential,
            super::RequiredProtocol::Anthropic
        ));
        assert!(!label_satisfies_protocol(
            &credential,
            super::RequiredProtocol::OpenAi
        ));
    }

    // Anthropic 探针判读：2xx 成立；404 不成立；错误信封与 anthropic-* 头也算讲该协议。
    #[test]
    fn classify_anthropic_probe_recognizes_protocol_signals() {
        assert_eq!(
            classify_anthropic_probe(200, &[], "{}"),
            ProbeVerdict::Supported
        );
        assert_eq!(
            classify_anthropic_probe(404, &[], "not found"),
            ProbeVerdict::Unsupported
        );
        assert_eq!(
            classify_anthropic_probe(
                400,
                &[],
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#
            ),
            ProbeVerdict::Supported
        );
        assert_eq!(
            classify_anthropic_probe(
                400,
                &["anthropic-ratelimit-requests-limit".to_string()],
                "{}"
            ),
            ProbeVerdict::Supported
        );
        assert_eq!(
            classify_anthropic_probe(500, &[], "oops"),
            ProbeVerdict::Unsupported
        );
    }

    // OpenAI 探针判读：只有 /models 2xx 且带 data/list 才成立。
    #[test]
    fn classify_openai_probe_requires_model_list_shape() {
        assert_eq!(
            classify_openai_probe(200, r#"{"object":"list","data":[{"id":"m1"}]}"#),
            ProbeVerdict::Supported
        );
        assert_eq!(
            classify_openai_probe(200, r#"{"data":[]}"#),
            ProbeVerdict::Supported
        );
        assert_eq!(
            classify_openai_probe(200, "<html>ok</html>"),
            ProbeVerdict::Unsupported
        );
        assert_eq!(classify_openai_probe(401, "{}"), ProbeVerdict::Unsupported);
        assert_eq!(
            classify_openai_probe(404, "not found"),
            ProbeVerdict::Unsupported
        );
    }

    #[test]
    fn profile_client_protocol_selects_each_clients_native_entry() {
        use crate::store::ai_services::AIServiceProtocol;
        use crate::store::gateway_profiles::GatewayProfile;

        let profile = GatewayProfile {
            revision: String::new(),
            id: "multi".to_string(),
            name: "多协议入口".to_string(),
            entry_protocol: AIServiceProtocol::OpenaiResponses,
            entry_protocols: vec![
                AIServiceProtocol::OpenaiResponses,
                AIServiceProtocol::Anthropic,
                AIServiceProtocol::OpenaiChat,
            ],
            default_model: "service/model".to_string(),
            enabled: true,
            routes: Vec::new(),
            created_at: "1".to_string(),
            updated_at: "2".to_string(),
        };

        assert_eq!(
            super::profile_client_entry_protocol("codex", &profile).unwrap(),
            AIServiceProtocol::OpenaiResponses
        );
        for target in ["claude-code", "claude-desktop", "zcode"] {
            assert_eq!(
                super::profile_client_entry_protocol(target, &profile).unwrap(),
                AIServiceProtocol::Anthropic
            );
        }
        assert_eq!(
            super::profile_client_entry_protocol("opencode", &profile).unwrap(),
            AIServiceProtocol::OpenaiChat
        );
    }

    #[test]
    fn profile_client_protocol_reports_missing_required_entry() {
        use crate::store::ai_services::AIServiceProtocol;
        use crate::store::gateway_profiles::GatewayProfile;

        let profile = GatewayProfile {
            revision: String::new(),
            id: "chat-only".to_string(),
            name: "Chat 入口".to_string(),
            entry_protocol: AIServiceProtocol::OpenaiChat,
            entry_protocols: vec![AIServiceProtocol::OpenaiChat],
            default_model: "service/model".to_string(),
            enabled: true,
            routes: Vec::new(),
            created_at: "1".to_string(),
            updated_at: "2".to_string(),
        };

        assert!(super::profile_client_entry_protocol("codex", &profile)
            .unwrap_err()
            .to_string()
            .contains("openai-responses"));
        assert!(
            super::profile_client_entry_protocol("claude-code", &profile)
                .unwrap_err()
                .to_string()
                .contains("anthropic")
        );
    }

    #[test]
    fn provider_config_format_follows_extension() {
        assert!(matches!(
            super::provider_config_format(Path::new("/tmp/config.json")),
            ProviderConfigFormat::Json
        ));
        assert!(matches!(
            super::provider_config_format(Path::new("/tmp/config.yaml")),
            ProviderConfigFormat::Yaml
        ));
        assert!(matches!(
            super::provider_config_format(Path::new("/tmp/.aider.conf.yml")),
            ProviderConfigFormat::Yaml
        ));
    }
    #[test]
    fn direct_mode_explanation_does_not_claim_an_observed_failure() {
        let warning = super::direct_compatibility_warning("opencode", "managed");
        assert!(warning.contains("直接连接"), "{warning}");
        assert!(warning.contains("格式适配和用量记录"), "{warning}");
        for claim in ["未证明", "风险较高", "400", "empty_content"] {
            assert!(!warning.contains(claim), "{warning}");
        }

        let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
        for target in crate::app::ai_compatibility::DEFAULT_GATEWAY_CLIENT_IDS {
            let client = matrix.client(target).unwrap();
            assert!(client.default_gateway, "{target} must default to gateway");
        }
    }

    #[test]
    fn direct_risk_requires_explicit_acknowledgement() {
        let error = super::require_direct_risk_acknowledgement("codex", "managed", false)
            .expect_err("rich-tool direct must require acknowledgement");
        assert!(error.contains("直连风险未确认"), "{error}");
        assert!(error.contains("直接连接"), "{error}");

        let acknowledged = super::require_direct_risk_acknowledgement("codex", "managed", true)
            .expect("acknowledged direct should pass");
        assert!(!acknowledged.is_empty());

        // 不在能力矩阵里的客户端没有可评估的直连风险，不应被闸门误伤。
        let unknown = super::require_direct_risk_acknowledgement("not-a-client", "managed", false)
            .expect("unknown client should not be gated");
        assert!(unknown.is_empty());
    }

    // ---- 字段级漂移检测（P0） ----

    /// 用户自己新增的键不进比较：只有「我们写过」的字段参与。
    #[test]
    fn drift_ignores_keys_himind_never_wrote() {
        let applied = super::ManagedFields::default()
            .with_segment("env")
            .with_key("env.ANTHROPIC_MODEL", "model-a");
        let current = super::ManagedFields::default()
            .with_segment("env")
            .with_key("env.ANTHROPIC_MODEL", "model-a")
            // 用户在同一个 env 块里加了自己的代理变量。
            .with_key("env.HTTP_PROXY", "http://proxy.local");
        assert_eq!(
            super::compare_managed_fields(&applied, &current),
            super::DriftVerdict::Intact
        );
    }

    #[test]
    fn drift_reports_modified_and_deleted_fields() {
        let applied = super::ManagedFields::default()
            .with_segment("model_providers.himind")
            .with_key("model_provider", "himind")
            .with_key("model", "deepseek-v4");
        let changed = super::ManagedFields::default()
            .with_segment("model_providers.himind")
            .with_key("model_provider", "openai")
            .with_key("model", "deepseek-v4");
        assert_eq!(
            super::compare_managed_fields(&applied, &changed),
            super::DriftVerdict::Drifted(super::DriftKind::FieldsModified)
        );

        let deleted = super::ManagedFields::default()
            .with_segment("model_providers.himind")
            .with_key("model_provider", "himind");
        assert_eq!(
            super::compare_managed_fields(&applied, &deleted),
            super::DriftVerdict::Drifted(super::DriftKind::FieldsModified)
        );
    }

    /// 托管段整体消失是比「字段被改」更强的信号，必须先报段消失。
    #[test]
    fn drift_prefers_missing_segment_over_field_changes() {
        let applied = super::ManagedFields::default()
            .with_segment("model_providers.himind")
            .with_key("model", "deepseek-v4");
        let current = super::ManagedFields::default().with_key("model", "gpt-5");
        assert_eq!(
            super::compare_managed_fields(&applied, &current),
            super::DriftVerdict::Drifted(super::DriftKind::SegmentRemoved)
        );
    }

    #[test]
    fn drift_detail_never_prints_secrets() {
        let applied = super::ManagedFields::default()
            .with_segment("env")
            .with_key("env.ANTHROPIC_AUTH_TOKEN", super::secret_placeholder());
        let current = super::ManagedFields::default()
            .with_segment("env")
            .with_key("env.ANTHROPIC_AUTH_TOKEN", "sk-live-abcdef");
        let detail = super::describe_drift(
            &applied,
            &current,
            super::DriftVerdict::Drifted(super::DriftKind::FieldsModified),
        );
        assert!(!detail.contains("sk-live-abcdef"), "{detail}");
        assert!(detail.contains("env.ANTHROPIC_AUTH_TOKEN"), "{detail}");
        assert!(detail.contains("已变更"), "{detail}");
    }

    /// 未实现 `current_managed_fields` 的适配器不得把客户端标成异常。
    #[test]
    fn drift_is_unknown_without_an_applied_snapshot() {
        let options = crate::Options::from_env();
        let adapter = adapter_for("crush").expect("crush adapter");
        let binding = super::AIProviderImportBinding::default();
        let report = super::managed_field_drift(adapter, &options, &binding);
        assert_eq!(report.verdict, super::DriftVerdict::Unknown);
        assert!(report.detail.is_empty());
    }

    /// 影子函数是 `mark_binding_applied` 的伴生：只在写入成功后采集，
    /// 未实现 `managed_fields` 的适配器保持 `None`（旧行为）。
    #[test]
    fn applied_fields_are_absent_for_adapters_without_managed_fields() {
        let options = crate::Options::from_env();
        let mut binding = super::AIProviderImportBinding::default();
        super::record_applied_fields(&options, "crush", &mut binding);
        assert!(binding.applied_fields.is_none());
    }

    /// Codex 的托管字段清单必须覆盖 `build_codex_config_toml` 写的每一个键，
    /// 否则那些字段被外部改动也检测不到。
    #[test]
    fn codex_managed_fields_cover_every_written_key() {
        use toml_edit::DocumentMut;
        let document: DocumentMut = r#"
model = "himind/deepseek-v4"
model_provider = "himind"
model_catalog_json = "/tmp/himind-models.json"

[model_providers.himind]
name = "HiMind"
base_url = "http://127.0.0.1:18181"
wire_api = "responses"
experimental_bearer_token = "tok"
"#
        .parse()
        .expect("valid toml");
        let fields = super::codex_managed_fields_from_document(&document);
        for key in [
            "model",
            "model_provider",
            "model_catalog_json",
            "model_providers.himind.name",
            "model_providers.himind.base_url",
            "model_providers.himind.wire_api",
            "model_providers.himind.experimental_bearer_token",
        ] {
            assert!(fields.keys.contains_key(key), "missing managed key: {key}");
        }
        assert_eq!(
            fields
                .keys
                .get("model_providers.himind.experimental_bearer_token"),
            Some(&super::secret_placeholder()),
            "token must be recorded as a placeholder, never as the value"
        );
        assert!(fields
            .segments
            .contains(&"model_providers.himind".to_string()));
    }

    /// Claude Code 的托管面只有 env 里那五个键；`env` 之外的设置不受影响。
    #[test]
    fn claude_code_managed_fields_match_the_written_env_keys() {
        let _guard = crate::store::paths::test_env_lock();
        let root = std::env::temp_dir().join(format!(
            "himind-drift-claude-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let settings = root.join("settings.json");
        std::fs::write(
            &settings,
            r#"{
  "env": {
    "ANTHROPIC_BASE_URL": "http://127.0.0.1:18181",
    "ANTHROPIC_AUTH_TOKEN": "local-token",
    "ANTHROPIC_MODEL": "deepseek-v4",
    "ANTHROPIC_CUSTOM_MODEL_OPTION": "deepseek-v4",
    "CLAUDE_CODE_MAX_CONTEXT_TOKENS": "128000",
    "HTTP_PROXY": "http://proxy.local"
  },
  "theme": "dark"
}"#,
        )
        .unwrap();
        let fields = super::read_claude_env_managed_fields(&settings)
            .expect("readable settings")
            .expect("fields present");
        assert!(fields.segments.contains(&"env".to_string()));
        assert_eq!(
            fields.keys.get("env.ANTHROPIC_MODEL").map(String::as_str),
            Some("deepseek-v4")
        );
        // 数字形式的上下文窗口也要能比较。
        assert_eq!(
            fields
                .keys
                .get("env.CLAUDE_CODE_MAX_CONTEXT_TOKENS")
                .map(String::as_str),
            Some("128000")
        );
        assert!(!fields.keys.contains_key("env.HTTP_PROXY"));
        assert_eq!(
            fields.keys.get("env.ANTHROPIC_AUTH_TOKEN"),
            Some(&super::secret_placeholder())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 未确认漂移时同步必须在写入前拒绝，且不改动客户端文件。
    #[test]
    fn sync_rejects_unconfirmed_drift_without_writing() {
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var("HIMIND_AGENT_HOME").ok();
        let previous_codex_home = std::env::var("CODEX_HOME").ok();
        let root = std::env::temp_dir().join(format!(
            "himind-drift-sync-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let codex_home = root.join("codex");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&codex_home).unwrap();
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        std::env::set_var("CODEX_HOME", &codex_home);
        let options = crate::Options::from_env();

        // 代码里的 config.toml 已被外部改成官方供应商。
        let config_file = codex_home.join("config.toml");
        std::fs::write(
            &config_file,
            "model = \"gpt-5\"\nmodel_provider = \"openai\"\n",
        )
        .unwrap();
        let before = std::fs::read_to_string(&config_file).unwrap();

        // 簿记里记着「我们写的是 himind / deepseek-v4」，与磁盘不一致 → 漂移。
        let applied = super::ManagedFields::default()
            .with_segment("model_providers.himind")
            .with_key("model", "deepseek-v4")
            .with_key("model_provider", "himind");
        let mut binding = super::AIProviderImportBinding {
            service: "custom:test".to_string(),
            mode: super::BINDING_MODE_GATEWAY.to_string(),
            applied_revision: "r1".to_string(),
            ..Default::default()
        };
        binding.applied_fields = Some(serde_json::to_value(applied).unwrap());
        let mut bindings = super::AIProviderImportBindings::default();
        bindings.clients.insert("codex".to_string(), binding);
        super::save_import_bindings(&options, &bindings).unwrap();

        let error = super::sync_binding_with_drift_consent(&options, "", "codex", None, false)
            .expect_err("unconfirmed drift must block the sync");
        assert!(
            error.to_string().contains("覆盖外部修改"),
            "error must ask for explicit consent: {error}"
        );
        assert_eq!(
            std::fs::read_to_string(&config_file).unwrap(),
            before,
            "a blocked sync must not touch the client config"
        );

        let _ = std::fs::remove_dir_all(&root);
        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        match previous_codex_home {
            Some(value) => std::env::set_var("CODEX_HOME", value),
            None => std::env::remove_var("CODEX_HOME"),
        }
    }
}
