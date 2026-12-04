//! 插件共享环境（Environment）：解析、探测、注入与按需安装。
//!
//! 解析优先级写死，插件不能自定义：
//!   1. Agent 托管 store（内容寻址）：`<root>/<id>/<version>/<platform>-<variant>/<sha256 前 12>/`
//!   2. 系统 PATH 与已知安装目录（复用 `runtime::process::resolve_executable`）
//!   3. 外部软件（Chrome、微信开发者工具等）只报告，不安装
//!
//! 来源由插件清单携带，Agent 只校验「说法能不能执行」并落库（见设计文档 §4.8/§4.9）。
//!
//! 版本约束宽松处理：PATH 里的工具版本探不到时按「未知」放行并记录，不用一次探测失败
//! 把本来能跑的工具判死。托管 store 里的版本是已知的，判定严格。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub(crate) const ROOT_ENV_VAR: &str = "HIMIND_ENVIRONMENT_HOME";
pub(crate) const ROOT_ARGUMENT: &str = "--environment-root";
pub(crate) const POINTER_FILE: &str = "environment-location.json";
pub(crate) const SCHEMA_VERSION: u32 = 1;

/// 探测超时。工具挂了不能把一次能力调用拖住。
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// 内置种子工具的 id。只为兼容「历史插件已声明、但没写 probe」这一种情况存在，
/// 不是允许清单，也不再参与盘点；新工具一律由插件声明探活方式。
#[cfg(test)]
const SEED_TOOL_IDS: [&str; 7] = [
    "ffmpeg", "ffprobe", "node", "npm", "python", "yt-dlp", "chrome",
];

/// 一个工具的探活规格。
///
/// 来源有两处：插件清单里声明的 `probe`（首选），或内置种子（仅历史兼容）。
/// 底座不再持有环境清单，只按这份规格去解析、注入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolSpec {
    pub id: String,
    /// 按顺序尝试的命令名。
    pub binaries: Vec<String>,
    /// 取版本的参数。
    pub version_args: Vec<String>,
    /// 是否可能由托管 store 提供。外部已装的软件只能探测。
    pub managed: bool,
}

fn seed_spec(id: &str) -> Option<ToolSpec> {
    let (binaries, version_args, managed): (&[&str], &[&str], bool) = match id {
        "ffmpeg" => (&["ffmpeg.exe", "ffmpeg"], &["-version"], true),
        "ffprobe" => (&["ffprobe.exe", "ffprobe"], &["-version"], true),
        "node" => (&["node.exe", "node"], &["--version"], true),
        "npm" => (&["npm.cmd", "npm"], &["--version"], true),
        "python" => (
            &[
                "python.exe",
                "python",
                "python3.exe",
                "python3",
                "py.exe",
                "py",
            ],
            &["--version"],
            true,
        ),
        "yt-dlp" => (&["yt-dlp.exe", "yt-dlp"], &["--version"], true),
        "chrome" => (&["chrome.exe", "msedge.exe"], &[], false),
        _ => return None,
    };
    Some(ToolSpec {
        id: id.to_string(),
        binaries: binaries.iter().map(|value| (*value).to_string()).collect(),
        version_args: version_args
            .iter()
            .map(|value| (*value).to_string())
            .collect(),
        managed,
    })
}

/// 兼容入口：只按内置种子解析。既有调用方（媒体、下载等）继续用它。
fn tool_spec(id: &str) -> Option<ToolSpec> {
    seed_spec(id)
}

/// 解析一条环境需求对应的探活规格：声明优先，内置种子兜底。
///
/// - 只声明 `probe`：表示「本机已装、只探测」，与历史 chrome 同类，Agent 不代装。
/// - 同时声明 `source`：表示「可托管安装」，安装后由 store 提供。
fn spec_for(requirement: &EnvironmentRequirement) -> Option<ToolSpec> {
    if !safe_segment(&requirement.id) || !requirement.id.as_bytes()[0].is_ascii_alphanumeric() {
        return None;
    }
    let mut spec = seed_spec(&requirement.id);
    if let Some(probe) = requirement.probe.as_ref() {
        let binaries = probe.declared_binaries();
        let version_args = &probe.version_args;
        if binaries.is_empty()
            || !(version_args.is_empty()
                || (version_args.len() == 1
                    && matches!(
                        version_args[0].as_str(),
                        "--version" | "-version" | "version" | "-v" | "-V"
                    )))
        {
            return None;
        }
        spec = Some(ToolSpec {
            id: requirement.id.clone(),
            binaries,
            version_args: version_args.clone(),
            managed: requirement.source.is_some(),
        });
    }
    if let Some(found) = spec.as_mut() {
        if requirement.source.is_some() {
            found.managed = true;
        }
    }
    spec
}

fn default_true() -> bool {
    true
}

/// 插件清单里声明的一条环境需求。
///
/// ```json
/// {
///   "id": "yt-dlp",
///   "constraint": ">=2024.11",
///   "required": true,
///   "source": {
///     "id": "yt-dlp-official",
///     "url": "https://github.com/yt-dlp/yt-dlp/releases/download/2026.11.23/yt-dlp.exe",
///     "size": 23627865,
///     "sha256": "622ed48023cac1daa52a3bf3a6ac38f03514de214b5f0fa069389fd0f6d17e5c",
///     "license": "Unlicense",
///     "layout": "file"
///   }
/// }
/// ```
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct EnvironmentRequirement {
    pub id: String,
    #[serde(default)]
    pub constraint: String,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default = "default_true")]
    pub required: bool,
    /// `degrade` 表示缺失时按插件自己的降级策略处理；默认阻断。
    #[serde(default)]
    pub fallback: String,
    /// 探活方式：按顺序尝试的命令名与取版本参数。
    ///
    /// 声明后底座不再依赖内置知识；不声明时回落到内置种子（仅历史兼容）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<EnvironmentProbe>,
    /// 插件携带的来源身份。没有来源时只能命中已装 store / PATH / 官方目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<EnvironmentSource>,
}

/// 插件自己声明的探活方式：底座照此解析，不再替插件维护工具清单。
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct EnvironmentProbe {
    /// 按顺序尝试的可执行文件名（Windows 可写 `.exe` / `.cmd`）。
    #[serde(default)]
    pub binaries: Vec<String>,
    /// 取版本的参数，例如 `--version`；留空表示不探测版本。
    #[serde(default)]
    pub version_args: Vec<String>,
}

impl EnvironmentProbe {
    fn declared_binaries(&self) -> Vec<String> {
        let mut binaries = Vec::new();
        for name in &self.binaries {
            let trimmed = name.trim();
            if !safe_segment(trimmed) || !trimmed.as_bytes()[0].is_ascii_alphanumeric() {
                return Vec::new();
            }
            binaries.push(trimmed.to_string());
        }
        binaries
    }
}

impl Default for EnvironmentRequirement {
    fn default() -> Self {
        Self {
            id: String::new(),
            constraint: String::new(),
            features: Vec::new(),
            required: true,
            fallback: String::new(),
            probe: None,
            source: None,
        }
    }
}

/// 制品来源身份。Agent 不判断来源对不对，只判断这份说法能不能执行（§4.8）。
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct EnvironmentSource {
    /// 稳定的来源标识，供组织做镜像覆盖（`source_overrides`）。
    #[serde(default)]
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub mirrors: Vec<String>,
    pub size: u64,
    pub sha256: String,
    /// 许可证名称，必填：这是用户按下安装前必须看到的信息。
    #[serde(default)]
    pub license: String,
    /// `file`（单个二进制，默认）或 `zip`（解包）。
    #[serde(default)]
    pub layout: String,
    /// `zip` 时可指定入口相对路径；`file` 时可指定落地文件名。
    #[serde(default)]
    pub entry: String,
    /// 声明的版本。探测不到版本时以它为准，探测到则以探测值为准并核对。
    #[serde(default)]
    pub version: String,
    /// 目录里的变体名，默认 `official`。
    #[serde(default)]
    pub variant: String,
    /// 这份制品提供哪些工具。默认只有需求本身的 id；ffmpeg 这类可声明 `["ffmpeg","ffprobe"]`。
    #[serde(default)]
    pub provides: Vec<String>,
}

/// 环境根的解析结果。`source` 要如实告诉用户这个位置是哪来的。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct EnvironmentRoot {
    pub path: String,
    /// `argument` / `environment` / `pointer` / `default`
    pub source: String,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct EnvironmentLocation {
    pub version: u32,
    pub root: String,
    #[serde(default)]
    pub previous_root: Option<String>,
    #[serde(default)]
    pub updated_at: String,
}

/// 解析到的一个工具。
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ResolvedTool {
    pub id: String,
    pub path: String,
    pub version: String,
    /// `store` / `path` / `external`
    pub source: String,
    /// 托管 store 里的目录版本（PATH 命中时为空）。
    pub store_version: String,
    pub variant: String,
    /// 托管制品的摘要；只有 store 命中时才有值。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub artifact_sha256: String,
    pub features: Vec<String>,
    /// 特性是否由清单核验过。PATH 命中时只能是 false。
    pub features_verified: bool,
    /// 版本探不到（PATH 里的工具常见）。
    pub version_unknown: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// preflight 失败时的错误：`Display` 直接给结构化 JSON，调用方与 AI 都能照读。
#[derive(Debug)]
pub(crate) struct EnvironmentBlocked {
    payload: Value,
}

impl EnvironmentBlocked {
    #[cfg(test)]
    pub(crate) fn payload(&self) -> &Value {
        &self.payload
    }
}

impl std::fmt::Display for EnvironmentBlocked {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.payload)
    }
}

impl Error for EnvironmentBlocked {}

// ---------------------------------------------------------------------------
// 根解析
// ---------------------------------------------------------------------------

/// 当前生效的环境根。
pub(crate) fn root() -> EnvironmentRoot {
    let shared = crate::store::paths::shared_agent_root();
    root_from(
        cli_root_argument(),
        env::var(ROOT_ENV_VAR).ok(),
        read_pointer(&shared),
        &shared,
    )
}

fn cli_root_argument() -> Option<String> {
    let mut arguments = env::args().skip(1);
    while let Some(argument) = arguments.next() {
        if let Some(value) = argument.strip_prefix(&format!("{ROOT_ARGUMENT}=")) {
            return Some(value.to_string());
        }
        if argument == ROOT_ARGUMENT {
            return arguments.next();
        }
    }
    None
}

fn read_pointer_entry(shared: &Path) -> Option<EnvironmentLocation> {
    let content = std::fs::read_to_string(shared.join(POINTER_FILE)).ok()?;
    serde_json::from_str::<EnvironmentLocation>(content.trim_start_matches('\u{feff}'))
        .ok()
        .filter(|location| !location.root.trim().is_empty())
}

fn read_pointer(shared: &Path) -> Option<String> {
    read_pointer_entry(shared).map(|location| location.root.trim().to_string())
}

fn location_file(shared: &Path) -> PathBuf {
    shared.join(POINTER_FILE)
}

fn validate_location_root(value: &str) -> Result<PathBuf, Box<dyn Error>> {
    let value = value.trim();
    usable_root(value)
        .ok_or_else(|| format!("环境根必须是本机绝对路径，且不能包含 .. 或 UNC：{value}").into())
}

/// 指针只对被「默认位置」生效；显式覆盖存在时写指针不会生效，必须直说。
fn location_override() -> Option<&'static str> {
    if cli_root_argument().is_some() {
        return Some(ROOT_ARGUMENT);
    }
    if env::var(ROOT_ENV_VAR)
        .ok()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Some(ROOT_ENV_VAR);
    }
    None
}

fn write_location(shared: &Path, location: &EnvironmentLocation) -> Result<(), Box<dyn Error>> {
    let root = validate_location_root(&location.root)?;
    fs::create_dir_all(&root)?;
    let content = serde_json::to_vec_pretty(location)?;
    crate::store::atomic_file::atomic_write(&location_file(shared), &content)?;
    Ok(())
}

/// 设置环境根指针（只切指针，不搬内容）。迁移请用 `migrate_location`。
pub(crate) fn set_location(input: &Value) -> Result<Value, Box<dyn Error>> {
    if let Some(source) = location_override() {
        return Err(format!(
            "当前实例的环境根由 {source} 指定，写指针不会生效；请改该配置或去掉它"
        )
        .into());
    }
    let shared = crate::store::paths::shared_agent_root();
    let target = input_text(input, "root");
    if target.is_empty() {
        return Err("必须提供 root".into());
    }
    let target = validate_location_root(&target)?;
    if target.join(".locks").is_dir()
        && fs::read_dir(target.join(".locks"))
            .map(|mut items| items.next().is_some())
            .unwrap_or(false)
    {
        return Err("目标目录里有安装锁，先确认没有安装任务在跑".into());
    }
    let current = root();
    let location = EnvironmentLocation {
        version: SCHEMA_VERSION,
        root: target.to_string_lossy().to_string(),
        previous_root: Some(current.path.clone()),
        updated_at: now_stamp(),
    };
    write_location(&shared, &location)?;
    Ok(
        json!({"state": "updated", "location": location, "pointer": display(&location_file(&shared))}),
    )
}

const ROOT_MARKER: &str = ".himind-environments-root";

fn copy_skip(name: &str) -> bool {
    matches!(name, ".locks" | ".staging")
}

fn tree_stats(root: &Path) -> (u64, u64) {
    let mut files = 0_u64;
    let mut bytes = 0_u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if copy_skip(&name) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if let Ok(metadata) = path.metadata() {
                files += 1;
                bytes = bytes.saturating_add(metadata.len());
            }
        }
    }
    (files, bytes)
}

/// 目标根是否可切换：不能嵌套、不能非空（除非只有我们自己的标记）。
fn target_blocker(source: &Path, target: &Path) -> Option<String> {
    if target.as_os_str().is_empty() {
        return Some("请选择目标文件夹。".to_string());
    }
    if !target.is_absolute()
        || target
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        || target.to_string_lossy().starts_with(r"\\")
    {
        return Some("目标必须是本机绝对路径，不能是 UNC。".to_string());
    }
    let source_key = source.to_string_lossy().to_lowercase();
    let target_key = target.to_string_lossy().to_lowercase();
    if source_key == target_key {
        return Some("目标就是当前环境根。".to_string());
    }
    if target_key.starts_with(&format!("{source_key}\\"))
        || source_key.starts_with(&format!("{target_key}\\"))
    {
        return Some("目标不能是当前环境根的子目录或父目录。".to_string());
    }
    if !target.exists() {
        return None;
    }
    if !target.is_dir() {
        return Some("目标位置必须是文件夹。".to_string());
    }
    let entries = fs::read_dir(target)
        .ok()?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect::<Vec<_>>();
    if !entries.is_empty() && entries != vec![ROOT_MARKER.to_string()] {
        return Some("目标目录不是空的：环境根只接受空目录（或上次迁移留下的标记）。".to_string());
    }
    None
}

fn write_root_marker(target: &Path, source: &Path) -> Result<(), Box<dyn Error>> {
    fs::write(
        target.join(ROOT_MARKER),
        serde_json::to_vec_pretty(&json!({
            "schema_version": SCHEMA_VERSION,
            "created_at": now_stamp(),
            "source_root": display(source),
        }))?,
    )?;
    Ok(())
}

/// 迁移计划：只读，不写盘。`dry_run` 与真正迁移共用同一套判定。
fn plan_migration(source: &Path, target: &Path) -> Value {
    let mut warnings = Vec::new();
    let blocker = if source.join(".locks").is_dir()
        && fs::read_dir(source.join(".locks"))
            .map(|mut items| items.next().is_some())
            .unwrap_or(false)
    {
        Some("有环境安装任务正在运行，完成后再迁移。".to_string())
    } else {
        target_blocker(source, target)
    };
    let (files, bytes) = if source.is_dir() {
        tree_stats(source)
    } else {
        (0, 0)
    };
    if blocker.is_none() {
        let free = crate::app::storage::free_bytes(target);
        if free > 0 && free < bytes.saturating_add(256 * 1024 * 1024) {
            return json!({
                "ready": false,
                "source": display(source),
                "target": display(target),
                "files": files,
                "bytes": bytes,
                "blocker": format!(
                    "目标磁盘剩余不足：可用 {free}，需要约 {}（复制期间两份并存）",
                    bytes + 256 * 1024 * 1024
                ),
                "warnings": warnings,
            });
        }
        if !target.exists() {
            warnings.push("目标目录尚不存在，迁移时会创建。".to_string());
        }
    }
    json!({
        "ready": blocker.is_none(),
        "source": display(source),
        "target": display(target),
        "files": files,
        "bytes": bytes,
        "blocker": blocker,
        "warnings": warnings,
    })
}

fn copy_tree_checked(source: &Path, target: &Path) -> Result<(u64, u64), Box<dyn Error>> {
    let mut files = 0_u64;
    let mut bytes = 0_u64;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if copy_skip(&name) {
            continue;
        }
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());
        if source_path.is_dir() {
            fs::create_dir_all(&target_path)?;
            let (nested_files, nested_bytes) = copy_tree_checked(&source_path, &target_path)?;
            files += nested_files;
            bytes = bytes.saturating_add(nested_bytes);
        } else if source_path.is_file() {
            fs::copy(&source_path, &target_path)?;
            let source_len = fs::metadata(&source_path)?.len();
            let target_len = fs::metadata(&target_path)?.len();
            if source_len != target_len || file_sha256(&source_path)? != file_sha256(&target_path)?
            {
                return Err(format!("环境迁移校验失败：{}", source_path.display()).into());
            }
            files += 1;
            bytes = bytes.saturating_add(source_len);
        }
    }
    Ok((files, bytes))
}

/// 迁移环境根：计划 → 复制并逐文件校验 → 复核已装环境 → 落标记 → 原子切指针。
pub(crate) fn migrate_location(input: &Value) -> Result<Value, Box<dyn Error>> {
    if let Some(override_source) = location_override() {
        return Err(format!(
            "当前实例的环境根由 {override_source} 指定，迁移不会生效；请改该配置或去掉它"
        )
        .into());
    }
    let shared = crate::store::paths::shared_agent_root();
    let source = validate_location_root(&root().path)?;
    let target = validate_location_root(&input_text(input, "root"))?;
    let plan = plan_migration(&source, &target);
    if input
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let mut planned = plan;
        planned["state"] = json!("planned");
        return Ok(planned);
    }
    if plan["ready"].as_bool() != Some(true) {
        return Err(plan["blocker"]
            .as_str()
            .unwrap_or("迁移计划未就绪")
            .to_string()
            .into());
    }
    if source.exists() {
        fs::create_dir_all(&target)?;
        let (copied_files, copied_bytes) = copy_tree_checked(&source, &target)?;
        let expected_files = plan["files"].as_u64().unwrap_or_default();
        let expected_bytes = plan["bytes"].as_u64().unwrap_or_default();
        if copied_files != expected_files || copied_bytes != expected_bytes {
            return Err(format!(
                "迁移校验失败：应为 {expected_files} 个文件 / {expected_bytes} 字节，实际 {copied_files} / {copied_bytes}"
            )
            .into());
        }
        let report = verify_in(&target, "")?;
        if report["state"] == json!("corrupt") {
            return Err("迁移后复核失败：目标环境里有文件摘要不匹配，指针未切换".into());
        }
    } else {
        fs::create_dir_all(&target)?;
    }
    write_root_marker(&target, &source)?;
    let location = EnvironmentLocation {
        version: SCHEMA_VERSION,
        root: target.to_string_lossy().to_string(),
        previous_root: Some(source.to_string_lossy().to_string()),
        updated_at: now_stamp(),
    };
    write_location(&shared, &location)?;
    Ok(json!({
        "state": "migrated",
        "location": location,
        "source": display(&source),
        "target": display(&target),
        "files": plan["files"],
        "bytes": plan["bytes"],
        "previous_root_kept": source.exists(),
    }))
}

/// 纯函数版本，方便测试：优先级 参数 > 环境变量 > 指针 > 默认。
fn root_from(
    argument: Option<String>,
    environment: Option<String>,
    pointer: Option<String>,
    shared: &Path,
) -> EnvironmentRoot {
    let default = shared.join("environments");
    for (candidate, source) in [
        (argument, "argument"),
        (environment, "environment"),
        (pointer, "pointer"),
    ] {
        let Some(candidate) = candidate else { continue };
        let candidate = candidate.trim();
        if candidate.is_empty() {
            continue;
        }
        if let Some(path) = usable_root(candidate) {
            return EnvironmentRoot {
                exists: path.is_dir(),
                path: display(&path),
                source: source.to_string(),
            };
        }
    }
    EnvironmentRoot {
        exists: default.is_dir(),
        path: display(&default),
        source: "default".to_string(),
    }
}

/// 只接受本机绝对路径：相对路径、`..` 与 UNC 都会让「读到的东西」和「以为在用的东西」
/// 分叉（UNC 还会在受限令牌下带来执行问题）。
fn usable_root(candidate: &str) -> Option<PathBuf> {
    let path = PathBuf::from(candidate);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        || candidate.starts_with(r"\\")
    {
        return None;
    }
    Some(path)
}

fn display(path: &Path) -> String {
    crate::extension_workspace::display_path(path)
}

fn platform_key() -> String {
    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

// ---------------------------------------------------------------------------
// 版本约束
// ---------------------------------------------------------------------------

/// 解析版本号里的前三个数字段。`v24.22.2`、`6.1.1-full_build`、`Python 3.12.4` 都认。
fn parse_version(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_digit() {
            let start = index;
            let mut end = index;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
                end += 1;
            }
            let candidate = text[start..end].trim_end_matches('.');
            if candidate.contains('.') || candidate.len() >= 2 {
                return candidate.to_string();
            }
            index = end;
            continue;
        }
        index += 1;
    }
    String::new()
}

/// 约束是否满足。`None` 表示无法判定（版本未知）。
///
/// 支持空格或逗号分隔的比较项：`>=6.0 <7`、`^6`、`=6.1.1`、`*`。空约束表示任意版本。
fn satisfies(version: &str, constraint: &str) -> Option<bool> {
    let constraint = constraint.trim();
    if constraint.is_empty() || constraint == "*" {
        return Some(true);
    }
    if version.trim().is_empty() {
        return None;
    }
    let version = version.trim();
    for token in constraint
        .split(|character: char| character == ',' || character == ' ')
        .filter(|token| !token.trim().is_empty())
    {
        let token = token.trim();
        let (operator, expected) = [
            (">=", ">="),
            ("<=", "<="),
            ("==", "="),
            (">", ">"),
            ("<", "<"),
            ("=", "="),
            ("^", "^"),
        ]
        .iter()
        .find_map(|(prefix, operator)| {
            token
                .strip_prefix(prefix)
                .map(|rest| (*operator, rest.trim()))
        })
        .unwrap_or(("=", token));
        let ordering = crate::skill::resolver::compare_versions(version, expected);
        let ok = match operator {
            ">=" => ordering.is_ge(),
            "<=" => ordering.is_le(),
            ">" => ordering.is_gt(),
            "<" => ordering.is_lt(),
            "^" => {
                // 主版本相同即满足。
                ordering.is_ge()
                    && crate::skill::resolver::compare_versions(
                        version.split('.').next().unwrap_or_default(),
                        expected.split('.').next().unwrap_or_default(),
                    )
                    .is_eq()
            }
            _ => ordering.is_eq(),
        };
        if !ok {
            return Some(false);
        }
    }
    Some(true)
}

// ---------------------------------------------------------------------------
// 探测
// ---------------------------------------------------------------------------

fn probe_cache() -> &'static Mutex<HashMap<String, Option<String>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 读工具版本。缓存键包含文件身份与探活参数。
fn probe_version(spec: &ToolSpec, path: &Path) -> Option<String> {
    if spec.version_args.is_empty() {
        return None;
    }
    let stamp = std::fs::metadata(path)
        .ok()
        .and_then(|metadata| {
            Some(format!(
                "{}|{}|{}",
                path.display(),
                metadata.len(),
                metadata
                    .modified()
                    .ok()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_millis()
            ))
        })
        .unwrap_or_else(|| path.display().to_string());
    let stamp = format!("{stamp}|{:?}", spec.version_args);
    if let Ok(cache) = probe_cache().lock() {
        if let Some(hit) = cache.get(&stamp) {
            return hit.clone();
        }
    }
    let version = run_probe(spec, path).and_then(|text| {
        let parsed = parse_version(&text);
        (!parsed.is_empty()).then_some(parsed)
    });
    if let Ok(mut cache) = probe_cache().lock() {
        cache.insert(stamp, version.clone());
    }
    version
}

fn run_probe(spec: &ToolSpec, path: &Path) -> Option<String> {
    let mut command = crate::runtime::process::hidden_command(path);
    command
        .args(&spec.version_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::runtime::process::remove_himind_secret_environment(&mut command);
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let stdout_reader = stdout.take().map(|mut reader| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = reader.read_to_end(&mut bytes);
            bytes
        })
    });
    let stderr_reader = stderr.take().map(|mut reader| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = reader.read_to_end(&mut bytes);
            bytes
        })
    });
    let started = Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => break,
        }
        if started.elapsed() >= PROBE_TIMEOUT {
            timed_out = true;
            crate::runtime::process::terminate_process_tree(&mut child);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut text = String::new();
    if let Some(reader) = stdout_reader {
        if let Ok(bytes) = reader.join() {
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    if let Some(reader) = stderr_reader {
        if let Ok(bytes) = reader.join() {
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    if timed_out || text.trim().is_empty() {
        return None;
    }
    Some(text)
}

// ---------------------------------------------------------------------------
// 托管 store（B1 只读扫描；写入在后续批次）
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct InstallManifest {
    #[serde(default)]
    id: String,
    version: String,
    #[serde(default)]
    variant: String,
    /// 制品摘要。内容寻址与「钉死摘要才复用」都靠它。
    #[serde(default)]
    artifact_sha256: String,
    #[serde(default)]
    features: Vec<String>,
    #[serde(default)]
    provides: Vec<ProvidedBinary>,
}

#[derive(Debug, Deserialize)]
struct ProvidedBinary {
    name: String,
    path: String,
}

fn scan_store(root: &Path, spec: &ToolSpec) -> Vec<ResolvedTool> {
    if !spec.managed {
        return Vec::new();
    }
    let base = root.join(&spec.id);
    let Ok(versions) = std::fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for version_entry in versions.flatten() {
        let Ok(version_type) = version_entry.file_type() else {
            continue;
        };
        if !version_type.is_dir() {
            continue;
        }
        let Ok(variants) = std::fs::read_dir(version_entry.path()) else {
            continue;
        };
        for variant_entry in variants.flatten() {
            let Ok(variant_type) = variant_entry.file_type() else {
                continue;
            };
            if !variant_type.is_dir() {
                continue;
            }
            let variant_dir = variant_entry.path();
            // 兼容两种布局：内容寻址（<variant>/<digest 前 12>/install.json）与 B1 的扁平布局。
            let mut install_dirs = vec![variant_dir.clone()];
            if let Ok(children) = std::fs::read_dir(&variant_dir) {
                for child in children.flatten() {
                    if child.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
                        && child.path().join("install.json").is_file()
                    {
                        install_dirs.push(child.path());
                    }
                }
            }
            for directory in install_dirs {
                let Ok(content) = std::fs::read_to_string(directory.join("install.json")) else {
                    continue;
                };
                let Ok(manifest) =
                    serde_json::from_str::<InstallManifest>(content.trim_start_matches('\u{feff}'))
                else {
                    continue;
                };
                if !manifest.id.is_empty() && manifest.id != spec.id {
                    continue;
                }
                let Some(binary) = manifest
                    .provides
                    .iter()
                    .find(|binary| binary.name == spec.id)
                    .or_else(|| manifest.provides.first())
                else {
                    continue;
                };
                let path = directory.join(binary.path.trim());
                if !path.is_file() {
                    continue;
                }
                candidates.push(ResolvedTool {
                    id: spec.id.to_string(),
                    path: display(&path),
                    version: manifest.version.clone(),
                    source: "store".to_string(),
                    store_version: version_entry.file_name().to_string_lossy().to_string(),
                    variant: if manifest.variant.is_empty() {
                        variant_entry.file_name().to_string_lossy().to_string()
                    } else {
                        manifest.variant.clone()
                    },
                    artifact_sha256: manifest.artifact_sha256.clone(),
                    features: manifest.features.clone(),
                    features_verified: true,
                    version_unknown: false,
                    warnings: Vec::new(),
                });
            }
        }
    }
    candidates
}

fn pick_store(
    candidates: Vec<ResolvedTool>,
    constraint: &str,
    features: &[String],
    expected_sha256: Option<&str>,
) -> Option<ResolvedTool> {
    let expected = expected_sha256
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);
    let mut best: Option<ResolvedTool> = None;
    for tool in candidates {
        // 插件钉了摘要就只认那一份字节：同版本不同构建不能互相顶替。
        if let Some(expected) = expected.as_deref() {
            if !tool.artifact_sha256.eq_ignore_ascii_case(expected) {
                continue;
            }
        }
        if satisfies(&tool.version, constraint) != Some(true) {
            continue;
        }
        if !features.is_empty()
            && !features
                .iter()
                .all(|feature| tool.features.contains(feature))
        {
            continue;
        }
        let newer = best.as_ref().is_none_or(|current| {
            crate::skill::resolver::compare_versions(&tool.version, &current.version).is_gt()
        });
        if newer {
            best = Some(tool);
        }
    }
    best
}

// ---------------------------------------------------------------------------
// 解析
// ---------------------------------------------------------------------------

/// 外部软件（用户自己装的 GUI 应用）只在常见安装位置找，装不了也不代装。
fn external_candidates(id: &str) -> Vec<PathBuf> {
    if id != "chrome" {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    for (key, suffix) in [
        ("ProgramFiles", "Google\\Chrome\\Application\\chrome.exe"),
        (
            "ProgramFiles(x86)",
            "Google\\Chrome\\Application\\chrome.exe",
        ),
        ("LOCALAPPDATA", "Google\\Chrome\\Application\\chrome.exe"),
        ("ProgramFiles", "Microsoft\\Edge\\Application\\msedge.exe"),
        (
            "ProgramFiles(x86)",
            "Microsoft\\Edge\\Application\\msedge.exe",
        ),
    ] {
        if let Some(root) = env::var_os(key).filter(|value| !value.is_empty()) {
            candidates.push(PathBuf::from(root).join(suffix));
        }
    }
    candidates
}

/// 解析一个工具：先托管 store，再外部软件的常见位置，最后系统 PATH/已知目录。
pub(crate) fn resolve(id: &str, constraint: &str, features: &[String]) -> Option<ResolvedTool> {
    resolve_with(id, constraint, features, None)
}

/// 同上，但可以钉死制品摘要：只有那一份字节才算满足。
pub(crate) fn resolve_with(
    id: &str,
    constraint: &str,
    features: &[String],
    expected_sha256: Option<&str>,
) -> Option<ResolvedTool> {
    let spec = tool_spec(id)?;
    resolve_spec(&spec, constraint, features, expected_sha256)
}

/// 按给定规格解析：托管 store → 外部已装位置 → 系统 PATH/已知目录。
///
/// 规格来自插件声明或内置种子，因此这条路径不依赖任何全局工具清单。
fn resolve_spec(
    spec: &ToolSpec,
    constraint: &str,
    features: &[String],
    expected_sha256: Option<&str>,
) -> Option<ResolvedTool> {
    let id = spec.id.as_str();
    let root = PathBuf::from(root().path);
    if let Some(tool) = pick_store(
        scan_store(&root, spec),
        constraint,
        features,
        expected_sha256,
    ) {
        return Some(tool);
    }
    // 钉了摘要就不能退回「系统里那个碰巧同名同版本的工具」。
    if expected_sha256.is_some_and(|value| !value.trim().is_empty()) {
        return None;
    }
    for path in external_candidates(id) {
        if !path.is_file() {
            continue;
        }
        // 外部 GUI 应用不执行 `--version` 探针：拿到的通常是启动器的输出，不是版本。
        return Some(ResolvedTool {
            id: id.to_string(),
            path: display(&path),
            version: String::new(),
            source: "external".to_string(),
            store_version: String::new(),
            variant: String::new(),
            artifact_sha256: String::new(),
            features: Vec::new(),
            features_verified: false,
            version_unknown: true,
            warnings: vec!["外部安装的软件，版本未探测".to_string()],
        });
    }
    for name in &spec.binaries {
        let Some(path) = crate::runtime::process::resolve_executable(name) else {
            continue;
        };
        let version = probe_version(spec, &path).unwrap_or_default();
        let version_unknown = version.is_empty();
        let mut warnings = Vec::new();
        match satisfies(&version, constraint) {
            Some(true) if !features.is_empty() => {
                warnings.push(format!(
                    "特性 {} 无法在系统安装的 {} 上核验",
                    features.join(","),
                    id
                ));
            }
            Some(true) => {}
            Some(false) => continue,
            None => {
                if !constraint.trim().is_empty() {
                    warnings.push(format!("未能读取 {id} 版本，无法核对约束 {constraint}"));
                }
            }
        }
        return Some(ResolvedTool {
            id: id.to_string(),
            path: display(&path),
            version,
            source: "path".to_string(),
            store_version: String::new(),
            variant: String::new(),
            artifact_sha256: String::new(),
            features: Vec::new(),
            features_verified: false,
            version_unknown,
            warnings,
        });
    }
    None
}

/// 需求是否满足。`Err` 里是给人看的原因。
pub(crate) fn requirement_state(
    requirement: &EnvironmentRequirement,
) -> Result<ResolvedTool, String> {
    let Some(spec) = spec_for(requirement) else {
        return Err(format!(
            "未知环境 id: {}：插件没有声明 probe，底座也不再内置这个工具",
            requirement.id
        ));
    };
    let expected_sha256 = requirement
        .source
        .as_ref()
        .map(|source| source.sha256.as_str())
        .filter(|value| !value.trim().is_empty());
    let Some(tool) = resolve_spec(
        &spec,
        &requirement.constraint,
        &requirement.features,
        expected_sha256,
    ) else {
        return Err(if expected_sha256.is_some() {
            format!(
                "未找到 {} 的指定版本（摘要 {}）",
                requirement.id,
                expected_sha256.unwrap_or_default()
            )
        } else if requirement.constraint.trim().is_empty() {
            format!("未找到 {}", requirement.id)
        } else {
            format!(
                "未找到满足 {} 的 {}",
                requirement.constraint, requirement.id
            )
        });
    };
    match satisfies(&tool.version, &requirement.constraint) {
        Some(false) => Err(format!(
            "已安装 {} {}，不满足 {}",
            requirement.id, tool.version, requirement.constraint
        )),
        _ => {
            if !requirement.features.is_empty()
                && tool.features_verified
                && !requirement
                    .features
                    .iter()
                    .all(|feature| tool.features.contains(feature))
            {
                return Err(format!(
                    "{} 缺少特性 {}",
                    requirement.id,
                    requirement.features.join(",")
                ));
            }
            Ok(tool)
        }
    }
}

// ---------------------------------------------------------------------------
// 注入与 preflight
// ---------------------------------------------------------------------------

fn env_name(id: &str) -> String {
    let mut name = String::from("HIMIND_ENV_");
    for character in id.chars() {
        if character.is_ascii_alphanumeric() {
            name.push(character.to_ascii_uppercase());
        } else {
            name.push('_');
        }
    }
    name
}

/// 生成要注入插件进程的环境变量。插件没有声明时返回空，不产生任何探测开销。
pub(crate) fn plugin_environment(requirements: &[EnvironmentRequirement]) -> Vec<(String, String)> {
    if requirements.is_empty() {
        return Vec::new();
    }
    let root = root();
    let mut variables = Vec::new();
    let mut tools = BTreeMap::new();
    let mut missing = Vec::new();
    for requirement in requirements {
        match requirement_state(requirement) {
            Ok(tool) => {
                variables.push((env_name(&tool.id), tool.path.clone()));
                tools.insert(
                    tool.id.clone(),
                    json!({
                        "path": tool.path,
                        "version": tool.version,
                        "source": tool.source,
                        "version_unknown": tool.version_unknown,
                    }),
                );
            }
            Err(reason) => missing.push(json!({
                "id": requirement.id,
                "constraint": requirement.constraint,
                "required": requirement.required,
                "reason": reason,
            })),
        }
    }
    variables.push((
        "HIMIND_ENV_JSON".to_string(),
        json!({
            "schema_version": SCHEMA_VERSION,
            "root": {"path": root.path, "source": root.source},
            "tools": tools,
            "missing": missing,
        })
        .to_string(),
    ));
    variables
}

/// 调用插件前的环境检查。没有任何声明时不做任何事。
pub(crate) fn preflight(
    plugin_id: &str,
    requirements: &[EnvironmentRequirement],
) -> Result<(), Box<dyn Error>> {
    if requirements.is_empty() {
        return Ok(());
    }
    let root = root();
    let mut missing = Vec::new();
    let mut blockers = Vec::new();
    for requirement in requirements {
        if let Err(reason) = requirement_state(requirement) {
            let blocking = requirement.required && requirement.fallback != "degrade";
            missing.push(json!({
                "id": requirement.id,
                "constraint": requirement.constraint,
                "required": requirement.required,
                "blocking": blocking,
                "reason": reason,
            }));
            if blocking {
                blockers.push(json!({
                    "code": "environment_missing",
                    "stage": "environment",
                    "severity": "error",
                    "message": format!("插件 {plugin_id} 需要 {}：{reason}", requirement.id),
                    "remediation": format!(
                        "安装 {} 后重试；或调用 extension.environment.status 查看当前解析到的工具",
                        requirement.id
                    ),
                    "retryable": true,
                }));
            }
        }
    }
    if blockers.is_empty() {
        return Ok(());
    }
    let payload = json!({
        "state": "blocked",
        "kind": "plugin",
        "code": "environment_missing",
        "plugin_id": plugin_id,
        "root": {"path": root.path, "source": root.source},
        "environment": missing,
        "blockers": blockers,
        "next_steps": [
            "调用 extension.environment.status 查看本机已解析的环境与来源",
            "安装缺失的工具后重新调用该能力"
        ],
    });
    Err(Box::new(EnvironmentBlocked { payload }))
}

// ---------------------------------------------------------------------------
// 状态能力
// ---------------------------------------------------------------------------

/// 一个插件的声明（id、名称、环境需求）。状态组装与探测分离，便于单测。
type PluginDeclaration = (String, String, Vec<EnvironmentRequirement>);

/// `extension.environment.status`：只读盘点。
pub(crate) fn status(input: &Value) -> Result<Value, Box<dyn Error>> {
    let only_plugin = input
        .get("plugin_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let declarations = crate::capability::plugin::scan_plugins()?
        .into_iter()
        .filter(|plugin| plugin.enabled && !plugin.environment.is_empty())
        .map(|plugin| (plugin.id, plugin.name, plugin.environment))
        .collect::<Vec<_>>();
    let probe = |spec: &ToolSpec| resolve_spec(spec, "", &[], None);
    let mut output = status_from(&declarations, only_plugin, &root(), &probe);
    // 迁移后的旧根只读展示：让用户知道「还有一份旧的」而不是凭空多出空间。
    if let Some(previous) = read_pointer_entry(&crate::store::paths::shared_agent_root())
        .and_then(|location| location.previous_root)
    {
        output["root"]["previous"] = json!(previous);
    }
    Ok(output)
}

fn status_from(
    plugins: &[PluginDeclaration],
    only_plugin: Option<&str>,
    root: &EnvironmentRoot,
    resolve: &dyn Fn(&ToolSpec) -> Option<ResolvedTool>,
) -> Value {
    let plugins = plugins
        .iter()
        .filter(|(id, _, environment)| {
            !environment.is_empty() && only_plugin.is_none_or(|only| id == only)
        })
        .collect::<Vec<_>>();

    // 一条声明：(constraint, required, plugin_id, 由该声明推导出的探活规格)
    let mut declared: BTreeMap<String, Vec<(String, bool, String, Option<ToolSpec>)>> =
        BTreeMap::new();
    for (id, _, environment) in &plugins {
        for requirement in environment {
            declared.entry(requirement.id.clone()).or_default().push((
                requirement.constraint.clone(),
                requirement.required,
                (*id).clone(),
                spec_for(requirement),
            ));
        }
    }
    // 盘点范围 = 插件声明 ∪ 托管 store 里实际存在的目录；底座不再内置工具清单。
    let mut ids = BTreeSet::new();
    ids.extend(declared.keys().cloned());
    if let Ok(entries) = fs::read_dir(&root.path) {
        for entry in entries.flatten() {
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            let name = entry.file_name().to_string_lossy().to_string();
            if is_dir && !name.starts_with('.') {
                ids.insert(name);
            }
        }
    }

    let mut tools = Vec::new();
    let mut missing = Vec::new();
    for id in ids {
        let requirements = declared.get(&id).cloned().unwrap_or_default();
        let spec = requirements
            .iter()
            .find_map(|(_, _, _, spec)| spec.clone())
            .or_else(|| tool_spec(&id));
        let Some(spec) = spec else {
            missing.push(json!({
                "id": id,
                "constraint": "",
                "required_by": [],
                "reason": "插件没有声明 probe，底座无法探测这个工具",
            }));
            continue;
        };
        let required_by = requirements
            .iter()
            .map(|(_, _, plugin_id, _)| plugin_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        match resolve(&spec) {
            Some(tool) => {
                for (constraint, _, plugin_id, _) in &requirements {
                    if satisfies(&tool.version, constraint) == Some(false) {
                        missing.push(json!({
                            "id": id,
                            "constraint": constraint,
                            "required_by": [plugin_id],
                            "current_version": tool.version,
                            "reason": "已安装版本不满足约束",
                        }));
                    }
                }
                tools.push(json!({
                    "id": tool.id,
                    "state": "satisfied",
                    "path": tool.path,
                    "version": tool.version,
                    "source": tool.source,
                    "storage": if tool.source == "store" { "managed" } else { "external" },
                    "version_unknown": tool.version_unknown,
                    "features": tool.features,
                    "features_verified": tool.features_verified,
                    "required_by": required_by,
                    "warnings": tool.warnings,
                }));
            }
            None => {
                missing.push(json!({
                    "id": id,
                    "constraint": requirements
                        .first()
                        .map(|(constraint, _, _, _)| constraint.clone())
                        .unwrap_or_default(),
                    "required_by": required_by,
                    "reason": "未找到",
                }));
            }
        }
    }

    json!({
        "schema_version": SCHEMA_VERSION,
        "root": {
            "path": root.path,
            "source": root.source,
            "exists": root.exists,
            "platform": platform_key(),
        },
        "tools": tools,
        "missing": missing,
        "plugins": plugins.iter().map(|(id, name, environment)| json!({
            "id": id,
            "name": name,
            "environment": environment,
        })).collect::<Vec<_>>(),
        "warnings": [],
    })
}

// ---------------------------------------------------------------------------
// 安装 / 校验 / 移除
// ---------------------------------------------------------------------------

const MAX_ARTIFACT_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const STALE_LOCK: Duration = Duration::from_secs(30 * 60);
const MAX_ARCHIVE_ENTRIES: usize = 4_096;

fn input_text(input: &Value, key: &str) -> String {
    input
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// 校验插件声明的来源是否「可执行」。返回规范化（小写）后的摘要。
pub(crate) fn validate_source(source: &EnvironmentSource) -> Result<String, String> {
    let urls = std::iter::once(source.url.trim())
        .chain(source.mirrors.iter().map(String::as_str))
        .filter(|value| !value.trim().is_empty())
        .collect::<Vec<_>>();
    if urls.is_empty() {
        return Err("来源缺少 url".to_string());
    }
    for url in urls {
        let url = url.trim();
        let lower = url.to_ascii_lowercase();
        if !lower.starts_with("https://") {
            return Err(format!("来源必须是 https 地址: {url}"));
        }
        if url.contains('@') {
            return Err("来源地址不能内嵌凭据".to_string());
        }
        if url.contains('?') || url.contains('#') {
            return Err("来源地址不能带查询串或片段（签名参数会进日志）".to_string());
        }
        let rest = &lower["https://".len()..];
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        if host.is_empty() {
            return Err(format!("来源缺少主机名: {url}"));
        }
        if path.contains("latest") {
            return Err(format!("来源必须是版本化地址，不能是 latest: {url}"));
        }
    }
    let digest = source.sha256.trim().to_ascii_lowercase();
    if digest.len() != 64
        || !digest
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Err("sha256 必须是 64 位十六进制".to_string());
    }
    if source.size == 0 || source.size > MAX_ARTIFACT_BYTES {
        return Err(format!("制品大小超出允许范围: {}", source.size));
    }
    if source.license.trim().is_empty() {
        return Err("必须声明许可（license），安装前要展示给用户".to_string());
    }
    match source.layout.trim() {
        "" | "file" | "zip" => {}
        other => return Err(format!("不支持的 layout: {other}")),
    }
    if !source.version.trim().is_empty() && !safe_segment(source.version.trim()) {
        return Err(format!("版本号不适合作为目录名: {}", source.version));
    }
    Ok(digest)
}

/// 版本/变体只允许安全字符，避免用 `..` 或分隔符写到别处。
fn safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+'))
}

fn effective_layout(source: &EnvironmentSource) -> &str {
    match source.layout.trim() {
        "" => "file",
        other => other,
    }
}

fn variant_name(source: &EnvironmentSource) -> String {
    let variant = source.variant.trim();
    if variant.is_empty() {
        "official".to_string()
    } else {
        variant.to_string()
    }
}

fn file_sha256(path: &Path) -> Result<String, Box<dyn Error>> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn download(url: &str, target: &Path) -> Result<(u64, String), Box<dyn Error>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|error| format!("无法创建下载客户端: {error}"))?;
    let mut response = client
        .get(url)
        .send()
        .map_err(|error| format!("下载失败: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("下载失败: HTTP {}", response.status()).into());
    }
    let mut file = fs::File::create(target)?;
    let mut hasher = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = response.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > MAX_ARTIFACT_BYTES {
            return Err("制品超过大小上限，已中止".into());
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])?;
    }
    file.flush()?;
    Ok((total, format!("{:x}", hasher.finalize())))
}

fn safe_relative(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        return None;
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

fn extract_zip(archive_path: &Path, target: &Path) -> Result<(), Box<dyn Error>> {
    let file = fs::File::open(archive_path)?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("解析 zip 失败: {error}"))?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(format!("压缩包条目过多: {}", archive.len()).into());
    }
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("读取 zip 条目失败: {error}"))?;
        let Some(relative) = safe_relative(entry.name()) else {
            return Err(format!("压缩包包含不安全路径: {}", entry.name()).into());
        };
        let destination = target.join(relative);
        if entry.name().ends_with('/') {
            fs::create_dir_all(&destination)?;
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = fs::File::create(&destination)?;
        std::io::copy(&mut entry, &mut output)?;
    }
    Ok(())
}

fn find_binary(directory: &Path, name: &str) -> Option<PathBuf> {
    let candidates = [
        format!("{name}.exe"),
        name.to_string(),
        format!("bin/{name}.exe"),
        format!("bin/{name}"),
    ];
    candidates
        .iter()
        .map(|candidate| directory.join(candidate))
        .find(|path| path.is_file())
}

fn final_directory(
    root: &Path,
    id: &str,
    version: &str,
    source: &EnvironmentSource,
    digest: &str,
) -> PathBuf {
    root.join(id)
        .join(version)
        .join(format!("{}-{}", platform_key(), variant_name(source)))
        .join(&digest[..12.min(digest.len())])
}

struct InstallLock {
    path: PathBuf,
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_lock(root: &Path, key: &str) -> Result<InstallLock, Box<dyn Error>> {
    let directory = root.join(".locks");
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{key}.lock"));
    for attempt in 0..2 {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                let _ = write!(file, "{}", std::process::id());
                return Ok(InstallLock { path });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let stale = fs::metadata(&path)
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                    .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                    .is_some_and(|age| age > STALE_LOCK);
                if stale && attempt == 0 {
                    let _ = fs::remove_file(&path);
                    continue;
                }
                return Err(format!("另一个安装任务正在进行：{}", path.display()).into());
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err("无法获取安装锁".into())
}

/// 把一份制品装进托管 store。`local` 为离线导入路径，None 时按清单下载。
pub(crate) fn install_source(
    root: &Path,
    spec: &ToolSpec,
    source: &EnvironmentSource,
    digest: &str,
    local: Option<&Path>,
) -> Result<Value, Box<dyn Error>> {
    let id = spec.id.as_str();
    if !spec.managed {
        return Err(format!("{id} 只声明了 probe，没有声明来源，Agent 不代装").into());
    }
    let staging = root
        .join(".staging")
        .join(format!("{id}-{}", &digest[..12]));
    if staging.exists() {
        fs::remove_dir_all(&staging).ok();
    }
    fs::create_dir_all(&staging)
        .map_err(|error| format!("创建 staging 失败（{}）: {error}", staging.display()))?;
    let artifact = staging.join("artifact.bin");

    let (size, actual_digest) = match local {
        Some(path) => {
            // 离线导入也走同一条落库路径：先拷进 staging，再统一校验与放置。
            fs::copy(path, &artifact)?;
            (fs::metadata(&artifact)?.len(), file_sha256(&artifact)?)
        }
        None => {
            let mut outcome: Result<(u64, String), Box<dyn Error>> =
                Err(format!("下载失败：{}", source.url).into());
            for url in std::iter::once(source.url.trim())
                .chain(source.mirrors.iter().map(String::as_str))
                .filter(|value| !value.trim().is_empty())
            {
                match download(url, &artifact) {
                    Ok(result) => {
                        outcome = Ok(result);
                        break;
                    }
                    Err(error) => outcome = Err(error),
                }
            }
            outcome?
        }
    };
    if size != source.size {
        fs::remove_dir_all(&staging).ok();
        return Err(format!("制品大小不符：声明 {}，实际 {size}", source.size).into());
    }
    if !actual_digest.eq_ignore_ascii_case(digest) {
        fs::remove_dir_all(&staging).ok();
        return Err(format!("摘要不符：声明 {digest}，实际 {actual_digest}").into());
    }

    let payload = staging.join("payload");
    fs::create_dir_all(&payload)?;
    let provides = if source.provides.is_empty() {
        vec![id.to_string()]
    } else {
        source.provides.clone()
    };
    match effective_layout(source) {
        "zip" => {
            extract_zip(&artifact, &payload)?;
            fs::remove_file(&artifact).ok();
        }
        _ => {
            // 单文件落地名固定为「第一个提供的工具名」：URL 文件名千奇百怪，
            // 用它会让后面的查找和注入依赖上游命名。
            let name = if source.entry.trim().is_empty() {
                if cfg!(windows) {
                    format!("{}.exe", provides[0])
                } else {
                    provides[0].clone()
                }
            } else {
                source.entry.trim().to_string()
            };
            let relative = safe_relative(&name).ok_or("制品文件名不安全")?;
            let destination = payload.join(&relative);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(&artifact, &destination)?;
        }
    }

    let mut binaries: Vec<(String, String, PathBuf)> = Vec::new();
    let mut probed_version = String::new();
    for name in &provides {
        let entry_path = if source.entry.trim().is_empty() {
            find_binary(&payload, name)
        } else {
            let relative = safe_relative(source.entry.trim()).ok_or("入口路径不安全")?;
            let candidate = payload.join(relative);
            candidate.is_file().then_some(candidate)
        };
        let Some(path) = entry_path else {
            fs::remove_dir_all(&staging).ok();
            return Err(format!("制品里没有找到 {name}").into());
        };
        if probed_version.is_empty() {
            // 优先用本条需求的规格；一个制品提供多个工具时回落到内置种子。
            let probe_spec = if name == &spec.id {
                Some(spec.clone())
            } else {
                tool_spec(name)
            };
            if let Some(probe_spec) = probe_spec {
                probed_version = probe_version(&probe_spec, &path).unwrap_or_default();
            }
        }
        let relative = path
            .strip_prefix(&payload)
            .map_err(|_| "制品路径越界")?
            .to_string_lossy()
            .replace('\\', "/");
        binaries.push((name.clone(), relative, path));
    }

    let version = match (probed_version.as_str(), source.version.trim()) {
        ("", "") => {
            fs::remove_dir_all(&staging).ok();
            return Err("无法确定版本：探测失败且清单未声明 version".into());
        }
        ("", declared) => declared.to_string(),
        (probed, "") => probed.to_string(),
        (probed, declared) => {
            if crate::skill::resolver::compare_versions(probed, declared).is_ne() {
                fs::remove_dir_all(&staging).ok();
                return Err(format!("版本不符：清单声明 {declared}，制品实际 {probed}").into());
            }
            probed.to_string()
        }
    };
    if !safe_segment(&version) {
        fs::remove_dir_all(&staging).ok();
        return Err(format!("版本号不适合作为目录名: {version}").into());
    }

    let final_dir = final_directory(root, id, &version, source, digest);
    if final_dir.join("install.json").is_file() {
        fs::remove_dir_all(&staging).ok();
        return Ok(json!({
            "state": "satisfied",
            "reused": true,
            "directory": display(&final_dir),
            "version": version,
            "artifact_sha256": digest,
        }));
    }
    if let Some(parent) = final_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    if final_dir.exists() {
        fs::remove_dir_all(&final_dir)?;
    }
    fs::rename(&payload, &final_dir).map_err(|error| format!("落库失败: {error}"))?;

    let mut files = Vec::new();
    for (_, relative, _) in &binaries {
        // payload 已经 rename 成 final_dir，按最终路径重算摘要。
        let path = final_dir.join(relative);
        files.push(json!({
            "path": relative,
            "size": fs::metadata(&path).map(|metadata| metadata.len()).unwrap_or(0),
            "sha256": file_sha256(&path)?,
        }));
    }
    let manifest = json!({
        "schema_version": SCHEMA_VERSION,
        "id": id,
        "version": version,
        "variant": variant_name(source),
        "artifact_sha256": digest,
        "artifact_size": size,
        "source_id": source.id,
        "source_url": source.url,
        "license": source.license,
        "installed_at": now_stamp(),
        "features": Vec::<String>::new(),
        "provides": binaries
            .iter()
            .map(|(name, relative, _)| json!({"name": name, "path": relative}))
            .collect::<Vec<_>>(),
        "files": files,
    });
    let temporary = final_dir.join("install.json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(&manifest)?)?;
    fs::rename(&temporary, final_dir.join("install.json"))?;
    fs::remove_dir_all(&staging).ok();

    Ok(json!({
        "state": "installed",
        "id": id,
        "version": version,
        "directory": display(&final_dir),
        "artifact_sha256": digest,
        "artifact_size": size,
        "license": source.license,
        "provides": manifest["provides"],
        "files": manifest["files"],
    }))
}

fn now_stamp() -> String {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

/// `extension.environment.install`：按插件声明的来源安装一个环境。
pub(crate) fn install(input: &Value) -> Result<Value, Box<dyn Error>> {
    let plugin_id = input_text(input, "plugin_id");
    let environment_id = input_text(input, "environment_id");
    if plugin_id.is_empty() || environment_id.is_empty() {
        return Err("必须提供 plugin_id 与 environment_id".into());
    }
    let plugin = crate::capability::plugin::scan_plugins()?
        .into_iter()
        .find(|item| item.id == plugin_id && item.enabled)
        .ok_or_else(|| format!("插件不可用：{plugin_id}"))?;
    let requirement = plugin
        .environment
        .iter()
        .find(|requirement| requirement.id == environment_id)
        .ok_or_else(|| format!("插件 {plugin_id} 没有声明 {environment_id}"))?;
    let spec = spec_for(requirement).ok_or_else(|| {
        format!("插件 {plugin_id} 的 {environment_id} 没有可用的探活规格（缺少 probe）")
    })?;
    let source = requirement.source.as_ref().ok_or_else(|| {
        format!("插件 {plugin_id} 没有为 {environment_id} 声明来源，Agent 不猜来源")
    })?;
    let digest = validate_source(source)?;
    if let Some(tool) = resolve_spec(
        &spec,
        &requirement.constraint,
        &requirement.features,
        Some(&digest),
    ) {
        return Ok(json!({"state": "satisfied", "reused": true, "tool": tool}));
    }
    let root = PathBuf::from(root().path);
    let local = input_text(input, "path");
    let local = if local.is_empty() {
        None
    } else {
        let path = PathBuf::from(&local);
        if !path.is_file() {
            return Err(format!("离线包路径不是文件：{local}").into());
        }
        Some(path)
    };
    let plan = json!({
        "environment": environment_id,
        "plugin_id": plugin_id,
        "url": source.url,
        "size": source.size,
        "sha256": digest,
        "license": source.license,
        "layout": effective_layout(source),
        "declared_version": source.version.trim(),
        "offline_path": local.as_ref().map(|path| display(path)),
        "target": display(&final_directory(
            &root,
            &environment_id,
            source.version.trim(),
            source,
            &digest
        )),
    });
    if input
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(json!({"state": "planned", "plan": plan}));
    }
    let _lock = acquire_lock(&root, &format!("{environment_id}-{}", &digest[..12]))?;
    let installed = install_source(&root, &spec, source, &digest, local.as_deref())?;
    Ok(json!({"state": "installed", "plan": plan, "installed": installed}))
}

/// `extension.environment.verify`：按 install.json 复核落库文件，发现被替换/损坏。
pub(crate) fn verify(input: &Value) -> Result<Value, Box<dyn Error>> {
    verify_in(&PathBuf::from(root().path), &input_text(input, "id"))
}

fn verify_in(root: &Path, only_id: &str) -> Result<Value, Box<dyn Error>> {
    let mut entries = Vec::new();
    let Ok(ids) = fs::read_dir(root) else {
        return Ok(json!({"schema_version": SCHEMA_VERSION, "state": "empty", "entries": []}));
    };
    for id_entry in ids.flatten() {
        if !id_entry
            .file_type()
            .map(|kind| kind.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let id = id_entry.file_name().to_string_lossy().to_string();
        if id.starts_with('.') || (!only_id.is_empty() && id != only_id) {
            continue;
        }
        for (directory, manifest) in installed_manifests(&id_entry.path()) {
            let mut mismatches = Vec::new();
            let mut checked = 0_u32;
            for file in manifest
                .get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let (Some(relative), Some(expected)) = (
                    file.get("path").and_then(Value::as_str),
                    file.get("sha256").and_then(Value::as_str),
                ) else {
                    continue;
                };
                checked += 1;
                match file_sha256(&directory.join(relative)) {
                    Ok(actual) if actual.eq_ignore_ascii_case(expected) => {}
                    Ok(actual) => mismatches
                        .push(json!({"path": relative, "expected": expected, "actual": actual})),
                    Err(error) => {
                        mismatches.push(json!({"path": relative, "error": error.to_string()}))
                    }
                }
            }
            entries.push(json!({
                "id": id,
                "version": manifest.get("version").cloned().unwrap_or(Value::Null),
                "variant": manifest.get("variant").cloned().unwrap_or(Value::Null),
                "artifact_sha256": manifest.get("artifact_sha256").cloned().unwrap_or(Value::Null),
                "directory": display(&directory),
                "files_checked": checked,
                "state": if mismatches.is_empty() { "ok" } else { "corrupt" },
                "mismatches": mismatches,
            }));
        }
    }
    let state = if entries.iter().any(|entry| entry["state"] == "corrupt") {
        "corrupt"
    } else if entries.is_empty() {
        "empty"
    } else {
        "ok"
    };
    Ok(json!({"schema_version": SCHEMA_VERSION, "state": state, "entries": entries}))
}

fn installed_manifests(base: &Path) -> Vec<(PathBuf, Value)> {
    let mut found = Vec::new();
    let mut pending = vec![base.to_path_buf()];
    let mut visited = 0;
    while let Some(directory) = pending.pop() {
        visited += 1;
        if visited > 512 {
            break;
        }
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if path.join("install.json").is_file() {
                if let Ok(content) = fs::read_to_string(path.join("install.json")) {
                    if let Ok(manifest) = serde_json::from_str::<Value>(&content) {
                        found.push((path, manifest));
                    }
                }
            } else {
                pending.push(path);
            }
        }
    }
    found
}

/// `extension.environment.remove`：移除一个已装版本。被插件引用且未 force 时拒绝。
pub(crate) fn remove(input: &Value) -> Result<Value, Box<dyn Error>> {
    let id = input_text(input, "id");
    let version = input_text(input, "version");
    if id.is_empty() || version.is_empty() {
        return Err("必须提供 id 与 version".into());
    }
    let force = input.get("force").and_then(Value::as_bool).unwrap_or(false);
    let root = PathBuf::from(root().path);
    let required_by = crate::capability::plugin::scan_plugins()?
        .into_iter()
        .filter(|plugin| plugin.enabled)
        .filter(|plugin| {
            plugin.environment.iter().any(|requirement| {
                requirement.id == id
                    && !matches!(satisfies(&version, &requirement.constraint), Some(false))
            })
        })
        .map(|plugin| plugin.id)
        .collect::<Vec<_>>();
    if !required_by.is_empty() && !force {
        return Err(format!(
            "仍有插件声明该环境：{}；确认不再需要后带 force 重试",
            required_by.join(", ")
        )
        .into());
    }
    let version_dir = root.join(&id).join(&version);
    if !version_dir.is_dir() {
        return Err(format!("未安装 {id} {version}").into());
    }
    let directories = installed_manifests(&version_dir)
        .into_iter()
        .map(|(directory, _)| directory)
        .collect::<Vec<_>>();
    let mut removed = 0;
    for directory in &directories {
        fs::remove_dir_all(directory)?;
        removed += 1;
    }
    // 变体目录空了就一起收掉，避免留下空壳让人以为还装着。
    if let Ok(variants) = fs::read_dir(&version_dir) {
        for variant in variants.flatten() {
            let path = variant.path();
            if path.is_dir()
                && fs::read_dir(&path)
                    .map(|mut items| items.next().is_none())
                    .unwrap_or(false)
            {
                fs::remove_dir(&path).ok();
            }
        }
    }
    if fs::read_dir(&version_dir)
        .map(|mut items| items.next().is_none())
        .unwrap_or(false)
    {
        fs::remove_dir(&version_dir).ok();
    }
    Ok(
        json!({"state": "removed", "id": id, "version": version, "removed": removed, "required_by": required_by}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requirement(id: &str, constraint: &str) -> EnvironmentRequirement {
        EnvironmentRequirement {
            id: id.to_string(),
            constraint: constraint.to_string(),
            ..EnvironmentRequirement::default()
        }
    }

    #[test]
    fn parses_versions_from_common_outputs() {
        assert_eq!(
            parse_version("ffmpeg version 6.1.1-full_build Copyright"),
            "6.1.1"
        );
        assert_eq!(parse_version("v24.22.2"), "24.22.2");
        assert_eq!(parse_version("Python 3.12.4"), "3.12.4");
        assert_eq!(parse_version("yt-dlp 2024.11.18"), "2024.11.18");
        assert_eq!(parse_version("no digits here"), "");
    }

    #[test]
    fn satisfies_supports_the_declared_operators() {
        assert_eq!(satisfies("6.1.1", ""), Some(true));
        assert_eq!(satisfies("6.1.1", "*"), Some(true));
        assert_eq!(satisfies("6.1.1", ">=6.0 <7"), Some(true));
        assert_eq!(satisfies("5.1.2", ">=6.0"), Some(false));
        assert_eq!(satisfies("7.0.0", "<7"), Some(false));
        assert_eq!(satisfies("6.1.1", "^6"), Some(true));
        assert_eq!(satisfies("7.0.0", "^6"), Some(false));
        assert_eq!(satisfies("6.1.1", "=6.1.1"), Some(true));
        assert_eq!(satisfies("6.1.0", "=6.1.1"), Some(false));
        assert_eq!(satisfies("", ">=6.0"), None);
    }

    #[test]
    fn root_precedence_is_argument_environment_pointer_default() {
        let shared = std::env::temp_dir().join(format!("env-root-{}", rand::random::<u64>()));
        let default = shared.join("environments");
        let argument = shared.join("from-argument");
        let environment = shared.join("from-environment");
        let pointer = shared.join("from-pointer");

        let resolved = root_from(
            Some(argument.to_string_lossy().to_string()),
            Some(environment.to_string_lossy().to_string()),
            Some(pointer.to_string_lossy().to_string()),
            &shared,
        );
        assert_eq!(resolved.source, "argument");
        assert_eq!(resolved.path, display(&argument));

        let resolved = root_from(
            None,
            Some(environment.to_string_lossy().to_string()),
            Some(pointer.to_string_lossy().to_string()),
            &shared,
        );
        assert_eq!(resolved.source, "environment");

        let resolved = root_from(
            None,
            None,
            Some(pointer.to_string_lossy().to_string()),
            &shared,
        );
        assert_eq!(resolved.source, "pointer");

        let resolved = root_from(None, None, None, &shared);
        assert_eq!(resolved.source, "default");
        assert_eq!(resolved.path, display(&default));
    }

    #[test]
    fn relative_unc_and_parent_roots_fall_back_to_default() {
        let shared = std::env::temp_dir().join(format!("env-root-{}", rand::random::<u64>()));
        for candidate in [
            "relative\\dir",
            r"\\server\share\environments",
            "..\\escape",
        ] {
            let resolved = root_from(Some(candidate.to_string()), None, None, &shared);
            assert_eq!(resolved.source, "default", "{candidate}");
        }
    }

    #[test]
    fn store_candidate_must_match_constraint_and_features() {
        let root = std::env::temp_dir().join(format!("env-store-{}", rand::random::<u64>()));
        let directory = root.join("ffmpeg").join("6.1.1").join("windows-x64-full");
        std::fs::create_dir_all(directory.join("bin")).unwrap();
        std::fs::write(directory.join("bin").join("ffmpeg.exe"), b"fixture").unwrap();
        std::fs::write(
            directory.join("install.json"),
            json!({
                "schema_version": 1,
                "id": "ffmpeg",
                "version": "6.1.1",
                "variant": "full",
                "features": ["libx264"],
                "provides": [{"name": "ffmpeg", "path": "bin/ffmpeg.exe"}]
            })
            .to_string(),
        )
        .unwrap();

        let spec = tool_spec("ffmpeg").unwrap();
        let candidates = scan_store(&root, &spec);
        assert_eq!(candidates.len(), 1);
        assert!(pick_store(
            scan_store(&root, &spec),
            ">=6.0 <7",
            &["libx264".to_string()],
            None
        )
        .is_some());
        assert!(pick_store(scan_store(&root, &spec), ">=7", &[], None).is_none());
        assert!(pick_store(
            scan_store(&root, &spec),
            ">=6",
            &["libx265".to_string()],
            None
        )
        .is_none());

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn requirement_parsing_defaults_to_required() {
        let parsed: Vec<EnvironmentRequirement> = serde_json::from_str(
            r#"[{"id":"ffmpeg","constraint":">=6"},{"id":"node","required":false,"fallback":"degrade"}]"#,
        )
        .unwrap();
        assert!(parsed[0].required);
        assert!(!parsed[1].required);
        assert_eq!(parsed[0].constraint, ">=6");
    }

    #[test]
    fn env_variable_names_are_stable() {
        assert_eq!(env_name("ffmpeg"), "HIMIND_ENV_FFMPEG");
        assert_eq!(env_name("yt-dlp"), "HIMIND_ENV_YT_DLP");
    }

    #[test]
    fn empty_requirements_never_probe() {
        assert!(plugin_environment(&[]).is_empty());
        assert!(preflight("com.himind.test", &[]).is_ok());
    }

    #[test]
    fn missing_required_environment_blocks_with_structured_payload() {
        let temporary = std::env::temp_dir().join(format!("env-missing-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&temporary).unwrap();
        // 用一个不可能存在的二进制名，保证与宿主机器无关。
        let requirement = EnvironmentRequirement {
            id: "ffmpeg".to_string(),
            constraint: ">=999".to_string(),
            required: true,
            ..EnvironmentRequirement::default()
        };
        let error = preflight("com.himind.test", &[requirement]).unwrap_err();
        let blocked = error.downcast_ref::<EnvironmentBlocked>().unwrap();
        assert_eq!(blocked.payload()["code"], "environment_missing");
        assert_eq!(blocked.payload()["plugin_id"], "com.himind.test");
        std::fs::remove_dir_all(&temporary).ok();
    }

    #[test]
    fn unknown_tool_id_is_reported_not_silently_ignored() {
        let state = requirement_state(&requirement("no-such-tool", ""));
        assert!(state.is_err());
        // 没有声明 probe 时必须说清原因，而不是只报「未知」。
        assert!(state.unwrap_err().contains("没有声明 probe"));
    }

    #[test]
    fn declared_probe_makes_an_unknown_tool_resolvable() {
        // 关键行为：底座不再持有工具清单，插件声明探活方式即可参与解析。
        let mut declared = requirement("dws", "");
        declared.probe = Some(EnvironmentProbe {
            binaries: vec!["dws-not-installed-on-this-machine".to_string()],
            version_args: vec!["--version".to_string()],
        });
        let spec = spec_for(&declared).expect("declared probe should produce a spec");
        assert_eq!(spec.id, "dws");
        assert_eq!(spec.binaries, vec!["dws-not-installed-on-this-machine"]);
        // 只声明 probe 表示「本机已装、只探测」，Agent 不代装。
        assert!(!spec.managed);

        // 探不到的报错是「未找到」，不再是「未知环境 id」。
        let state = requirement_state(&declared);
        assert!(state.is_err());
        assert!(state.unwrap_err().contains("未找到"));
    }

    #[test]
    fn probes_require_tool_names_and_single_version_flags() {
        let mut declared = requirement("../dws", "");
        let mut probe = EnvironmentProbe {
            binaries: vec!["dws.cmd".into()],
            version_args: vec!["--version".into()],
        };
        declared.probe = Some(probe.clone());
        assert!(spec_for(&declared).is_none());
        declared.id = "dws".into();
        probe.binaries = vec!["C:/tools/dws.cmd".into()];
        declared.probe = Some(probe.clone());
        assert!(spec_for(&declared).is_none());
        probe.binaries = vec!["dws.cmd".into()];
        probe.version_args = vec!["--version".into(), "extra".into()];
        declared.probe = Some(probe);
        assert!(spec_for(&declared).is_none());
    }

    #[test]
    fn declared_probe_overrides_the_seed_spec() {
        let mut overridden = requirement("node", "");
        overridden.probe = Some(EnvironmentProbe {
            binaries: vec!["custom-node-binary".to_string()],
            version_args: vec!["-v".to_string()],
        });
        let spec = spec_for(&overridden).unwrap();
        assert_eq!(spec.binaries, vec!["custom-node-binary"]);
        assert_eq!(spec.version_args, vec!["-v"]);
    }

    #[test]
    fn seeded_tools_still_resolve_without_any_probe() {
        // 历史插件没写 probe，仍按内置种子解析。
        for id in SEED_TOOL_IDS {
            let spec = spec_for(&requirement(id, "")).unwrap_or_else(|| panic!("{id} seed lost"));
            assert_eq!(spec.id, id);
            assert!(!spec.binaries.is_empty(), "{id} seed lost binaries");
        }
    }

    #[test]
    fn declared_source_marks_the_tool_as_installable() {
        let mut declared = requirement("dws", "");
        declared.probe = Some(EnvironmentProbe {
            binaries: vec!["dws.cmd".to_string()],
            version_args: vec!["--version".to_string()],
        });
        // 只声明 probe 时不可托管；补上来源后变得可托管。
        assert!(!spec_for(&declared).unwrap().managed);
        declared.source = Some(EnvironmentSource {
            url: "https://example.com/dws.zip".to_string(),
            size: 1,
            sha256: "00".repeat(32),
            ..EnvironmentSource::default()
        });
        assert!(spec_for(&declared).unwrap().managed);
    }

    fn fake_tool(id: &str, version: &str) -> ResolvedTool {
        ResolvedTool {
            id: id.to_string(),
            path: format!("C:\\tools\\{id}.exe"),
            version: version.to_string(),
            source: "path".to_string(),
            store_version: String::new(),
            variant: String::new(),
            artifact_sha256: String::new(),
            features: Vec::new(),
            features_verified: false,
            version_unknown: false,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn status_reports_satisfied_missing_and_usage() {
        let root = EnvironmentRoot {
            path: "C:\\HiMindAgent\\environments".to_string(),
            source: "default".to_string(),
            exists: false,
        };
        let plugins: Vec<PluginDeclaration> = vec![
            (
                "com.himind.a".to_string(),
                "A".to_string(),
                vec![requirement("ffmpeg", ">=6")],
            ),
            (
                "com.himind.b".to_string(),
                "B".to_string(),
                vec![
                    EnvironmentRequirement {
                        id: "ffmpeg".to_string(),
                        constraint: ">=7".to_string(),
                        ..EnvironmentRequirement::default()
                    },
                    requirement("node", ">=20"),
                ],
            ),
        ];
        let resolve = |spec: &ToolSpec| match spec.id.as_str() {
            "ffmpeg" => Some(fake_tool("ffmpeg", "6.1.1")),
            _ => None,
        };
        let output = status_from(&plugins, None, &root, &resolve);
        let tools = output["tools"].as_array().unwrap();
        let ffmpeg = tools.iter().find(|tool| tool["id"] == "ffmpeg").unwrap();
        assert_eq!(ffmpeg["state"], "satisfied");
        assert_eq!(ffmpeg["version"], "6.1.1");
        assert_eq!(ffmpeg["required_by"].as_array().unwrap().len(), 2);

        let missing = output["missing"].as_array().unwrap();
        assert!(missing.iter().any(|item| item["id"] == "node"));
        assert!(missing
            .iter()
            .any(|item| item["id"] == "ffmpeg" && item["constraint"] == ">=7"));
        assert_eq!(output["plugins"].as_array().unwrap().len(), 2);

        let filtered = status_from(&plugins, Some("com.himind.a"), &root, &resolve);
        assert_eq!(filtered["plugins"].as_array().unwrap().len(), 1);
        // 过滤的是插件，不是工具：ffmpeg 仍按 A 的声明盘点，B 的 >=7 约束被过滤掉。
        let ffmpeg = filtered["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["id"] == "ffmpeg")
            .unwrap();
        assert_eq!(ffmpeg["required_by"].as_array().unwrap().len(), 1);
        assert!(!filtered["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "ffmpeg"));
    }

    #[test]
    fn injection_never_rewrites_path() {
        assert!(plugin_environment(&[]).is_empty());
        let variables = plugin_environment(&[requirement("node", ">=999")]);
        assert!(variables.iter().all(|(key, _)| key != "PATH"));
        let payload = variables
            .iter()
            .find(|(key, _)| key == "HIMIND_ENV_JSON")
            .map(|(_, value)| value)
            .expect("HIMIND_ENV_JSON must always be present");
        let parsed: Value = serde_json::from_str(payload).unwrap();
        assert!(parsed["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "node"));
    }

    /// 真机烟雾：只断言结构不变量，不依赖这台机器装了哪些工具。
    #[test]
    fn status_smoke_keeps_structural_invariants() {
        let output = status(&json!({})).expect("extension.environment.status");
        assert_eq!(output["schema_version"], SCHEMA_VERSION);
        let root = output["root"]["path"].as_str().unwrap_or_default();
        assert!(!root.is_empty());
        assert!(Path::new(root).is_absolute(), "{root}");
        assert!(output["tools"].is_array());
        assert!(output["missing"].is_array());
        assert!(output["plugins"].is_array());
        if std::env::var_os("HIMIND_ENV_STATUS_DUMP").is_some() {
            println!(
                "{}",
                serde_json::to_string_pretty(&output).unwrap_or_default()
            );
        }
    }

    fn sample_source(size: u64, digest: &str) -> EnvironmentSource {
        EnvironmentSource {
            id: "test-source".to_string(),
            url: "https://example.com/tool.exe".to_string(),
            mirrors: Vec::new(),
            size,
            sha256: digest.to_string(),
            license: "Unlicense".to_string(),
            layout: "file".to_string(),
            entry: String::new(),
            version: "2026.11.23".to_string(),
            variant: String::new(),
            provides: Vec::new(),
        }
    }

    #[test]
    fn source_policy_rejects_unsafe_shapes() {
        let digest = "a".repeat(64);
        let ok = sample_source(10, &digest);
        assert!(validate_source(&ok).is_ok());

        let mut http = ok.clone();
        http.url = "http://example.com/x.exe".to_string();
        assert!(validate_source(&http).is_err());

        let mut latest = ok.clone();
        latest.url = "https://example.com/latest/download".to_string();
        assert!(validate_source(&latest).is_err());

        let mut query = ok.clone();
        query.url = "https://example.com/x.exe?token=1".to_string();
        assert!(validate_source(&query).is_err());

        let mut no_license = ok.clone();
        no_license.license = String::new();
        assert!(validate_source(&no_license).is_err());

        let mut bad_hash = ok.clone();
        bad_hash.sha256 = "xyz".to_string();
        assert!(validate_source(&bad_hash).is_err());

        let mut too_big = ok.clone();
        too_big.size = MAX_ARTIFACT_BYTES + 1;
        assert!(validate_source(&too_big).is_err());
    }

    #[test]
    fn local_install_is_content_addressed_and_digest_pinned() {
        let base = std::env::temp_dir().join(format!("env-install-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&base).unwrap();
        let artifact = base.join("artifact.exe");
        std::fs::write(&artifact, b"fake-binary").unwrap();
        let digest = file_sha256(&artifact).unwrap();
        let size = std::fs::metadata(&artifact).unwrap().len();
        let source = sample_source(size, &digest);
        let root = base.join("environments");

        let outcome = install_source(
            &root,
            &tool_spec("yt-dlp").unwrap(),
            &source,
            &digest,
            Some(&artifact),
        )
        .unwrap();
        assert_eq!(outcome["state"], "installed");
        let directory = outcome["directory"].as_str().unwrap().to_string();
        assert!(directory.contains(&digest[..12]), "{directory}");
        assert!(Path::new(&directory).join("install.json").is_file());
        assert!(Path::new(&directory).join("yt-dlp.exe").is_file());

        let found = scan_store(&root, &tool_spec("yt-dlp").unwrap());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].artifact_sha256, digest);
        assert!(pick_store(found, ">=2024", &[], Some(&digest)).is_some());
        let other = "b".repeat(64);
        assert!(
            pick_store(
                scan_store(&root, &tool_spec("yt-dlp").unwrap()),
                ">=2024",
                &[],
                Some(&other)
            )
            .is_none(),
            "不同摘要不能被当成同一份制品"
        );

        // 篡改后 verify 必须报 corrupt
        std::fs::write(Path::new(&directory).join("yt-dlp.exe"), b"tampered").unwrap();
        let report = verify_in(&root, "").unwrap();
        assert_eq!(report["state"], "corrupt");

        // 同摘要重复安装是幂等的
        let again = install_source(
            &root,
            &tool_spec("yt-dlp").unwrap(),
            &source,
            &digest,
            Some(&artifact),
        )
        .unwrap();
        assert_eq!(again["reused"], true);

        std::fs::remove_dir_all(&base).ok();
    }

    /// 联网端到端：手动运行（`--ignored`）。下载 yt-dlp 到临时根并复核。
    ///
    /// 不写真实环境根：本机 `%LOCALAPPDATA%\HiMindAgent` 带有沙箱能力 SID 的 ACL，
    /// 由测试宿主派生的进程不一定持有该 SID；真实写入留待安装版 Agent 验收。
    #[test]
    #[ignore = "联网下载约 24MB，手动运行"]
    fn installs_yt_dlp_from_official_release() {
        let base = std::env::temp_dir().join(format!("env-ytdlp-{}", rand::random::<u64>()));
        let root = base.join("environments");
        let source = EnvironmentSource {
            id: "yt-dlp-official".to_string(),
            url: "https://github.com/yt-dlp/yt-dlp/releases/download/2026.11.23/yt-dlp.exe"
                .to_string(),
            mirrors: Vec::new(),
            size: 23_627_865,
            sha256: "622ed48023cac1daa52a3bf3a6ac38f03514de214b5f0fa069389fd0f6d17e5c".to_string(),
            license: "Unlicense".to_string(),
            layout: "file".to_string(),
            entry: String::new(),
            version: "2026.11.23".to_string(),
            variant: "official".to_string(),
            provides: Vec::new(),
        };
        let digest = validate_source(&source).unwrap();
        let outcome =
            install_source(&root, &tool_spec("yt-dlp").unwrap(), &source, &digest, None).unwrap();
        let report = verify_in(&root, "yt-dlp").unwrap();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"installed": outcome, "verify": report}))
                .unwrap_or_default()
        );
        let directory = outcome["directory"].as_str().unwrap();
        assert!(Path::new(directory).join("install.json").is_file());
        assert!(Path::new(directory).join("yt-dlp.exe").is_file());
        assert_eq!(report["state"], "ok");
        std::fs::remove_dir_all(&base).ok();
    }

    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn temporary(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("env-{label}-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn pointer_round_trip_records_previous_root() {
        let shared = temporary("pointer");
        let target = shared.join("moved");
        let location = EnvironmentLocation {
            version: SCHEMA_VERSION,
            root: target.to_string_lossy().to_string(),
            previous_root: Some("C:\\old-envs".to_string()),
            updated_at: "1".to_string(),
        };
        write_location(&shared, &location).unwrap();
        let read = read_pointer_entry(&shared).unwrap();
        assert_eq!(read.root, location.root);
        assert_eq!(read.previous_root, location.previous_root);
        assert_eq!(read_pointer(&shared).unwrap(), location.root);
        assert!(read_pointer_entry(&shared.join("missing")).is_none());
        std::fs::remove_dir_all(&shared).ok();
    }

    #[test]
    fn migration_plan_rejects_non_empty_or_nested_targets() {
        let base = temporary("plan");
        let source = base.join("source");
        let target = base.join("target");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(source.join("a.bin"), b"a").unwrap();
        std::fs::write(target.join("occupied.bin"), b"b").unwrap();

        let plan = plan_migration(&source, &target);
        assert_eq!(plan["ready"], false);
        assert!(plan["blocker"].as_str().unwrap().contains("空"));

        let nested = source.join("child");
        let plan = plan_migration(&source, &nested);
        assert_eq!(plan["ready"], false);

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn migration_copies_everything_and_switches_pointer() {
        let base = temporary("migrate");
        let shared = base.join("shared");
        let store = shared.join("environments");
        let installed = store.join("yt-dlp/2026.11.23/windows-x64-official/622ed48023ca");
        std::fs::create_dir_all(&installed).unwrap();
        let binary = installed.join("yt-dlp.exe");
        std::fs::write(&binary, b"binary").unwrap();
        let digest = file_sha256(&binary).unwrap();
        std::fs::write(
            installed.join("install.json"),
            json!({
                "schema_version": 1,
                "id": "yt-dlp",
                "version": "2026.11.23",
                "variant": "official",
                "artifact_sha256": "622ed48023ca",
                "files": [{"path": "yt-dlp.exe", "size": 6, "sha256": digest}]
            })
            .to_string(),
        )
        .unwrap();

        let target = base.join("target");
        let _guard = EnvGuard::set("HIMIND_AGENT_HOME", &shared);
        let outcome = migrate_location(&json!({"root": target.to_string_lossy()})).unwrap();
        assert_eq!(outcome["state"], "migrated");
        assert_eq!(outcome["files"], 2);
        assert!(target
            .join("yt-dlp/2026.11.23/windows-x64-official/622ed48023ca/yt-dlp.exe")
            .is_file());
        assert!(target.join(ROOT_MARKER).is_file());
        let location = read_pointer_entry(&shared).unwrap();
        assert_eq!(Path::new(&location.root), target.as_path());
        assert_eq!(
            location.previous_root.as_deref(),
            Some(store.to_string_lossy().as_ref())
        );

        // 目标根现在就是生效根，且旧根仍在（默认不删）
        let resolved = root_from(None, None, read_pointer(&shared), &shared);
        assert_eq!(Path::new(&resolved.path), target.as_path());
        assert!(store.is_dir());

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn offline_install_rejects_bytes_that_do_not_match_the_declared_identity() {
        let base = temporary("offline");
        let artifact = base.join("tool.bin");
        std::fs::write(&artifact, b"declared-bytes").unwrap();
        let digest = file_sha256(&artifact).unwrap();
        let size = std::fs::metadata(&artifact).unwrap().len();
        let source = sample_source(size, &digest);
        let root = base.join("environments");

        let wrong = "f".repeat(64);
        let error = install_source(
            &root,
            &tool_spec("yt-dlp").unwrap(),
            &source,
            &wrong,
            Some(&artifact),
        )
        .unwrap_err();
        assert!(error.to_string().contains("摘要不符"), "{error}");
        assert!(!root.join("yt-dlp").exists());

        std::fs::remove_dir_all(&base).ok();
    }
}
