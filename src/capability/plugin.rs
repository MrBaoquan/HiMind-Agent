use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, LazyLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) mod performance;
pub(crate) mod registry_snapshot;
mod resident;
pub(crate) mod scheduler;
pub(crate) mod storage;
pub(crate) use registry_snapshot::get as registry_snapshot;

static REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const DEFAULT_MAX_PLUGIN_INVOCATIONS: usize = 8;
static MAX_PLUGIN_INVOCATIONS: LazyLock<usize> = LazyLock::new(|| {
    let configured = env::var("HIMIND_AGENT_MAX_PLUGIN_INVOCATIONS").ok();
    parse_plugin_invocation_limit(configured.as_deref())
});
const PLUGIN_TIMEOUT: Duration = Duration::from_secs(30);
/// 单条插件响应的传输上限。
///
/// 这里刻意给得比"业务上想内联多少"更宽：合法能力（例如把产物 base64 内联给插件自己的
/// 预览界面）本来就可能是几 MB。1 MiB 会把这种正常调用判成插件故障，进而阻塞全部依赖者。
/// 默认 16 MiB，部署覆盖仅影响插件进程的响应读取。
const DEFAULT_MAX_PLUGIN_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
// Covers a 64 MiB legacy inline file after Base64 plus envelope overhead.
const HARD_MAX_PLUGIN_RESPONSE_BYTES: usize = 96 * 1024 * 1024;
const MAX_PLUGIN_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_PLUGIN_STDERR_BYTES: usize = 64 * 1024;
const PLUGIN_EXIT_GRACE_PERIOD: Duration = Duration::from_secs(2);

fn parse_plugin_invocation_limit(configured: Option<&str>) -> usize {
    configured
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|limit| *limit > 0)
        .unwrap_or(DEFAULT_MAX_PLUGIN_INVOCATIONS)
}

/// "最近失败"作为降级信号的有效窗口。
///
/// 健康记录是历史事实，不该永久污染依赖者：一次超限响应或一次超时会在几周后仍然让
/// 所有依赖它的技能显示"部分功能不可用"。超过这个窗口的失败只留在插件卡片里供排障，
/// 不再影响技能状态；窗口内再次失败会刷新时间戳。
pub(crate) const PLUGIN_FAILURE_RECENCY_SECONDS: u64 = 24 * 60 * 60;

/// 插件调用的失败分类。
///
/// 关键区别是「这是插件坏了，还是这次调用不行」：只有进程/协议层面的故障才计入插件健康
/// 并可能触发熔断；能力层错误与超出传输上限的响应属于这次调用的问题，返回给调用方即可，
/// 不应让插件的所有依赖者一起不可用。
#[derive(Debug)]
pub(crate) enum PluginInvocationError {
    /// 进程或 JSON-RPC 传输失败：计入插件健康。
    Transport(String),
    /// 插件正常应答但返回 error：不计入插件健康，也不触发熔断。
    Capability { capability: String, message: String },
    /// 单条响应超过传输上限：不计入插件健康，提示该能力改成分页或返回引用。
    ResponseTooLarge {
        plugin: String,
        capability: String,
        observed_bytes: usize,
        limit: usize,
    },
}

impl PluginInvocationError {
    /// 是否应计入插件健康（进而可能熔断）。
    pub(crate) fn records_health(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

impl std::fmt::Display for PluginInvocationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(message) => write!(formatter, "{message}"),
            Self::Capability {
                capability,
                message,
            } => write!(formatter, "plugin capability {capability} failed: {message}"),
            Self::ResponseTooLarge {
                plugin,
                capability,
                observed_bytes,
                limit,
            } => write!(
                formatter,
                "plugin {plugin} 的 {capability} 响应超过单条上限：已读到 {observed_bytes} 字节，上限 {limit} 字节。请分页读取或使用产物引用。"
            ),
        }
    }
}

impl std::error::Error for PluginInvocationError {}

/// 单条插件响应的实际上限，允许用环境变量覆盖以便排障。
fn max_plugin_response_bytes() -> usize {
    let configured = env::var("HIMIND_AGENT_MAX_PLUGIN_RESPONSE_BYTES").ok();
    parse_plugin_response_limit(configured.as_deref())
}

fn parse_plugin_response_limit(configured: Option<&str>) -> usize {
    configured
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MAX_PLUGIN_RESPONSE_BYTES)
        .min(HARD_MAX_PLUGIN_RESPONSE_BYTES)
}
const PLUGIN_FAILURE_THRESHOLD: u32 = 3;

/// 熔断后的冷却窗口。
///
/// 熔断的目的不是永久封禁插件，而是避免连续失败继续拖垮调用方：冷却结束后进入半开
/// 状态，允许下一次调用去验证插件是否已经恢复——成功就清空健康记录，失败则重新计时。
/// 少了这一步，被熔断的插件再也不会被调用，也就永远没有自愈的机会。
const PLUGIN_BREAKER_COOLDOWN: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct PluginHealth {
    #[serde(default)]
    failure_count: u32,
    #[serde(default)]
    last_failure_at: Option<u64>,
    #[serde(default)]
    last_error: Option<String>,
}

/// 熔断是否仍然生效（处于冷却窗口内）。
///
/// 超过冷却窗口的失败只作为排障信息保留在插件卡片里，不再阻止调用：插件的健康记录
/// 是历史事实，但"历史失败"不能变成永久不可用。
fn circuit_is_open(health: &PluginHealth) -> bool {
    if health.failure_count < PLUGIN_FAILURE_THRESHOLD {
        return false;
    }
    match health.last_failure_at {
        Some(at) => unix_now().saturating_sub(at) < PLUGIN_BREAKER_COOLDOWN.as_secs(),
        None => true,
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct PluginCapabilityManifest {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
    #[serde(default = "default_risk_level")]
    pub risk_level: String,
    #[serde(default)]
    pub availability: String,
    #[serde(default = "default_plugin_capability_timeout")]
    pub timeout_seconds: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broker_export: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker_write_scope: Option<BrokerWriteScope>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrokerWriteScope {
    pub capability: String,
    pub input_field: String,
}

pub(crate) const BROKER_EXTERNAL_WRITE_PERMISSION: &str = "network.external.write";

/// 插件声明的一个凭据字段。
///
/// 旧清单使用 `"api_key"` 这样的字符串；新清单使用对象来声明展示名、公开/秘密
/// 属性和输入类型。反序列化同时接受两种写法，序列化统一输出对象，避免 UI 和
/// broker 继续猜测字段语义。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct PluginCredentialField {
    pub key: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_credential_field_type")]
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default = "default_true")]
    pub secret: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub help: String,
}

impl PluginCredentialField {
    pub(crate) fn display_label(&self) -> &str {
        if self.label.trim().is_empty() {
            self.key.as_str()
        } else {
            self.label.as_str()
        }
    }
}

impl<'de> Deserialize<'de> for PluginCredentialField {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::String(key) => {
                let key = key.trim().to_string();
                Ok(Self {
                    label: key.clone(),
                    key,
                    field_type: default_credential_field_type(),
                    secret: true,
                    required: true,
                    placeholder: String::new(),
                    help: String::new(),
                })
            }
            Value::Object(map) => {
                let key = map
                    .get("key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                let field_type = map
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or("password")
                    .to_string();
                Ok(Self {
                    label: map
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                    key,
                    field_type,
                    secret: map.get("secret").and_then(Value::as_bool).unwrap_or(true),
                    required: map
                        .get("required")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    placeholder: map
                        .get("placeholder")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                    help: map
                        .get("help")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                })
            }
            _ => Err(serde::de::Error::custom(
                "credential field must be a string or object",
            )),
        }
    }
}

/// 插件声明凭据的字段及受控导入合同；业务语义由扩展解释。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub(crate) struct PluginCredentialRequest {
    /// 插件内唯一的凭据标识（如 `wechat.app`）。
    pub id: String,
    /// 展示名（如「微信小程序 AppSecret」）。
    #[serde(default)]
    pub label: String,
    /// api_key | oauth | userpass | cookie | file —— 只影响界面提示与字段拆分。
    #[serde(default)]
    pub kind: String,
    /// 多字段凭据的字段描述；旧版字符串字段仍可读取。
    #[serde(default)]
    pub fields: Vec<PluginCredentialField>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub docs_url: String,
    /// Optional plugin capability that checks whether the saved profile is usable.
    #[serde(default)]
    pub verify_capability: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broker_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure_import: Option<crate::app::secure_import::ImportDeclaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_binding: Option<crate::app::extension_binding::BindingDeclaration>,
}

fn default_credential_field_type() -> String {
    "password".to_string()
}

pub(crate) fn credential_declaration_fingerprint(
    credentials: &[PluginCredentialRequest],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(serde_json::to_vec(credentials).unwrap_or_default());
    format!("{:x}", hasher.finalize())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct PluginManifest {
    pub id: String,
    pub name: String,
    #[serde(default = "default_plugin_author")]
    pub author: String,
    #[serde(default)]
    pub description: String,
    /// Optional package-local PNG/WebP path used as the extension brand icon.
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub release_notes: String,
    pub version: String,
    #[serde(default)]
    pub entry: String,
    #[serde(default)]
    pub runtime: String,
    pub storage: storage::StorageLayout,
    #[serde(default)]
    pub min_agent_version: String,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default = "default_plugin_governance")]
    pub governance: String,
    /// Package role. Applications ship their capabilities with the app; only
    /// independently distributed packages are extensions.
    #[serde(default = "default_package_role")]
    pub package_role: String,
    /// 能力命名空间（ADR 0119）：留空时取插件 ID 的可读 slug（`com.himind.work-log` → `work-log`）。
    #[serde(default)]
    pub capability_namespace: String,
    #[serde(default)]
    pub capabilities: Vec<PluginCapabilityManifest>,
    #[serde(default)]
    pub permissions: Vec<String>,
    /// 插件声明的凭据需求（用户自己的账号/密钥）。
    ///
    /// 值以 DPAPI 按当前 Windows 用户加密、按插件隔离；运行时由 Agent 的
    /// per-invocation broker 校验声明、指纹和权限后按需下发。插件不能直接读取存储。
    #[serde(default)]
    pub credentials: Vec<PluginCredentialRequest>,
    #[serde(default)]
    pub plugin_dependencies: Vec<PluginDependencyManifest>,
    /// Registered capabilities this plugin backend may call through the
    /// per-invocation capability broker. Installation dependencies are declared
    /// separately in `plugin_dependencies`.
    #[serde(default)]
    pub capability_dependencies: Vec<String>,
    /// 插件运行期需要的外部工具（ffmpeg / node / yt-dlp 等）。
    ///
    /// 只声明需求，不写下载逻辑：Agent 负责解析、供给与注入。缺声明等于维持旧行为。
    #[serde(default)]
    pub environment: Vec<crate::environment::EnvironmentRequirement>,
    #[serde(default)]
    pub contributes: PluginContributions,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct PluginDependencyManifest {
    pub plugin_id: String,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub min_version: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub(crate) struct PluginContributions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<crate::help::HelpContribution>,
    #[serde(default)]
    pub views: Vec<PluginViewContribution>,
    #[serde(default)]
    pub commands: Vec<PluginCommandContribution>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct PluginViewContribution {
    pub id: String,
    pub title: String,
    /// Compact label for host quick-launch surfaces. Full title remains used
    /// for the plugin window title and accessibility text.
    #[serde(default)]
    pub short_title: String,
    /// Semantic icon key resolved by the host. Unknown keys use app-window.
    #[serde(default = "default_view_icon")]
    pub icon: String,
    /// Whether this view is shown in the Agent quick-tools surface.
    #[serde(default = "default_true")]
    pub quick_access: bool,
    /// Preferred entry when opening this plugin from an application shortcut.
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub order: i32,
    #[serde(default = "default_view_location")]
    pub location: String,
    pub entry: String,
    /// Optional host-rendered live preview contribution for the currently
    /// bound conversation workspace. Operations remain declared capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_preview: Option<PluginConversationPreviewContribution>,
    /// Capabilities from other plugins this view may invoke through the host bridge.
    /// Exact IDs or trailing `.*` namespace patterns; management namespaces are rejected.
    #[serde(default)]
    pub external_capabilities: Vec<String>,
    /// Opt-in to the single-instance native host. Omitted views stay standalone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<PluginViewPresentation>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginConversationPreviewContribution {
    pub title: String,
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_path: Option<PluginPreviewToolPath>,
    pub start_capability: String,
    pub status_capability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_capability: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_capability: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_capability: Option<String>,
    pub project_root_field: String,
}

pub(crate) const CONVERSATION_PREVIEW_SCHEMA: &str = "himind.conversation-preview/v1";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginPreviewToolPath {
    pub field: String,
    pub label: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginViewPresentation {
    pub default: PluginViewMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PluginViewMode {
    Embedded,
    Detached,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct PluginCommandContribution {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginRegistryItem {
    pub id: String,
    pub name: String,
    pub author_name: String,
    pub description: String,
    pub release_notes: String,
    pub version: String,
    pub runtime: String,
    pub min_agent_version: String,
    pub governance: String,
    #[serde(default = "default_package_role")]
    pub package_role: String,
    #[serde(default)]
    pub availability: String,
    #[serde(default)]
    pub source: String,
    pub status: String,
    pub enabled: bool,
    /// 条目语义：plugin（本地能力包）/ connector（特权集成：凭据、本机进程）
    /// / provider（控制面契约适配，本地没有实现）。插件列表只展示前两类。
    #[serde(default = "default_registry_kind")]
    pub kind: String,
    pub path: String,
    pub development: bool,
    pub entry: String,
    pub entry_modified_at: Option<u64>,
    pub entry_size: Option<u64>,
    pub previous_version: Option<String>,
    pub rollback_available: bool,
    /// 本机开发登记（免安装直挂）接管了同名已安装副本时才有的字段，记录被接管的
    /// 已安装版本。界面据此回答"我本来装的是哪个版本、现在跑的又是哪个版本"，
    /// 而不是让一条开发草稿顶掉已安装条目、把版本号和操作入口一起带偏。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides_installed_version: Option<String>,
    pub capabilities: Vec<PluginCapabilityManifest>,
    pub credentials: Vec<PluginCredentialRequest>,
    pub permissions: Vec<String>,
    pub plugin_dependencies: Vec<PluginDependencyManifest>,
    pub capability_dependencies: Vec<String>,
    /// 插件声明的运行期环境需求（只读解析用；不下发安装动作）。
    #[serde(default)]
    pub environment: Vec<crate::environment::EnvironmentRequirement>,
    pub views: Vec<PluginViewContribution>,
    pub commands: Vec<PluginCommandContribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<crate::app::extension_icons::ExtensionIconInfo>,
    pub error: Option<String>,
    pub failure_count: u32,
    pub circuit_open: bool,
    /// 最近一次失败的时间（epoch 秒）。用于判断"最近失败"是否仍在有效窗口内。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_at: Option<u64>,
}

pub(crate) fn plugin_registry_dir() -> PathBuf {
    crate::store::paths::agent_home().join("plugins")
}

fn development_registry_path() -> PathBuf {
    if let Some(path) = env::var_os("HIMIND_PLUGIN_DEVELOPMENT_REGISTRY") {
        return PathBuf::from(path);
    }
    plugin_registry_dir()
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("plugin-development.json")
}

pub(crate) fn register_development_plugin(
    path: &std::path::Path,
) -> Result<String, Box<dyn Error>> {
    register_development_plugin_at(path, &development_registry_path())
}

pub(crate) fn register_development_plugin_at(
    path: &std::path::Path,
    registry_path: &std::path::Path,
) -> Result<String, Box<dyn Error>> {
    register_development_plugin_with_mode_at(path, registry_path, false)
}

/// Register a build candidate as the explicitly active development plugin in
/// the current profile. Unlike legacy manual registration, this bypasses the
/// semver takeover heuristic because the active pointer is an explicit choice.
pub(crate) fn activate_development_plugin(
    path: &std::path::Path,
) -> Result<String, Box<dyn Error>> {
    activate_development_plugin_at(path, &development_registry_path())
}

pub(crate) fn activate_development_plugin_at(
    path: &std::path::Path,
    registry_path: &std::path::Path,
) -> Result<String, Box<dyn Error>> {
    register_development_plugin_with_mode_at(path, registry_path, true)
}

fn register_development_plugin_with_mode_at(
    path: &std::path::Path,
    registry_path: &std::path::Path,
    explicit_active: bool,
) -> Result<String, Box<dyn Error>> {
    let root = path.canonicalize()?;
    let content = fs::read_to_string(root.join("plugin.json"))?;
    let manifest = parse_plugin_manifest(content.trim_start_matches('\u{feff}'))?;
    validate_manifest_contributions(&root, &manifest)?;
    validate_development_entry(&root, &manifest)?;
    // 多个工作区会话可以同时登记各自的开发插件，读改写必须整体串行化，
    // 否则后登记的会话会把先登记的条目整表覆盖掉。
    let _lock = crate::store::atomic_file::lock(registry_path)?;
    let mut entries = development_plugins_at(registry_path);
    entries.retain(|entry| entry.id != manifest.id);
    entries.push(DevelopmentPlugin {
        id: manifest.id.clone(),
        path: root.to_string_lossy().to_string(),
        explicit_active,
    });
    write_development_plugins_at(registry_path, &entries)?;
    // A development registration changes the discoverable capability set, and
    // carrying a previous health record forward would hide the new build.
    clear_plugin_health(
        &registry_path
            .with_file_name("plugin-development-health")
            .join(format!("{}.json", manifest.id)),
    );
    crate::capability::service::invalidate_capability_discovery();
    Ok(manifest.id)
}

pub(crate) fn unregister_development_plugin(plugin_id: &str) -> Result<(), Box<dyn Error>> {
    unregister_development_plugin_at(plugin_id, &development_registry_path())
}

pub(crate) fn unregister_development_plugin_at(
    plugin_id: &str,
    registry_path: &std::path::Path,
) -> Result<(), Box<dyn Error>> {
    let _lock = crate::store::atomic_file::lock(registry_path)?;
    let mut entries = development_plugins_at(registry_path);
    let original_len = entries.len();
    entries.retain(|entry| entry.id != plugin_id);
    let changed = entries.len() != original_len;
    write_development_plugins_at(registry_path, &entries)?;
    if changed {
        crate::capability::service::invalidate_capability_discovery();
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct DevelopmentPlugin {
    id: String,
    path: String,
    #[serde(default)]
    explicit_active: bool,
}

fn development_plugins() -> Vec<DevelopmentPlugin> {
    development_plugins_at(&development_registry_path())
}

/// 版本比较统一走技能解析器里的语义化比较，避免插件侧再写一套规则。
fn compare_plugin_versions(left: &str, right: &str) -> std::cmp::Ordering {
    crate::skill::resolver::compare_versions(left, right)
}

/// 免安装直挂的插件及其源码/产物目录，供分发单元状态展示。
pub(crate) fn development_plugin_entries() -> Vec<(String, PathBuf)> {
    development_plugins()
        .into_iter()
        .map(|entry| (entry.id, PathBuf::from(entry.path)))
        .collect()
}

fn development_plugins_at(path: &std::path::Path) -> Vec<DevelopmentPlugin> {
    fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default()
}

fn write_development_plugins_at(
    path: &std::path::Path,
    entries: &[DevelopmentPlugin],
) -> Result<(), Box<dyn Error>> {
    // 原子替换：并发读永远看到完整内容，也不会因为多个会话共用同一个
    // `.json.tmp` 而互相截断。调用方负责持有注册表锁。
    crate::store::atomic_file::atomic_write(path, &serde_json::to_vec_pretty(entries)?)?;
    Ok(())
}

/// 把本机开发登记合并进已安装清单。
///
/// 两条规则合起来才叫"单一真源"：
/// 1. 已安装副本是"我拥有的能力"，默认它就是这条目的全部事实；
/// 2. 开发登记只有在版本严格更高时才接管条目——它代表运行态真的换成了本机开发版本，
///    此时条目必须留下被接管的已安装版本（`overrides_installed_version`），
///    否则用户会看到"已安装"的版本号突然倒退回一条草稿，或者以为插件被降级了。
///
/// 版本相同或更低的开发登记不产生任何接管：它仍是「扩展开发」里的草稿，
/// 但不参与能力列表，免得旧草稿静默盖住用户真正安装的版本。
fn merge_development_items(
    items: &mut Vec<PluginRegistryItem>,
    development_items: Vec<PluginRegistryItem>,
) {
    merge_development_items_with_mode(
        items,
        development_items
            .into_iter()
            .map(|item| (item, false))
            .collect(),
    );
}

fn merge_development_items_with_mode(
    items: &mut Vec<PluginRegistryItem>,
    development_items: Vec<(PluginRegistryItem, bool)>,
) {
    for (development_item, explicitly_active) in development_items {
        if development_item.status == "failed"
            && items
                .iter()
                .any(|item| item.id == development_item.id && item.status != "failed")
        {
            continue;
        }
        let mut installed_versions = items
            .iter()
            .filter(|item| item.id == development_item.id)
            .map(|item| item.version.clone());
        let Some(installed_version) = installed_versions.next() else {
            // 没有已安装副本：这条开发登记就是该插件在本机的唯一存在形式。
            items.push(development_item);
            continue;
        };
        let installed_version = installed_versions.fold(installed_version, |current, other| {
            if compare_plugin_versions(&other, &current) == std::cmp::Ordering::Greater {
                other
            } else {
                current
            }
        });
        if !explicitly_active
            && compare_plugin_versions(&development_item.version, &installed_version)
                != std::cmp::Ordering::Greater
        {
            continue;
        }
        let Some(index) = items.iter().position(|item| item.id == development_item.id) else {
            // 条目可能在扫描期间被移除；把这次开发登记视为独立条目，
            // 不让一个目录竞争把 Agent 线程打崩。
            items.push(development_item);
            continue;
        };
        let mut taken_over = development_item;
        taken_over.overrides_installed_version = Some(installed_version);
        items[index] = taken_over;
    }
}

/// 插件能力命名空间（提示/文案用）：优先清单声明，否则取插件 ID 的最后一段 slug。
pub(crate) fn plugin_capability_namespace(manifest: &PluginManifest) -> String {
    declared_plugin_namespace(manifest)
        .map(str::to_string)
        .unwrap_or_else(|| plugin_slug(manifest))
}

/// 清单显式声明的命名空间（`plugin.json#/capability_namespace`）；未声明时为 `None`。
fn declared_plugin_namespace(manifest: &PluginManifest) -> Option<&str> {
    let declared = manifest.capability_namespace.trim().trim_end_matches('.');
    (!declared.is_empty()).then_some(declared)
}

/// 插件 ID 最后一段 slug（`com.himind.work-log` → `work-log`）。
fn plugin_slug(manifest: &PluginManifest) -> String {
    manifest
        .id
        .rsplit('.')
        .next()
        .unwrap_or(manifest.id.as_str())
        .trim()
        .to_string()
}

/// ADR 0119 插件门禁：能力 ID 必须结构合规，并落在插件可用的命名边界内。
///
/// 边界判定：
/// - 清单显式声明 `capability_namespace` 时，能力 ID 必须以该命名空间开头
///   （多段前缀如 `wechat.miniprogram` 同样按整段前缀匹配）；
/// - 未声明时，首段允许是 ADR 0119 领域注册表内的域（例如 `extension.*`
///   这类内核共享域），或插件 ID 的最后一段 slug（例如 `com.himind.work-log`
///   → `work-log`）。共享同一命名空间的插件（如 work-log 与 work-log-collector）
///   应显式声明 `capability_namespace`，不依赖 slug 推导。
///
/// 返回可读问题列表；为空表示通过。规则事实源与内核共用
/// `contracts/capability-naming-rules.json`。
pub(crate) fn plugin_capability_naming_issues(manifest: &PluginManifest) -> Vec<String> {
    let declared = declared_plugin_namespace(manifest);
    let slug = plugin_slug(manifest);
    let domains = crate::capability::service::capability_naming_domains();
    let mut issues = Vec::new();
    if let Some(namespace) = declared {
        if !is_valid_namespace(namespace) {
            issues.push(format!(
                "capability_namespace `{namespace}` 必须小写、以 `.` 分层、词内用 `-`"
            ));
        }
    }
    for capability in &manifest.capabilities {
        let id = capability.id.trim();
        for rule in crate::capability::service::capability_id_structure_violations(id) {
            issues.push(format!("{id}: {rule}"));
        }
        let first = id.split('.').next().unwrap_or(id);
        match declared {
            Some(namespace) => {
                if id != namespace && !id.starts_with(&format!("{namespace}.")) {
                    issues.push(format!(
                        "{id}: 能力 ID 必须以清单声明的 capability_namespace `{namespace}` 开头"
                    ));
                }
            }
            None => {
                let in_registry = domains.iter().any(|domain| *domain == first);
                if !in_registry && first != slug {
                    issues.push(format!(
                        "{id}: 首段必须是 ADR 0119 领域注册表内的域，或插件命名空间 `{slug}`"
                    ));
                }
            }
        }
    }
    issues.sort();
    issues.dedup();
    issues
}

fn is_valid_namespace(namespace: &str) -> bool {
    !namespace.is_empty()
        && namespace.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_lowercase())
                && !segment.ends_with('-')
                && segment
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        })
}

/// 已安装且启用的插件占用的能力 ID → 归属描述。
///
/// 创作期冲突预检用它回答「这个 ID 是不是已经被别的插件占了」。`exclude_plugin_id`
/// 排除候选插件自身：候选在测试前后可能已经在开发登记里，不能自己和自己冲突。
pub(crate) fn installed_capability_owners(
    exclude_plugin_id: &str,
) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let mut owners = BTreeMap::new();
    for plugin in scan_plugins()?.into_iter().filter(|item| item.enabled) {
        if plugin.id == exclude_plugin_id {
            continue;
        }
        for capability in &plugin.capabilities {
            let id = capability.id.trim();
            if id.is_empty() {
                continue;
            }
            owners
                .entry(id.to_string())
                .or_insert_with(|| format!("插件 {}", plugin.id));
        }
    }
    Ok(owners)
}

/// 候选清单的能力 ID 冲突（ADR 0119）：
///
/// 1. 同一份清单里声明了两条同名能力（先到者保留）；
/// 2. 与 `occupied` 中已有归属的 ID 重名（内核内置能力或其它插件）。
///
/// 重名不是命名风格问题：内核按「先到者胜」注册，后到的会变成幽灵能力——
/// 装了却调不到。所以必须在创作期拦下。
///
/// 返回可读问题列表；为空表示通过。
pub(crate) fn plugin_capability_conflict_issues(
    manifest: &PluginManifest,
    occupied: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut issues = Vec::new();
    let mut seen = BTreeMap::<String, usize>::new();
    for (index, capability) in manifest.capabilities.iter().enumerate() {
        let id = capability.id.trim();
        if id.is_empty() {
            continue;
        }
        if let Some(first_index) = seen.insert(id.to_string(), index) {
            issues.push(format!(
                "{id}: 同一插件内重复声明（第 {} 条与第 {} 条）",
                first_index + 1,
                index + 1
            ));
            continue;
        }
        if let Some(owner) = occupied.get(id) {
            issues.push(format!("{id}: 已被 {owner} 占用，请更换能力 ID"));
        }
    }
    issues.sort();
    issues.dedup();
    issues
}

/// 安装前冲突预检：候选清单的能力 ID 是否已被内核内置能力或其它已启用插件占用。
///
/// `manifest.id` 是候选插件自身：升级时它旧版本占的能力不算冲突，所以要排除掉自己。
/// 内置能力集合取自内核的 builtin 分支（只建 builtin，不触发下游 MCP 与业务目录发现）。
///
/// 返回可读问题列表；为空表示可以安装。
pub(crate) fn plugin_install_conflict_issues(
    manifest: &PluginManifest,
) -> Result<Vec<String>, Box<dyn Error>> {
    let mut occupied = installed_capability_owners(&manifest.id)?;
    let gateway = crate::capability::service::CapabilityGateway::new(
        crate::Options::from_env(),
        std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::types::LocalWorkerStatus::default(),
        )),
    );
    for id in gateway.builtin_capability_ids()? {
        occupied
            .entry(id)
            .or_insert_with(|| "内核内置能力".to_string());
    }
    Ok(plugin_capability_conflict_issues(manifest, &occupied))
}

/// 记录插件的能力 ID 冲突。
///
/// 冲突是结构性问题而不是调用失败：只写 `last_error` 让 `plugin.list` 能曝光，
/// 不累加失败计数、不触发熔断——插件的其余能力仍然可用，用户也能看到原因。
/// 注册表每几秒重建一次，所以只在内容真正变化时落盘。
pub(crate) fn record_capability_conflict(plugin: &PluginRegistryItem, detail: &str) {
    let root = plugin_health_root(
        std::path::Path::new(&plugin.path),
        plugin.development,
        &plugin.id,
    );
    let mut health = read_plugin_health(&root);
    let message: String = detail.chars().take(2048).collect();
    if health.last_error.as_deref() == Some(message.as_str()) {
        return;
    }
    health.last_error = Some(message);
    let _ = write_plugin_health(&root, &health);
}

pub(crate) fn scan_plugins() -> Result<Vec<PluginRegistryItem>, Box<dyn Error>> {
    Ok(registry_snapshot()?.items.clone())
}

fn scan_plugins_uncached() -> Result<Vec<PluginRegistryItem>, Box<dyn Error>> {
    let mut trace = performance::Trace::new("plugin.registry.scan", "", "");
    let mut items = builtin_plugin_items();
    let builtin_ids: std::collections::HashSet<String> =
        items.iter().map(|item| item.id.clone()).collect();
    let root = plugin_registry_dir();
    if root.exists() {
        for entry in fs::read_dir(&root)?.flatten() {
            let path = entry.path();
            if !is_plugin_install_directory(&path) {
                continue;
            }
            items.push(read_plugin_item(path, false));
        }
    }
    // 开发登记（免安装直挂）是"我正在开发的那份制品"，不是"我拥有的能力"。
    // 它一旦无条件覆盖同名已安装副本，界面就会出现"已安装"却挂着更低版本号，
    // 运行态也会静默跑起旧草稿（例如 v0.3.11 盖住已安装的 v0.3.13）。
    // 只有开发版本严格更高时才接管，否则已安装副本是唯一真源。
    let development_items = development_plugins()
        .into_iter()
        .map(|entry| (PathBuf::from(entry.path), entry.explicit_active))
        // 目录已被删除或移动时登记已失效，直接跳过，不要用一条读不出来的记录
        // 去顶掉用户真正安装在 plugins/ 下的副本。
        .filter(|(path, _)| path.is_dir())
        .map(|(path, explicit_active)| (read_plugin_item(path, true), explicit_active))
        // 内置身份不允许被开发副本覆盖：同一 ID 只能对应一个插件。
        .filter(|(item, _)| !builtin_ids.contains(&item.id))
        .collect();
    merge_development_items_with_mode(&mut items, development_items);
    trace.mark("read_packages");
    // 同一 ID 只对应一个插件：内置条目是唯一身份，外部同 ID 副本一律忽略。
    // 不能反过来让外置覆盖内置，否则同一个 ID 会同时存在两个实现，能力归属、
    // 升级和卸载语义都会变得不可判定。这里独立成函数，便于用单测锁住优先级。
    // This collector is retired by its source. Keep the install and report
    // data intact, without offering a second work-log provider.
    items.retain(|item| item.id != "com.himind.work-log-collector");
    let mut items = dedupe_plugins_by_id(items);
    items.sort_by(|a, b| a.id.cmp(&b.id));
    // 来源/工作区门禁必须先于依赖解析生效，否则依赖被停用插件的插件仍会被注册。
    apply_disabled_source_gate(&mut items);
    trace.mark("source_gate");
    for (plugin_id, issue) in plugin_dependency_cycle_issues(&items) {
        if let Some(item) = items
            .iter_mut()
            .find(|candidate| candidate.id == plugin_id && candidate.error.is_none())
        {
            item.status = "blocked".to_string();
            item.enabled = false;
            item.error = Some(issue);
        }
    }
    // Resolve plugin dependencies after all sources have been discovered. A
    // plugin with an unsatisfied required dependency remains visible for
    // diagnostics, but is blocked from the Capability Registry and MCP.
    loop {
        let snapshot = items.clone();
        let mut changed = false;
        for item in &mut items {
            let issues = plugin_dependency_issues(item, &snapshot);
            if !issues.is_empty() && item.error.is_none() {
                item.status = "blocked".to_string();
                item.enabled = false;
                item.error = Some(issues.join("; "));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    trace.value("plugins", items.len());
    trace.mark("dependencies");
    trace.outcome("ok");
    Ok(items)
}

fn dedupe_plugins_by_id(items: Vec<PluginRegistryItem>) -> Vec<PluginRegistryItem> {
    let mut deduped: Vec<PluginRegistryItem> = Vec::with_capacity(items.len());
    let mut index_by_id: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for item in items {
        match index_by_id.get(&item.id).copied() {
            Some(index) => {
                // 内置条目无论扫描顺序如何都必须胜出；非内置副本之间保持
                // 「后写入者生效」，用于已安装/开发版本的正常替换。
                if item.source == "builtin"
                    || (deduped[index].source != "builtin"
                        && (item.status != "failed" || deduped[index].status == "failed"))
                {
                    deduped[index] = item;
                }
            }
            None => {
                index_by_id.insert(item.id.clone(), deduped.len());
                deduped.push(item);
            }
        }
    }
    deduped
}

fn plugin_source_id(source: &str) -> Option<&str> {
    let (kind, id) = source.trim().split_once(':')?;
    if !matches!(kind, "local" | "github") {
        return None;
    }
    let id = id.trim();
    (!id.is_empty()).then_some(id)
}

/// 来源/工作区停用是能力门禁：先让插件注册表返回 enabled=false，
/// 后续能力发现、MCP 暴露和直接调用才会统一阻断。
fn apply_disabled_source_gate(items: &mut [PluginRegistryItem]) {
    let Ok(source_settings) = crate::app::extension_source::settings() else {
        return;
    };
    let disabled_sources = source_settings
        .sources
        .iter()
        .filter(|source| !source.enabled)
        .map(|source| source.id.clone())
        .collect::<HashSet<_>>();
    if disabled_sources.is_empty() {
        return;
    }

    // 开发插件本身没有 policy.json，需用草稿登记的 workspace_path 反查来源。
    let development_sources = crate::plugin_authoring::list()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|draft| {
            let source_id = draft.workspace_path.as_deref().and_then(|workspace| {
                crate::app::extension_source::source_id_for_workspace(
                    workspace,
                    &source_settings.sources,
                )
            })?;
            Some((draft.manifest.id, source_id))
        })
        .collect::<HashMap<_, _>>();

    for item in items {
        let source_id = plugin_source_id(&item.source)
            .map(str::to_string)
            .or_else(|| {
                if item.development {
                    development_sources.get(&item.id).cloned()
                } else {
                    None
                }
            });
        if source_id
            .as_deref()
            .is_some_and(|source_id| disabled_sources.contains(source_id))
        {
            item.enabled = false;
            if item.status == "installed" {
                item.status = "disabled".to_string();
            }
        }
    }
}

fn plugin_dependency_cycle_issues(installed: &[PluginRegistryItem]) -> HashMap<String, String> {
    fn visit(
        plugin_id: &str,
        installed: &[PluginRegistryItem],
        index: &HashMap<String, usize>,
        visited: &mut HashSet<String>,
        active: &mut HashMap<String, usize>,
        stack: &mut Vec<String>,
        issues: &mut HashMap<String, String>,
    ) {
        if let Some(start) = active.get(plugin_id).copied() {
            let mut cycle = stack[start..].to_vec();
            cycle.push(plugin_id.to_string());
            let message = format!("插件依赖存在循环: {}", cycle.join(" -> "));
            for member in &stack[start..] {
                issues
                    .entry(member.clone())
                    .or_insert_with(|| message.clone());
            }
            return;
        }
        if visited.contains(plugin_id) {
            return;
        }
        let Some(item) = index
            .get(plugin_id)
            .and_then(|position| installed.get(*position))
        else {
            return;
        };
        active.insert(plugin_id.to_string(), stack.len());
        stack.push(plugin_id.to_string());
        for dependency in item
            .plugin_dependencies
            .iter()
            .filter(|dependency| dependency.required)
        {
            if index.contains_key(&dependency.plugin_id) {
                visit(
                    &dependency.plugin_id,
                    installed,
                    index,
                    visited,
                    active,
                    stack,
                    issues,
                );
            }
        }
        stack.pop();
        active.remove(plugin_id);
        visited.insert(plugin_id.to_string());
    }

    let index = installed
        .iter()
        .enumerate()
        .map(|(position, item)| (item.id.clone(), position))
        .collect::<HashMap<_, _>>();
    let mut visited = HashSet::new();
    let mut active = HashMap::new();
    let mut stack = Vec::new();
    let mut issues = HashMap::new();
    for item in installed {
        visit(
            &item.id,
            installed,
            &index,
            &mut visited,
            &mut active,
            &mut stack,
            &mut issues,
        );
    }
    issues
}

/// Returns required dependency failures for an installed plugin. Optional
/// dependencies are intentionally omitted: their absence must not prevent a
/// plugin from being used, but can be surfaced by management UIs later.
pub(crate) fn plugin_dependency_issues(
    plugin: &PluginRegistryItem,
    installed: &[PluginRegistryItem],
) -> Vec<String> {
    plugin
        .plugin_dependencies
        .iter()
        .filter(|dependency| dependency.required)
        .filter_map(|dependency| {
            let Some(provider) = installed
                .iter()
                .find(|item| item.id == dependency.plugin_id)
            else {
                return Some(format!("缺少必需插件 {}", dependency.plugin_id));
            };
            // 只有真的不可用（被停用或已熔断）才阻断依赖者。仅仅"最近一次调用失败"
            // 不算不可用——否则一次超时/一次超限响应就会永久阻断所有依赖它的插件，
            // 而且被阻断后它再也不会被调用，无法自愈。
            if !provider.enabled {
                return Some(format!(
                    "必需插件 {} {}",
                    dependency.plugin_id,
                    if provider.circuit_open {
                        "连续失败已熔断"
                    } else {
                        "当前已停用"
                    }
                ));
            }
            if !dependency.min_version.trim().is_empty()
                && crate::skill::resolver::compare_versions(
                    &provider.version,
                    &dependency.min_version,
                ) == std::cmp::Ordering::Less
            {
                return Some(format!(
                    "插件 {} 版本低于 {}",
                    dependency.plugin_id, dependency.min_version
                ));
            }
            None
        })
        .collect()
}

/// Resolves dependencies for a manifest before it is installed as a
/// development candidate. This keeps candidate tests aligned with the same
/// runtime gate used by the live registry.
pub(crate) fn plugin_manifest_dependency_issues(manifest: &PluginManifest) -> Vec<String> {
    match scan_plugins() {
        Ok(installed) => {
            let candidate = PluginRegistryItem {
                id: manifest.id.clone(),
                name: manifest.name.clone(),
                author_name: manifest.author.clone(),
                description: manifest.description.clone(),
                release_notes: manifest.release_notes.clone(),
                version: manifest.version.clone(),
                runtime: manifest.runtime.clone(),
                min_agent_version: manifest.min_agent_version.clone(),
                governance: manifest.governance.clone(),
                package_role: manifest.package_role.clone(),
                availability: "local".to_string(),
                source: "candidate".to_string(),
                status: "installed".to_string(),
                kind: "plugin".to_string(),
                enabled: true,
                path: String::new(),
                development: true,
                entry: manifest.entry.clone(),
                entry_modified_at: None,
                entry_size: None,
                previous_version: None,
                rollback_available: false,
                overrides_installed_version: None,
                icon: None,
                capabilities: manifest.capabilities.clone(),
                credentials: manifest.credentials.clone(),
                permissions: manifest.permissions.clone(),
                plugin_dependencies: manifest.plugin_dependencies.clone(),
                capability_dependencies: manifest.capability_dependencies.clone(),
                environment: manifest.environment.clone(),
                views: manifest.contributes.views.clone(),
                commands: manifest.contributes.commands.clone(),
                error: None,
                failure_count: 0,
                circuit_open: false,
                last_failure_at: None,
            };
            plugin_dependency_issues(&candidate, &installed)
        }
        Err(error) => vec![format!("读取插件依赖失败: {error}")],
    }
}

fn is_plugin_install_directory(path: &std::path::Path) -> bool {
    path.is_dir()
        && (path.join("plugin.json").is_file()
            || path.join("current").join("plugin.json").is_file())
}

/// 当前生效的那条插件是否就是内置条目（没有外置/开发副本覆盖）。
///
/// 卸载/停用守卫必须用这个判据，而不是"ID 是否出现在内置清单里"：
/// 同一个 ID 可能既有内置兜底、又有用户安装的外置插件，后者应当可以卸载。
pub(crate) fn effective_plugin_is_builtin(plugin_id: &str) -> bool {
    scan_plugins()
        .ok()
        .and_then(|items| items.into_iter().find(|item| item.id == plugin_id))
        .is_some_and(|item| item.source == "builtin")
}

/// 按 ID 取内置条目。仅看内核清单，不触发磁盘扫描；依赖判定和本地状态
/// 都通过它把内置插件视为已安装。
pub(crate) fn builtin_plugin_entry(plugin_id: &str) -> Option<PluginRegistryItem> {
    builtin_plugin_items()
        .into_iter()
        .find(|item| item.id == plugin_id)
}

fn builtin_plugin_items() -> Vec<PluginRegistryItem> {
    vec![
        builtin_plugin(
            "com.himind.workbench.dashboard",
            "AI 工作台",
            crate::VERSION,
            "内置控制面 provider：承载工作台连接、授权、任务、同步和远端审批生命周期。",
            &[
                "workbench.context.resolve",
                "workbench.project.context.get",
                "workbench.exhibit.context.get",
                "workbench.work.summary.get",
                "workbench.knowledge.search",
            ],
            &["dashboard.business.read", "dashboard.knowledge.search", "oauth.delegated_user"],
        ),
        // 扩展开发工具以「内置插件」形态存在：注册表里可见（来源 builtin → UI 显示
        // 「系统内置」）、不可卸载；能力由内核实现。同一 ID 的外部副本不加载、
        // 不允许安装，避免同一个插件出现两个实现。
        builtin_plugin(
            "com.himind.extension-development-tools",
            "扩展开发工具",
            crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
            "随 Agent 发布的内置开发工具：新建骨架、校验、构建与打包，不连接工作台也可用。",
            &crate::extension_toolchain::BUILTIN_CAPABILITIES,
            &[],
        ),
        builtin_plugin(
            "com.himind.software-distribution",
            "软件分发工具",
            crate::distribution_native::SOFTWARE_DISTRIBUTION_PLUGIN_VERSION,
            "随 Agent 发布的软件分发内核：项目/制品检查与渠道版本解析；发布由 Agent 的 distribution.release.publish 提供。",
            &[
                "distribution.project.inspect",
                "distribution.artifact.inspect",
                "distribution.channel.resolve",
                "distribution.release.resolve",
            ],
            &[],
        ),
        builtin_plugin(
            "com.himind.builtin.svn",
            "SVN 个人账号与工作区",
            crate::VERSION,
            "管理当前用户自己的 SVN 凭据和本机展项工作区。",
            &[
                "svn.connection.list",
                "svn.connection.test",
                "svn.exhibit.workspace.checkout",
                "svn.exhibit.workspace.status",
                "workspace.exhibit.migration.scan",
                "svn.exhibit.workspace.update",
                "workspace.exhibit.open",
                "workspace.exhibit.repository.import",
            ],
            &["secret.svn.broker", "network.svn", "process.tortoisesvn"],
        ),
        builtin_plugin(
            "com.himind.builtin.inner-admin",
            "内网交付与上传",
            crate::VERSION,
            "内网工程同步、代码预处理、分片上传和占位说明交付模块。",
            &["network.inner-admin.login.status"],
            &[
                "secret.inner_admin.broker",
                "network.internal",
                "artifact.read",
            ],
        ),
        builtin_plugin(
            "com.himind.dashboard-business",
            "项目业务助手",
            crate::VERSION,
            "以当前用户身份读取 Dashboard 项目、展项、需求、IP 和我的工作聚合事实。",
            &[
                "workbench.context.resolve",
                "workbench.project.context.get",
                "workbench.exhibit.context.get",
                "workbench.work.summary.get",
            ],
            &["dashboard.business.read", "oauth.delegated_user"],
        ),
        builtin_plugin(
            "com.himind.knowledge",
            "知识检索",
            crate::VERSION,
            "以当前用户身份检索获准向外部 AI 工具开放的 Dashboard 知识空间。",
            &["workbench.knowledge.search"],
            &["dashboard.knowledge.search", "oauth.delegated_user"],
        ),
        builtin_plugin(
            "com.himind.session-history", "会话历史服务", "1.1.0",
            "向工作区、工作日志和工作流提供跨客户端会话与活动的只读投影。",
            &["workspace.session.sources", "workspace.session.list", "workspace.session.messages", "workspace.session.activity", "workspace.session.source.get", "workspace.session.source.configure"],
            &[],
        ),
        builtin_plugin(
            "com.himind.asset-packs", "素材包基础服务", crate::asset_pack::VERSION,
            "统一发现、校验和管理版本化资源；由消费工具解释模板和执行渲染。",
            &["asset.pack.list", "asset.pack.search", "asset.pack.describe", "asset.pack.versions", "asset.pack.read", "asset.pack.resolve", "asset.pack.validate", "asset.pack.candidate.test", "asset.pack.package", "asset.pack.install", "asset.pack.uninstall", "asset.pack.catalog.list", "asset.pack.catalog.install"], &[],
        ),
        // 工作区登记表：共享项目身份落在 Agent 的 data/，不是任何单个拓展的私有目录。
        // 能力全部由内核实现，与扩展开发工具同一形态。
        builtin_plugin(
            "com.himind.workspace-registry",
            "工作区登记工具",
            crate::workspace_registry::CAPABILITY_VERSION,
            "登记本机路径属于哪个项目，维护父子与聚合关系、别名和工程上下文，供 AI 在对话中解析工作区。",
            &[
                "workspace.registry.resolve",
                "workspace.registry.context.get",
                "workspace.registry.project.list",
                "workspace.registry.project.upsert",
                "workspace.registry.project.delete",
                "workspace.registry.path.bind",
                "workspace.registry.candidate.list",
                "workspace.registry.candidate.accept",
                "workspace.registry.candidate.dismiss",
                "workspace.registry.validate",
            ],
            &[],
        ),
    ]
}

fn builtin_credential_requests(id: &str) -> Vec<PluginCredentialRequest> {
    match id {
        "com.himind.builtin.svn" => vec![PluginCredentialRequest {
            id: "svn.account".to_string(),
            label: "SVN 账号".to_string(),
            kind: "userpass".to_string(),
            fields: vec![
                PluginCredentialField {
                    key: "base_url".to_string(),
                    label: "仓库地址".to_string(),
                    field_type: "url".to_string(),
                    secret: false,
                    required: true,
                    placeholder: "https://svn.example.com/repo".to_string(),
                    help: String::new(),
                },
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
            description: "用于访问当前账号有权限的 SVN 项目仓库。".to_string(),
            docs_url: String::new(),
            verify_capability: "svn.connection.test".to_string(),
            broker_capabilities: Vec::new(),
            secure_import: None,
            workspace_binding: None,
        }],
        "com.himind.builtin.inner-admin" => vec![PluginCredentialRequest {
            id: "inner-admin.account".to_string(),
            label: "内网平台账号".to_string(),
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
            description: "用于内网工程同步、代码上传和展项信息读取。".to_string(),
            docs_url: String::new(),
            verify_capability: "network.inner-admin.login.status".to_string(),
            broker_capabilities: Vec::new(),
            secure_import: None,
            workspace_binding: None,
        }],
        _ => Vec::new(),
    }
}

fn builtin_plugin(
    id: &str,
    name: &str,
    version: &str,
    description: &str,
    capability_ids: &[&str],
    permissions: &[&str],
) -> PluginRegistryItem {
    let availability = if matches!(
        id,
        "com.himind.workbench.dashboard" | "com.himind.dashboard-business" | "com.himind.knowledge"
    ) {
        "control_plane"
    } else {
        "local"
    };
    let kind = if matches!(
        id,
        "com.himind.builtin.svn" | "com.himind.builtin.inner-admin"
    ) {
        "connector"
    } else if matches!(
        id,
        "com.himind.workbench.dashboard" | "com.himind.dashboard-business" | "com.himind.knowledge"
    ) {
        "provider"
    } else {
        "plugin"
    };
    PluginRegistryItem {
        id: id.to_string(),
        name: name.to_string(),
        kind: kind.to_string(),
        author_name: "马宝全".to_string(),
        description: description.to_string(),
        release_notes: description.to_string(),
        version: version.to_string(),
        runtime: "builtin".to_string(),
        min_agent_version: crate::VERSION.to_string(),
        governance: "required".to_string(),
        package_role: "application".to_string(),
        availability: availability.to_string(),
        source: "builtin".to_string(),
        status: "installed".to_string(),
        enabled: true,
        path: String::new(),
        development: false,
        entry: String::new(),
        entry_modified_at: None,
        entry_size: None,
        previous_version: None,
        rollback_available: false,
        overrides_installed_version: None,
        icon: None,
        capabilities: capability_ids
            .iter()
            .map(|id| PluginCapabilityManifest {
                id: (*id).to_string(),
                description: description.to_string(),
                input_schema: Value::Null,
                risk_level: "builtin_policy".to_string(),
                availability: "local".to_string(),
                timeout_seconds: default_plugin_capability_timeout(),
                broker_export: false,
                broker_write_scope: None,
            })
            .collect(),
        credentials: builtin_credential_requests(id),
        permissions: permissions
            .iter()
            .map(|value| (*value).to_string())
            .collect(),
        plugin_dependencies: Vec::new(),
        capability_dependencies: Vec::new(),
        environment: Vec::new(),
        views: Vec::new(),
        commands: Vec::new(),
        error: None,
        failure_count: 0,
        circuit_open: false,
        last_failure_at: None,
    }
}

pub(crate) fn find_plugin(plugin_id: &str) -> Result<Option<PluginRegistryItem>, Box<dyn Error>> {
    Ok(registry_snapshot()?.plugin(plugin_id).cloned())
}

pub(crate) fn plugin_view_entry(
    plugin_id: &str,
    view_id: &str,
) -> Result<Option<(PluginRegistryItem, PluginViewContribution, PathBuf)>, Box<dyn Error>> {
    let Some(plugin) = find_plugin(plugin_id)? else {
        return Ok(None);
    };
    if !plugin.enabled {
        return Err(format!(
            "plugin is unavailable: {}: {}",
            plugin.id,
            plugin.error.as_deref().unwrap_or("disabled")
        )
        .into());
    }
    let Some(view) = plugin.views.iter().find(|view| view.id == view_id).cloned() else {
        return Ok(None);
    };
    let root = plugin_execution_dir(&plugin).canonicalize()?;
    let entry = relative_plugin_resource(&root, &view.entry)?;
    if entry.extension().and_then(|value| value.to_str()) != Some("html") {
        return Err(format!("plugin view entry must be an HTML file: {}", view.entry).into());
    }
    Ok(Some((plugin, view, entry)))
}

/// Host-owned SDK assets do not grant capabilities; invocation still checks the view manifest.
pub(crate) fn embedded_plugin_sdk_resource(
    url: &url::Url,
) -> Result<Option<&'static [u8]>, Box<dyn Error>> {
    if !is_plugin_ui_origin(url) {
        return Err("invalid plugin UI resource origin".into());
    }
    let segments = url
        .path_segments()
        .ok_or("missing plugin UI path")?
        .collect::<Vec<_>>();
    if segments.len() != 5
        || segments[2] != "_himind"
        || !matches!(segments[3], "ai-v1" | "conversation-v1")
    {
        return Ok(None);
    }
    if plugin_view_entry(segments[0], segments[1])?.is_none() {
        return Err("plugin UI view is unavailable".into());
    }
    match (segments[3], segments[4]) {
        ("ai-v1", "client.mjs") => Ok(Some(include_bytes!(
            "../../integrations/plugin-ai/client.mjs"
        ))),
        ("ai-v1", "service-selector.mjs") => Ok(Some(include_bytes!(
            "../../integrations/plugin-ai/service-selector.mjs"
        ))),
        ("conversation-v1", "panel.mjs") => Ok(Some(include_bytes!(
            "../../integrations/plugin-conversation/panel.mjs"
        ))),
        _ => Err("unknown plugin SDK resource".into()),
    }
}

pub(crate) fn resolve_plugin_ui_resource(
    url: &url::Url,
) -> Result<(PathBuf, &'static str), Box<dyn Error>> {
    if !is_plugin_ui_origin(url) {
        return Err("invalid plugin UI resource origin".into());
    }
    let segments: Vec<&str> = url
        .path_segments()
        .ok_or("plugin UI resource path is missing")?
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() < 3 {
        return Err("plugin UI resource path is incomplete".into());
    }
    let plugin_id = segments[0];
    let view_id = segments[1];
    let relative = segments[2..].join("/");
    let Some((plugin, _view, _entry)) = plugin_view_entry(plugin_id, view_id)? else {
        return Err("plugin UI view is unavailable".into());
    };
    let root = plugin_execution_dir(&plugin).canonicalize()?;
    let resource = relative_plugin_resource(&root, &relative)?;
    let content_type = match resource.extension().and_then(|value| value.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    };
    Ok((resource, content_type))
}

pub(crate) fn is_plugin_ui_origin(url: &url::Url) -> bool {
    (url.scheme() == "plugin-ui" && url.host_str() == Some("localhost"))
        || (matches!(url.scheme(), "http" | "https")
            && url.host_str() == Some("plugin-ui.localhost"))
}

pub(crate) fn is_plugin_ui_navigation(url: &url::Url) -> bool {
    url.as_str() == "about:blank" || is_plugin_ui_origin(url)
}

fn read_plugin_item(path: PathBuf, development: bool) -> PluginRegistryItem {
    let manifest_path = path.join("current").join("plugin.json");
    let fallback_manifest_path = path.join("plugin.json");
    let manifest_path = if manifest_path.exists() {
        manifest_path
    } else {
        fallback_manifest_path
    };
    let default_id = path
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let content = fs::read_to_string(&manifest_path);
    let manifest = content
        .as_ref()
        .map_err(|error| error.to_string())
        .and_then(|content| parse_plugin_manifest(content).map_err(|error| error.to_string()));
    // Diagnostic identity only. A stale package must never contribute capabilities.
    let default_id = if manifest.is_err() {
        content
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| {
                v["id"]
                    .as_str()
                    .filter(|id| storage::valid_id(id))
                    .map(str::to_owned)
            })
            .unwrap_or(default_id)
    } else {
        default_id
    };

    match manifest {
        Ok(manifest) => {
            let validation = validate_manifest_contributions(&path, &manifest);
            let entry_metadata = development_entry_metadata(&path, &manifest.entry);
            let governance = fs::read_to_string(path.join("current").join("policy.json"))
                .ok()
                .and_then(|content| serde_json::from_str::<Value>(&content).ok())
                .and_then(|value| {
                    value
                        .get("governance")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| manifest.governance.clone());
            let disabled = path.join("disabled").exists();
            let health_root = plugin_health_root(&path, development, &manifest.id);
            let health = read_plugin_health(&health_root);
            let circuit_open = circuit_is_open(&health);
            let source = fs::read_to_string(path.join("current").join("policy.json"))
                .ok()
                .and_then(|content| serde_json::from_str::<Value>(&content).ok())
                .and_then(|value| {
                    value
                        .get("source")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| {
                    if development {
                        "development".to_string()
                    } else {
                        "local".to_string()
                    }
                });
            let availability = manifest_availability(&manifest);
            // 上一版本与当前版本相同时不算"可回滚"：互换只会让版本号原地不动。
            let icon = crate::app::extension_icons::resolve_effective_icon(
                "plugin",
                &manifest.id,
                &path,
                Some(&manifest.icon),
            )
            .ok()
            .flatten();
            let previous_version = previous_plugin_version(&path);
            let rollback_available = previous_version.as_deref().is_some_and(|previous| {
                crate::skill::resolver::compare_versions(previous, &manifest.version)
                    != std::cmp::Ordering::Equal
            });
            PluginRegistryItem {
                id: manifest.id,
                name: manifest.name,
                author_name: manifest.author,
                description: manifest.description,
                release_notes: manifest.release_notes,
                version: manifest.version,
                runtime: manifest.runtime,
                min_agent_version: manifest.min_agent_version,
                governance,
                package_role: manifest.package_role.clone(),
                availability,
                source,
                kind: "plugin".to_string(),
                status: validation
                    .as_ref()
                    .map(|_| {
                        if circuit_open {
                            "failed".to_string()
                        } else {
                            "installed".to_string()
                        }
                    })
                    .unwrap_or_else(|_| "failed".to_string()),
                enabled: validation.is_ok() && !disabled && !circuit_open,
                path: path.to_string_lossy().to_string(),
                development,
                entry: manifest.entry,
                entry_modified_at: entry_metadata.as_ref().and_then(|metadata| metadata.0),
                entry_size: entry_metadata.map(|metadata| metadata.1),
                previous_version,
                rollback_available,
                overrides_installed_version: None,
                icon,
                capabilities: manifest.capabilities,
                credentials: manifest.credentials,
                permissions: manifest.permissions,
                plugin_dependencies: manifest.plugin_dependencies,
                capability_dependencies: manifest.capability_dependencies,
                environment: manifest.environment,
                views: manifest.contributes.views,
                commands: manifest.contributes.commands,
                error: validation
                    .err()
                    .map(|error| error.to_string())
                    .or(health.last_error),
                failure_count: health.failure_count,
                circuit_open,
                last_failure_at: health.last_failure_at,
            }
        }
        Err(error) => PluginRegistryItem {
            id: default_id.clone(),
            name: default_id,
            author_name: "未知作者".to_string(),
            description: String::new(),
            release_notes: String::new(),
            version: String::new(),
            runtime: String::new(),
            min_agent_version: String::new(),
            governance: "optional".to_string(),
            package_role: default_package_role(),
            availability: "local".to_string(),
            source: "local".to_string(),
            status: "failed".to_string(),
            kind: "plugin".to_string(),
            enabled: false,
            path: path.to_string_lossy().to_string(),
            development,
            entry: String::new(),
            entry_modified_at: None,
            entry_size: None,
            previous_version: None,
            rollback_available: false,
            overrides_installed_version: None,
            icon: None,
            capabilities: Vec::new(),
            credentials: Vec::new(),
            permissions: Vec::new(),
            plugin_dependencies: Vec::new(),
            capability_dependencies: Vec::new(),
            environment: Vec::new(),
            views: Vec::new(),
            commands: Vec::new(),
            error: Some(error.to_string()),
            failure_count: 0,
            circuit_open: false,
            last_failure_at: None,
        },
    }
}

fn manifest_availability(manifest: &PluginManifest) -> String {
    let dashboard_permission = manifest
        .permissions
        .iter()
        .any(|permission| permission == "network.dashboard.public");
    let mut has_local = false;
    let mut has_network = false;
    let mut has_control_plane = false;
    for capability in &manifest.capabilities {
        match capability.availability.trim().to_ascii_lowercase().as_str() {
            "control_plane" | "dashboard" => has_control_plane = true,
            "network_service" | "network" => has_network = true,
            "local" => has_local = true,
            _ if dashboard_permission => has_control_plane = true,
            _ => has_local = true,
        }
    }
    if has_local {
        "local".to_string()
    } else if has_network {
        "network_service".to_string()
    } else if has_control_plane || dashboard_permission {
        "control_plane".to_string()
    } else {
        "local".to_string()
    }
}

fn previous_plugin_version(root: &std::path::Path) -> Option<String> {
    let content = fs::read_to_string(root.join("previous/plugin.json")).ok()?;
    parse_plugin_manifest(&content)
        .ok()
        .map(|manifest| manifest.version)
}

fn development_entry_metadata(root: &std::path::Path, entry: &str) -> Option<(Option<u64>, u64)> {
    let execution_dir = {
        let current = root.join("current");
        if current.join("plugin.json").exists() {
            current
        } else {
            root.to_path_buf()
        }
    };
    let metadata = fs::metadata(execution_dir.join(entry)).ok()?;
    let modified_at = metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|value| value.as_millis() as u64);
    Some((modified_at, metadata.len()))
}

pub(crate) fn registry_json() -> Result<Value, Box<dyn Error>> {
    registry_json_for_control_plane(true)
}

pub(crate) fn registry_json_for_control_plane(
    control_plane_enabled: bool,
) -> Result<Value, Box<dyn Error>> {
    let items = scan_plugins()?
        .into_iter()
        .filter(|item| control_plane_enabled || item.availability != "control_plane")
        .collect::<Vec<_>>();
    Ok(json!({
        "items": items,
        "total": items.len(),
        "registry_ready": true,
        "registry_dir": plugin_registry_dir().to_string_lossy().to_string(),
        "external_runtime": "process-jsonrpc-stdio"
    }))
}

fn health_path(root: &std::path::Path) -> PathBuf {
    if root.extension().and_then(|value| value.to_str()) == Some("json") {
        root.to_path_buf()
    } else {
        root.join("health.json")
    }
}

fn plugin_health_root(path: &std::path::Path, development: bool, plugin_id: &str) -> PathBuf {
    if development {
        development_registry_path()
            .with_file_name("plugin-development-health")
            .join(format!("{plugin_id}.json"))
    } else {
        path.to_path_buf()
    }
}

fn read_plugin_health(root: &std::path::Path) -> PluginHealth {
    fs::read_to_string(health_path(root))
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default()
}

fn write_plugin_health(
    root: &std::path::Path,
    health: &PluginHealth,
) -> Result<(), Box<dyn Error>> {
    let path = health_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("{}.tmp", next_request_id()));
    fs::write(&temporary, serde_json::to_vec_pretty(health)?)?;
    fs::rename(temporary, path)?;
    Ok(())
}

fn record_plugin_failure(root: &std::path::Path, error: &str) {
    let mut health = read_plugin_health(root);
    let was_unhealthy = health.failure_count >= PLUGIN_FAILURE_THRESHOLD;
    health.failure_count = health
        .failure_count
        .saturating_add(1)
        .min(PLUGIN_FAILURE_THRESHOLD);
    health.last_failure_at = Some(unix_now());
    health.last_error = Some(error.chars().take(2048).collect());
    let _ = write_plugin_health(root, &health);
    if !was_unhealthy && health.failure_count >= PLUGIN_FAILURE_THRESHOLD {
        // The plugin just crossed into the unavailable state.
        crate::capability::service::invalidate_capability_discovery();
    }
}

fn clear_plugin_health(root: &std::path::Path) {
    let _ = fs::remove_file(health_path(root));
}

pub(crate) fn reset_plugin_health(plugin_id: &str) -> Result<(), Box<dyn Error>> {
    let root = plugin_registry_dir().join(plugin_id);
    clear_plugin_health(&root);
    clear_plugin_health(
        &development_registry_path()
            .with_file_name("plugin-development-health")
            .join(format!("{plugin_id}.json")),
    );
    crate::capability::service::invalidate_capability_discovery();
    Ok(())
}

pub(crate) fn invoke_plugin_capability(
    capability_id: &str,
    input: Value,
    trusted_dashboard_url: Option<&str>,
    extra_env: &[(String, String)],
) -> Result<Value, Box<dyn Error>> {
    let snapshot = registry_snapshot()?;
    let plugin = snapshot
        .owner(capability_id)
        .filter(|item| item.runtime == "process-jsonrpc-stdio")
        .ok_or_else(|| format!("plugin capability not found: {capability_id}"))?;

    invoke_plugin_capability_for_item(
        plugin,
        capability_id,
        input,
        trusted_dashboard_url,
        extra_env,
    )
}

/// 候选包的运行时契约探针：只验证「能启动、能读一行 JSON、能写一行 JSON」，
/// 不执行任何声明能力。构建流水线不应因为某个能力会访问网络、跑 30 秒任务或
/// 修改用户数据而被卡住；这些属于能力测试，不是打包前置条件。
pub(crate) fn probe_plugin_transport(
    package: &std::path::Path,
    probe_home: &std::path::Path,
) -> Result<Value, Box<dyn Error>> {
    let plugin = read_plugin_item(package.to_path_buf(), true);
    if !plugin.enabled {
        return Err(format!("plugin not found or unavailable: {}", plugin.id).into());
    }
    let capability = PluginCapabilityManifest {
        id: "__himind.contract.probe".to_string(),
        description: "候选包传输契约探针".to_string(),
        input_schema: Value::Null,
        risk_level: "read_only".to_string(),
        availability: "local".to_string(),
        timeout_seconds: 30,
        broker_export: false,
        broker_write_scope: None,
    };
    let started = std::time::Instant::now();
    let outcome = invoke_plugin_process(
        &plugin,
        &capability,
        "__himind.contract.probe",
        json!({}),
        None,
        &[],
        Duration::from_secs(30),
        Some(probe_home),
    );
    let latency_ms = started.elapsed().as_millis();
    match outcome {
        Ok(output) => Ok(json!({
            "state": "passed",
            "probe": "transport",
            "latency_ms": latency_ms,
            "output": output,
        })),
        Err(error) => {
            let capability_error = error
                .downcast_ref::<PluginInvocationError>()
                .is_some_and(|error| matches!(error, PluginInvocationError::Capability { .. }));
            if capability_error {
                // 未实现探针方法时插件返回 JSON-RPC error，这已经证明传输链路可用。
                Ok(json!({
                    "state": "passed",
                    "probe": "transport",
                    "outcome": "error_response",
                    "latency_ms": latency_ms,
                    "error": error.to_string(),
                }))
            } else {
                Err(error)
            }
        }
    }
}

pub(crate) fn invoke_plugin_capability_for_plugin(
    plugin_id: &str,
    capability_id: &str,
    input: Value,
    trusted_dashboard_url: Option<&str>,
    extra_env: &[(String, String)],
) -> Result<Value, Box<dyn Error>> {
    let snapshot = registry_snapshot()?;
    let plugin = snapshot
        .plugin(plugin_id)
        .filter(|item| item.enabled)
        .ok_or_else(|| format!("plugin not found or unavailable: {plugin_id}"))?;
    invoke_plugin_capability_for_item(
        plugin,
        capability_id,
        input,
        trusted_dashboard_url,
        extra_env,
    )
}

pub(crate) fn invoke_plugin_capability_for_item(
    plugin: &PluginRegistryItem,
    capability_id: &str,
    input: Value,
    trusted_dashboard_url: Option<&str>,
    extra_env: &[(String, String)],
) -> Result<Value, Box<dyn Error>> {
    invoke_plugin_capability_checked(
        plugin,
        capability_id,
        input,
        trusted_dashboard_url,
        extra_env,
        false,
        None,
    )
}

pub(crate) fn invoke_plugin_capability_checked(
    plugin: &PluginRegistryItem,
    capability_id: &str,
    input: Value,
    trusted_dashboard_url: Option<&str>,
    extra_env: &[(String, String)],
    approved_external_write: bool,
    before_dispatch: Option<&dyn Fn() -> Result<(), Box<dyn Error>>>,
) -> Result<Value, Box<dyn Error>> {
    let mut trace = performance::Trace::new("plugin.invocation", &plugin.id, capability_id);
    let _scope = scheduler::ensure_scope();
    let capability = plugin
        .capabilities
        .iter()
        .find(|capability| capability.id == capability_id)
        .ok_or_else(|| format!("plugin capability not found: {capability_id}"))?;
    if (capability.broker_write_scope.is_some()
        || capability.broker_export && capability.risk_level == "network_write")
        && !approved_external_write
    {
        return Err("external write requires Gateway approval".into());
    }
    validate_input_schema(&capability.input_schema, &input)?;
    trace.mark("schema");
    // 环境不满足时在宿主侧直接阻断：这是「这台机器还缺工具」，不是插件故障，
    // 因此不计入插件健康计数（否则连续几次会把插件熔断）。
    crate::environment::preflight(&plugin.id, &plugin.environment)?;
    trace.mark("preflight");
    let timeout = plugin_invocation_timeout(capability, &input);
    let _active_invocation =
        scheduler::acquire(&plugin.id, timeout, capability_id.ends_with(".watch"))
            .map_err(|error| Box::<dyn Error>::from(error))?;
    scheduler::check_cancelled()?;
    trace.mark("admission");

    // Admission may wait. Never execute an old permission/health/installation
    // snapshot or reuse credentials prepared for a different plugin revision.
    let snapshot = registry_snapshot()?;
    let current = snapshot
        .plugin(&plugin.id)
        .filter(|item| item.enabled)
        .ok_or("plugin became unavailable while queued")?;
    if serde_json::to_value(current)? != serde_json::to_value(plugin)? {
        return Err("plugin registry changed while queued; retry authorization".into());
    }
    trace.mark("revalidate");
    let timeout = scheduler::remaining(timeout)?;
    if let Some(check) = before_dispatch {
        check()?;
    }

    let result = invoke_plugin_process(
        &plugin,
        capability,
        capability_id,
        input,
        trusted_dashboard_url,
        extra_env,
        timeout,
        None,
    );
    trace.mark("process");
    let health_root = plugin_health_root(
        std::path::Path::new(&plugin.path),
        plugin.development,
        &plugin.id,
    );
    if result.is_ok() {
        clear_plugin_health(&health_root);
    } else if let Err(error) = &result {
        // 只有进程/协议故障才算插件不健康；能力层错误与超限响应只属于这次调用。
        let records = error
            .downcast_ref::<PluginInvocationError>()
            .map(PluginInvocationError::records_health)
            .unwrap_or(true);
        if records && scheduler::check_cancelled().is_ok() {
            record_plugin_failure(&health_root, &error.to_string());
        }
    }
    trace.mark("health");
    trace.outcome(if result.is_ok() { "ok" } else { "failed" });
    result
}

pub(crate) fn invoke_credential_import_handler(
    plugin: &PluginRegistryItem,
    input: Value,
) -> Result<Value, Box<dyn Error>> {
    let capability = PluginCapabilityManifest {
        id: "credential.import.verify".into(),
        description: String::new(),
        input_schema: Value::Null,
        risk_level: "read_only".into(),
        availability: "local".into(),
        timeout_seconds: 15,
        broker_export: false,
        broker_write_scope: None,
    };
    invoke_plugin_process(
        plugin,
        &capability,
        &capability.id,
        input,
        None,
        &[],
        Duration::from_secs(15),
        None,
    )
}

fn start_credential_broker_for_plugin(
    plugin: &PluginRegistryItem,
    capability_id: &str,
    timeout: Duration,
) -> Result<Option<crate::capability::credential_broker::BrokerSession>, Box<dyn Error>> {
    if !plugin
        .permissions
        .iter()
        .any(|permission| permission == crate::capability::credential_broker::BROKER_PERMISSION)
    {
        return Ok(None);
    }
    crate::capability::credential_broker::BrokerSession::start(
        &plugin.id,
        capability_id,
        &plugin.credentials,
        timeout,
    )
}

fn invoke_plugin_process(
    plugin: &PluginRegistryItem,
    capability: &PluginCapabilityManifest,
    capability_id: &str,
    mut input: Value,
    trusted_dashboard_url: Option<&str>,
    extra_env: &[(String, String)],
    timeout: Duration,
    probe_home: Option<&std::path::Path>,
) -> Result<Value, Box<dyn Error>> {
    let mut trace = performance::Trace::new("plugin.process", &plugin.id, capability_id);
    let deadline = Instant::now() + scheduler::remaining(timeout)?;
    if plugin.status != "installed" {
        return Err(format!("plugin is not installed: {}", plugin.id).into());
    }
    if plugin.runtime != "process-jsonrpc-stdio" {
        return Err(format!("unsupported plugin runtime: {}", plugin.runtime).into());
    }

    if plugin.credentials.iter().any(|c| {
        c.workspace_binding.as_ref().is_some_and(|b| {
            b.bind_capability == capability_id
                || b.bound_capabilities.iter().any(|id| id == capability_id)
        })
    }) {
        let digest = crate::approval::policy::args_digest(&input)?;
        if !extra_env
            .iter()
            .any(|(k, v)| k == "HIMIND_VERIFIED_BINDING" && v == &digest)
        {
            return Err("bound extension operations require the trusted capability gateway".into());
        }
    }
    let profile_ref = input
        .get("credential_ref")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let entry = plugin_manifest_entry(&plugin)?;
    let request = json!({
        "jsonrpc": "2.0",
        "id": next_request_id(),
        "method": capability_id,
        "params": input,
    });
    trace.value("rpc_request_id", request["id"].clone());
    let mut request_bytes = serde_json::to_vec(&request)?;
    if request_bytes.len() > MAX_PLUGIN_REQUEST_BYTES {
        return Err(PluginInvocationError::Capability {
            capability: capability_id.into(),
            message: "request exceeds 8 MiB; use commands, pagination or resource references"
                .into(),
        }
        .into());
    }
    request_bytes.push(b'\n');

    let broker_session = if capability_id == "credential.import.verify" {
        None
    } else if profile_ref.is_some()
        && plugin
            .permissions
            .iter()
            .any(|permission| permission == crate::capability::credential_broker::BROKER_PERMISSION)
    {
        crate::capability::credential_broker::BrokerSession::start_with_profile(
            &plugin.id,
            capability_id,
            &plugin.credentials,
            timeout,
            profile_ref.as_deref(),
        )?
    } else {
        start_credential_broker_for_plugin(plugin, capability_id, timeout)?
    };

    let mut command = crate::runtime::process::hidden_command(entry);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("HIMIND_VERIFIED_BINDING")
        .env_remove("HIMIND_CHANNEL_ORGANIZER")
        .env_remove(crate::capability::capability_broker::BROKER_URL_ENV)
        .env_remove(crate::capability::capability_broker::BROKER_TOKEN_ENV)
        .env_remove("HIMIND_CONTROL_PLANE_URL")
        .env_remove("HIMIND_DASHBOARD_URL")
        .env_remove("HIMIND_API_BASE")
        .env_remove(crate::capability::credential_broker::BROKER_URL_ENV)
        .env_remove(crate::capability::credential_broker::BROKER_TOKEN_ENV);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    if let Some(broker) = broker_session.as_ref() {
        command
            .env(
                crate::capability::credential_broker::BROKER_URL_ENV,
                &broker.url,
            )
            .env(
                crate::capability::credential_broker::BROKER_TOKEN_ENV,
                &broker.token,
            );
    }
    if let Some(url) = trusted_plugin_dashboard_url(plugin, capability, trusted_dashboard_url) {
        // The Agent owns the trusted endpoint. Plugins never select or persist
        // an arbitrary control-plane URL supplied by the AI caller.
        command
            .env("HIMIND_CONTROL_PLANE_URL", url)
            .env("HIMIND_DASHBOARD_URL", url);
    }
    // 环境声明由宿主解析后注入绝对路径；插件只消费，不自己收录或持久化路径。
    // 没有声明时这里什么都不做，也不产生探测开销。
    for (key, value) in crate::environment::plugin_environment(&plugin.environment) {
        command.env(key, value);
    }
    storage::configure_process_at(&mut command, plugin, &input, probe_home).map_err(|error| {
        format!(
            "failed to prepare data directory for {}: {error}",
            plugin.id
        )
    })?;
    // 媒体预览由 Agent 统一提供 Range 端点；插件进程是短生命周期，不能自己常驻
    // 回环服务。票据用每台 Agent 独立的密钥签发，插件只拿到 URL。
    if let Some(base) = crate::app::media_stream::base_url() {
        command.env("HIMIND_MEDIA_STREAM_BASE", base).env(
            "HIMIND_MEDIA_STREAM_SECRET",
            crate::app::media_stream::secret(),
        );
    }
    trace.mark("prepare");
    let response_bytes = if probe_home.is_none() && resident::eligible(plugin, capability)? {
        if broker_session.is_some()
            || extra_env
                .iter()
                .any(|(key, _)| key.contains("BROKER") || key == "HIMIND_VERIFIED_BINDING")
        {
            return Err("resident plugin calls cannot retain per-call broker credentials".into());
        }
        resident::invoke(command, plugin, request.clone(), timeout)?
    } else {
        let manifest: Value =
            serde_json::from_slice(&fs::read(plugin_execution_dir(plugin).join("plugin.json"))?)?;
        let managed = managed_observation_allowed(
            &manifest["runtime_options"],
            capability_id,
            &capability.risk_level,
        )?;
        let (mut child, mut process_tree) = if managed {
            let (child, tree) = crate::runtime::owned_tree::OwnedTree::spawn(&mut command)?;
            (child, Some(tree))
        } else {
            (
                command
                    .spawn()
                    .map_err(|error| format!("failed to start plugin {}: {error}", plugin.id))?,
                None,
            )
        };
        trace.mark("spawn");
        trace.value("child_pid", child.id());

        // The Agent launches one short-lived plugin process per capability call.
        // Close the request pipe after the single JSON-RPC message so a normal
        // stdio server can observe EOF and exit after writing its response. If we
        // leave `ChildStdin` attached to the child, the response is readable but
        // `child.wait()` blocks until the plugin timeout because the server keeps
        // waiting for another request.
        let Some(mut stdin) = child.stdin.take() else {
            terminate_owned_plugin_child(&mut child, &mut process_tree);
            return Err("plugin stdin unavailable".into());
        };
        let Some(stdout) = child.stdout.take() else {
            terminate_owned_plugin_child(&mut child, &mut process_tree);
            return Err(format!("plugin stdout unavailable: {}", plugin.id).into());
        };
        let Some(stderr) = child.stderr.take() else {
            terminate_owned_plugin_child(&mut child, &mut process_tree);
            return Err(format!("plugin stderr unavailable: {}", plugin.id).into());
        };
        let (response_tx, response_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut bytes = Vec::new();
            let result = reader
                .by_ref()
                .take((max_plugin_response_bytes() + 1) as u64)
                .read_until(b'\n', &mut bytes)
                .map(|_| bytes);
            let _ = response_tx.send(result);
        });
        thread::spawn(move || drain_plugin_stderr(stderr));
        // Read/drain before writing. A plugin can emit stderr before reading a
        // large request; both pipes must keep progressing under the same deadline.
        let (write_tx, write_rx) = mpsc::channel();
        trace.value("request_bytes", request_bytes.len());
        thread::spawn(move || {
            let _ = write_tx.send(stdin.write_all(&request_bytes));
        });
        if let Err(error) =
            wait_plugin_io(&write_rx, deadline).and_then(|result| result.map_err(Into::into))
        {
            terminate_owned_plugin_child(&mut child, &mut process_tree);
            return Err(error);
        }
        trace.mark("write");

        let response_bytes = match wait_plugin_io(&response_rx, deadline) {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(error)) => {
                terminate_owned_plugin_child(&mut child, &mut process_tree);
                return Err(error.into());
            }
            Err(error) => {
                terminate_owned_plugin_child(&mut child, &mut process_tree);
                return Err(error);
            }
        };

        trace.mark("read");
        trace.value("response_bytes", response_bytes.len());
        let response_limit = max_plugin_response_bytes();
        if response_bytes.len() > response_limit {
            terminate_owned_plugin_child(&mut child, &mut process_tree);
            return Err(PluginInvocationError::ResponseTooLarge {
                plugin: plugin.id.clone(),
                capability: capability_id.into(),
                observed_bytes: response_bytes.len(),
                limit: response_limit,
            }
            .into());
        }
        let status = match wait_plugin_child(&mut child) {
            Ok(Some(status)) => status,
            Ok(None) => {
                terminate_owned_plugin_child(&mut child, &mut process_tree);
                return Err(format!(
                    "plugin did not exit after returning a response: {}",
                    plugin.id
                )
                .into());
            }
            Err(error) => {
                terminate_owned_plugin_child(&mut child, &mut process_tree);
                return Err(error.into());
            }
        };
        trace.mark("exit");
        if !status.success() {
            return Err(format!("plugin exited with status: {status}").into());
        }
        response_bytes
    };
    let response_line = String::from_utf8(response_bytes)?;
    if response_line.trim().is_empty() {
        return Err(format!("plugin returned empty response: {}", plugin.id).into());
    }

    let response: Value =
        serde_json::from_str(response_line.trim()).map_err(|_| "invalid plugin JSON response")?;
    validate_plugin_response(&response, &request["id"])?;
    let response = if let Some(broker) = broker_session.as_ref() {
        broker.redact_output(response)
    } else {
        response
    };
    if let Some(error) = response.get("error").filter(|error| !error.is_null()) {
        // 插件正常应答、只是这次能力调用报了错（例如参数不合法或业务前置不满足）：
        // 这是能力层结果，不属于插件健康问题，不能据此把插件和它的依赖者一起判死。
        return Err(PluginInvocationError::Capability {
            capability: capability_id.to_string(),
            message: error.to_string(),
        }
        .into());
    }
    drop(broker_session);
    trace.mark("decode");
    trace.outcome("ok");
    Ok(response.get("result").cloned().unwrap_or(response))
}

fn validate_plugin_response(response: &Value, request_id: &Value) -> Result<(), Box<dyn Error>> {
    // Older plugins returned a raw object. Keep that established one-shot
    // behavior; correlated envelopes must carry the correct identity.
    if response.get("jsonrpc").is_none() && response.get("id").is_none() {
        return Ok(());
    }
    if response["jsonrpc"] != "2.0"
        || &response["id"] != request_id
        || (response.get("result").is_some()
            == response.get("error").is_some_and(|error| !error.is_null()))
    {
        return Err("invalid plugin JSON-RPC version, request identity or result envelope".into());
    }
    Ok(())
}

fn wait_plugin_io<T>(receiver: &mpsc::Receiver<T>, deadline: Instant) -> Result<T, Box<dyn Error>> {
    loop {
        scheduler::check_cancelled().map_err(|error| {
            Box::<dyn Error>::from(PluginInvocationError::Capability {
                capability: "runtime".into(),
                message: error.to_string(),
            })
        })?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("plugin invocation deadline exceeded".into());
        }
        match receiver.recv_timeout(remaining.min(Duration::from_millis(20))) {
            Ok(value) => return Ok(value),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("plugin IO channel closed".into())
            }
        }
    }
}

fn drain_plugin_stderr(mut reader: impl Read) {
    let mut captured = Vec::with_capacity(MAX_PLUGIN_STDERR_BYTES);
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => captured.extend_from_slice(
                &buffer[..count.min(MAX_PLUGIN_STDERR_BYTES.saturating_sub(captured.len()))],
            ),
        }
    }
}

fn managed_observation_allowed(options: &Value, id: &str, risk: &str) -> Result<bool, String> {
    let enabled = options["managed_observations"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|value| value == id));
    if enabled && (risk != "read_only" || !id.ends_with(".watch")) {
        return Err(
            "managed observations require an explicitly declared read-only .watch capability"
                .into(),
        );
    }
    Ok(enabled)
}

fn terminate_owned_plugin_child(
    child: &mut std::process::Child,
    tree: &mut Option<crate::runtime::owned_tree::OwnedTree>,
) {
    if let Some(tree) = tree.take() {
        let _ = tree.terminate(child);
        drop(tree);
        let _ = child.kill();
        let _ = child.wait();
    } else {
        terminate_plugin_child(child);
    }
}

fn terminate_plugin_child(child: &mut std::process::Child) {
    #[cfg(windows)]
    if child.try_wait().ok().flatten().is_none() {
        // A failed/cancelled one-shot call must reap helpers it started. Keep
        // success unchanged: legacy plugins intentionally launch background
        // workers before replying. The live Child handle pins this PID while
        // taskkill walks only this invocation's descendants.
        let mut stop = crate::runtime::process::hidden_command("taskkill");
        stop.args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Ok(mut killer) = stop.spawn() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while killer.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            let _ = killer.kill();
            let _ = killer.wait();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn wait_plugin_child(
    child: &mut std::process::Child,
) -> Result<Option<std::process::ExitStatus>, std::io::Error> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::WaitForSingleObject,
        };
        let deadline = Instant::now() + PLUGIN_EXIT_GRACE_PERIOD;
        loop {
            scheduler::check_cancelled().map_err(|error| {
                std::io::Error::new(std::io::ErrorKind::Interrupted, error.to_string())
            })?;
            let remaining =
                scheduler::remaining(deadline.saturating_duration_since(Instant::now())).map_err(
                    |error| std::io::Error::new(std::io::ErrorKind::TimedOut, error.to_string()),
                )?;
            if remaining.is_zero() {
                return Ok(None);
            }
            let result = unsafe {
                WaitForSingleObject(
                    child.as_raw_handle() as _,
                    remaining.min(Duration::from_millis(20)).as_millis().max(1) as u32,
                )
            };
            match result {
                WAIT_OBJECT_0 => return child.try_wait(),
                WAIT_TIMEOUT => {}
                _ => return Err(std::io::Error::last_os_error()),
            }
        }
    }
    #[cfg(not(windows))]
    {
        let deadline = Instant::now() + PLUGIN_EXIT_GRACE_PERIOD;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

fn trusted_plugin_dashboard_url<'a>(
    plugin: &PluginRegistryItem,
    capability: &PluginCapabilityManifest,
    trusted_dashboard_url: Option<&'a str>,
) -> Option<&'a str> {
    let control_plane_capability = matches!(
        capability.availability.trim().to_ascii_lowercase().as_str(),
        "control_plane" | "dashboard"
    );
    let dashboard_permission = plugin
        .permissions
        .iter()
        .any(|permission| permission == "network.dashboard.public");
    trusted_dashboard_url
        .map(str::trim)
        .filter(|url| !url.is_empty() && control_plane_capability && dashboard_permission)
}

fn validate_input_schema(schema: &Value, input: &Value) -> Result<(), Box<dyn Error>> {
    let Some(schema) = schema.as_object() else {
        return Ok(());
    };
    if schema.get("type").and_then(Value::as_str) == Some("object") {
        let object = input.as_object().ok_or("plugin input must be an object")?;
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for name in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(name) {
                    return Err(format!("plugin input is missing required property: {name}").into());
                }
            }
        }
        if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false) {
            if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
                if let Some(unknown) = object.keys().find(|key| !properties.contains_key(*key)) {
                    return Err(format!("plugin input contains unknown property: {unknown}").into());
                }
            }
        }
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (name, property_schema) in properties {
                if let Some(value) = object.get(name) {
                    validate_json_type(name, property_schema, value)?;
                }
            }
        }
    }
    Ok(())
}

fn validate_json_type(name: &str, schema: &Value, value: &Value) -> Result<(), Box<dyn Error>> {
    let expected = schema
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let valid = match expected {
        "string" => value.is_string(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "" => true,
        _ => true,
    };
    if !valid {
        return Err(format!("plugin input property has invalid type: {name}").into());
    }
    if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64) {
        if value
            .as_f64()
            .map(|number| number < minimum)
            .unwrap_or(false)
        {
            return Err(format!("plugin input property is below minimum: {name}").into());
        }
    }
    Ok(())
}

pub(crate) fn plugin_manifest_entry(
    plugin: &PluginRegistryItem,
) -> Result<PathBuf, Box<dyn Error>> {
    let root = plugin_execution_dir(plugin);
    let manifest_path = root.join("plugin.json");
    let manifest_content = fs::read_to_string(manifest_path)?;
    let manifest = parse_plugin_manifest(&manifest_content)?;
    if manifest.entry.trim().is_empty() {
        return Err(format!("plugin entry is required: {}", plugin.id).into());
    }
    let entry = PathBuf::from(manifest.entry);
    if entry.is_absolute() {
        return Err(format!("plugin entry must be relative: {}", plugin.id).into());
    }
    let root = root.canonicalize()?;
    let entry = root.join(entry).canonicalize()?;
    if !entry.starts_with(&root) {
        return Err(format!(
            "plugin entry must stay inside plugin directory: {}",
            plugin.id
        )
        .into());
    }
    Ok(entry)
}

pub(crate) fn plugin_execution_dir(plugin: &PluginRegistryItem) -> PathBuf {
    let root = PathBuf::from(&plugin.path);
    let current = root.join("current");
    if current.join("plugin.json").exists() {
        current
    } else {
        root
    }
}

/// 依赖锁校验用的插件内容目录：已安装副本取 `versions/<当前版本>`，开发直挂取源码目录。
///
/// 不能直接用 `path`（插件产品根）：那个目录里还躺着 `current/`、`previous/`、
/// `versions/` 和安装期写进去的 `policy.json`（记录来源、治理、授权等本机状态），
/// 同一个版本在不同机器上装一次摘要就变一次，跨机器校验必然对不上。版本目录是
/// 打包产物的原样落点，只有它才和发布侧算出来的摘要一致。
pub(crate) fn plugin_content_dir(plugin: &PluginRegistryItem) -> PathBuf {
    let root = PathBuf::from(&plugin.path);
    let version = plugin.version.trim();
    if validate_plugin_version(version).is_ok() {
        let version_dir = root.join("versions").join(version);
        if version_dir.is_dir() {
            return version_dir;
        }
    }
    // 开发直挂（免安装登记）的插件目录本身就是内容根，没有 `versions/<版本>` 这一层。
    root
}

pub(crate) fn validate_manifest_contributions(
    plugin_path: &std::path::Path,
    manifest: &PluginManifest,
) -> Result<(), Box<dyn Error>> {
    let execution_dir = {
        let current = plugin_path.join("current");
        if current.join("plugin.json").exists() {
            current
        } else {
            plugin_path.to_path_buf()
        }
    };
    let root = execution_dir.canonicalize()?;
    if !storage::valid_id(&manifest.id) {
        return Err(format!("invalid plugin id: {}", manifest.id).into());
    }
    storage::validate_package(&root)?;
    // 版本号会被拼成 `versions/<版本>`。它不参与任何"用户可见的名字"，却直接
    // 决定安装落点，所以必须和 ID 用同一把尺子量。
    validate_plugin_version(&manifest.version)?;
    validate_independent_capability_contract(manifest)?;
    let mut dependency_ids = std::collections::HashSet::new();
    for dependency in &manifest.plugin_dependencies {
        if !is_safe_resource_segment(&dependency.plugin_id) {
            return Err(format!("invalid plugin dependency id: {}", dependency.plugin_id).into());
        }
        if dependency.plugin_id == manifest.id {
            return Err("plugin cannot depend on itself".into());
        }
        if !dependency_ids.insert(dependency.plugin_id.as_str()) {
            return Err(format!("duplicate plugin dependency: {}", dependency.plugin_id).into());
        }
        if !dependency.min_version.trim().is_empty()
            && semver::Version::parse(&dependency.min_version).is_err()
        {
            return Err(format!(
                "invalid plugin dependency version: {}",
                dependency.min_version
            )
            .into());
        }
    }
    let mut view_ids = std::collections::HashSet::new();
    for view in &manifest.contributes.views {
        if !is_safe_resource_segment(&view.id) || view.title.trim().is_empty() {
            return Err("plugin view id and title are required".into());
        }
        if !view_ids.insert(view.id.as_str()) {
            return Err(format!("duplicate plugin view id: {}", view.id).into());
        }
        if !matches!(view.location.as_str(), "plugin_navigation" | "host_panel") {
            return Err(format!("unsupported plugin view location: {}", view.location).into());
        }
        let entry = relative_plugin_resource(&root, &view.entry)?;
        if entry.extension().and_then(|value| value.to_str()) != Some("html") {
            return Err(format!("plugin view entry must be an HTML file: {}", view.entry).into());
        }
    }
    if manifest.capability_dependencies.len() > 64 {
        return Err("plugin may declare at most 64 capability dependencies".into());
    }
    let mut capability_dependencies = std::collections::HashSet::new();
    for pattern in &manifest.capability_dependencies {
        validate_broker_capability_pattern(pattern)?;
        if !capability_dependencies.insert(pattern.as_str()) {
            return Err(format!("duplicate capability dependency: {pattern}").into());
        }
    }
    for capability in &manifest.capabilities {
        let network_write = capability.risk_level == "network_write";
        let can_write = manifest
            .permissions
            .iter()
            .any(|permission| permission == BROKER_EXTERNAL_WRITE_PERMISSION);
        if capability.broker_export
            && (manifest.runtime != "process-jsonrpc-stdio"
                || !matches!(capability.availability.as_str(), "" | "local")
                || !(matches!(capability.risk_level.as_str(), "read_only" | "local_write")
                    || network_write && can_write))
        {
            return Err(format!("invalid broker export: {}", capability.id).into());
        }
        if let Some(scope) = &capability.broker_write_scope {
            if capability.broker_export
                || !network_write
                || !can_write
                || scope.capability.contains('*')
                || !capability_dependencies.contains(scope.capability.as_str())
                || !valid_capability_segment(&scope.input_field)
            {
                return Err(format!("invalid broker write scope: {}", capability.id).into());
            }
        }
    }
    for view in &manifest.contributes.views {
        let Some(preview) = &view.conversation_preview else {
            continue;
        };
        if preview.title.trim().is_empty()
            || preview.schema != CONVERSATION_PREVIEW_SCHEMA
            || !valid_capability_segment(&preview.project_root_field)
            || preview.tool_path.as_ref().is_some_and(|tool| {
                !valid_capability_segment(&tool.field)
                    || tool.label.trim().is_empty()
                    || tool.field == preview.project_root_field
            })
        {
            return Err(format!("invalid conversation preview declaration: {}", view.id).into());
        }
        for capability_id in [
            Some(preview.start_capability.as_str()),
            Some(preview.status_capability.as_str()),
            preview.stop_capability.as_deref(),
            preview.build_capability.as_deref(),
            preview.verify_capability.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if !manifest
                .capabilities
                .iter()
                .any(|capability| capability.id == capability_id)
            {
                return Err(format!(
                    "conversation preview capability is not declared: {capability_id}"
                )
                .into());
            }
        }
    }
    for view in &manifest.contributes.views {
        let mut external = std::collections::HashSet::new();
        for pattern in &view.external_capabilities {
            validate_external_capability_pattern(pattern)?;
            if !external.insert(pattern.as_str()) {
                return Err(format!("duplicate external capability pattern: {pattern}").into());
            }
        }
    }
    let mut command_ids = std::collections::HashSet::new();
    for command in &manifest.contributes.commands {
        if command.id.trim().is_empty() || command.title.trim().is_empty() {
            return Err("plugin command id and title are required".into());
        }
        if !command_ids.insert(command.id.as_str()) {
            return Err(format!("duplicate plugin command id: {}", command.id).into());
        }
    }
    if manifest.credentials.len() > 16 {
        return Err("plugin may declare at most 16 credentials".into());
    }
    let mut credential_ids = std::collections::HashSet::new();
    for credential in &manifest.credentials {
        if !is_safe_resource_segment(&credential.id) {
            return Err(format!("invalid credential id: {}", credential.id).into());
        }
        if !credential_ids.insert(credential.id.as_str()) {
            return Err(format!("duplicate credential id: {}", credential.id).into());
        }
        if credential.fields.is_empty() || credential.fields.len() > 8 {
            return Err(format!(
                "credential {} must declare between 1 and 8 fields",
                credential.id
            )
            .into());
        }
        if !matches!(
            credential.kind.trim(),
            "" | "api_key" | "oauth" | "userpass" | "cookie" | "file"
        ) {
            return Err(format!(
                "credential {} has unsupported kind: {}",
                credential.id, credential.kind
            )
            .into());
        }
        let mut field_keys = std::collections::HashSet::new();
        for field in &credential.fields {
            if !is_safe_resource_segment(&field.key) {
                return Err(format!(
                    "credential {} has invalid field key: {}",
                    credential.id, field.key
                )
                .into());
            }
            if !field_keys.insert(field.key.as_str()) {
                return Err(format!(
                    "credential {} has duplicate field: {}",
                    credential.id, field.key
                )
                .into());
            }
            if !matches!(
                field.field_type.trim(),
                "text" | "password" | "url" | "file" | "cookie"
            ) {
                return Err(format!(
                    "credential {} field {} has unsupported type: {}",
                    credential.id, field.key, field.field_type
                )
                .into());
            }
        }
    }
    Ok(())
}

/// Short-video creation is a local production workflow. Keep that boundary
/// enforced by the Agent as well as by the extension repository so a future
/// manifest edit cannot accidentally turn it into a Dashboard capability.
fn validate_independent_capability_contract(
    manifest: &PluginManifest,
) -> Result<(), Box<dyn Error>> {
    if !manifest
        .capabilities
        .iter()
        .any(|capability| capability.id.starts_with("short.video."))
    {
        return Ok(());
    }
    if manifest
        .permissions
        .iter()
        .any(|permission| permission == "network.dashboard.public")
    {
        return Err(
            "short.video.* capabilities cannot request network.dashboard.public; the workflow must remain independent"
                .into(),
        );
    }
    for capability in manifest
        .capabilities
        .iter()
        .filter(|capability| capability.id.starts_with("short.video."))
    {
        if capability.availability.trim().to_ascii_lowercase() != "local" {
            return Err(format!(
                "short.video.* capability {} must declare availability=local",
                capability.id
            )
            .into());
        }
    }
    Ok(())
}

pub(crate) fn validate_development_entry(
    plugin_path: &std::path::Path,
    manifest: &PluginManifest,
) -> Result<(), Box<dyn Error>> {
    if manifest.runtime != "process-jsonrpc-stdio" {
        return Err(format!(
            "unsupported development plugin runtime: {}",
            manifest.runtime
        )
        .into());
    }
    if manifest.entry.trim().is_empty() {
        return Err("development plugin entry is required".into());
    }
    let root = plugin_path.canonicalize()?;
    let relative = PathBuf::from(&manifest.entry);
    if relative.is_absolute() {
        return Err("development plugin entry must be relative".into());
    }
    let entry = root.join(relative).canonicalize()?;
    if !entry.starts_with(&root) || !entry.is_file() {
        return Err("development plugin entry must be a file inside the project directory".into());
    }
    Ok(())
}

fn is_safe_resource_segment(value: &str) -> bool {
    !value.is_empty()
        && crate::path_guard::is_safe_dir_name(value)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// 插件版本号会原样拼进 `versions/<版本>` 目录名，因此比"任意字符串"更严：
/// 字符集受限之外，还必须是文件系统会当成普通名字的那种（不是 `.`、`..`、
/// 也不是以点号结尾的名字，后者在 Windows 上会被规范化掉）。
///
/// 这里不强制三段式语义化版本：老包可能用 `1.0` 这类写法，装不上会变成
/// 用户侧的功能回归；真正要挡住的是"版本号把安装落点挪出插件目录"。
pub(crate) fn validate_plugin_version(version: &str) -> Result<(), Box<dyn Error>> {
    let trimmed = version.trim();
    if !crate::path_guard::is_safe_dir_name(trimmed)
        || !trimmed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+'))
    {
        return Err(format!("invalid plugin version: {version}").into());
    }
    Ok(())
}

fn relative_plugin_resource(
    root: &std::path::Path,
    relative: &str,
) -> Result<PathBuf, Box<dyn Error>> {
    let relative_path = PathBuf::from(relative);
    if relative.trim().is_empty() || relative_path.is_absolute() {
        return Err(format!("plugin resource entry must be relative: {relative}").into());
    }
    let resolved = root.join(relative_path).canonicalize()?;
    if !resolved.starts_with(root) {
        return Err(format!("plugin resource entry escapes plugin directory: {relative}").into());
    }
    Ok(resolved)
}

fn next_request_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    let sequence = REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("req_{millis}_{sequence}")
}

pub(crate) fn parse_plugin_manifest(content: &str) -> Result<PluginManifest, serde_json::Error> {
    let manifest: PluginManifest = serde_json::from_str(content.trim_start_matches('\u{feff}'))?;
    for credential in &manifest.credentials {
        let namespace = plugin_capability_namespace(&manifest);
        if credential.secure_import.is_some()
            && (!credential.id.starts_with(&format!(
                "{}.",
                namespace.split('.').next().unwrap_or_default()
            )) || credential
                .broker_capabilities
                .iter()
                .any(|id| !manifest.capabilities.iter().any(|c| &c.id == id)))
        {
            return Err(serde_json::Error::io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "secure credential declaration must stay in the extension namespace",
            )));
        }

        crate::app::secure_import::validate_declaration(credential).map_err(|_| {
            serde_json::Error::io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid secure credential declaration",
            ))
        })?;
        if let Some(binding) = &credential.workspace_binding {
            let namespace = plugin_capability_namespace(&manifest);
            if !binding
                .bind_capability
                .starts_with(&format!("{namespace}."))
                || binding.root_field.is_empty()
                || !manifest
                    .capabilities
                    .iter()
                    .any(|c| c.id == binding.bind_capability)
                || binding
                    .bound_capabilities
                    .iter()
                    .any(|id| !manifest.capabilities.iter().any(|c| &c.id == id))
                || binding.target_fields.len() > 16
                || binding.bound_capabilities.len() > 64
                || binding.target_fields.is_empty()
                || binding.target_fields.iter().any(|f| {
                    matches!(
                        f.as_str(),
                        "credential_ref" | "binding_revision" | "project_root" | "workspace_root"
                    )
                })
                || binding
                    .bound_capabilities
                    .iter()
                    .any(|id| !id.starts_with(&format!("{namespace}.")))
            {
                return Err(serde_json::Error::io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid workspace binding declaration",
                )));
            }
        }
    }
    if !matches!(manifest.package_role.as_str(), "application" | "extension") {
        return Err(serde_json::Error::io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "plugin package_role must be application or extension",
        )));
    }
    if !manifest.icon.trim().is_empty()
        && crate::app::extension_icons::validate_icon_reference(&manifest.icon).is_err()
    {
        return Err(serde_json::Error::io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "plugin icon must be a package-local PNG or WebP path",
        )));
    }
    Ok(manifest)
}

fn default_registry_kind() -> String {
    "plugin".to_string()
}

fn default_risk_level() -> String {
    "read_only".to_string()
}

fn default_plugin_capability_timeout() -> u64 {
    PLUGIN_TIMEOUT.as_secs()
}

fn plugin_invocation_timeout(capability: &PluginCapabilityManifest, input: &Value) -> Duration {
    // 第一方创作能力跑的是真实构建（go test/go build），工具内部封顶 10 分钟：
    // 清单没声明上限时要按创作上限走，而不是 30 秒的插件默认值。
    let maximum = if crate::extension_toolchain::is_authoring_capability(&capability.id) {
        capability
            .timeout_seconds
            .max(crate::extension_toolchain::AUTHORING_CAPABILITY_TIMEOUT.as_secs())
            .clamp(1, 60 * 60)
    } else {
        capability.timeout_seconds.clamp(1, 60 * 60)
    };
    let requested = input
        .get("timeout_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(maximum)
        .clamp(1, maximum);
    Duration::from_secs(requested)
}

fn default_true() -> bool {
    true
}

fn default_plugin_governance() -> String {
    "optional".to_string()
}

fn default_package_role() -> String {
    "extension".to_string()
}

fn default_plugin_author() -> String {
    "未知作者".to_string()
}

fn default_view_location() -> String {
    "plugin_navigation".to_string()
}

fn default_view_icon() -> String {
    "app-window".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_response_limit_keeps_independent_default_and_hard_cap() {
        for value in [None, Some("0"), Some("-1"), Some("invalid")] {
            assert_eq!(
                parse_plugin_response_limit(value),
                DEFAULT_MAX_PLUGIN_RESPONSE_BYTES
            );
        }
        assert_eq!(
            parse_plugin_response_limit(Some(" 12582912 ")),
            12 * 1024 * 1024
        );
        let too_large = usize::MAX.to_string();
        assert_eq!(
            parse_plugin_response_limit(Some(&too_large)),
            HARD_MAX_PLUGIN_RESPONSE_BYTES
        );
    }

    #[test]
    fn managed_observation_requires_exact_readonly_watch_opt_in() {
        let options = json!({"managed_observations":["test.job.watch","test.write"]});
        assert!(managed_observation_allowed(&options, "test.job.watch", "read_only").unwrap());
        assert!(managed_observation_allowed(&options, "test.job.watch", "write").is_err());
        assert!(managed_observation_allowed(&options, "test.write", "read_only").is_err());
        assert!(!managed_observation_allowed(&json!({}), "test.job.watch", "read_only").unwrap());
    }
    #[test]
    #[cfg(windows)]
    fn managed_observation_cancel_reaps_helpers_without_taskkill_delay() {
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject,
        };
        let mut command = crate::runtime::process::hidden_command("pwsh");
        command.args(["-NoProfile","-Command","$p=Start-Process pwsh -WindowStyle Hidden -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru;[Console]::WriteLine($p.Id);Start-Sleep -Seconds 60"]).stdout(Stdio::piped()).stderr(Stdio::null());
        let (mut child, tree) = crate::runtime::owned_tree::OwnedTree::spawn(&mut command).unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let helper = line.trim().parse::<u32>().unwrap();
        let handle =
            unsafe { windows_sys::Win32::System::Threading::OpenProcess(0x00100000, 0, helper) };
        assert!(!handle.is_null());
        let started = Instant::now();
        terminate_owned_plugin_child(&mut child, &mut Some(tree));
        let exited = unsafe { WaitForSingleObject(handle, 1000) };
        unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
        assert_eq!(exited, WAIT_OBJECT_0);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
    #[test]
    #[cfg(windows)]
    fn cancelled_one_shot_reaps_owned_helper_tree() {
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject,
        };
        let mut command = crate::runtime::process::hidden_command("pwsh");
        command.args(["-NoProfile","-Command","$p=Start-Process pwsh -WindowStyle Hidden -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru;[Console]::WriteLine($p.Id);Start-Sleep -Seconds 60"]).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let helper = line.trim().parse::<u32>().unwrap();
        let handle =
            unsafe { windows_sys::Win32::System::Threading::OpenProcess(0x00100000, 0, helper) };
        assert!(!handle.is_null());
        let started = Instant::now();
        terminate_plugin_child(&mut child);
        assert!(child.try_wait().unwrap().is_some());
        let exited = unsafe { WaitForSingleObject(handle, 2000) };
        unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
        assert_eq!(exited, WAIT_OBJECT_0, "one-shot helper leaked");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn response_identity_and_envelope_are_checked() {
        let id = json!("call-1");
        assert!(
            validate_plugin_response(&json!({"jsonrpc":"2.0","id":id,"result":null}), &id).is_ok()
        );
        for response in [
            json!({"jsonrpc":"1.0","id":id,"result":null}),
            json!({"jsonrpc":"2.0","id":"other","result":null}),
            json!({"jsonrpc":"2.0","id":id}),
            json!({"jsonrpc":"2.0","id":id,"result":null,"error":{}}),
        ] {
            assert!(validate_plugin_response(&response, &id).is_err());
        }
    }
    #[test]
    fn stderr_is_drained_after_capture_limit() {
        let mut input = std::io::Cursor::new(vec![b'x'; MAX_PLUGIN_STDERR_BYTES * 5]);
        drain_plugin_stderr(&mut input);
        assert_eq!(input.position(), (MAX_PLUGIN_STDERR_BYTES * 5) as u64);
    }
    #[test]
    fn blocked_io_honors_cancellation_and_deadline() {
        let (_sender, receiver) = mpsc::channel::<()>();
        let control = scheduler::Control::new(scheduler::Priority::Interactive);
        let _scope = scheduler::InvocationScope::enter(
            "cancel-test",
            scheduler::Priority::Interactive,
            Some(control.clone()),
        );
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            control.cancel();
        });
        let start = Instant::now();
        assert!(wait_plugin_io(&receiver, start + Duration::from_secs(5))
            .unwrap_err()
            .to_string()
            .contains("canceled"));
        assert!(start.elapsed() < Duration::from_secs(1));
        canceller.join().unwrap();
        drop(_scope);
        assert!(
            wait_plugin_io(&receiver, Instant::now() + Duration::from_millis(20))
                .unwrap_err()
                .to_string()
                .contains("deadline")
        );
    }

    #[test]
    fn plugin_invocation_limit_defaults_to_eight_and_accepts_positive_overrides() {
        assert_eq!(parse_plugin_invocation_limit(None), 8);
        for invalid in ["", "0", "-1", "invalid", "18446744073709551616"] {
            assert_eq!(parse_plugin_invocation_limit(Some(invalid)), 8);
        }
        assert_eq!(parse_plugin_invocation_limit(Some("2")), 2);
        assert_eq!(parse_plugin_invocation_limit(Some(" 12 ")), 12);
    }

    #[test]
    fn plugin_invocation_limit_releases_slots_after_a_call() {
        for configured in [None, Some("2"), Some("12")] {
            let limit = parse_plugin_invocation_limit(configured);
            let scheduler = std::sync::Arc::new(scheduler::Scheduler::new(limit));
            let mut calls: Vec<_> = (0..limit)
                .map(|index| {
                    scheduler
                        .acquire(
                            &format!("plugin-{index}"),
                            format!("call-{index}"),
                            scheduler::Priority::Interactive,
                            Duration::from_secs(1),
                            || false,
                        )
                        .unwrap()
                })
                .collect();
            assert!(scheduler
                .acquire(
                    "overflow",
                    "overflow".into(),
                    scheduler::Priority::Interactive,
                    Duration::from_millis(1),
                    || false
                )
                .is_err());

            drop(calls.pop());
            calls.push(
                scheduler
                    .acquire(
                        "replacement",
                        "replacement".into(),
                        scheduler::Priority::Interactive,
                        Duration::from_secs(1),
                        || false,
                    )
                    .unwrap(),
            );
            assert!(scheduler
                .acquire(
                    "overflow",
                    "overflow".into(),
                    scheduler::Priority::Interactive,
                    Duration::from_millis(1),
                    || false
                )
                .is_err());
            drop(calls);
            assert!(scheduler
                .acquire(
                    "released",
                    "released".into(),
                    scheduler::Priority::Interactive,
                    Duration::from_millis(50),
                    || false
                )
                .is_ok());
        }
    }

    #[test]
    fn plugin_manifest_requires_managed_storage_layout() {
        let manifest = r#"{
            "id":"com.test.storage","name":"Storage","version":"1.0.0",
            "runtime":"process-jsonrpc-stdio","entry":"plugin.exe"
        }"#;
        let error = parse_plugin_manifest(manifest).unwrap_err();
        assert!(error.to_string().contains("storage"));
    }

    #[test]
    fn package_role_defaults_to_extension_and_accepts_application() {
        let base = r#"{
            "id":"com.test.role","name":"Role","version":"1.0.0",
            "runtime":"process-jsonrpc-stdio","storage":"managed-v1","entry":"plugin.exe"
        }"#;
        let manifest = parse_plugin_manifest(base).unwrap();
        assert_eq!(manifest.package_role, "extension");

        let application = base.replace(
            r#""runtime":"process-jsonrpc-stdio""#,
            r#""runtime":"process-jsonrpc-stdio","package_role":"application""#,
        );
        let manifest = parse_plugin_manifest(&application).unwrap();
        assert_eq!(manifest.package_role, "application");
    }

    #[test]
    fn package_role_rejects_unknown_values() {
        let invalid = r#"{
            "id":"com.test.role","name":"Role","version":"1.0.0",
            "runtime":"process-jsonrpc-stdio","storage":"managed-v1","entry":"plugin.exe",
            "package_role":"media"
        }"#;
        let error = parse_plugin_manifest(invalid).unwrap_err();
        assert!(error.to_string().contains("package_role"));
    }

    #[test]
    fn authoring_capabilities_get_the_build_ceiling_not_the_plugin_default() {
        // 构建类能力跑真实 go test/go build（工具内部封顶 10 分钟）。清单没声明
        // 上限时，必须用创作上限，而不是 30 秒的插件默认值：否则一个 52 秒的
        // 单测套件永远建不出来，调用方只看到一句「请稍后重试」。
        let mut capability = PluginCapabilityManifest {
            id: "extension.plugin.build".to_string(),
            description: String::new(),
            input_schema: Value::Null,
            risk_level: default_risk_level(),
            availability: String::new(),
            timeout_seconds: default_plugin_capability_timeout(),
            broker_export: false,
            broker_write_scope: None,
        };
        assert_eq!(
            plugin_invocation_timeout(&capability, &Value::Null),
            crate::extension_toolchain::AUTHORING_CAPABILITY_TIMEOUT
        );

        // 清单显式声明了更大的上限时，按声明的走（仍受 1 小时硬上限约束）。
        capability.timeout_seconds = 3600;
        assert_eq!(
            plugin_invocation_timeout(&capability, &Value::Null),
            Duration::from_secs(3600)
        );

        // 普通插件能力保持原来的 30 秒默认。
        capability.id = "demo.echo".to_string();
        capability.timeout_seconds = default_plugin_capability_timeout();
        assert_eq!(
            plugin_invocation_timeout(&capability, &Value::Null),
            PLUGIN_TIMEOUT
        );
    }

    use super::*;
    use std::fs;

    #[test]
    fn credential_broker_requires_both_declarations_and_explicit_permission() {
        let mut plugin = builtin_plugin(
            "com.test.broker-gate",
            "Broker gate",
            "1.0.0",
            "test",
            &[],
            &["secret.broker.acquire"],
        );
        plugin.credentials = vec![PluginCredentialRequest {
            id: "demo.api".to_string(),
            label: "Demo API".to_string(),
            kind: "api_key".to_string(),
            fields: vec![PluginCredentialField {
                key: "api_key".to_string(),
                label: "API Key".to_string(),
                field_type: "password".to_string(),
                secret: true,
                required: true,
                placeholder: String::new(),
                help: String::new(),
            }],
            required: true,
            description: String::new(),
            docs_url: String::new(),
            verify_capability: String::new(),
            broker_capabilities: Vec::new(),
            secure_import: None,
            workspace_binding: None,
        }];
        let session =
            start_credential_broker_for_plugin(&plugin, "broker-gate.run", Duration::from_secs(5))
                .unwrap();
        assert!(session.is_some());
        drop(session);

        plugin.permissions.clear();
        assert!(start_credential_broker_for_plugin(
            &plugin,
            "broker-gate.run",
            Duration::from_secs(5),
        )
        .unwrap()
        .is_none());

        plugin.permissions.push("secret.broker.acquire".to_string());
        plugin.credentials.clear();
        assert!(start_credential_broker_for_plugin(
            &plugin,
            "broker-gate.run",
            Duration::from_secs(5),
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn capability_naming_gate_uses_the_plugin_namespace_and_adr_0119_rules() {
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "com.himind.work-log",
            "name": "工时日志工具",
            "version": "1.0.0",
            "storage": "managed-v1",
            "capabilities": [
                { "id": "work-log.project.path.map" },
                { "id": "work-log.project.mapPath" },
                { "id": "document.inspect" },
                { "id": "work-log.project.path.map.v1" }
            ]
        }))
        .expect("manifest");

        assert_eq!(plugin_capability_namespace(&manifest), "work-log");
        let issues = plugin_capability_naming_issues(&manifest);
        // 合规项不应出现在问题列表里。
        assert!(!issues
            .iter()
            .any(|item| item.starts_with("work-log.project.path.map:")));
        // 驼峰、丢命名空间、版本后缀都必须被抓到。
        assert!(
            issues.iter().any(|item| item.contains("mapPath")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|item| item.contains("document.inspect") && item.contains("命名空间")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|item| item.contains("版本不得进入能力 ID")),
            "{issues:?}"
        );

        // 显式声明的命名空间优先于 ID slug 推导。
        let declared: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "com.himind.image-optimizer",
            "name": "图片优化工具",
            "version": "1.0.0",
            "storage": "managed-v1",
            "capability_namespace": "image-optimizer",
            "capabilities": [{ "id": "image-optimizer.optimize" }]
        }))
        .unwrap();
        assert_eq!(plugin_capability_namespace(&declared), "image-optimizer");
        assert!(plugin_capability_naming_issues(&declared).is_empty());
        // 未声明命名空间时，内核领域注册表内的共享域同样放行（例如 extension.*）。
        let shared: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "com.himind.extension-development-tools",
            "name": "扩展开发工具",
            "version": "1.0.0",
            "storage": "managed-v1",
            "capabilities": [{ "id": "extension.plugin.validate" }]
        }))
        .unwrap();
        assert!(
            plugin_capability_naming_issues(&shared).is_empty(),
            "{:?}",
            plugin_capability_naming_issues(&shared)
        );

        // 多段命名空间按整段前缀匹配：同名首段但不完整的前缀要拦下。
        let multi: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "com.himind.wechat-miniprogram-tools",
            "name": "微信小程序工具",
            "version": "1.0.0",
            "storage": "managed-v1",
            "capability_namespace": "wechat.miniprogram",
            "capabilities": [
                { "id": "wechat.miniprogram.code.upload" },
                { "id": "wechat.code.upload" }
            ]
        }))
        .unwrap();
        let multi_issues = plugin_capability_naming_issues(&multi);
        assert!(
            !multi_issues
                .iter()
                .any(|item| item.starts_with("wechat.miniprogram.code.upload:")),
            "{multi_issues:?}"
        );
        assert!(
            multi_issues
                .iter()
                .any(|item| item.starts_with("wechat.code.upload:")),
            "{multi_issues:?}"
        );

        // 一旦显式声明了命名空间，其它内核域也不能越界使用。
        let mismatched: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "com.himind.work-log",
            "name": "工时日志工具",
            "version": "1.0.0",
            "storage": "managed-v1",
            "capability_namespace": "work-log",
            "capabilities": [{ "id": "media.image.generate" }]
        }))
        .unwrap();
        assert!(plugin_capability_naming_issues(&mismatched)
            .iter()
            .any(|item| item.contains("capability_namespace")));
    }

    #[test]
    fn capability_conflicts_cover_manifest_duplicates_and_occupied_ids() {
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "com.himind.work-log",
            "name": "工时日志工具",
            "version": "1.0.0",
            "storage": "managed-v1",
            "capabilities": [
                { "id": "work-log.entry.list" },
                { "id": "work-log.entry.list" },
                { "id": "system.health" },
                { "id": "work-log.entry.upsert" }
            ]
        }))
        .unwrap();

        let mut occupied = BTreeMap::new();
        occupied.insert("system.health".to_string(), "内核内置能力".to_string());
        occupied.insert(
            "work-log.entry.read".to_string(),
            "插件 com.himind.work-log-collector".to_string(),
        );

        let issues = plugin_capability_conflict_issues(&manifest, &occupied);
        assert!(
            issues
                .iter()
                .any(|item| item.contains("同一插件内重复声明")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|item| item.contains("system.health") && item.contains("内核内置能力")),
            "{issues:?}"
        );
        // 未被占用的 ID 不报；占用集里没被清单引用的 ID 也不报。
        assert!(
            !issues
                .iter()
                .any(|item| item.contains("work-log.entry.upsert")),
            "{issues:?}"
        );
        assert_eq!(issues.len(), 2, "{issues:?}");

        // 完全干净的清单必须零问题。
        let clean: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "com.himind.work-log",
            "name": "工时日志工具",
            "version": "1.0.0",
            "storage": "managed-v1",
            "capabilities": [{ "id": "work-log.entry.upsert" }]
        }))
        .unwrap();
        assert!(plugin_capability_conflict_issues(&clean, &occupied).is_empty());
    }

    #[test]
    fn capability_timeout_respects_the_declared_upper_bound() {
        let capability = PluginCapabilityManifest {
            id: "example.long".to_string(),
            description: String::new(),
            input_schema: serde_json::json!({}),
            risk_level: "process".to_string(),
            availability: "local".to_string(),
            timeout_seconds: 1800,
            broker_export: false,
            broker_write_scope: None,
        };
        assert_eq!(
            plugin_invocation_timeout(&capability, &serde_json::json!({})).as_secs(),
            1800
        );
        assert_eq!(
            plugin_invocation_timeout(&capability, &serde_json::json!({"timeout_seconds": 600}))
                .as_secs(),
            600
        );
        assert_eq!(
            plugin_invocation_timeout(&capability, &serde_json::json!({"timeout_seconds": 7200}))
                .as_secs(),
            1800
        );
    }

    #[test]
    fn ignores_registry_support_directories_without_plugin_manifest() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-scan-test-{}", next_request_id()));
        let candidates = root.join("candidates");
        let installed = root.join("com.himind.example").join("current");
        fs::create_dir_all(&candidates).unwrap();
        fs::create_dir_all(&installed).unwrap();
        fs::write(installed.join("plugin.json"), "{}").unwrap();

        assert!(!is_plugin_install_directory(&candidates));
        assert!(is_plugin_install_directory(installed.parent().unwrap()));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn installed_plugin_item_includes_release_notes() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-release-notes-{}", next_request_id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("plugin.json"),
            r#"{"id":"com.himind.release-notes-test","name":"更新说明测试","version":"1.2.3","storage":"managed-v1","release_notes":"新增本机详情更新说明。"}"#,
        )
        .unwrap();

        let item = read_plugin_item(root.clone(), false);
        assert_eq!(item.version, "1.2.3");
        assert_eq!(item.release_notes, "新增本机详情更新说明。");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn required_plugin_dependency_blocks_missing_or_old_provider() {
        let dependent = builtin_plugin(
            "com.example.dependent",
            "依赖测试",
            "1.0.0",
            "依赖测试",
            &[],
            &[],
        );
        let mut dependent = dependent;
        dependent.plugin_dependencies = vec![PluginDependencyManifest {
            plugin_id: "com.example.provider".to_string(),
            required: true,
            min_version: "2.0.0".to_string(),
        }];

        let missing = plugin_dependency_issues(&dependent, &[]);
        assert_eq!(missing, vec!["缺少必需插件 com.example.provider"]);

        let mut old = builtin_plugin(
            "com.example.provider",
            "能力提供者",
            "1.0.0",
            "能力提供者",
            &[],
            &[],
        );
        old.version = "1.0.0".to_string();
        let outdated = plugin_dependency_issues(&dependent, &[old]);
        assert_eq!(outdated, vec!["插件 com.example.provider 版本低于 2.0.0"]);
    }

    #[test]
    fn optional_plugin_dependency_does_not_block_runtime() {
        let mut dependent = builtin_plugin(
            "com.example.dependent",
            "可选依赖测试",
            "1.0.0",
            "可选依赖测试",
            &[],
            &[],
        );
        dependent.plugin_dependencies = vec![PluginDependencyManifest {
            plugin_id: "com.example.optional".to_string(),
            required: false,
            min_version: "1.0.0".to_string(),
        }];

        assert!(plugin_dependency_issues(&dependent, &[]).is_empty());
    }

    #[test]
    fn required_plugin_dependency_cycle_blocks_every_cycle_member() {
        let mut first =
            builtin_plugin("com.example.first", "第一个插件", "1.0.0", "测试", &[], &[]);
        first.plugin_dependencies = vec![PluginDependencyManifest {
            plugin_id: "com.example.second".to_string(),
            required: true,
            min_version: "1.0.0".to_string(),
        }];
        let mut second = builtin_plugin(
            "com.example.second",
            "第二个插件",
            "1.0.0",
            "测试",
            &[],
            &[],
        );
        second.plugin_dependencies = vec![PluginDependencyManifest {
            plugin_id: "com.example.first".to_string(),
            required: true,
            min_version: "1.0.0".to_string(),
        }];
        let mut upstream = builtin_plugin(
            "com.example.upstream",
            "上游插件",
            "1.0.0",
            "测试",
            &[],
            &[],
        );
        upstream.plugin_dependencies = vec![PluginDependencyManifest {
            plugin_id: "com.example.first".to_string(),
            required: true,
            min_version: "1.0.0".to_string(),
        }];

        let issues = plugin_dependency_cycle_issues(&[first, second, upstream]);
        assert_eq!(issues.len(), 2);
        assert!(issues.contains_key("com.example.first"));
        assert!(issues.contains_key("com.example.second"));
        assert!(!issues.contains_key("com.example.upstream"));
        assert!(issues["com.example.first"]
            .contains("com.example.first -> com.example.second -> com.example.first"));
    }

    #[test]
    fn mixed_plugin_remains_visible_when_it_has_local_capabilities() {
        let manifest = parse_plugin_manifest(
            r#"{
            "id":"com.himind.mixed-test",
            "name":"混合能力测试",
            "version":"1.0.0",
            "storage":"managed-v1",
            "permissions":["network.dashboard.public"],
            "capabilities":[
                {"id":"mixed.inspect","availability":"local"},
                {"id":"mixed.publish","availability":"control_plane"}
            ]
        }"#,
        )
        .unwrap();
        assert_eq!(manifest_availability(&manifest), "local");
    }

    #[test]
    fn short_video_manifest_is_required_to_be_local_only() {
        let local = parse_plugin_manifest(
            r#"{
            "id":"com.himind.short-video-test",
            "name":"短视频测试",
            "version":"1.0.0",
            "storage":"managed-v1",
            "capabilities":[{"id":"short.video.project.create","availability":"local"}]
        }"#,
        )
        .unwrap();
        assert!(validate_independent_capability_contract(&local).is_ok());

        let dashboard = parse_plugin_manifest(
            r#"{
            "id":"com.himind.short-video-dashboard-test",
            "name":"短视频测试",
            "version":"1.0.0",
            "storage":"managed-v1",
            "capabilities":[{"id":"short.video.project.create","availability":"control_plane"}]
        }"#,
        )
        .unwrap();
        assert!(validate_independent_capability_contract(&dashboard).is_err());

        let permission = parse_plugin_manifest(
            r#"{
            "id":"com.himind.short-video-permission-test",
            "name":"短视频测试",
            "version":"1.0.0",
            "storage":"managed-v1",
            "permissions":["network.dashboard.public"],
            "capabilities":[{"id":"short.video.project.create","availability":"local"}]
        }"#,
        )
        .unwrap();
        assert!(validate_independent_capability_contract(&permission).is_err());
    }

    #[test]
    fn dashboard_only_plugin_is_control_plane() {
        let manifest = parse_plugin_manifest(
            r#"{
            "id":"com.himind.dashboard-test",
            "name":"控制面能力测试",
            "version":"1.0.0",
            "storage":"managed-v1",
            "permissions":["network.dashboard.public"],
            "capabilities":[{"id":"dashboard.read","availability":"control_plane"}]
        }"#,
        )
        .unwrap();
        assert_eq!(manifest_availability(&manifest), "control_plane");
    }

    #[test]
    fn dashboard_url_is_injected_only_for_permitted_control_plane_capabilities() {
        let root = std::env::temp_dir().join(format!(
            "agent-plugin-dashboard-environment-{}",
            next_request_id()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("plugin.json"),
            r#"{
                "id":"com.himind.dashboard-environment-test",
                "name":"控制面环境测试",
                "version":"1.0.0",
                "runtime":"process-jsonrpc-stdio","storage":"managed-v1",
                "permissions":["network.dashboard.public"],
                "capabilities":[
                    {"id":"distribution.resolve","availability":"control_plane"},
                    {"id":"distribution.inspect","availability":"local"}
                ]
            }"#,
        )
        .unwrap();
        let plugin = read_plugin_item(root.clone(), false);
        let resolve = plugin
            .capabilities
            .iter()
            .find(|item| item.id == "distribution.resolve")
            .unwrap();
        let inspect = plugin
            .capabilities
            .iter()
            .find(|item| item.id == "distribution.inspect")
            .unwrap();

        assert_eq!(
            trusted_plugin_dashboard_url(&plugin, resolve, Some("https://dashboard.example")),
            Some("https://dashboard.example")
        );
        assert_eq!(
            trusted_plugin_dashboard_url(&plugin, inspect, Some("https://dashboard.example")),
            None
        );
        assert_eq!(trusted_plugin_dashboard_url(&plugin, resolve, None), None);

        let mut unpermitted = plugin.clone();
        unpermitted.permissions.clear();
        assert_eq!(
            trusted_plugin_dashboard_url(&unpermitted, resolve, Some("https://dashboard.example")),
            None
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extension_development_is_available_as_a_builtin_plugin() {
        // 内部架构保持「插件结构」：注册表里有一个内置条目、能力清单可读、
        // 且它不允许被卸载/停用；同一个 ID 不再有外置提供方。
        let items = builtin_plugin_items();
        let item = items
            .iter()
            .find(|item| item.id == "com.himind.extension-development-tools")
            .expect("内置扩展开发工具条目必须存在（与外置插件同 ID）");
        assert_eq!(item.source, "builtin");
        assert_eq!(item.availability, "local");
        assert_eq!(item.runtime, "builtin");
        assert_eq!(
            item.capabilities.len(),
            crate::extension_toolchain::BUILTIN_CAPABILITIES.len(),
            "内置条目只登记内核真正实现的能力"
        );
        // 同一 ID 只允许一个身份：内置条目恒定胜出，外部同 ID 副本被忽略。
        assert_eq!(item.source, "builtin");
    }

    #[test]
    fn workspace_registry_is_available_as_a_builtin_plugin() {
        // 与扩展开发工具同一形态：注册表里有条目、能力由内核实现、
        // 不受「哪些外部插件装了」影响。
        let items = builtin_plugin_items();
        let item = items
            .iter()
            .find(|item| item.id == "com.himind.workspace-registry")
            .expect("内置工作区登记插件条目必须存在");
        assert_eq!(item.source, "builtin");
        assert_eq!(item.kind, "plugin");
        assert_eq!(item.availability, "local");
        assert_eq!(item.runtime, "builtin");
        assert_eq!(item.version, crate::workspace_registry::CAPABILITY_VERSION);
        assert_eq!(
            item.capabilities.len(),
            10,
            "10 条通用 workspace.registry.* 能力都应在这个条目里"
        );
        for capability in &item.capabilities {
            assert!(
                capability.id.starts_with("workspace.registry."),
                "能力必须落在声明的命名空间内：{}",
                capability.id
            );
        }
    }

    #[test]
    fn builtin_entries_are_classified_and_never_empty() {
        for item in builtin_plugin_items() {
            assert!(
                matches!(item.kind.as_str(), "plugin" | "connector" | "provider"),
                "{} 的内置条目缺少合法 kind: {}",
                item.id,
                item.kind
            );
            // 除控制面 provider 外，内置条目必须有能力；不允许"空插件"。
            if item.kind != "provider" {
                assert!(
                    !item.capabilities.is_empty(),
                    "{} 是 {} 却没有声明任何能力",
                    item.id,
                    item.kind
                );
            }
        }
        assert!(
            !builtin_plugin_items()
                .iter()
                .any(|item| item.id == "com.himind.builtin.smb"),
            "SMB 空壳条目应已移除"
        );
    }

    #[test]
    fn builtin_plugin_versions_track_their_capability_contracts() {
        let items = builtin_plugin_items();
        let development = items
            .iter()
            .find(|item| item.id == "com.himind.extension-development-tools")
            .unwrap();
        assert_eq!(
            development.version,
            crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION
        );
        let distribution = items
            .iter()
            .find(|item| item.id == "com.himind.software-distribution")
            .unwrap();
        assert_eq!(
            distribution.version,
            crate::distribution_native::SOFTWARE_DISTRIBUTION_PLUGIN_VERSION
        );
    }

    #[test]
    fn builtin_identity_wins_over_external_duplicate_regardless_of_order() {
        let builtin = builtin_plugin_items()
            .into_iter()
            .find(|item| item.id == "com.himind.extension-development-tools")
            .unwrap();
        let mut external = builtin.clone();
        external.source = "local".to_string();
        external.version = "99.0.0".to_string();
        external.name = "外置同 ID 副本".to_string();

        for items in [
            vec![builtin.clone(), external.clone()],
            vec![external, builtin.clone()],
        ] {
            let deduped = dedupe_plugins_by_id(items);
            assert_eq!(deduped.len(), 1, "同一 ID 只能留下一个条目");
            assert_eq!(deduped[0].source, "builtin");
            assert_eq!(deduped[0].name, builtin.name);
        }
    }

    #[test]
    fn independent_registry_hides_control_plane_builtins() {
        let registry = registry_json_for_control_plane(false).unwrap();
        let items = registry["items"].as_array().unwrap();
        assert!(items
            .iter()
            .any(|item| item["id"] == "com.himind.builtin.svn"));
        assert!(!items
            .iter()
            .any(|item| item["id"] == "com.himind.dashboard-business"));
        assert!(!items
            .iter()
            .any(|item| item["id"] == "com.himind.knowledge"));
        assert!(!items
            .iter()
            .any(|item| item["id"] == "com.himind.workbench.dashboard"));
        assert_eq!(registry["total"].as_u64().unwrap(), items.len() as u64);
    }

    #[test]
    fn plugin_health_opens_at_threshold_and_clears_on_success() {
        let root = std::env::temp_dir().join(format!("agent-plugin-health-{}", next_request_id()));
        fs::create_dir_all(&root).unwrap();

        record_plugin_failure(&root, "first failure");
        record_plugin_failure(&root, "second failure");
        assert!(read_plugin_health(&root).failure_count < PLUGIN_FAILURE_THRESHOLD);

        record_plugin_failure(&root, "third failure");
        let health = read_plugin_health(&root);
        assert_eq!(health.failure_count, PLUGIN_FAILURE_THRESHOLD);
        assert!(health.last_error.as_deref() == Some("third failure"));

        clear_plugin_health(&root);
        assert_eq!(read_plugin_health(&root).failure_count, 0);
        let _ = fs::remove_dir_all(root);
    }

    /// 熔断是"冷却"而不是"封禁"：冷却窗口内拒绝调用，窗口结束后重新放行，
    /// 让下一次调用有机会成功并把插件带回可用状态。
    #[test]
    fn plugin_breaker_reopens_after_cooldown() {
        let cooling = PluginHealth {
            failure_count: PLUGIN_FAILURE_THRESHOLD,
            last_failure_at: Some(unix_now()),
            last_error: Some("plugin timed out after 30 seconds".to_string()),
        };
        assert!(circuit_is_open(&cooling));

        let cooled_down = PluginHealth {
            last_failure_at: Some(unix_now() - PLUGIN_BREAKER_COOLDOWN.as_secs() - 1),
            ..cooling.clone()
        };
        assert!(!circuit_is_open(&cooled_down));

        let below_threshold = PluginHealth {
            failure_count: PLUGIN_FAILURE_THRESHOLD - 1,
            ..cooling
        };
        assert!(!circuit_is_open(&below_threshold));
    }

    #[test]
    fn legacy_plugin_view_defaults_to_quick_access_metadata() {
        let manifest = parse_plugin_manifest(
            r#"{
                "id":"com.himind.legacy-view",
                "name":"旧版视图插件",
                "version":"1.0.0",
                "storage":"managed-v1",
                "contributes": {
                    "views": [{
                        "id":"legacy.main",
                        "title":"旧版工具",
                        "entry":"ui/index.html"
                    }]
                }
            }"#,
        )
        .unwrap();

        let view = manifest.contributes.views.first().unwrap();
        assert_eq!(view.short_title, "");
        assert_eq!(view.icon, "app-window");
        assert!(view.quick_access);
        assert_eq!(view.order, 0);
        assert_eq!(view.location, "plugin_navigation");
    }

    #[test]
    fn plugin_view_can_opt_out_of_quick_access() {
        let manifest = parse_plugin_manifest(
            r#"{
                "id":"com.himind.hidden-view",
                "name":"隐藏快捷入口插件",
                "version":"1.0.0",
                "storage":"managed-v1",
                "contributes": {
                    "views": [{
                        "id":"hidden.main",
                        "title":"隐藏工具",
                        "short_title":"隐藏",
                        "icon":"video",
                        "quick_access":false,
                        "order":42,
                        "location":"host_panel",
                        "entry":"ui/index.html"
                    }]
                }
            }"#,
        )
        .unwrap();

        let view = manifest.contributes.views.first().unwrap();
        assert_eq!(view.short_title, "隐藏");
        assert_eq!(view.icon, "video");
        assert!(!view.quick_access);
        assert_eq!(view.order, 42);
        assert_eq!(view.location, "host_panel");
    }

    #[test]
    fn accepts_html_view_inside_plugin_root() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-view-test-{}", next_request_id()));
        fs::create_dir_all(root.join("ui")).unwrap();
        fs::write(root.join("ui/index.html"), "<html></html>").unwrap();
        let mut manifest = PluginManifest {
            icon: String::new(),
            id: "demo.view".to_string(),
            name: "Demo".to_string(),
            author: "测试作者".to_string(),
            description: String::new(),
            release_notes: "测试插件视图。".to_string(),
            version: "1.0.0".to_string(),
            entry: "plugin.exe".to_string(),
            runtime: "process-jsonrpc-stdio".to_string(),
            storage: storage::StorageLayout::ManagedV1,
            min_agent_version: String::new(),
            categories: Vec::new(),
            governance: "optional".to_string(),
            package_role: default_package_role(),
            capability_namespace: String::new(),
            capabilities: vec![PluginCapabilityManifest {
                id: "preview.dev.start".to_string(),
                description: String::new(),
                input_schema: serde_json::json!({"type":"object","properties":{"project_root":{"type":"string"}}}),
                risk_level: "local_write".to_string(),
                availability: "local".to_string(),
                timeout_seconds: 30,
                broker_export: false,
                broker_write_scope: None,
            }],
            credentials: Vec::new(),
            permissions: Vec::new(),
            plugin_dependencies: Vec::new(),
            capability_dependencies: Vec::new(),
            environment: Vec::new(),
            contributes: PluginContributions {
                help: None,
                views: vec![PluginViewContribution {
                    id: "demo.view.main".to_string(),
                    title: "Demo".to_string(),
                    short_title: String::new(),
                    icon: default_view_icon(),
                    quick_access: true,
                    primary: false,
                    order: 0,
                    location: "plugin_navigation".to_string(),
                    entry: "ui/index.html".to_string(),
                    external_capabilities: Vec::new(),
                    conversation_preview: Some(PluginConversationPreviewContribution {
                        title: "Preview".to_string(),
                        schema: CONVERSATION_PREVIEW_SCHEMA.to_string(),
                        tool_path: None,
                        start_capability: "preview.dev.start".to_string(),
                        status_capability: "preview.dev.start".to_string(),
                        stop_capability: None,
                        build_capability: None,
                        verify_capability: None,
                        project_root_field: "project_root".to_string(),
                    }),
                    presentation: None,
                }],
                commands: Vec::new(),
            },
        };

        let validation = validate_manifest_contributions(&root, &manifest);
        assert!(validation.is_ok(), "{validation:?}");
        manifest.contributes.views[0]
            .conversation_preview
            .as_mut()
            .unwrap()
            .stop_capability = Some("preview.dev.missing".to_string());
        assert!(validate_manifest_contributions(&root, &manifest).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn broker_capability_dependencies_allow_explicit_workspace_services() {
        let workspace_candidate = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".himind")
            .join("test-tmp")
            .join(format!(
                "agent-plugin-broker-dependency-test-{}",
                next_request_id()
            ));
        fs::create_dir_all(&workspace_candidate).unwrap();
        let root = workspace_candidate;
        let manifest = PluginManifest {
            icon: String::new(),
            id: "com.test.work-log".to_string(),
            name: "Work log".to_string(),
            author: "Test".to_string(),
            description: String::new(),
            release_notes: "Test broker capability dependencies.".to_string(),
            version: "1.0.0".to_string(),
            entry: "plugin.exe".to_string(),
            runtime: "process-jsonrpc-stdio".to_string(),
            storage: storage::StorageLayout::ManagedV1,
            min_agent_version: String::new(),
            categories: Vec::new(),
            governance: "optional".to_string(),
            package_role: default_package_role(),
            capability_namespace: "work-log".to_string(),
            capabilities: Vec::new(),
            credentials: Vec::new(),
            permissions: Vec::new(),
            plugin_dependencies: Vec::new(),
            capability_dependencies: vec![
                "workspace.session.activity".to_string(),
                "workspace.session.sources".to_string(),
                "workspace.session.list".to_string(),
                "workspace.session.messages".to_string(),
                "workspace.registry.project.list".to_string(),
                "workspace.registry.context.get".to_string(),
                "workspace.registry.project.upsert".to_string(),
                "workspace.registry.path.bind".to_string(),
                "media.image.generate".to_string(),
            ],
            environment: Vec::new(),
            contributes: PluginContributions::default(),
        };

        assert!(validate_manifest_contributions(&root, &manifest).is_ok());
        assert!(validate_external_capability_pattern("workspace.session.activity").is_err());

        let mut invalid_dependency = manifest;
        for pattern in [
            "workspace.session.*",
            "workspace.*",
            "*",
            "workspace.session.activity.*.bad",
            "workspace.session.activity bad",
            "media.*.generate",
            "media..generate",
        ] {
            invalid_dependency.capability_dependencies = vec![pattern.to_string()];
            assert!(
                validate_manifest_contributions(&root, &invalid_dependency).is_err(),
                "unexpected broker authorization for {pattern}"
            );
        }
        for id in [
            "workspace.registry.resolve",
            "workspace.registry.project.delete",
            "system.health",
            "market.install",
        ] {
            assert!(!broker_host_capability_allowed(id));
        }
        invalid_dependency.capability_dependencies = vec![
            "workspace.session.sources".to_string(),
            "workspace.session.sources".to_string(),
        ];
        assert!(validate_manifest_contributions(&root, &invalid_dependency)
            .unwrap_err()
            .to_string()
            .contains("duplicate capability dependency"));
        invalid_dependency.capability_dependencies =
            vec!["workspace.session.sources".to_string(); 65];
        assert!(validate_manifest_contributions(&root, &invalid_dependency)
            .unwrap_err()
            .to_string()
            .contains("at most 64"));
        let _ = fs::remove_dir_all(root);
    }

    /// 版本号会被拼成 `versions/<版本>`：`..` 之类会改变落点的写法必须在清单
    /// 校验阶段就被拒，而不是等到拼接路径时才被文件系统解释成上级目录。
    #[test]
    fn rejects_version_that_escapes_the_version_directory() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-version-test-{}", next_request_id()));
        fs::create_dir_all(&root).unwrap();
        let mut manifest = PluginManifest {
            icon: String::new(),
            id: "demo.version".to_string(),
            name: "Demo".to_string(),
            author: "测试作者".to_string(),
            description: String::new(),
            release_notes: "测试插件版本号。".to_string(),
            version: "1.0.0".to_string(),
            entry: "plugin.exe".to_string(),
            runtime: "process-jsonrpc-stdio".to_string(),
            storage: storage::StorageLayout::ManagedV1,
            min_agent_version: String::new(),
            categories: Vec::new(),
            governance: "optional".to_string(),
            package_role: default_package_role(),
            capability_namespace: String::new(),
            capabilities: Vec::new(),
            credentials: Vec::new(),
            permissions: Vec::new(),
            plugin_dependencies: Vec::new(),
            capability_dependencies: Vec::new(),
            environment: Vec::new(),
            contributes: PluginContributions::default(),
        };
        assert!(validate_manifest_contributions(&root, &manifest).is_ok());

        for version in [".", "..", "...", "1.0.0.", "..\\..\\escaped", "../escaped"] {
            manifest.version = version.to_string();
            assert!(
                validate_plugin_version(version).is_err(),
                "{version:?} 不该通过版本号校验"
            );
            assert!(
                validate_manifest_contributions(&root, &manifest).is_err(),
                "{version:?} 不该通过插件清单校验"
            );
        }
        manifest.version = "0.0.0+sha.abcdef123456".to_string();
        assert!(
            validate_manifest_contributions(&root, &manifest).is_ok(),
            "标准包用内容摘要生成的版本号必须继续可用"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_non_html_view_entry() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-view-test-{}", next_request_id()));
        fs::create_dir_all(root.join("ui")).unwrap();
        fs::write(root.join("ui/index.js"), "console.log(1)").unwrap();
        let manifest = PluginManifest {
            icon: String::new(),
            id: "demo.view".to_string(),
            name: "Demo".to_string(),
            author: "测试作者".to_string(),
            description: String::new(),
            release_notes: "测试插件视图。".to_string(),
            version: "1.0.0".to_string(),
            entry: "plugin.exe".to_string(),
            runtime: "process-jsonrpc-stdio".to_string(),
            storage: storage::StorageLayout::ManagedV1,
            min_agent_version: String::new(),
            categories: Vec::new(),
            governance: "optional".to_string(),
            package_role: default_package_role(),
            capability_namespace: String::new(),
            capabilities: Vec::new(),
            credentials: Vec::new(),
            permissions: Vec::new(),
            plugin_dependencies: Vec::new(),
            capability_dependencies: Vec::new(),
            environment: Vec::new(),
            contributes: PluginContributions {
                help: None,
                views: vec![PluginViewContribution {
                    id: "demo.view.main".to_string(),
                    title: "Demo".to_string(),
                    short_title: String::new(),
                    icon: default_view_icon(),
                    quick_access: true,
                    primary: false,
                    order: 0,
                    location: "plugin_navigation".to_string(),
                    entry: "ui/index.js".to_string(),
                    external_capabilities: Vec::new(),
                    conversation_preview: None,
                    presentation: None,
                }],
                commands: Vec::new(),
            },
        };

        assert!(validate_manifest_contributions(&root, &manifest).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_view_path_escape() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-view-test-{}", next_request_id()));
        fs::create_dir_all(&root).unwrap();
        let outside = root.parent().unwrap().join(format!(
            "agent-plugin-view-outside-{}.html",
            next_request_id()
        ));
        fs::write(&outside, "<html></html>").unwrap();
        let manifest = PluginManifest {
            icon: String::new(),
            id: "demo.view".to_string(),
            name: "Demo".to_string(),
            author: "测试作者".to_string(),
            description: String::new(),
            release_notes: "测试插件视图。".to_string(),
            version: "1.0.0".to_string(),
            entry: "plugin.exe".to_string(),
            runtime: "process-jsonrpc-stdio".to_string(),
            storage: storage::StorageLayout::ManagedV1,
            min_agent_version: String::new(),
            categories: Vec::new(),
            governance: "optional".to_string(),
            package_role: default_package_role(),
            capability_namespace: String::new(),
            capabilities: Vec::new(),
            credentials: Vec::new(),
            permissions: Vec::new(),
            plugin_dependencies: Vec::new(),
            capability_dependencies: Vec::new(),
            environment: Vec::new(),
            contributes: PluginContributions {
                help: None,
                views: vec![PluginViewContribution {
                    id: "demo.view.main".to_string(),
                    title: "Demo".to_string(),
                    short_title: String::new(),
                    icon: default_view_icon(),
                    quick_access: true,
                    primary: false,
                    order: 0,
                    location: "plugin_navigation".to_string(),
                    entry: format!("../{}", outside.file_name().unwrap().to_string_lossy()),
                    external_capabilities: Vec::new(),
                    conversation_preview: None,
                    presentation: None,
                }],
                commands: Vec::new(),
            },
        };

        assert!(validate_manifest_contributions(&root, &manifest).is_err());
        let _ = fs::remove_file(outside);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn accepts_windows_plugin_ui_origin() {
        for scheme in ["http", "https"] {
            let url = url::Url::parse(&format!(
                "{scheme}://plugin-ui.localhost/demo.multi-cap/demo.multi-cap.overview/ui/index.html"
            ))
            .unwrap();
            assert!(is_plugin_ui_origin(&url));
        }
    }

    #[test]
    fn rejects_unrelated_plugin_ui_origin() {
        let url = url::Url::parse(
            "https://example.com/demo.multi-cap/demo.multi-cap.overview/ui/index.html",
        )
        .unwrap();
        assert!(!is_plugin_ui_origin(&url));
    }

    #[test]
    fn allows_webview_initial_blank_navigation() {
        let url = url::Url::parse("about:blank").unwrap();
        assert!(is_plugin_ui_navigation(&url));
    }

    #[test]
    fn validates_required_and_unknown_plugin_input_properties() {
        let schema = json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "page": { "type": "integer", "minimum": 1 }
            },
            "required": ["query"],
            "additionalProperties": false
        });

        assert!(validate_input_schema(&schema, &json!({ "query": "rust", "page": 1 })).is_ok());
        assert!(validate_input_schema(&schema, &json!({})).is_err());
        assert!(
            validate_input_schema(&schema, &json!({ "query": "rust", "extra": true })).is_err()
        );
        assert!(validate_input_schema(&schema, &json!({ "query": "rust", "page": 0 })).is_err());
    }

    #[test]
    fn rejects_plugin_input_with_wrong_property_type() {
        let schema = json!({
            "type": "object",
            "properties": { "query": { "type": "string" } },
            "required": ["query"]
        });

        assert!(validate_input_schema(&schema, &json!({ "query": 42 })).is_err());
    }

    #[test]
    fn registers_and_unregisters_development_plugin_without_deleting_source() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-dev-test-{}", next_request_id()));
        let project = root.join("project");
        let registry = root.join("plugin-development.json");
        fs::create_dir_all(project.join("bin")).unwrap();
        fs::write(project.join("bin/demo.exe"), "test executable").unwrap();
        fs::write(
            project.join("plugin.json"),
            r#"{"id":"demo.development","name":"Demo","version":"1.0.0","runtime":"process-jsonrpc-stdio","storage":"managed-v1","entry":"bin/demo.exe"}"#,
        )
        .unwrap();

        assert_eq!(
            register_development_plugin_at(&project, &registry).unwrap(),
            "demo.development"
        );
        assert_eq!(development_plugins_at(&registry).len(), 1);
        let item = read_plugin_item(project.clone(), true);
        assert_eq!(item.entry, "bin/demo.exe");
        assert_eq!(item.entry_size, Some(15));
        assert!(item.entry_modified_at.is_some());
        unregister_development_plugin_at("demo.development", &registry).unwrap();
        assert!(development_plugins_at(&registry).is_empty());
        assert!(project.join("plugin.json").exists());
        let _ = fs::remove_dir_all(root);
    }

    /// 一个 Agent 可以同时服务多个工作区会话，每个会话都在登记自己的开发插件。
    /// 并发登记不允许丢条目，也不允许出现读不到的中间态。
    #[test]
    fn concurrent_development_plugin_registrations_lose_nothing() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-dev-concurrent-{}", next_request_id()));
        let registry = root.join("plugin-development.json");
        let projects = (0..6)
            .map(|index| {
                let project = root.join(format!("project-{index}"));
                fs::create_dir_all(project.join("bin")).unwrap();
                fs::write(project.join("bin/demo.exe"), "test executable").unwrap();
                fs::write(
                    project.join("plugin.json"),
                    format!(
                        r#"{{"id":"demo.concurrent.{index}","name":"Demo {index}","version":"1.0.0","runtime":"process-jsonrpc-stdio","storage":"managed-v1","entry":"bin/demo.exe"}}"#
                    ),
                )
                .unwrap();
                project
            })
            .collect::<Vec<_>>();

        let barrier = std::sync::Barrier::new(projects.len());
        std::thread::scope(|scope| {
            for project in &projects {
                let registry = registry.clone();
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    register_development_plugin_at(project, &registry).unwrap();
                });
            }
        });

        let mut ids = development_plugins_at(&registry)
            .into_iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>();
        ids.sort();
        assert_eq!(
            ids,
            (0..6)
                .map(|index| format!("demo.concurrent.{index}"))
                .collect::<Vec<_>>()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_unbuilt_or_escaping_development_entry() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-dev-test-{}", next_request_id()));
        let project = root.join("project");
        let registry = root.join("plugin-development.json");
        fs::create_dir_all(&project).unwrap();
        fs::write(
            project.join("plugin.json"),
            r#"{"id":"demo.unbuilt","name":"Demo","version":"1.0.0","runtime":"process-jsonrpc-stdio","storage":"managed-v1","entry":"bin/missing.exe"}"#,
        )
        .unwrap();
        assert!(register_development_plugin_at(&project, &registry).is_err());

        fs::write(root.join("outside.exe"), "test executable").unwrap();
        fs::write(
            project.join("plugin.json"),
            r#"{"id":"demo.escape","name":"Demo","version":"1.0.0","runtime":"process-jsonrpc-stdio","storage":"managed-v1","entry":"../outside.exe"}"#,
        )
        .unwrap();
        assert!(register_development_plugin_at(&project, &registry).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn installed_copy_stays_authoritative_until_development_version_is_newer() {
        let root =
            std::env::temp_dir().join(format!("agent-plugin-merge-test-{}", next_request_id()));
        let installed_dir = root.join("plugins/demo.merge");
        let development_dir = root.join("draft/demo.merge");
        let write_package = |dir: &std::path::Path, version: &str| {
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(dir.join("bin/demo.exe"), "test executable").unwrap();
            fs::write(
                dir.join("plugin.json"),
                format!(
                    r#"{{"id":"demo.merge","name":"Demo","version":"{version}","runtime":"process-jsonrpc-stdio","storage":"managed-v1","entry":"bin/demo.exe"}}"#
                ),
            )
            .unwrap();
        };
        write_package(&installed_dir, "0.3.13");

        // 旧草稿（更低版本）不接管：这就是用户报的"已安装却挂着 v0.3.11"。
        write_package(&development_dir, "0.3.11");
        let mut items = vec![read_plugin_item(installed_dir.clone(), false)];
        merge_development_items(
            &mut items,
            vec![read_plugin_item(development_dir.clone(), true)],
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].version, "0.3.13");
        assert!(!items[0].development);
        assert!(items[0].overrides_installed_version.is_none());

        // 版本相同也不接管：重建一份同版本草稿不该让已安装条目变成"开发中"。
        write_package(&development_dir, "0.3.13");
        let mut items = vec![read_plugin_item(installed_dir.clone(), false)];
        merge_development_items(
            &mut items,
            vec![read_plugin_item(development_dir.clone(), true)],
        );
        assert_eq!(items[0].version, "0.3.13");
        assert!(!items[0].development);

        // 更高版本接管，但必须留下被接管的已安装版本，界面上两个版本都要说清楚。
        write_package(&development_dir, "0.3.14");
        let mut items = vec![read_plugin_item(installed_dir.clone(), false)];
        merge_development_items(
            &mut items,
            vec![read_plugin_item(development_dir.clone(), true)],
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].version, "0.3.14");
        assert!(items[0].development);
        assert_eq!(
            items[0].overrides_installed_version.as_deref(),
            Some("0.3.13")
        );

        // 没有已安装副本时，开发登记就是这条插件在本机的唯一存在形式。
        let mut items: Vec<PluginRegistryItem> = Vec::new();
        merge_development_items(
            &mut items,
            vec![read_plugin_item(development_dir.clone(), true)],
        );
        assert_eq!(items.len(), 1);
        assert!(items[0].development);
        assert!(items[0].overrides_installed_version.is_none());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn explicit_lower_development_version_overrides_installed_version() {
        let root = std::env::temp_dir().join(format!(
            "agent-plugin-explicit-lower-test-{}",
            next_request_id()
        ));
        let installed_dir = root.join("plugins/demo.explicit-lower");
        let development_dir = root.join("draft/demo.explicit-lower");
        let write_package = |dir: &std::path::Path, version: &str| {
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(dir.join("bin/demo.exe"), "test executable").unwrap();
            fs::write(
                dir.join("plugin.json"),
                format!(
                    r#"{{"id":"demo.explicit-lower","name":"Demo","version":"{version}","runtime":"process-jsonrpc-stdio","storage":"managed-v1","entry":"bin/demo.exe"}}"#
                ),
            )
            .unwrap();
        };
        write_package(&installed_dir, "1.0.0");
        write_package(&development_dir, "0.9.0");
        let mut items = vec![read_plugin_item(installed_dir, false)];
        merge_development_items_with_mode(
            &mut items,
            vec![(read_plugin_item(development_dir, true), true)],
        );
        assert_eq!(items.len(), 1);
        assert!(items[0].development);
        assert_eq!(items[0].version, "0.9.0");
        assert_eq!(
            items[0].overrides_installed_version.as_deref(),
            Some("1.0.0")
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn explicit_development_activation_overrides_same_installed_version() {
        let root = std::env::temp_dir().join(format!(
            "agent-plugin-explicit-activation-test-{}",
            next_request_id()
        ));
        let installed_dir = root.join("plugins/demo.explicit");
        let development_dir = root.join("draft/demo.explicit");
        let write_package = |dir: &std::path::Path| {
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(dir.join("bin/demo.exe"), "test executable").unwrap();
            fs::write(
                dir.join("plugin.json"),
                r#"{"id":"demo.explicit","name":"Demo","version":"1.0.0","runtime":"process-jsonrpc-stdio","storage":"managed-v1","entry":"bin/demo.exe"}"#,
            )
            .unwrap();
        };
        write_package(&installed_dir);
        write_package(&development_dir);
        let mut items = vec![read_plugin_item(installed_dir, false)];
        merge_development_items_with_mode(
            &mut items,
            vec![(read_plugin_item(development_dir, true), true)],
        );
        assert_eq!(items.len(), 1);
        assert!(items[0].development);
        assert_eq!(items[0].version, "1.0.0");
        assert_eq!(
            items[0].overrides_installed_version.as_deref(),
            Some("1.0.0")
        );
        let _ = fs::remove_dir_all(root);
    }
}

const VIEW_EXTERNAL_CAPABILITY_PREFIXES: &[&str] =
    &["media.", "audio.", "visual.", "asset.", "render."];

// Legacy media integrations expose stable IDs outside the media namespace.
// Permit only the operations used by the workbench; no management wildcards.
const MEDIA_INTEGRATION_CAPABILITIES: &[&str] = &[
    "media-library.repository.list",
    "media-library.asset.search",
    "media-library.asset.preview",
    "media-library.asset.adopt",
    "mcp.davinci_resolve.get_resolve_status",
    "mcp.davinci_resolve.run_script",
    "mcp.davinci_resolve.get_image",
    "mcp.davinci_resolve.get_thumbnails",
    "mcp.davinci_resolve.describe_grade",
];

// Fixed-version asset access is performed by the consuming plugin backend.
// Keep these broker-only: views submit selections through their own backend.
const MEDIA_ASSET_BROKER_CAPABILITIES: &[&str] = &[
    "media-library.remote.preview",
    "media-library.remote.preview.cancel",
    "media-library.remote.resolve",
    "media-library.discovery.search",
    "media-library.acquisition.start",
    "media-library.acquisition.status",
    "media-library.asset.get",
    "media-library.asset.verify",
    "media-library.asset.resolve",
    "media-library.asset.materialize",
    "media-library.asset.usage.record",
    "media-library.ingest.start",
    "media-library.ingest.status",
    "media-library.ingest.retry",
];

fn valid_capability_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
}

pub(crate) fn validate_external_capability_pattern(pattern: &str) -> Result<(), Box<dyn Error>> {
    validate_capability_pattern_shape(pattern)?;
    let value = pattern.trim();
    if matches!(
        value,
        crate::app::personal_workbench::ENTRY | crate::channels::stream::supervisor::ENTRY
    ) {
        return Ok(());
    }
    if value.starts_with("asset.pack.") {
        if crate::asset_pack::operations()
            .iter()
            .any(|(operation, _, _)| value == format!("asset.pack.{operation}"))
        {
            return Ok(());
        }
        return Err("素材包能力必须逐项声明，不能使用管理通配符".into());
    }
    if !MEDIA_INTEGRATION_CAPABILITIES.contains(&value)
        && !VIEW_EXTERNAL_CAPABILITY_PREFIXES
            .iter()
            .any(|prefix| value.starts_with(prefix))
    {
        return Err(format!(
            "external capability namespace is not allowed for plugin views: {value}"
        )
        .into());
    }
    Ok(())
}

fn validate_broker_capability_pattern(pattern: &str) -> Result<(), Box<dyn Error>> {
    let value = pattern.trim();
    validate_capability_pattern_shape(value)?;
    if !value.contains('*') || broker_host_capability_allowed(value) {
        return Ok(());
    }
    Err(format!("plugin broker dependencies must name an exact capability: {value}").into())
}

pub(crate) fn broker_host_capability_allowed(value: &str) -> bool {
    if value.starts_with("asset.pack.") {
        if crate::asset_pack::operations()
            .iter()
            .any(|(operation, _, _)| value == format!("asset.pack.{operation}"))
        {
            return true;
        }
        return false;
    }
    if matches!(
        value,
        "workspace.session.sources"
            | "workspace.session.source.get"
            | "workspace.session.source.configure"
            | "workspace.session.list"
            | "workspace.session.messages"
            | "workspace.session.activity"
            | "workspace.registry.project.list"
            | "workspace.registry.context.get"
            | "workspace.registry.project.upsert"
            | "workspace.registry.path.bind"
    ) || MEDIA_INTEGRATION_CAPABILITIES.contains(&value)
        || MEDIA_ASSET_BROKER_CAPABILITIES.contains(&value)
        || VIEW_EXTERNAL_CAPABILITY_PREFIXES
            .iter()
            .any(|prefix| value.starts_with(prefix))
    {
        return true;
    }
    false
}

fn validate_capability_pattern_shape(pattern: &str) -> Result<(), Box<dyn Error>> {
    let value = pattern.trim();
    if value.is_empty() {
        return Err("external capability pattern is empty".into());
    }
    if value.contains(char::is_whitespace) {
        return Err(format!("external capability pattern contains whitespace: {value}").into());
    }
    let wildcard = value.ends_with(".*");
    if value.contains('*') && !wildcard {
        return Err(format!("external capability wildcard must be a trailing .*: {value}").into());
    }
    let prefix = if wildcard {
        &value[..value.len() - 2]
    } else {
        value
    };
    if prefix.is_empty() || !prefix.split('.').all(valid_capability_segment) {
        return Err(format!("external capability pattern is invalid: {value}").into());
    }
    Ok(())
}

pub(crate) fn external_capability_matches(pattern: &str, capability_id: &str) -> bool {
    let value = pattern.trim();
    if capability_id.starts_with("asset.pack.") {
        return value == capability_id;
    }
    if let Some(prefix) = value.strip_suffix(".*") {
        capability_id.starts_with(prefix)
            && capability_id
                .as_bytes()
                .get(prefix.len())
                .is_some_and(|byte| *byte == b'.')
    } else {
        value == capability_id
    }
}

pub(crate) fn view_can_invoke_external(view: &PluginViewContribution, capability_id: &str) -> bool {
    view.external_capabilities
        .iter()
        .any(|pattern| external_capability_matches(pattern, capability_id))
}

#[cfg(test)]
mod view_external_capability_tests {
    use super::*;

    fn view(patterns: &[&str]) -> PluginViewContribution {
        PluginViewContribution {
            id: "demo.view.main".to_string(),
            title: "Demo".to_string(),
            short_title: String::new(),
            icon: default_view_icon(),
            quick_access: true,
            primary: false,
            order: 0,
            location: "plugin_navigation".to_string(),
            entry: "ui/index.html".to_string(),
            external_capabilities: patterns.iter().map(|item| item.to_string()).collect(),
            conversation_preview: None,
            presentation: None,
        }
    }

    #[test]
    fn plugin_ai_embedded_sdk_requires_a_real_enabled_view() {
        let _guard = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("himind-plugin-ai-assets-{}", std::process::id()));
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let plugin = root.join("plugins").join("com.test.ai-assets");
        fs::create_dir_all(plugin.join("current/ui")).unwrap();
        fs::write(plugin.join("current/ui/index.html"), "<html></html>").unwrap();
        fs::write(plugin.join("current/plugin.exe"), "fixture never executed").unwrap();
        fs::write(plugin.join("current/plugin.json"), serde_json::to_vec(&serde_json::json!({
            "id":"com.test.ai-assets","name":"服务选择测试","author":"测试","description":"仅测试宿主资源","release_notes":"验证资源","version":"1.0.0","entry":"plugin.exe","runtime":"process-jsonrpc-stdio","storage":"managed-v1","capabilities":[],"permissions":[],
            "contributes":{"views":[{"id":"main","title":"测试","entry":"ui/index.html","external_capabilities":["media.provider.catalog","media.route.plan"]}]}
        })).unwrap()).unwrap();
        let url = url::Url::parse(
            "http://plugin-ui.localhost/com.test.ai-assets/main/_himind/ai-v1/client.mjs",
        )
        .unwrap();
        let bytes = embedded_plugin_sdk_resource(&url)
            .unwrap()
            .expect("embedded SDK");
        assert!(std::str::from_utf8(bytes)
            .unwrap()
            .contains("createAiClient"));
        let panel = url.join("../conversation-v1/panel.mjs").unwrap();
        let bytes = embedded_plugin_sdk_resource(&panel)
            .unwrap()
            .expect("embedded conversation panel");
        assert!(std::str::from_utf8(bytes)
            .unwrap()
            .contains("export function mountConversationPanel"));
        assert!(embedded_plugin_sdk_resource(&panel.join("client.mjs").unwrap()).is_err());
        assert!(embedded_plugin_sdk_resource(
            &url::Url::parse(
                "https://example.com/com.test.ai-assets/main/_himind/ai-v1/client.mjs"
            )
            .unwrap()
        )
        .is_err());
        assert!(embedded_plugin_sdk_resource(
            &url::Url::parse(
                "http://plugin-ui.localhost/com.test.ai-assets/missing/_himind/ai-v1/client.mjs"
            )
            .unwrap()
        )
        .is_err());
        fs::write(plugin.join("disabled"), "disabled").unwrap();
        assert!(embedded_plugin_sdk_resource(&url).is_err());
        assert!(embedded_plugin_sdk_resource(&panel).is_err());
        match previous {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn plugin_ai_discovery_permissions_do_not_grant_execution_or_management() {
        let view = view(&["media.provider.catalog", "media.route.plan"]);
        assert!(view_can_invoke_external(&view, "media.provider.catalog"));
        assert!(view_can_invoke_external(&view, "media.route.plan"));
        assert!(!view_can_invoke_external(&view, "media.image.generate"));
        assert!(!view_can_invoke_external(&view, "ai.service.list"));
        assert!(!view_can_invoke_external(&view, "ai.service.image.set"));
        assert!(validate_external_capability_pattern("media.route.plan").is_ok());
        assert!(validate_external_capability_pattern("media.provider.catalog").is_ok());
    }

    #[test]
    fn external_capability_matches_exact_and_namespace() {
        assert!(external_capability_matches(
            "audio.*",
            "audio.speech.synthesize"
        ));
        assert!(external_capability_matches(
            "media.visual.*",
            "media.visual.upscale"
        ));
        assert!(external_capability_matches(
            "media.image.generate",
            "media.image.generate"
        ));
        assert!(!external_capability_matches(
            "audio.*",
            "audioprocess.speech"
        ));
        assert!(!external_capability_matches(
            "audio.speech.*",
            "audio.speech"
        ));
        assert!(!external_capability_matches(
            "media.image.generate",
            "media.image.edit"
        ));
    }

    #[test]
    fn external_capability_patterns_reject_management_namespaces() {
        for pattern in [
            "system.health",
            "system.*",
            "extension.plugin.package",
            "plugin.invoke",
            "workflow.run.start",
            "skill.run",
            "market.install",
            "media-library.*",
            "media-library.account.disconnect",
            "mcp.*",
            "mcp.davinci_resolve.*",
            "mcp.other.run_script",
            "ai.text.generate",
            "*",
            "audio.*.speech",
            "audio speech",
        ] {
            assert!(
                validate_external_capability_pattern(pattern).is_err(),
                "pattern should be rejected: {pattern}"
            );
        }
    }

    #[test]
    fn external_capability_patterns_accept_media_namespaces() {
        for pattern in [
            "audio.*",
            "audio.speech.synthesize",
            "media.image.generate",
            "media.visual.*",
            "asset.*",
            "render.*",
            "visual.*",
        ] {
            assert!(
                validate_external_capability_pattern(pattern).is_ok(),
                "pattern should be accepted: {pattern}"
            );
        }
    }

    #[test]
    fn media_integrations_require_exact_declarations_for_both_brokers() {
        for capability in MEDIA_INTEGRATION_CAPABILITIES {
            assert!(validate_external_capability_pattern(capability).is_ok());
            assert!(validate_broker_capability_pattern(capability).is_ok());
            assert!(view_can_invoke_external(&view(&[capability]), capability));
        }
        for denied in ["media-library.*", "mcp.davinci_resolve.*"] {
            assert!(validate_broker_capability_pattern(denied).is_err());
        }
        assert!(!broker_host_capability_allowed("ai.text.generate"));
        assert!(!view_can_invoke_external(
            &view(&["media-library.asset.search"]),
            "media-library.asset.adopt"
        ));
    }

    #[test]
    fn fixed_media_asset_access_is_explicit_and_backend_only() {
        for capability in MEDIA_ASSET_BROKER_CAPABILITIES {
            assert!(validate_broker_capability_pattern(capability).is_ok());
            assert!(validate_external_capability_pattern(capability).is_err());
        }
        for denied in [
            "media-library.asset.*",
            "media-library.remote.*",
            "media-library.discovery.*",
            "media-library.acquisition.*",
        ] {
            assert!(validate_broker_capability_pattern(denied).is_err());
        }
        assert!(!broker_host_capability_allowed(
            "media-library.asset.delete"
        ));
        assert!(!broker_host_capability_allowed(
            "media-library.acquisition.delete"
        ));
    }

    #[test]
    fn asset_pack_dependencies_are_exact_and_host_service_is_discoverable() {
        for &(operation, _, _) in crate::asset_pack::operations() {
            let id = format!("asset.pack.{operation}");
            assert!(validate_broker_capability_pattern(&id).is_ok());
        }
        assert!(validate_broker_capability_pattern("asset.pack.*").is_err());
        assert!(!broker_host_capability_allowed("asset.pack.execute"));
        assert!(!external_capability_matches(
            "asset.*",
            "asset.pack.install"
        ));
        let item = builtin_plugin_items()
            .into_iter()
            .find(|item| item.id == "com.himind.asset-packs")
            .unwrap();
        assert_eq!(
            item.capabilities.len(),
            crate::asset_pack::operations().len()
        );
    }

    #[test]
    fn exact_asset_pack_dependencies_fit_within_the_bounded_plugin_contract() {
        let root = std::env::temp_dir().join(format!(
            "himind-dependency-limit-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir(&root).unwrap();
        let mut manifest: PluginManifest = serde_json::from_value(json!({
            "id":"com.test.dependency-limit", "name":"Dependency limit", "version":"1.0.0", "storage":"managed-v1"
        }))
        .unwrap();
        manifest.capability_dependencies = (0..64)
            .map(|index| format!("media.fixture.op{index}"))
            .collect();
        manifest.capability_dependencies[63] = "asset.pack.list".into();
        assert!(validate_manifest_contributions(&root, &manifest).is_ok());
        manifest
            .capability_dependencies
            .push("asset.pack.read".into());
        assert!(validate_manifest_contributions(&root, &manifest)
            .unwrap_err()
            .to_string()
            .contains("at most 64"));
        fs::remove_dir(&root).unwrap();
    }

    #[test]
    fn view_can_invoke_only_declared_external_capability() {
        let item = view(&["audio.*", "media.image.generate"]);
        assert!(view_can_invoke_external(&item, "audio.mix.render"));
        assert!(view_can_invoke_external(&item, "media.image.generate"));
        assert!(!view_can_invoke_external(&item, "media.video.generate"));
        assert!(!view_can_invoke_external(&item, "system.health"));
    }
    #[test]
    fn credential_fields_accept_legacy_strings_and_typed_objects() {
        let legacy: PluginManifest = serde_json::from_value(json!({
            "id":"com.test.legacy",
            "name":"Legacy",
            "version":"1.0.0",
            "storage":"managed-v1",
            "credentials":[{"id":"demo.api","fields":["api_key"]}]
        }))
        .unwrap();
        assert_eq!(legacy.credentials[0].fields[0].key, "api_key");
        assert!(legacy.credentials[0].fields[0].secret);

        let typed: PluginManifest = serde_json::from_value(json!({
            "id":"com.test.typed",
            "name":"Typed",
            "version":"1.0.0",
            "storage":"managed-v1",
            "credentials":[{"id":"demo.account","kind":"userpass","fields":[
                {"key":"username","label":"账号","type":"text","secret":false,"required":true},
                {"key":"password","label":"密码","type":"password","secret":true,"required":true}
            ]}]
        }))
        .unwrap();
        assert!(!typed.credentials[0].fields[0].secret);
        assert_eq!(typed.credentials[0].fields[0].display_label(), "账号");
        assert_ne!(
            credential_declaration_fingerprint(&legacy.credentials),
            credential_declaration_fingerprint(&typed.credentials)
        );
    }

    #[test]
    fn plugin_icon_is_optional_and_package_local() {
        let valid = parse_plugin_manifest(
            r#"{"id":"com.test.icon","name":"Icon plugin","version":"1.0.0","storage":"managed-v1","icon":"assets/icon.webp"}"#,
        )
        .unwrap();
        assert_eq!(valid.icon, "assets/icon.webp");
        for invalid in ["../icon.png", "C:/icon.png", "assets/icon.svg"] {
            let content = format!(
                r#"{{"id":"com.test.icon","name":"Icon plugin","version":"1.0.0","storage":"managed-v1","icon":"{invalid}"}}"#
            );
            assert!(parse_plugin_manifest(&content).is_err(), "{invalid}");
        }
    }
}
