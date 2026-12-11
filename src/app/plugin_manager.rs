use crate::api::distribution::{
    plugin_catalog, plugin_versions, report_plugin_status, PluginCatalogItem, PluginStatusReport,
    SkillPluginDependency,
};
use crate::app::control_plane_provider;
use crate::app::extension_lock::TransientPolicy;
use crate::app::system::verify_extension_artifact_signature;
use crate::capability::plugin::{
    builtin_plugin_entry, effective_plugin_is_builtin, parse_plugin_manifest, plugin_registry_dir,
    validate_manifest_contributions, PluginManifest,
};
use crate::skill::resolver::compare_versions;
use crate::store::plugin_outbox::{
    list as list_statuses, remove as remove_status, store as store_status, PluginStatusRecord,
};
use crate::Options;
use reqwest::{blocking::Client, Url};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::ZipArchive;

const MAX_PLUGIN_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PLUGIN_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PLUGIN_ARCHIVE_ENTRIES: usize = 100_000;
const LOCAL_PLUGIN_LIMITS: crate::app::local_package::PackageLimits =
    crate::app::local_package::PackageLimits {
        max_files: MAX_PLUGIN_ARCHIVE_ENTRIES,
        max_bytes: MAX_PLUGIN_EXTRACTED_BYTES,
        label: "本地插件",
    };

#[derive(Default)]
pub(crate) struct LocalPluginStatus {
    pub current_version: String,
    pub previous_version: String,
    pub enabled: bool,
    pub status: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct PluginDependencyAction {
    pub plugin_id: String,
    pub plugin_name: String,
    pub plugin_description: String,
    pub required: bool,
    pub current_version: String,
    pub target_version: String,
    pub action: String,
    pub reason: String,
    pub requested_by: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct PluginInstallPlan {
    pub plugin: PluginCatalogItem,
    pub dependency_actions: Vec<PluginDependencyAction>,
    pub blocked_reasons: Vec<String>,
    pub ready: bool,
}

pub(crate) fn local_status(plugin_id: &str) -> LocalPluginStatus {
    // 内置插件没有可写目录，但对依赖解析和界面而言就是已安装：
    // 这条分支必须先于磁盘探测，否则 Skill/Workflow 会因为找不到外部副本
    // 而尝试安装一个明确禁止外置的同 ID 插件。
    if let Some(item) = builtin_plugin_entry(plugin_id) {
        return LocalPluginStatus {
            enabled: item.enabled,
            status: if item.enabled {
                "installed"
            } else {
                "disabled"
            }
            .to_string(),
            current_version: item.version,
            previous_version: String::new(),
        };
    }
    let Ok(root) = plugin_root(plugin_id) else {
        return LocalPluginStatus::default();
    };
    let current_version = manifest_version(&root.join("current/plugin.json"));
    let previous_version = manifest_version(&root.join("previous/plugin.json"));
    LocalPluginStatus {
        enabled: !root.join("disabled").exists() && !current_version.is_empty(),
        status: if current_version.is_empty() {
            "uninstalled"
        } else if root.join("disabled").exists() {
            "disabled"
        } else {
            "installed"
        }
        .to_string(),
        current_version,
        previous_version,
    }
}

pub(crate) fn report_status(
    options: &Options,
    agent_id: &str,
    plugin_id: &str,
    action: &str,
    from_version: &str,
    error: &str,
) -> Result<(), Box<dyn Error>> {
    if !control_plane_provider::available(options) {
        return Ok(());
    }
    flush_status_outbox(options, agent_id);
    let local = local_status(plugin_id);
    let status = if error.is_empty() {
        local.status.as_str()
    } else {
        "failed"
    };
    let record = PluginStatusRecord {
        agent_id: agent_id.to_string(),
        plugin_id: plugin_id.to_string(),
        action: action.to_string(),
        from_version: from_version.to_string(),
        current_version: local.current_version,
        previous_version: local.previous_version,
        enabled: local.enabled,
        status: status.to_string(),
        error: error.chars().take(2048).collect(),
    };
    if let Err(send_error) = send_status(options, &record) {
        store_status(&options.state_path, &record)?;
        return Err(Box::new(send_error) as Box<dyn Error>);
    }
    Ok(())
}

fn send_status(
    options: &Options,
    record: &PluginStatusRecord,
) -> Result<(), crate::api::distribution::PluginStatusDeliveryError> {
    if !control_plane_provider::available(options) {
        return Ok(());
    }
    let credential = options.agent_credential();
    if record.agent_id.is_empty() || credential.is_empty() {
        // 未授权属于可恢复状态：用户随时可能完成授权，保留记录等待重试。
        return Err(
            crate::api::distribution::PluginStatusDeliveryError::Transient(
                "HiMind 账号尚未授权".to_string(),
            ),
        );
    }
    let mut client_builder = Client::builder().timeout(std::time::Duration::from_secs(10));
    if Url::parse(&options.api_base())
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .map(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .parse::<std::net::IpAddr>()
                    .map(|address| address.is_loopback())
                    .unwrap_or(false)
        })
        .unwrap_or(false)
    {
        client_builder = client_builder.no_proxy();
    }
    let client = client_builder.build().map_err(|error| {
        crate::api::distribution::PluginStatusDeliveryError::Transient(error.to_string())
    })?;
    report_plugin_status(
        &client,
        &options.api_base(),
        &record.agent_id,
        &credential,
        &PluginStatusReport {
            plugin_id: &record.plugin_id,
            action: &record.action,
            from_version: &record.from_version,
            current_version: &record.current_version,
            previous_version: &record.previous_version,
            enabled: record.enabled,
            status: &record.status,
            error: &record.error,
        },
    )
}

pub(crate) fn flush_status_outbox(options: &Options, agent_id: &str) {
    let records = match list_statuses(&options.state_path) {
        Ok(records) => records,
        Err(error) => {
            eprintln!("plugin status outbox read failed: {error}");
            return;
        }
    };
    replay_status_outbox(records, agent_id, |record| send_status(options, record));
}

/// 重放状态队列。
///
/// 永久失败（例如工作台没有这个产品，返回 404）必须丢弃：重试不会改变结果，留着
/// 只会让一条死记录永久堵住后续上报。暂时失败（超时、5xx、401/403）保留并按顺序
/// 停下，等下一次 flush 再试。
fn replay_status_outbox<F>(
    records: Vec<(
        std::path::PathBuf,
        crate::store::plugin_outbox::PluginStatusRecord,
    )>,
    agent_id: &str,
    mut send: F,
) where
    F: FnMut(
        &crate::store::plugin_outbox::PluginStatusRecord,
    ) -> Result<(), crate::api::distribution::PluginStatusDeliveryError>,
{
    for (path, mut record) in records {
        if record.agent_id.is_empty() {
            record.agent_id = agent_id.to_string();
        }
        match send(&record) {
            Ok(()) => {
                if let Err(error) = remove_status(&path) {
                    eprintln!("plugin status outbox cleanup failed: {error}");
                }
            }
            Err(crate::api::distribution::PluginStatusDeliveryError::Permanent(error)) => {
                // 丢掉之前先把原因说清楚，避免静默少报一条状态。
                eprintln!(
                    "plugin status outbox dropped {} {}: {error}",
                    record.action, record.plugin_id
                );
                if let Err(cleanup) = remove_status(&path) {
                    eprintln!("plugin status outbox cleanup failed: {cleanup}");
                }
            }
            Err(crate::api::distribution::PluginStatusDeliveryError::Transient(error)) => {
                eprintln!("plugin status outbox replay deferred: {error}");
                break;
            }
        }
    }
}

fn manifest_version(path: &Path) -> String {
    fs::read_to_string(path)
        .ok()
        .and_then(|content| {
            serde_json::from_str::<PluginManifest>(content.trim_start_matches('\u{feff}')).ok()
        })
        .map(|manifest| manifest.version)
        .unwrap_or_default()
}

pub(crate) fn local_display_name(plugin_id: &str) -> Option<String> {
    let root = plugin_root(plugin_id).ok()?;
    let content = fs::read_to_string(root.join("current/plugin.json")).ok()?;
    let manifest =
        serde_json::from_str::<PluginManifest>(content.trim_start_matches('\u{feff}')).ok()?;
    (!manifest.name.trim().is_empty()).then_some(manifest.name)
}

pub(crate) fn install(
    options: &Options,
    agent_id: &str,
    plugin_id: &str,
    version: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    install_bound(options, agent_id, plugin_id, version, None, None)
}

pub(crate) fn install_bound(
    options: &Options,
    agent_id: &str,
    plugin_id: &str,
    version: Option<&str>,
    expected_artifact_id: Option<&str>,
    expected_sha256: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()?;
    let credential = options.agent_credential();
    let catalog = plugin_catalog(&client, &options.api_base(), agent_id, &credential)?;
    let plugin = requested_catalog_item(
        &client,
        options,
        agent_id,
        plugin_id,
        version,
        &catalog,
        expected_artifact_id,
        expected_sha256,
    )?;
    let plan = build_install_plan_for_item(&catalog, plugin)?;
    if !plan.ready {
        return Err(format!("插件安装计划被阻止：{}", plan.blocked_reasons.join("；")).into());
    }
    let root_before = local_status(plugin_id);
    let mut changes = Vec::new();
    for action in &plan.dependency_actions {
        if !action.required || !matches!(action.action.as_str(), "install" | "update") {
            continue;
        }
        let item = catalog
            .iter()
            .find(|item| item.plugin_id == action.plugin_id)
            .ok_or_else(|| format!("依赖插件未上架：{}", action.plugin_name))?;
        let before = local_status(&action.plugin_id);
        if let Err(error) = install_catalog_item(&client, options, agent_id, item) {
            compensate_plugin_changes(&changes);
            return Err(error);
        }
        changes.push((action.plugin_id.clone(), before));
    }
    if let Err(error) = install_catalog_item(&client, options, agent_id, &plan.plugin) {
        compensate_plugin_changes(&changes);
        return Err(error);
    }
    let dependency_owner = format!("plugin:{plugin_id}");
    let dependency_ids = plan
        .dependency_actions
        .iter()
        .filter(|action| action.required)
        .map(|action| action.plugin_id.clone())
        .collect::<Vec<_>>();
    if let Err(error) = set_owner_references(&dependency_owner, &dependency_ids) {
        compensate_plugin_changes(&[(plugin_id.to_string(), root_before)]);
        compensate_plugin_changes(&changes);
        return Err(format!("记录插件依赖失败：{error}").into());
    }
    Ok(())
}

/// Installs a locally supplied .hmpkg archive or unpacked plugin directory.
/// No Dashboard catalog or credential is consulted in this path.
pub(crate) fn install_local_package(path: &Path) -> Result<(), Box<dyn Error>> {
    install_local_package_from_source(path, "local")
}

pub(crate) fn install_local_package_from_source(
    path: &Path,
    source_kind: &str,
) -> Result<(), Box<dyn Error>> {
    install_local_package_with_trust(path, source_kind, None, false, false)
}

pub(crate) fn install_local_package_with_trust(
    path: &Path,
    source_kind: &str,
    provenance: Option<&str>,
    verified_release: bool,
    require_package_signature: bool,
) -> Result<(), Box<dyn Error>> {
    let source = path.canonicalize()?;
    if !source.is_file() && !source.is_dir() {
        return Err("本地插件路径不存在".into());
    }
    let temporary_archive =
        env::temp_dir().join(format!("himind-local-plugin-{}.hmpkg", unique_suffix()));
    let archive_path = if source.is_dir() {
        if let Err(error) = pack_local_plugin_directory(&source, &temporary_archive) {
            let _ = fs::remove_file(&temporary_archive);
            return Err(error);
        }
        temporary_archive.as_path()
    } else {
        if !source
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("hmpkg"))
        {
            return Err("本地插件文件必须是 .hmpkg".into());
        }
        if fs::metadata(&source)?.len() > MAX_PLUGIN_ARCHIVE_BYTES {
            return Err("本地插件包超过 512 MiB 限制".into());
        }
        fs::copy(&source, &temporary_archive)?;
        temporary_archive.as_path()
    };
    if fs::metadata(archive_path)?.len() > MAX_PLUGIN_ARCHIVE_BYTES {
        if temporary_archive.exists() {
            let _ = fs::remove_file(&temporary_archive);
        }
        return Err("本地插件包超过 512 MiB 限制".into());
    }
    let result = (|| -> Result<(), Box<dyn Error>> {
        let manifest = read_plugin_manifest_from_archive(archive_path)?;
        ensure_agent_version_supported(&manifest.min_agent_version)?;
        let icon = if source.is_dir() {
            crate::app::extension_icons::resolve_effective_icon(
                "plugin",
                &manifest.id,
                &source,
                Some(&manifest.icon),
            )
            .ok()
            .flatten()
        } else {
            crate::app::extension_icons::resolve_user_override("plugin", &manifest.id)
        };
        let item = PluginCatalogItem {
            plugin_id: manifest.id.clone(),
            name: manifest.name.clone(),
            description: manifest.description.clone(),
            author_name: manifest.author.clone(),
            categories: Vec::new(),
            review_status: "local".to_string(),
            governance: "optional".to_string(),
            version: manifest.version.clone(),
            release_notes: manifest.release_notes.clone(),
            published_at: String::new(),
            min_agent_version: manifest.min_agent_version.clone(),
            channel: "local".to_string(),
            artifact_id: String::new(),
            file_name: source
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("local.hmpkg")
                .to_string(),
            file_size: fs::metadata(archive_path)?.len(),
            sha256: crate::app::local_package::sha256_file(archive_path)?,
            signature: String::new(),
            signature_key_id: String::new(),
            signature_algorithm: String::new(),
            download_url: provenance.map_or_else(|| source.display().to_string(), str::to_owned),
            source: source_kind.trim().to_string(),
            assignment: "optional".to_string(),
            management: "user_managed".to_string(),
            install_mode: "prompt".to_string(),
            organization_reason: String::new(),
            managed: false,
            allow_disable: true,
            allow_uninstall: true,
            capability_ids: manifest
                .capabilities
                .iter()
                .map(|item| item.id.clone())
                .collect(),
            permissions: manifest.permissions.clone(),
            view_count: manifest.contributes.views.len(),
            icon,
            plugin_dependencies: manifest
                .plugin_dependencies
                .iter()
                .map(|item| SkillPluginDependency {
                    plugin_id: item.plugin_id.clone(),
                    required: item.required,
                    min_version: item.min_version.clone(),
                })
                .collect(),
        };
        install_archive_with_trust(
            archive_path,
            &item,
            verified_release,
            require_package_signature,
        )
    })();
    if temporary_archive.exists() {
        let _ = fs::remove_file(&temporary_archive);
    }
    result
}

/// Checks dependencies for a user-managed package without contacting the
/// Dashboard catalog. This is used by GitHub imports so a package either has
/// a complete local dependency graph or fails before changing the registry.
pub(crate) fn validate_local_dependencies(manifest: &PluginManifest) -> Result<(), Box<dyn Error>> {
    let installed = crate::capability::plugin::scan_plugins()?
        .into_iter()
        .map(|item| (item.id.clone(), item))
        .collect::<HashMap<_, _>>();
    let mut visiting = HashSet::new();
    for dependency in &manifest.plugin_dependencies {
        validate_local_dependency(
            &dependency.plugin_id,
            &dependency.min_version,
            dependency.required,
            &installed,
            &mut visiting,
        )?;
    }
    Ok(())
}

pub(crate) fn validate_local_plugin_package_dependencies(
    package_root: &Path,
) -> Result<(), Box<dyn Error>> {
    let content = fs::read_to_string(package_root.join("plugin.json"))?;
    let manifest = parse_plugin_manifest(content.trim_start_matches('\u{feff}'))?;
    validate_local_dependencies(&manifest)
}

fn validate_local_dependency(
    plugin_id: &str,
    minimum_version: &str,
    required: bool,
    installed: &HashMap<String, crate::capability::plugin::PluginRegistryItem>,
    visiting: &mut HashSet<String>,
) -> Result<(), Box<dyn Error>> {
    let Some(item) = installed.get(plugin_id) else {
        return if required {
            Err(format!("缺少必需插件依赖：{plugin_id}，请先安装依赖插件").into())
        } else {
            Ok(())
        };
    };
    if !visiting.insert(plugin_id.to_string()) {
        return Err(format!("插件依赖存在循环：{plugin_id}").into());
    }
    let result: Result<(), Box<dyn Error>> = (|| {
        if !item.enabled {
            if required {
                return Err(format!("必需插件依赖不可用：{plugin_id}").into());
            }
            return Ok(());
        }
        if !minimum_version.trim().is_empty()
            && compare_versions(&item.version, minimum_version) == Ordering::Less
        {
            if required {
                return Err(format!(
                    "插件依赖 {plugin_id} 版本过低，需要 v{minimum_version}，当前为 v{}",
                    item.version
                )
                .into());
            }
            return Ok(());
        }
        for dependency in &item.plugin_dependencies {
            validate_local_dependency(
                &dependency.plugin_id,
                &dependency.min_version,
                required && dependency.required,
                installed,
                visiting,
            )?;
        }
        Ok(())
    })();
    visiting.remove(plugin_id);
    result
}

fn read_plugin_manifest_from_archive(path: &Path) -> Result<PluginManifest, Box<dyn Error>> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    let mut entry = archive
        .by_name("plugin.json")
        .map_err(|_| "插件包缺少 plugin.json")?;
    let mut content = String::new();
    entry.read_to_string(&mut content)?;
    Ok(serde_json::from_str(
        content.trim_start_matches('\u{feff}'),
    )?)
}

fn pack_local_plugin_directory(source: &Path, target: &Path) -> Result<(), Box<dyn Error>> {
    let staging = env::temp_dir().join(format!("himind-local-plugin-stage-{}", unique_suffix()));
    let result = (|| -> Result<(), Box<dyn Error>> {
        // 本地源安装必须落成「和发布载荷同一份内容」：开发工作区里有源码、旧制品和
        // 构建缓存，官方打包器不会把它们放进制品。这里少过滤一个文件，同一版本的插件
        // 就会因为安装来源不同而摘要不同，依赖锁随之在任何另一台机器上校验失败。
        crate::app::local_package::stage_local_package(
            source,
            &staging,
            &LOCAL_PLUGIN_LIMITS,
            crate::app::local_package::is_portable_payload_path,
        )?;
        crate::app::local_package::archive_directory(&staging, target)
    })();
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

pub(crate) fn plan_install(
    options: &Options,
    agent_id: &str,
    plugin_id: &str,
    version: Option<&str>,
) -> Result<PluginInstallPlan, Box<dyn Error>> {
    plan_install_bound(options, agent_id, plugin_id, version, None, None)
}

pub(crate) fn plan_install_bound(
    options: &Options,
    agent_id: &str,
    plugin_id: &str,
    version: Option<&str>,
    expected_artifact_id: Option<&str>,
    expected_sha256: Option<&str>,
) -> Result<PluginInstallPlan, Box<dyn Error>> {
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let catalog = plugin_catalog(
        &client,
        &options.api_base(),
        agent_id,
        &options.agent_credential(),
    )?;
    let plugin = requested_catalog_item(
        &client,
        options,
        agent_id,
        plugin_id,
        version,
        &catalog,
        expected_artifact_id,
        expected_sha256,
    )?;
    build_install_plan_for_item(&catalog, plugin)
}

fn requested_catalog_item(
    client: &Client,
    options: &Options,
    agent_id: &str,
    plugin_id: &str,
    version: Option<&str>,
    catalog: &[PluginCatalogItem],
    expected_artifact_id: Option<&str>,
    expected_sha256: Option<&str>,
) -> Result<PluginCatalogItem, Box<dyn Error>> {
    let latest = catalog
        .iter()
        .find(|item| item.plugin_id == plugin_id)
        .cloned()
        .ok_or_else(|| "插件未上架或当前不可用".to_string())?;
    let item = match version.map(str::trim).filter(|value| !value.is_empty()) {
        None => latest,
        Some(version) if latest.version == version => latest,
        Some(version) => {
            if latest.management != "user_managed" || latest.managed {
                return Err("该插件由组织管理，不能切换版本".into());
            }
            plugin_versions(
                client,
                &options.api_base(),
                agent_id,
                &options.agent_credential(),
                plugin_id,
            )?
            .into_iter()
            .find(|item| item.version == version)
            .ok_or_else(|| format!("插件版本 v{version} 不可用"))?
        }
    };
    crate::app::extension_lock::verify_catalog_artifact(
        "插件",
        &item.artifact_id,
        &item.sha256,
        expected_artifact_id,
        expected_sha256,
    )?;
    Ok(item)
}

pub(crate) fn plan_dependency_set(
    options: &Options,
    agent_id: &str,
    dependencies: &[SkillPluginDependency],
    root_name: &str,
) -> Result<(Vec<PluginDependencyAction>, Vec<String>), Box<dyn Error>> {
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let catalog_items = plugin_catalog(
        &client,
        &options.api_base(),
        agent_id,
        &options.agent_credential(),
    )?;
    let catalog = catalog_items
        .iter()
        .map(|item| (item.plugin_id.clone(), item))
        .collect::<HashMap<_, _>>();
    let mut actions = Vec::new();
    let mut action_indexes = HashMap::new();
    let mut visiting = HashSet::new();
    let mut blocked_reasons = Vec::new();
    for dependency in dependencies {
        resolve_dependency(
            dependency,
            root_name,
            true,
            &catalog,
            &mut visiting,
            &mut action_indexes,
            &mut actions,
            &mut blocked_reasons,
        );
    }
    blocked_reasons.sort();
    blocked_reasons.dedup();
    Ok((actions, blocked_reasons))
}

fn install_catalog_item(
    client: &Client,
    options: &Options,
    agent_id: &str,
    item: &PluginCatalogItem,
) -> Result<(), Box<dyn Error>> {
    // 同一 ID 只对应一个插件：内置身份的存在意味着外部副本不允许安装。
    if effective_plugin_is_builtin(&item.plugin_id) {
        return Err(format!(
            "插件 {} 已由 Agent 内置提供，不允许安装外部同 ID 副本",
            item.plugin_id
        )
        .into());
    }
    if item.governance == "blocked" {
        return Err(format!("插件 {} 已被组织策略禁止安装", item.name).into());
    }
    ensure_agent_version_supported(&item.min_agent_version)?;
    let archive = download(client, options, agent_id, item)?;
    let result = install_archive_with_trust(&archive, item, !item.signature.is_empty(), false);
    let _ = fs::remove_file(archive);
    result
}

/// Installs a plugin release from a configured public extension source.
/// The caller must normalize policy fields before invoking this function.
pub(crate) fn install_public_catalog_item(
    item: &PluginCatalogItem,
    require_signature: bool,
) -> Result<(), Box<dyn Error>> {
    if item.governance != "optional"
        || item.management != "user_managed"
        || item.assignment != "optional"
        || item.managed
    {
        return Err("公共扩展源不能授予组织管理策略".into());
    }
    ensure_agent_version_supported(&item.min_agent_version)?;
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .user_agent("HiMind-Agent")
        .build()?;
    let archive = download_public(&client, item, require_signature)?;
    let result = install_archive_with_trust(&archive, item, !item.signature.is_empty(), false);
    let _ = fs::remove_file(archive);
    result
}

fn build_install_plan(
    catalog: &[PluginCatalogItem],
    plugin_id: &str,
) -> Result<PluginInstallPlan, Box<dyn Error>> {
    let plugin = catalog
        .iter()
        .find(|item| item.plugin_id == plugin_id)
        .cloned()
        .ok_or_else(|| "插件未上架或当前不可用".to_string())?;
    build_install_plan_for_item(catalog, plugin)
}

fn build_install_plan_for_item(
    catalog: &[PluginCatalogItem],
    plugin: PluginCatalogItem,
) -> Result<PluginInstallPlan, Box<dyn Error>> {
    let mut blocked_reasons = Vec::new();
    if plugin.governance == "blocked" {
        blocked_reasons.push(format!("{} 已被组织禁止使用", plugin.name));
    }
    if let Err(error) = ensure_agent_version_supported(&plugin.min_agent_version) {
        blocked_reasons.push(error.to_string());
    }
    let catalog_by_id = catalog
        .iter()
        .map(|item| (item.plugin_id.clone(), item))
        .collect::<HashMap<_, _>>();
    let mut actions = Vec::new();
    let mut action_indexes = HashMap::new();
    let mut visiting = HashSet::from([plugin.plugin_id.clone()]);
    for dependency in &plugin.plugin_dependencies {
        resolve_dependency(
            dependency,
            &plugin.name,
            true,
            &catalog_by_id,
            &mut visiting,
            &mut action_indexes,
            &mut actions,
            &mut blocked_reasons,
        );
    }
    blocked_reasons.sort();
    blocked_reasons.dedup();
    Ok(PluginInstallPlan {
        plugin,
        dependency_actions: actions,
        ready: blocked_reasons.is_empty(),
        blocked_reasons,
    })
}

#[allow(clippy::too_many_arguments)]
fn resolve_dependency(
    dependency: &SkillPluginDependency,
    requested_by: &str,
    parent_required: bool,
    catalog: &HashMap<String, &PluginCatalogItem>,
    visiting: &mut HashSet<String>,
    action_indexes: &mut HashMap<String, usize>,
    actions: &mut Vec<PluginDependencyAction>,
    blocked_reasons: &mut Vec<String>,
) {
    let required = parent_required && dependency.required;
    if visiting.contains(&dependency.plugin_id) {
        if required {
            blocked_reasons.push(format!("检测到插件循环依赖：{}", dependency.plugin_id));
        }
        return;
    }
    if let Some(index) = action_indexes.get(&dependency.plugin_id).copied() {
        if required {
            actions[index].required = true;
        }
        let Some(item) = catalog.get(&dependency.plugin_id).copied() else {
            if required {
                blocked_reasons.push(format!("缺少必需插件 {}", dependency.plugin_id));
            }
            return;
        };
        if required && item.governance == "blocked" {
            blocked_reasons.push(format!("{} 已被组织禁止使用", item.name));
        }
        if required {
            if let Err(error) = ensure_agent_version_supported(&item.min_agent_version) {
                blocked_reasons.push(format!("{}：{error}", item.name));
            }
        }
        let minimum = dependency.min_version.trim();
        if !minimum.is_empty() && compare_versions(&item.version, minimum) == Ordering::Less {
            if required {
                blocked_reasons.push(format!("{} 的可用版本低于要求 v{}", item.name, minimum));
            }
            return;
        }
        let local = local_status(&dependency.plugin_id);
        if !minimum.is_empty()
            && !local.current_version.is_empty()
            && compare_versions(&local.current_version, minimum) == Ordering::Less
            && item.governance != "blocked"
        {
            actions[index].action = "update".to_string();
            actions[index].reason = "升级到所需版本".to_string();
        }
        return;
    }
    let Some(item) = catalog.get(&dependency.plugin_id).copied() else {
        if required {
            blocked_reasons.push(format!("缺少必需插件 {}", dependency.plugin_id));
        }
        action_indexes.insert(dependency.plugin_id.clone(), actions.len());
        actions.push(PluginDependencyAction {
            plugin_id: dependency.plugin_id.clone(),
            plugin_name: dependency.plugin_id.clone(),
            plugin_description: String::new(),
            required,
            current_version: String::new(),
            target_version: String::new(),
            action: "unavailable".to_string(),
            reason: "插件未上架".to_string(),
            requested_by: requested_by.to_string(),
        });
        return;
    };
    visiting.insert(dependency.plugin_id.clone());
    for child in &item.plugin_dependencies {
        resolve_dependency(
            child,
            &item.name,
            required,
            catalog,
            visiting,
            action_indexes,
            actions,
            blocked_reasons,
        );
    }
    visiting.remove(&dependency.plugin_id);
    let local = local_status(&dependency.plugin_id);
    let minimum = dependency.min_version.trim();
    let local_satisfied = !local.current_version.is_empty()
        && (minimum.is_empty()
            || compare_versions(&local.current_version, minimum) != Ordering::Less);
    let (action, reason) = if item.governance == "blocked" {
        if required {
            blocked_reasons.push(format!("{} 已被组织禁止使用", item.name));
        }
        ("blocked", "组织策略禁止安装")
    } else if let Err(error) = ensure_agent_version_supported(&item.min_agent_version) {
        if required {
            blocked_reasons.push(format!("{}：{error}", item.name));
        }
        ("blocked", "当前 Agent 版本不满足要求")
    } else if !minimum.is_empty() && compare_versions(&item.version, minimum) == Ordering::Less {
        if required {
            blocked_reasons.push(format!("{} 的可用版本低于要求 v{}", item.name, minimum));
        }
        ("blocked", "可用版本不满足最低要求")
    } else if local_satisfied {
        ("satisfied", "本机版本已满足")
    } else if local.current_version.is_empty() {
        ("install", "安装所需插件")
    } else {
        ("update", "升级到所需版本")
    };
    action_indexes.insert(dependency.plugin_id.clone(), actions.len());
    actions.push(PluginDependencyAction {
        plugin_id: dependency.plugin_id.clone(),
        plugin_name: item.name.clone(),
        plugin_description: item.description.clone(),
        required,
        current_version: local.current_version,
        target_version: item.version.clone(),
        action: action.to_string(),
        reason: reason.to_string(),
        requested_by: requested_by.to_string(),
    });
}

fn compensate_plugin_changes(changes: &[(String, LocalPluginStatus)]) {
    for (plugin_id, before) in changes.iter().rev() {
        let current = local_status(plugin_id);
        if before.current_version.is_empty() {
            let _ = remove_for_policy(plugin_id);
        } else if current.current_version != before.current_version {
            let _ = rollback(plugin_id);
        }
        if !before.enabled {
            let _ = set_enabled(plugin_id, false);
        }
    }
}

fn dependency_references_at(root: &Path) -> Result<HashSet<String>, Box<dyn Error>> {
    let path = root.join("dependency-references.json");
    if !path.exists() {
        return Ok(HashSet::new());
    }
    Ok(serde_json::from_slice::<Vec<String>>(&fs::read(path)?)?
        .into_iter()
        .collect())
}

fn add_dependency_reference_at(root: &Path, owner: &str) -> Result<(), Box<dyn Error>> {
    if !root.exists() {
        return Err("依赖插件尚未安装".into());
    }
    let mut references = dependency_references_at(root)?;
    references.insert(owner.to_string());
    let mut values = references.into_iter().collect::<Vec<_>>();
    values.sort();
    fs::write(
        root.join("dependency-references.json"),
        serde_json::to_vec_pretty(&values)?,
    )?;
    Ok(())
}

fn owner_dependency_ids_in(registry: &Path, owner: &str) -> Vec<String> {
    let Ok(entries) = fs::read_dir(registry) else {
        return Vec::new();
    };
    let mut result = entries
        .flatten()
        .filter_map(|entry| {
            dependency_references_at(&entry.path())
                .ok()
                .filter(|references| references.contains(owner))
                .map(|_| entry.file_name().to_string_lossy().to_string())
        })
        .collect::<Vec<_>>();
    result.sort();
    result
}

pub(crate) fn owner_dependency_ids(owner: &str) -> Vec<String> {
    owner_dependency_ids_in(&plugin_registry_dir(), owner)
}

fn remove_owner_references_from(registry: &Path, owner: &str) {
    let Ok(entries) = fs::read_dir(registry) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(mut references) = dependency_references_at(&entry.path()) else {
            continue;
        };
        if !references.remove(owner) {
            continue;
        }
        let path = entry.path().join("dependency-references.json");
        if references.is_empty() {
            let _ = fs::remove_file(path);
        } else {
            let mut values = references.into_iter().collect::<Vec<_>>();
            values.sort();
            let _ = fs::write(path, serde_json::to_vec_pretty(&values).unwrap_or_default());
        }
    }
}

pub(crate) fn remove_owner_references(owner: &str) {
    remove_owner_references_from(&plugin_registry_dir(), owner);
}

fn set_owner_references_in(
    registry: &Path,
    owner: &str,
    plugin_ids: &[String],
) -> Result<(), Box<dyn Error>> {
    let previous = owner_dependency_ids_in(registry, owner);
    remove_owner_references_from(registry, owner);
    let mut unique_ids = plugin_ids
        .iter()
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    unique_ids.sort();
    for plugin_id in unique_ids {
        if let Err(error) = add_dependency_reference_at(&registry.join(&plugin_id), owner) {
            remove_owner_references_from(registry, owner);
            for previous_id in &previous {
                let _ = add_dependency_reference_at(&registry.join(previous_id), owner);
            }
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) fn set_owner_references(
    owner: &str,
    plugin_ids: &[String],
) -> Result<(), Box<dyn Error>> {
    for plugin_id in plugin_ids {
        let _ = plugin_root(plugin_id)?;
    }
    set_owner_references_in(&plugin_registry_dir(), owner, plugin_ids)
}

fn ensure_plugin_not_referenced(root: &Path) -> Result<(), Box<dyn Error>> {
    let references = dependency_references_at(root)?;
    if references.is_empty() {
        Ok(())
    } else {
        Err(format!("该插件仍被 {} 个 Skill 或插件使用", references.len()).into())
    }
}

pub(crate) fn rollback(plugin_id: &str) -> Result<(), Box<dyn Error>> {
    if effective_plugin_is_builtin(plugin_id) {
        return Err("内置系统扩展不支持回滚".into());
    }
    rollback_root(&plugin_root(plugin_id)?, plugin_id)
}

fn rollback_root(root: &Path, plugin_id: &str) -> Result<(), Box<dyn Error>> {
    rollback_root_with_lock(root, plugin_id, &crate::app::extension_lock::path())
}

fn rollback_root_with_lock(
    root: &Path,
    plugin_id: &str,
    lock_path: &Path,
) -> Result<(), Box<dyn Error>> {
    let current = root.join("current");
    let previous = root.join("previous");
    if !current.exists() || !previous.exists() {
        return Err("插件没有可用的上一版本".into());
    }
    let current_manifest: PluginManifest = serde_json::from_str(
        fs::read_to_string(current.join("plugin.json"))?.trim_start_matches('\u{feff}'),
    )?;
    let previous_manifest: PluginManifest = serde_json::from_str(
        fs::read_to_string(previous.join("plugin.json"))?.trim_start_matches('\u{feff}'),
    )?;
    if current_manifest.id != previous_manifest.id || current_manifest.id != plugin_id {
        return Err("插件 current/previous 身份不一致".into());
    }
    // 同版本互换只会得到一次"看起来成功"的回滚：版本号没变，用户会以为功能已经恢复。
    // 这里不限制方向——上一版本高于当前版本是合法的（例如组织策略把版本钉回旧版后，
    // 回滚就是撤销这次降级），只有"没有变化"才是真的无事可做。
    if compare_versions(&previous_manifest.version, &current_manifest.version) == Ordering::Equal {
        return Err(format!(
            "上一版本与当前版本同为 {}，没有可回滚的版本",
            current_manifest.version
        )
        .into());
    }
    ensure_agent_version_supported(&previous_manifest.min_agent_version)?;
    swap_current_previous(&plugin_guard_for(root)?, &root)?;
    crate::app::extension_lock::record_local_plugin_at(
        lock_path,
        &previous_manifest,
        "local_rollback",
    )?;
    crate::capability::service::invalidate_capability_discovery();
    Ok(())
}

pub(crate) fn uninstall(plugin_id: &str) -> Result<(), Box<dyn Error>> {
    if effective_plugin_is_builtin(plugin_id) {
        return Err("内置系统扩展不允许卸载".into());
    }
    let root = plugin_root(plugin_id)?;
    let governance = installed_governance(&root)?;
    if matches!(governance.as_str(), "required" | "managed") {
        return Err("核心或组织管理插件不允许卸载".into());
    }
    ensure_plugin_not_referenced(&root)?;
    let existed = plugin_registry_guard()?.remove_tree(&root, "卸载插件")?;
    remove_owner_references(&format!("plugin:{plugin_id}"));
    let _ = crate::app::extension_lock::remove("plugin", plugin_id);
    crate::app::extension_source::remove_provenance("plugin", plugin_id);
    crate::app::extension_icons::clear_user_override_after_uninstall("plugin", plugin_id);
    if existed {
        crate::capability::service::invalidate_capability_discovery();
    }
    Ok(())
}

pub(crate) fn remove_for_policy(plugin_id: &str) -> Result<(), Box<dyn Error>> {
    if effective_plugin_is_builtin(plugin_id) {
        return Err("内置系统扩展不能由分发策略移除".into());
    }
    let root = plugin_root(plugin_id)?;
    ensure_plugin_not_referenced(&root)?;
    let existed = plugin_registry_guard()?.remove_tree(&root, "按分发策略移除插件")?;
    remove_owner_references(&format!("plugin:{plugin_id}"));
    let _ = crate::app::extension_lock::remove("plugin", plugin_id);
    crate::app::extension_source::remove_provenance("plugin", plugin_id);
    crate::app::extension_icons::clear_user_override_after_uninstall("plugin", plugin_id);
    if existed {
        crate::capability::service::invalidate_capability_discovery();
    }
    Ok(())
}

pub(crate) fn apply_effective_policy(
    plugin_id: &str,
    governance: &str,
    source: &str,
    assignment_id: &str,
    reason: &str,
    allow_disable: bool,
    allow_uninstall: bool,
) -> Result<(), Box<dyn Error>> {
    let root = plugin_root(plugin_id)?;
    let current = root.join("current");
    if !current.exists() {
        return Ok(());
    }
    fs::write(
        current.join("policy.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "governance": governance,
            "source": source,
            "assignment_id": assignment_id,
            "reason": reason,
            "allow_disable": allow_disable,
            "allow_uninstall": allow_uninstall,
        }))?,
    )?;
    crate::capability::service::invalidate_capability_discovery();
    Ok(())
}

/// 清除插件的失败/熔断记录，让它立刻重新参与能力发现。
///
/// 熔断本身会在冷却窗口结束后自动放行（见 `capability::plugin`），这个入口是用户的
/// 立即重试：插件已经修好，或者上一次失败只是一次偶发超时，都不必等冷却。
/// 它不改动安装状态与启停状态——那些是 `install`/`set_enabled` 的职责，
/// 所以组织统一管理的插件（不允许停用/卸载）同样可以修复。
pub(crate) fn repair(plugin_id: &str) -> Result<(), Box<dyn Error>> {
    let root = plugin_root(plugin_id)?;
    if !root.exists() {
        return Err("插件未安装".into());
    }
    crate::capability::plugin::reset_plugin_health(plugin_id)
}

pub(crate) fn set_enabled(plugin_id: &str, enabled: bool) -> Result<(), Box<dyn Error>> {
    let development_ids: Vec<String> = crate::capability::plugin::development_plugin_entries()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    if let Some(reason) = disable_rejection(plugin_id, enabled, &development_ids) {
        return Err(reason.into());
    }
    let root = plugin_root(plugin_id)?;
    if !root.exists() {
        return Err("插件未安装".into());
    }
    let governance = installed_governance(&root)?;
    if !enabled && matches!(governance.as_str(), "required" | "managed") {
        return Err("核心或组织管理插件不允许停用".into());
    }
    let marker = root.join("disabled");
    if enabled {
        if marker.exists() {
            let current = root.join("current");
            let manifest: PluginManifest = serde_json::from_str(
                fs::read_to_string(current.join("plugin.json"))?.trim_start_matches('\u{feff}'),
            )?;
            crate::capability::plugin::validate_plugin_version(&manifest.version)?;
            let version_root = root.join("versions").join(&manifest.version);
            let payload = if version_root.is_dir() {
                &version_root
            } else {
                &current
            };
            verify_plugin_checksums_at(payload, payload == &current)?;
            let sha256 = crate::app::local_package::sha256_file(&payload.join("checksums.sha256"))?;
            verify_plugin_checksums_at(&current, true)?;
            let activation_matches_review = || -> Result<bool, Box<dyn Error>> {
                Ok(sha256
                    == crate::app::local_package::sha256_file(&current.join("checksums.sha256"))?)
            };
            if !activation_matches_review()? {
                return Err("插件实际内容与已安装版本不一致".into());
            }
            let signed = crate::app::local_package::verify_package_signature(&current, false)?
                || crate::app::local_package::verify_package_signature(payload, false)?;
            crate::app::system::review_extension_activation(
                &format!("插件 {}（{}）", manifest.name, manifest.id),
                &manifest.version,
                &current.display().to_string(),
                &sha256,
                &manifest.permissions,
                signed,
            )?;
            verify_plugin_checksums_at(&current, true)?;
            if !activation_matches_review()? {
                return Err("插件内容在审批期间发生变化".into());
            }
            fs::remove_file(marker)?;
        }
        crate::capability::plugin::reset_plugin_health(plugin_id)?;
    } else {
        fs::write(marker, b"disabled")?;
    }
    crate::capability::service::invalidate_capability_discovery();
    Ok(())
}

/// 停用请求应当被拒绝时返回原因。
///
/// 开发中的插件以「扩展开发」登记的源码目录为准参与扫描，安装目录里的 `disabled`
/// 标记根本不会被读到——写进去只会得到一次"看起来成功"的停用。与其静默无效，
/// 不如直接说明该走哪条路。
fn disable_rejection(
    plugin_id: &str,
    enabled: bool,
    development_ids: &[String],
) -> Option<&'static str> {
    if enabled {
        return None;
    }
    if effective_plugin_is_builtin(plugin_id) {
        return Some("内置系统扩展不允许停用");
    }
    if development_ids.iter().any(|id| id == plugin_id) {
        return Some("开发中的插件由「扩展开发」管理，请在那里停用或移除");
    }
    None
}

fn catalog_item(
    client: &Client,
    options: &Options,
    agent_id: &str,
    plugin_id: &str,
) -> Result<PluginCatalogItem, Box<dyn Error>> {
    let credential = options.agent_credential();
    if credential.is_empty() {
        return Err("HiMind 账号尚未授权".into());
    }
    plugin_catalog(client, &options.api_base(), agent_id, &credential)?
        .into_iter()
        .find(|item| item.plugin_id == plugin_id)
        .ok_or_else(|| "插件未上架或当前不可用".into())
}

fn download(
    client: &Client,
    options: &Options,
    agent_id: &str,
    item: &PluginCatalogItem,
) -> Result<PathBuf, Box<dyn Error>> {
    if item.file_size == 0 || item.file_size > MAX_PLUGIN_ARCHIVE_BYTES {
        return Err("插件制品大小无效或超过 512 MiB 限制".into());
    }
    let api = url::Url::parse(&options.api_base())?;
    let url = url::Url::parse(&item.download_url)?;
    if api.scheme() != url.scheme()
        || api.host_str() != url.host_str()
        || api.port_or_known_default() != url.port_or_known_default()
    {
        return Err("插件制品下载地址必须与 Dashboard 同源".into());
    }
    let mut response = client
        .get(url)
        .header(
            "Authorization",
            format!("Agent {agent_id}:{}", options.agent_credential()),
        )
        .send()?
        .error_for_status()?;
    if response
        .content_length()
        .map(|size| size > item.file_size || size > MAX_PLUGIN_ARCHIVE_BYTES)
        .unwrap_or(false)
    {
        return Err("插件制品响应大小超过发布记录".into());
    }
    let path = env::temp_dir().join(format!("himind-plugin-{}.zip", unique_suffix()));
    let mut file = File::create(&path)?;
    let mut hasher = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = response.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > MAX_PLUGIN_ARCHIVE_BYTES || total > item.file_size {
            let _ = fs::remove_file(&path);
            return Err("插件制品实际大小超过发布记录".into());
        }
        file.write_all(&buffer[..count])?;
        hasher.update(&buffer[..count]);
    }
    file.flush()?;
    if total != item.file_size {
        let _ = fs::remove_file(&path);
        return Err(format!(
            "插件制品大小校验失败，期望 {}，实际 {total}",
            item.file_size
        )
        .into());
    }
    let actual = format!("{:x}", hasher.finalize());
    if !actual.eq_ignore_ascii_case(&item.sha256) {
        let _ = fs::remove_file(&path);
        return Err(format!(
            "插件制品 SHA-256 校验失败，期望 {}，实际 {actual}",
            item.sha256
        )
        .into());
    }
    verify_extension_artifact_signature(
        &path,
        &item.signature,
        &item.signature_key_id,
        &item.signature_algorithm,
        crate::app::system::signed_extension_releases_required(),
    )?;
    Ok(path)
}

fn download_public(
    client: &Client,
    item: &PluginCatalogItem,
    require_signature: bool,
) -> Result<PathBuf, Box<dyn Error>> {
    if item.file_size == 0 || item.file_size > MAX_PLUGIN_ARCHIVE_BYTES {
        return Err("插件制品大小无效或超过 512 MiB 限制".into());
    }
    let url = url::Url::parse(&item.download_url)?;
    if url.scheme() != "https" || url.host_str() != Some("github.com") {
        return Err("公共插件制品必须使用 github.com 的 HTTPS Release 地址".into());
    }
    let mut response = client.get(url).send()?.error_for_status()?;
    if response
        .content_length()
        .map(|size| size > item.file_size || size > MAX_PLUGIN_ARCHIVE_BYTES)
        .unwrap_or(false)
    {
        return Err("插件制品响应大小超过发布记录".into());
    }
    let path = env::temp_dir().join(format!("himind-public-plugin-{}.hmpkg", unique_suffix()));
    let mut file = File::create(&path)?;
    let mut hasher = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = response.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > MAX_PLUGIN_ARCHIVE_BYTES || total > item.file_size {
            let _ = fs::remove_file(&path);
            return Err("插件制品实际大小超过发布记录".into());
        }
        file.write_all(&buffer[..count])?;
        hasher.update(&buffer[..count]);
    }
    file.flush()?;
    if total != item.file_size {
        let _ = fs::remove_file(&path);
        return Err("插件制品实际大小与发布记录不一致".into());
    }
    let actual = format!("{:x}", hasher.finalize());
    if !actual.eq_ignore_ascii_case(&item.sha256) {
        let _ = fs::remove_file(&path);
        return Err("插件制品 SHA-256 校验失败".into());
    }
    verify_extension_artifact_signature(
        &path,
        &item.signature,
        &item.signature_key_id,
        &item.signature_algorithm,
        require_signature,
    )?;
    Ok(path)
}

#[cfg(test)]
fn install_archive(archive_path: &Path, item: &PluginCatalogItem) -> Result<(), Box<dyn Error>> {
    crate::app::system::without_extension_review(|| {
        install_archive_with_trust(archive_path, item, true, false)
    })
}

fn install_archive_with_trust(
    archive_path: &Path,
    item: &PluginCatalogItem,
    verified_release: bool,
    require_package_signature: bool,
) -> Result<(), Box<dyn Error>> {
    if fs::metadata(archive_path)?.len() > MAX_PLUGIN_ARCHIVE_BYTES {
        return Err("插件制品超过 512 MiB 限制".into());
    }
    let candidate_manifest = read_plugin_manifest_from_archive(archive_path)?;
    if candidate_manifest.id != item.plugin_id || candidate_manifest.version != item.version {
        return Err("插件 Manifest ID 或版本与发布记录不一致".into());
    }
    // 版本号马上要参与 `versions/<版本>` 的拼接，先挡住 `..` 这类会把安装落点
    // 挪出插件目录的写法，再谈文件系统操作。
    crate::capability::plugin::validate_plugin_version(&candidate_manifest.version)?;
    ensure_agent_version_supported(&candidate_manifest.min_agent_version)?;
    validate_local_dependencies(&candidate_manifest)?;
    // 能力 ID 是全局唯一资源。装完才发现重名，用户只会得到一条被遮蔽的幽灵能力，
    // 所以要在碰文件系统之前就拒掉：安装要么完整可用，要么完全不落盘。
    let conflict_issues =
        crate::capability::plugin::plugin_install_conflict_issues(&candidate_manifest)?;
    if !conflict_issues.is_empty() {
        return Err(format!(
            "插件 {} 的能力 ID 与已占用能力冲突，已拒绝安装：{}",
            item.plugin_id,
            conflict_issues.join("；")
        )
        .into());
    }
    let root = plugin_root(&item.plugin_id)?;
    fs::create_dir_all(root.join("versions"))?;
    let root_guard = crate::path_guard::TrustedRoot::new(&root)?;
    let mut transaction = crate::app::extension_lock::InstallGuard::begin(
        "plugin",
        &item.plugin_id,
        &item.version,
        &root,
    )?;
    let staging = root.join(format!("staging-{}", unique_suffix()));
    fs::create_dir_all(&staging)?;
    transaction.stage("staged")?;
    let result: Result<(), Box<dyn Error>> = (|| {
        let mut archive = ZipArchive::new(File::open(archive_path)?)?;
        if archive.len() > MAX_PLUGIN_ARCHIVE_ENTRIES {
            return Err("插件 ZIP 文件数量超过 100000 个限制".into());
        }
        let mut extracted_bytes = 0_u64;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            extracted_bytes = extracted_bytes
                .checked_add(entry.size())
                .ok_or("插件 ZIP 解压大小溢出")?;
            if extracted_bytes > MAX_PLUGIN_EXTRACTED_BYTES {
                return Err("插件 ZIP 解压后超过 512 MiB 限制".into());
            }
            let relative = entry
                .enclosed_name()
                .ok_or("插件 ZIP 包含非法路径")?
                .to_path_buf();
            let output = staging.join(relative);
            if entry.is_dir() {
                fs::create_dir_all(output)?;
                continue;
            }
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            std::io::copy(&mut entry, &mut File::create(output)?)?;
        }
        verify_plugin_checksums(&staging)?;
        let signed = crate::app::local_package::verify_package_signature(
            &staging,
            require_package_signature
                || (!verified_release && crate::app::system::signed_extension_releases_required()),
        )? || verified_release;
        let manifest_path = staging.join("plugin.json");
        let manifest: PluginManifest = serde_json::from_str(
            fs::read_to_string(manifest_path)?.trim_start_matches('\u{feff}'),
        )?;
        if manifest.id != item.plugin_id || manifest.version != item.version {
            return Err("插件 Manifest ID 或版本与发布记录不一致".into());
        }
        validate_manifest_contributions(&staging, &manifest)?;
        crate::app::system::review_extension_source(
            &format!("插件 {}（{}）", manifest.name, manifest.id),
            &manifest.version,
            &item.download_url,
            &crate::app::local_package::sha256_file(archive_path)?,
            &crate::app::local_package::sha256_file(&staging.join("checksums.sha256"))?,
            &manifest.permissions,
            signed,
        )?;
        // 台账里的 item 来自发布记录或本地包，拼接之前必须确认落点还在插件目录内：
        // 版本号过了字符集校验也挡不住"插件目录被换成指向别处的联接"。
        let version_dir = root_guard.ensure_within(
            &root.join("versions").join(&item.version),
            "写入插件版本目录",
        )?;
        if version_dir.exists() {
            let existing =
                parse_plugin_checksums(&fs::read_to_string(version_dir.join("checksums.sha256"))?)?;
            let incoming =
                parse_plugin_checksums(&fs::read_to_string(staging.join("checksums.sha256"))?)?;
            if existing != incoming {
                // 这句话会原样出现在安装失败的提示里，所以要同时给发布者和安装者一条出路：
                // 发布者需要提升版本号，安装者需要先卸载本机那一版才能换成这个来源的内容。
                return Err(format!(
                    "本机已有 v{}，内容与这个来源不一致，不能覆盖。请先卸载本机版本，或改用更高版本",
                    item.version
                )
                .into());
            }
            fs::remove_dir_all(&staging)?;
        } else {
            fs::rename(&staging, &version_dir)?;
        }
        let next = root.join(format!("current-{}", unique_suffix()));
        copy_dir(&version_dir, &next)?;
        fs::write(
            next.join("policy.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "governance": item.governance,
                "source": item.source,
                "assignment": item.assignment,
                "management": item.management,
                "install_mode": item.install_mode,
                "assignment_id": "",
                "reason": item.organization_reason,
                "allow_disable": item.allow_disable,
                "allow_uninstall": item.allow_uninstall,
            }))?,
        )?;
        let current = root.join("current");
        let previous = root.join("previous");
        if previous.exists() {
            fs::remove_dir_all(&previous)?;
        }
        if current.exists() {
            fs::rename(&current, &previous)?;
        }
        if let Err(error) = fs::rename(&next, &current) {
            if previous.exists() && !current.exists() {
                let _ = fs::rename(&previous, &current);
            }
            return Err(error.into());
        }
        transaction.stage("installed")?;
        let marker = root.join("disabled");
        if marker.exists() {
            fs::remove_file(marker)?;
        }
        Ok(())
    })();
    if staging.exists() {
        let _ = fs::remove_dir_all(staging);
    }
    result?;
    crate::app::extension_lock::record_plugin(item)?;
    transaction.stage("lock_committed")?;
    transaction.commit()?;
    prune_plugin_versions(&root, TransientPolicy::Remove);
    Ok(())
}

/// 读插件目录里那一版的 `plugin.json` 版本号。
fn directory_plugin_version(directory: &Path) -> Option<String> {
    let content = fs::read_to_string(directory.join("plugin.json")).ok()?;
    let manifest: PluginManifest =
        serde_json::from_str(content.trim_start_matches('\u{feff}')).ok()?;
    let version = manifest.version.trim().to_string();
    (!version.is_empty()).then_some(version)
}

/// 收掉历史版本目录，只留 `current` 与 `previous` 对应的两版，返回删除的数量。
///
/// `versions/<v>` 只在安装时被写入，运行用的是 `current`，回退用的是
/// `previous` 快照，所以更早的版本目录没有任何离线价值——留着只会让插件
/// 目录随每次升级无限膨胀。两个版本号都从实际目录里读，不靠安装参数推断：
/// 回退之后 `current` 可能比 `previous` 更旧，猜错就会把还在用的版本删掉。
fn prune_plugin_versions(root: &Path, transient: TransientPolicy) -> usize {
    let Some(current_version) = directory_plugin_version(&root.join("current")) else {
        return 0;
    };
    let previous_directory = root.join("previous");
    let previous_version = if previous_directory.exists() {
        match directory_plugin_version(&previous_directory) {
            Some(version) => Some(version),
            // 读不出上一版就整体放弃：宁可留着旧版本，也不能删掉回退要用的那一份。
            None => return 0,
        }
    } else {
        None
    };
    let keep = match previous_version {
        Some(version) => vec![current_version, version],
        None => vec![current_version],
    };
    crate::app::extension_lock::prune_version_dirs(&root.join("versions"), &keep, transient)
}

/// 启动巡检：把所有已装插件的 `versions/` 收敛到 `current` + `previous` 两版，
/// 返回删除的目录数。
///
/// 安装完成时的清理只覆盖刚装过的那一个插件，装完就不再更新的插件会一直带着
/// 历史版本。巡检只删确定是历史版本的目录与确定放旧的暂存残留
/// （`TransientPolicy::RemoveStale`），避免和并发安装抢文件。
pub(crate) fn sweep_plugin_versions() -> usize {
    let Ok(entries) = fs::read_dir(crate::capability::plugin::plugin_registry_dir()) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        removed += prune_plugin_versions(&entry.path(), TransientPolicy::RemoveStale);
    }
    removed
}

fn swap_current_previous(
    guard: &crate::path_guard::TrustedRoot,
    root: &Path,
) -> Result<(), Box<dyn Error>> {
    let current = root.join("current");
    let previous = root.join("previous");
    let temporary = root.join(format!("swap-{}", unique_suffix()));
    guard.rename_within(&current, &temporary, "回滚插件版本")?;
    if let Err(error) = guard.rename_within(&previous, &current, "回滚插件版本") {
        let _ = guard.rename_within(&temporary, &current, "撤销回滚");
        return Err(error.into());
    }
    if let Err(error) = guard.rename_within(&temporary, &previous, "回滚插件版本") {
        let restore_previous = root.join(format!("restore-{}", unique_suffix()));
        let _ = guard.rename_within(&current, &restore_previous, "撤销回滚");
        let _ = guard.rename_within(&temporary, &current, "撤销回滚");
        let _ = guard.rename_within(&restore_previous, &previous, "撤销回滚");
        return Err(error.into());
    }
    Ok(())
}

fn ensure_agent_version_supported(minimum: &str) -> Result<(), Box<dyn Error>> {
    let minimum = minimum.trim();
    if minimum.is_empty() {
        return Ok(());
    }
    if compare_versions(crate::VERSION, minimum) == Ordering::Less {
        return Err(format!(
            "当前 Agent {} 不满足插件最低版本 {}",
            crate::VERSION,
            minimum
        )
        .into());
    }
    Ok(())
}

/// 解析 `checksums.sha256`，返回 `相对路径 -> 摘要`。行序只是打包产物，
/// 不代表包内容，因此判断「同一版本内容是否一致」必须比较该映射。
fn parse_plugin_checksums(content: &str) -> Result<HashMap<String, String>, Box<dyn Error>> {
    let mut expected = HashMap::new();
    for (index, line) in content.lines().enumerate() {
        let Some((checksum, relative)) = line.split_once("  ") else {
            return Err(format!("checksums.sha256 第 {} 行格式无效", index + 1).into());
        };
        if checksum.len() != 64 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!("checksums.sha256 第 {} 行摘要无效", index + 1).into());
        }
        let relative_path = PathBuf::from(relative);
        if crate::app::local_package::is_checksums_file(relative)
            || relative.is_empty()
            || relative_path.is_absolute()
            || relative_path
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(format!("checksums.sha256 第 {} 行路径无效", index + 1).into());
        }
        if expected
            .insert(relative.replace('\\', "/"), checksum.to_ascii_lowercase())
            .is_some()
        {
            return Err(format!("checksums.sha256 包含重复路径: {relative}").into());
        }
    }
    Ok(expected)
}

pub(crate) fn verify_plugin_checksums(root: &Path) -> Result<(), Box<dyn Error>> {
    verify_plugin_checksums_at(root, false)
}

fn verify_plugin_checksums_at(
    root: &Path,
    installed_projection: bool,
) -> Result<(), Box<dyn Error>> {
    let checksum_path = root.join("checksums.sha256");
    let content = fs::read_to_string(&checksum_path).map_err(|_| "插件包缺少 checksums.sha256")?;
    let expected = parse_plugin_checksums(&content)?;

    let mut actual_files = HashSet::new();
    for entry in walkdir::WalkDir::new(root) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        if crate::app::local_package::is_packaging_metadata(&relative)
            || (installed_projection
                && relative == "policy.json"
                && !expected.contains_key(&relative))
        {
            continue;
        }
        actual_files.insert(relative.clone());
        let expected_checksum = expected
            .get(&relative)
            .ok_or_else(|| format!("插件文件未包含在 checksums.sha256: {relative}"))?;
        let mut file = File::open(entry.path())?;
        let mut hasher = Sha256::new();
        std::io::copy(&mut file, &mut hasher)?;
        let actual = format!("{:x}", hasher.finalize());
        if &actual != expected_checksum {
            return Err(format!("插件文件摘要不匹配: {relative}").into());
        }
    }
    if let Some(missing) = expected.keys().find(|name| !actual_files.contains(*name)) {
        return Err(format!("checksums.sha256 引用了缺失文件: {missing}").into());
    }
    Ok(())
}

fn installed_governance(root: &Path) -> Result<String, Box<dyn Error>> {
    let policy = root.join("current/policy.json");
    if policy.exists() {
        let value: serde_json::Value = serde_json::from_str(&fs::read_to_string(policy)?)?;
        if let Some(value) = value.get("governance").and_then(|value| value.as_str()) {
            return Ok(value.to_string());
        }
    }
    let manifest: PluginManifest =
        serde_json::from_str(&fs::read_to_string(root.join("current/plugin.json"))?)?;
    Ok(manifest.governance)
}

/// 已安装插件的策略治理级别；未安装或读不到策略时返回空串。
///
/// 批量更新用它区分「组织直接管理版本」的插件：这些插件的版本由组织推进，
/// 手动更新会被安装层拒绝，UI 必须提前把它们排除在勾选范围之外。
pub(crate) fn local_governance(plugin_id: &str) -> String {
    plugin_root(plugin_id)
        .and_then(|root| installed_governance(&root))
        .unwrap_or_default()
}

fn plugin_root(plugin_id: &str) -> Result<PathBuf, Box<dyn Error>> {
    if plugin_id.is_empty()
        || !plugin_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err("插件 ID 无效".into());
    }
    Ok(plugin_registry_dir().join(plugin_id))
}

/// 插件目录的可信根。
///
/// 插件 ID 的字符集校验挡住了 `..`，但挡不住"插件目录被换成指向别处的联接"。
/// 删除、改名一律先解析真实路径，再确认落在这个根里。
fn plugin_registry_guard() -> Result<crate::path_guard::TrustedRoot, Box<dyn Error>> {
    crate::path_guard::TrustedRoot::nearest_existing(&plugin_registry_dir())
}

/// 单个插件目录（`<注册表>/<插件 ID>`）的可信根。
///
/// 回滚只在插件目录内部改名，尺子就该是「拥有这个插件目录的那一层」：生产
/// 路径下等于插件注册表目录，与卸载用的是同一层；自定义根或临时根（测试、
/// 定制安装位置）也照样落在这层里，不会因为「和默认注册表不是同一个目录」
/// 被误拒。反过来，插件目录本身被换成指向别处的联接时，解析结果会落到这一
/// 层之外，依旧被拒 —— 这是 BUG-231 想要的语义。
fn plugin_guard_for(root: &Path) -> Result<crate::path_guard::TrustedRoot, Box<dyn Error>> {
    match root
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(parent) => crate::path_guard::TrustedRoot::nearest_existing(parent),
        None => crate::path_guard::TrustedRoot::nearest_existing(root),
    }
}

fn copy_dir(source: &Path, target: &Path) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(target)?;
    for entry in walkdir::WalkDir::new(source) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(source)?;
        let destination = target.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

fn unique_suffix() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::{
        add_dependency_reference_at, build_install_plan, build_install_plan_for_item,
        compare_versions, dependency_references_at, disable_rejection,
        ensure_plugin_not_referenced, flush_status_outbox, owner_dependency_ids_in,
        prune_plugin_versions, remove_owner_references_from, replay_status_outbox, report_status,
        rollback_root_with_lock, set_enabled, set_owner_references_in, uninstall,
        verify_plugin_checksums,
    };
    use crate::api::distribution::{PluginCatalogItem, SkillPluginDependency};
    use crate::app::system::verify_extension_artifact_signature;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, RwLock};

    fn write_plugin_version_dir(root: &Path, directory: &str, version: &str) {
        let target = root.join(directory);
        fs::create_dir_all(&target).unwrap();
        fs::write(
            target.join("plugin.json"),
            format!(
                r#"{{"id":"com.example.plugin","name":"示例","description":"测试","version":"{version}"}}"#
            ),
        )
        .unwrap();
    }

    fn plugin_version_directories(root: &Path) -> Vec<String> {
        let mut names = fs::read_dir(root.join("versions"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    /// 只放 `plugin.json` 的最小包：本轮校验发生在解包之前，用不到 checksums。
    fn write_plugin_manifest_archive(path: &Path, manifest: &serde_json::Value) {
        let mut archive = zip::ZipWriter::new(fs::File::create(path).unwrap());
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        archive.start_file("plugin.json", options).unwrap();
        archive
            .write_all(serde_json::to_vec(manifest).unwrap().as_slice())
            .unwrap();
        archive.finish().unwrap();
    }

    /// 版本号会拼成 `versions/<版本>`。带上级目录引用的版本号等于把安装落点挪出
    /// 插件目录，必须在碰文件系统之前就被拒。
    #[test]
    fn refuses_plugin_package_whose_version_escapes_the_plugin_dir() {
        // `HIMIND_AGENT_HOME` 是进程级变量：不持锁改写会让并行用例读到本用例的
        // 临时 home，或在恢复时把别人的 home 清掉，从而读到真实数据目录。
        let home = env::temp_dir().join(format!("himind-plugin-home-{}", unique_suffix()));
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = env::var_os("HIMIND_AGENT_HOME");
        fs::create_dir_all(&home).unwrap();
        env::set_var("HIMIND_AGENT_HOME", &home);

        let traversal = "..\\..\\escaped";
        assert!(
            crate::capability::plugin::validate_plugin_version(traversal).is_err(),
            "版本号校验必须挡住上级目录引用"
        );
        let archive =
            env::temp_dir().join(format!("himind-plugin-escape-{}.hmpkg", unique_suffix()));
        write_plugin_manifest_archive(
            &archive,
            &serde_json::json!({
                "id": "com.himind.escape-test",
                "name": "越界测试插件",
                "description": "版本号带上级目录引用，安装必须失败",
                "version": traversal,
                "entry": "plugin.exe",
                "runtime": "process-jsonrpc-stdio",
                "storage": "managed-v1",
            }),
        );

        let item = catalog_plugin(
            "com.himind.escape-test",
            "越界测试插件",
            traversal,
            Vec::new(),
        );
        let result = install_archive(&archive, &item);
        assert!(result.is_err(), "安装必须失败，实际返回 {result:?}");
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("invalid plugin version"),
            "失败原因应当是版本号不合法"
        );
        assert!(
            !home.join("plugins").join("escaped").exists(),
            "安装不能把目录写到插件目录之外"
        );

        match previous_home {
            Some(value) => env::set_var("HIMIND_AGENT_HOME", value),
            None => env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_dir_all(&home);
    }

    /// 能力 ID 是全局唯一资源：与内核内置能力重名的插件必须在落盘前就被拒，
    /// 否则装出来只是一条被内置能力遮蔽、永远调不到的幽灵能力。
    #[test]
    fn refuses_plugin_package_whose_capability_id_is_already_owned() {
        let home = env::temp_dir().join(format!("himind-plugin-conflict-{}", unique_suffix()));
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = env::var_os("HIMIND_AGENT_HOME");
        fs::create_dir_all(&home).unwrap();
        env::set_var("HIMIND_AGENT_HOME", &home);

        let archive =
            env::temp_dir().join(format!("himind-plugin-conflict-{}.hmpkg", unique_suffix()));
        write_plugin_manifest_archive(
            &archive,
            &serde_json::json!({
                "id": "com.example.conflict",
                "name": "重名测试插件",
                "description": "能力 ID 与内核内置能力重名",
                "version": "1.0.0",
                "entry": "plugin.exe",
                "runtime": "process-jsonrpc-stdio",
                "storage": "managed-v1",
                "capabilities": [{"id": "system.health"}],
            }),
        );

        let item = catalog_plugin("com.example.conflict", "重名测试插件", "1.0.0", Vec::new());
        let error = install_archive(&archive, &item)
            .expect_err("与内核内置能力重名的插件必须拒绝安装")
            .to_string();
        assert!(
            error.contains("冲突") && error.contains("system.health"),
            "失败原因应当点名冲突的能力 ID: {error}"
        );
        assert!(
            !home.join("plugins").join("com.example.conflict").exists(),
            "被拒绝的安装不能留下插件目录"
        );

        match previous_home {
            Some(value) => env::set_var("HIMIND_AGENT_HOME", value),
            None => env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn keeps_only_the_versions_current_and_previous_point_at() {
        let root = env::temp_dir().join(format!("himind-plugin-versions-{}", unique_suffix()));
        // 回退之后 current 比 previous 更旧，保留名单必须按实际目录读，不能靠安装顺序猜。
        write_plugin_version_dir(&root, "current", "1.3.1");
        write_plugin_version_dir(&root, "previous", "1.4.0");
        for version in ["1.0.0", "1.3.1", "1.3.2", "1.4.0"] {
            fs::create_dir_all(root.join("versions").join(version)).unwrap();
        }
        // 中断残留：版本目录名不会以点开头。
        fs::create_dir_all(root.join("versions").join(".staging-abc")).unwrap();
        fs::create_dir_all(root.join("versions").join("staging-1")).unwrap();

        prune_plugin_versions(&root, TransientPolicy::Remove);

        assert_eq!(plugin_version_directories(&root), vec!["1.3.1", "1.4.0"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn background_sweep_keeps_transient_directories_an_install_may_be_using() {
        let root = env::temp_dir().join(format!("himind-plugin-versions-{}", unique_suffix()));
        write_plugin_version_dir(&root, "current", "2.0.0");
        for version in ["1.0.0", "2.0.0"] {
            fs::create_dir_all(root.join("versions").join(version)).unwrap();
        }
        // 巡检与安装可能同时发生，暂存目录只能由安装收尾自己清。
        fs::create_dir_all(root.join("versions").join(".staging-live")).unwrap();

        prune_plugin_versions(&root, TransientPolicy::RemoveStale);

        assert_eq!(
            plugin_version_directories(&root),
            vec![".staging-live", "2.0.0"]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn drops_history_even_when_there_is_nothing_to_roll_back_to() {
        let root = env::temp_dir().join(format!("himind-plugin-versions-{}", unique_suffix()));
        write_plugin_version_dir(&root, "current", "2.0.0");
        for version in ["1.0.0", "2.0.0"] {
            fs::create_dir_all(root.join("versions").join(version)).unwrap();
        }

        prune_plugin_versions(&root, TransientPolicy::Remove);

        assert_eq!(plugin_version_directories(&root), vec!["2.0.0"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn keeps_every_version_when_the_rollback_snapshot_is_unreadable() {
        let root = env::temp_dir().join(format!("himind-plugin-versions-{}", unique_suffix()));
        write_plugin_version_dir(&root, "current", "2.0.0");
        fs::create_dir_all(root.join("previous")).unwrap();
        for version in ["1.0.0", "2.0.0"] {
            fs::create_dir_all(root.join("versions").join(version)).unwrap();
        }

        prune_plugin_versions(&root, TransientPolicy::Remove);

        assert_eq!(plugin_version_directories(&root), vec!["1.0.0", "2.0.0"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn disabling_a_development_plugin_is_rejected_instead_of_silently_ignored() {
        let development = vec!["com.himind.short-video-creation".to_string()];
        assert_eq!(
            disable_rejection("com.himind.short-video-creation", false, &development),
            Some("开发中的插件由「扩展开发」管理，请在那里停用或移除")
        );
        // 启用不需要拦：开发插件本来就没有停用标记需要清除。
        assert_eq!(
            disable_rejection("com.himind.short-video-creation", true, &development),
            None
        );
        // 普通安装的插件照常允许停用。
        assert_eq!(
            disable_rejection("com.example.installed", false, &development),
            None
        );
    }

    #[test]
    fn packs_local_workspace_into_the_same_payload_the_release_build_ships() {
        let source = env::temp_dir().join(format!("himind-local-plugin-{}", unique_suffix()));
        fs::create_dir_all(source.join("node_modules").join("left-pad")).unwrap();
        fs::create_dir_all(source.join(".git")).unwrap();
        fs::write(
            source.join("plugin.json"),
            r#"{"id":"com.himind.local-pack-test","name":"本地打包","description":"测试本地打包","version":"0.1.0"}"#,
        )
        .unwrap();
        fs::write(source.join("main.go"), "package main\n").unwrap();
        fs::write(
            source
                .join("node_modules")
                .join("left-pad")
                .join("index.js"),
            "module.exports = 1;\n",
        )
        .unwrap();
        fs::write(source.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let target = env::temp_dir().join(format!("himind-local-pack-{}.hmpkg", unique_suffix()));
        pack_local_plugin_directory(&source, &target).unwrap();
        assert!(
            !source.join("checksums.sha256").exists(),
            "本地打包不得污染源码工作区"
        );

        let staging = env::temp_dir().join(format!("himind-local-pack-stage-{}", unique_suffix()));
        fs::create_dir_all(&staging).unwrap();
        let mut archive = ZipArchive::new(File::open(&target).unwrap()).unwrap();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let relative = entry.enclosed_name().unwrap().to_path_buf();
            let output = staging.join(relative);
            if entry.is_dir() {
                fs::create_dir_all(output).unwrap();
                continue;
            }
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            std::io::copy(&mut entry, &mut File::create(output).unwrap()).unwrap();
        }

        verify_plugin_checksums(&staging).unwrap();
        assert!(staging.join("plugin.json").is_file());
        // 本地源安装必须落成发布载荷那一份内容：Go 源码是构建输入，官方打包器不会
        // 把它放进制品。少过滤一个文件，同一版本的插件就会因为安装来源不同而摘要
        // 不同，工作流的依赖锁随之在任何另一台机器上校验失败。
        assert!(!staging.join("main.go").exists());
        assert!(!staging.join("node_modules").exists());
        assert!(!staging.join(".git").exists());

        let _ = fs::remove_dir_all(source);
        let _ = fs::remove_dir_all(staging);
        let _ = fs::remove_file(target);
    }

    #[test]
    fn accepts_repackaged_plugin_version_when_manifest_layout_differs_but_content_matches() {
        let installed =
            "1111111111111111111111111111111111111111111111111111111111111111  main.go\n\
2222222222222222222222222222222222222222222222222222222222222222  plugin.json\n";
        let repackaged =
            "2222222222222222222222222222222222222222222222222222222222222222  plugin.json\n\
1111111111111111111111111111111111111111111111111111111111111111  main.go\n";
        assert_eq!(
            parse_plugin_checksums(installed).unwrap(),
            parse_plugin_checksums(repackaged).unwrap()
        );
        assert_ne!(installed, repackaged);
    }

    #[test]
    fn builtin_plugins_cannot_be_disabled_or_uninstalled() {
        assert!(set_enabled("com.himind.builtin.svn", false).is_err());
        assert!(uninstall("com.himind.software-distribution").is_err());
    }

    fn dependency(plugin_id: &str, required: bool, min_version: &str) -> SkillPluginDependency {
        SkillPluginDependency {
            plugin_id: plugin_id.to_string(),
            required,
            min_version: min_version.to_string(),
        }
    }

    fn catalog_plugin(
        plugin_id: &str,
        name: &str,
        version: &str,
        dependencies: Vec<SkillPluginDependency>,
    ) -> PluginCatalogItem {
        PluginCatalogItem {
            icon: None,
            plugin_id: plugin_id.to_string(),
            name: name.to_string(),
            description: format!("{name} description"),
            author_name: "测试团队".to_string(),
            categories: vec!["开发工具".to_string()],
            review_status: "approved".to_string(),
            governance: "optional".to_string(),
            version: version.to_string(),
            release_notes: String::new(),
            published_at: String::new(),
            min_agent_version: String::new(),
            channel: "stable".to_string(),
            artifact_id: format!("artifact-{plugin_id}"),
            file_name: format!("{plugin_id}.hmpkg"),
            file_size: 1,
            sha256: "0".repeat(64),
            signature: String::new(),
            signature_key_id: String::new(),
            signature_algorithm: String::new(),
            download_url: "http://localhost/plugin".to_string(),
            source: "marketplace".to_string(),
            assignment: "optional".to_string(),
            management: "user_managed".to_string(),
            install_mode: "prompt".to_string(),
            organization_reason: String::new(),
            managed: false,
            allow_disable: true,
            allow_uninstall: true,
            capability_ids: Vec::new(),
            permissions: Vec::new(),
            view_count: 0,
            plugin_dependencies: dependencies,
        }
    }

    #[test]
    fn unsigned_plugin_is_allowed_only_when_the_source_policy_is_optional() {
        let path = std::env::temp_dir().join(format!(
            "himind-plugin-signature-policy-test-{}",
            super::unique_suffix()
        ));
        fs::write(&path, b"unsigned plugin").unwrap();
        let mut item = catalog_plugin("com.himind.test.unsigned", "未签名插件", "1.0.0", vec![]);

        assert!(verify_extension_artifact_signature(
            &path,
            &item.signature,
            &item.signature_key_id,
            &item.signature_algorithm,
            false
        )
        .is_ok());
        assert!(verify_extension_artifact_signature(
            &path,
            &item.signature,
            &item.signature_key_id,
            &item.signature_algorithm,
            true
        )
        .is_err());

        item.signature = "c2ln".to_string();
        item.signature_algorithm = "rsa-pss-sha256".to_string();
        assert!(verify_extension_artifact_signature(
            &path,
            &item.signature,
            &item.signature_key_id,
            &item.signature_algorithm,
            false
        )
        .is_err());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn selected_version_uses_its_own_dependencies() {
        let root_id = "com.himind.test.versioned-root";
        let latest_dependency = "com.himind.test.latest-dependency";
        let previous_dependency = "com.himind.test.previous-dependency";
        let catalog = vec![
            catalog_plugin(latest_dependency, "最新依赖", "1.0.0", Vec::new()),
            catalog_plugin(previous_dependency, "旧版依赖", "1.0.0", Vec::new()),
            catalog_plugin(
                root_id,
                "版本化插件",
                "2.0.0",
                vec![dependency(latest_dependency, true, "1.0.0")],
            ),
        ];
        let selected = catalog_plugin(
            root_id,
            "版本化插件",
            "1.0.0",
            vec![dependency(previous_dependency, true, "1.0.0")],
        );

        let plan = build_install_plan_for_item(&catalog, selected).unwrap();

        assert_eq!(plan.plugin.version, "1.0.0");
        assert_eq!(plan.dependency_actions.len(), 1);
        assert_eq!(plan.dependency_actions[0].plugin_id, previous_dependency);
    }

    #[test]
    fn plans_transitive_dependencies_in_install_order() {
        let leaf_id = "com.himind.test.plan.leaf";
        let middle_id = "com.himind.test.plan.middle";
        let root_id = "com.himind.test.plan.root";
        let catalog = vec![
            catalog_plugin(leaf_id, "基础能力", "1.0.0", Vec::new()),
            catalog_plugin(
                middle_id,
                "组合能力",
                "1.0.0",
                vec![dependency(leaf_id, true, "1.0.0")],
            ),
            catalog_plugin(
                root_id,
                "桌面工具",
                "1.0.0",
                vec![dependency(middle_id, true, "1.0.0")],
            ),
        ];

        let plan = build_install_plan(&catalog, root_id).unwrap();

        assert!(plan.ready, "{:?}", plan.blocked_reasons);
        assert_eq!(
            plan.dependency_actions
                .iter()
                .map(|action| action.plugin_id.as_str())
                .collect::<Vec<_>>(),
            vec![leaf_id, middle_id]
        );
        assert!(plan
            .dependency_actions
            .iter()
            .all(|action| action.action == "install"));
    }

    #[test]
    fn blocks_required_cycles_and_unsatisfied_versions() {
        let root_id = "com.himind.test.plan.cycle-root";
        let child_id = "com.himind.test.plan.cycle-child";
        let catalog = vec![
            catalog_plugin(
                root_id,
                "循环入口",
                "1.0.0",
                vec![dependency(child_id, true, "2.0.0")],
            ),
            catalog_plugin(
                child_id,
                "循环依赖",
                "1.0.0",
                vec![dependency(root_id, true, "1.0.0")],
            ),
        ];

        let plan = build_install_plan(&catalog, root_id).unwrap();

        assert!(!plan.ready);
        assert!(plan
            .blocked_reasons
            .iter()
            .any(|reason| reason.contains("循环依赖")));
        assert!(plan
            .blocked_reasons
            .iter()
            .any(|reason| reason.contains("低于要求")));
    }

    #[test]
    fn optional_missing_dependency_does_not_block_install() {
        let root_id = "com.himind.test.plan.optional-root";
        let missing_id = "com.himind.test.plan.optional-missing";
        let catalog = vec![catalog_plugin(
            root_id,
            "可选能力工具",
            "1.0.0",
            vec![dependency(missing_id, false, "1.0.0")],
        )];

        let plan = build_install_plan(&catalog, root_id).unwrap();

        assert!(plan.ready);
        assert_eq!(plan.dependency_actions.len(), 1);
        assert!(!plan.dependency_actions[0].required);
        assert_eq!(plan.dependency_actions[0].action, "unavailable");
    }

    #[test]
    fn updates_dependency_references_atomically_and_blocks_removal() {
        let registry = std::env::temp_dir().join(format!(
            "himind-plugin-reference-test-{}",
            super::unique_suffix()
        ));
        let first = registry.join("com.himind.test.reference.first");
        let second = registry.join("com.himind.test.reference.second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        add_dependency_reference_at(&second, "plugin:other").unwrap();

        let owner = "skill:com.himind.skill.reference-test";
        set_owner_references_in(
            &registry,
            owner,
            &[
                "com.himind.test.reference.first".to_string(),
                "com.himind.test.reference.second".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(
            owner_dependency_ids_in(&registry, owner),
            vec![
                "com.himind.test.reference.first".to_string(),
                "com.himind.test.reference.second".to_string()
            ]
        );
        assert!(ensure_plugin_not_referenced(&first).is_err());

        set_owner_references_in(
            &registry,
            owner,
            &["com.himind.test.reference.second".to_string()],
        )
        .unwrap();
        assert!(dependency_references_at(&first).unwrap().is_empty());
        assert_eq!(dependency_references_at(&second).unwrap().len(), 2);

        let failed = set_owner_references_in(
            &registry,
            owner,
            &["com.himind.test.reference.missing".to_string()],
        );
        assert!(failed.is_err());
        assert_eq!(
            owner_dependency_ids_in(&registry, owner),
            vec!["com.himind.test.reference.second".to_string()]
        );

        remove_owner_references_from(&registry, owner);
        remove_owner_references_from(&registry, "plugin:other");
        assert!(ensure_plugin_not_referenced(&second).is_ok());
        let _ = fs::remove_dir_all(registry);
    }

    #[test]
    fn applies_strongest_version_constraint_across_dependency_paths() {
        let shared_id = "com.himind.test.plan.shared";
        let first_id = "com.himind.test.plan.first";
        let second_id = "com.himind.test.plan.second";
        let root_id = "com.himind.test.plan.constraints-root";
        let catalog = vec![
            catalog_plugin(shared_id, "共享能力", "1.5.0", Vec::new()),
            catalog_plugin(
                first_id,
                "低版本路径",
                "1.0.0",
                vec![dependency(shared_id, true, "1.0.0")],
            ),
            catalog_plugin(
                second_id,
                "高版本路径",
                "1.0.0",
                vec![dependency(shared_id, true, "2.0.0")],
            ),
            catalog_plugin(
                root_id,
                "约束测试工具",
                "1.0.0",
                vec![
                    dependency(first_id, true, "1.0.0"),
                    dependency(second_id, true, "1.0.0"),
                ],
            ),
        ];

        let plan = build_install_plan(&catalog, root_id).unwrap();

        assert!(!plan.ready);
        assert!(plan
            .blocked_reasons
            .iter()
            .any(|reason| reason.contains("共享能力") && reason.contains("v2.0.0")));
    }

    #[test]
    fn verifies_complete_plugin_checksums_and_rejects_tampering() {
        let root = std::env::temp_dir().join(format!(
            "himind-plugin-checksum-test-{}",
            super::unique_suffix()
        ));
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("plugin.json"), b"{}").unwrap();
        fs::write(root.join("bin/tool.exe"), b"binary").unwrap();
        let manifest_hash = format!("{:x}", Sha256::digest(b"{}"));
        let entry_hash = format!("{:x}", Sha256::digest(b"binary"));
        fs::write(
            root.join("checksums.sha256"),
            format!("{manifest_hash}  plugin.json\n{entry_hash}  bin/tool.exe\n"),
        )
        .unwrap();
        assert!(verify_plugin_checksums(&root).is_ok());
        fs::write(root.join("bin/tool.exe"), b"tampered").unwrap();
        assert!(verify_plugin_checksums(&root).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn compares_agent_versions_for_plugin_minimum_gate() {
        assert_eq!(
            compare_versions("0.2.0", "0.1.9"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.2.0", "0.2.0"),
            std::cmp::Ordering::Equal
        );
        assert_eq!(compare_versions("0.2.0", "0.3.0"), std::cmp::Ordering::Less);
        assert_eq!(
            compare_versions("0.2.0-beta.1", "0.2.0"),
            std::cmp::Ordering::Equal
        );
    }

    #[test]
    fn rolls_back_by_swapping_current_and_previous() {
        let root = std::env::temp_dir().join(format!(
            "himind-plugin-rollback-test-{}",
            super::unique_suffix()
        ));
        fs::create_dir_all(root.join("current")).unwrap();
        fs::create_dir_all(root.join("previous")).unwrap();
        let manifest = |version: &str| {
            format!(
                r#"{{"id":"com.himind.rollback","name":"Rollback","version":"{version}","runtime":"process-jsonrpc-stdio","storage":"managed-v1","min_agent_version":"0.1.0"}}"#
            )
        };
        fs::write(root.join("current/plugin.json"), manifest("2.0.0")).unwrap();
        fs::write(root.join("previous/plugin.json"), manifest("1.0.0")).unwrap();

        rollback_root_with_lock(
            &root,
            "com.himind.rollback",
            &root.join("extension.lock.json"),
        )
        .unwrap();

        let current = fs::read_to_string(root.join("current/plugin.json")).unwrap();
        let previous = fs::read_to_string(root.join("previous/plugin.json")).unwrap();
        assert!(current.contains(r#""version":"1.0.0""#));
        assert!(previous.contains(r#""version":"2.0.0""#));
        let _ = fs::remove_dir_all(root);
    }

    /// 起一个只应答一次的状态上报服务，返回它的地址。
    fn status_report_server(
        response: &'static str,
    ) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0_u8; 4096];
            let _ = stream.read(&mut buffer);
            stream.write_all(response.as_bytes()).unwrap();
        });
        (address, handle)
    }

    fn status_test_options(state_path: &std::path::Path, api_base: String) -> crate::Options {
        crate::Options {
            api_base: crate::api_base_cell(api_base),
            state_path: state_path.to_path_buf(),
            workbench_mode: crate::app::runtime_mode::mode_cell(
                crate::app::runtime_mode::AgentMode::Connected,
            ),
            once: false,
            interval_seconds: 10,
            local_app: false,
            hidden: false,
            local_port: 18181,
            reenroll: false,
            enrollment_token: String::new(),
            agent_credential: Arc::new(RwLock::new("credential".to_string())),
            identity_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            platform_access: Arc::new(RwLock::new(None)),
            task_execution: Arc::new(RwLock::new(None)),
            provider_availability_override: Arc::new(std::sync::atomic::AtomicU8::new(2)),
        }
    }

    #[test]
    fn permanent_status_response_drops_the_record_instead_of_blocking_the_queue() {
        let root = std::env::temp_dir().join(format!(
            "himind-plugin-status-permanent-{}",
            super::unique_suffix()
        ));
        fs::create_dir_all(&root).unwrap();
        let state_path = root.join("agent-state.json");
        let offline = status_test_options(&state_path, "http://127.0.0.1:1".to_string());
        assert!(report_status(
            &offline,
            "agent-1",
            "com.himind.unknown-product",
            "install",
            "1.0.0",
            ""
        )
        .is_err());
        assert_eq!(
            crate::store::plugin_outbox::list(&state_path)
                .unwrap()
                .len(),
            1
        );

        // 工作台不认识这个产品时返回 404；重试不会改变结果，记录必须出队。
        let (address, server) = status_report_server(
            "HTTP/1.1 404 Not Found\r\nContent-Length: 33\r\nConnection: close\r\n\r\n{\"error\":\"plugin product not found\"}",
        );
        let recovered = status_test_options(&state_path, format!("http://{address}"));
        flush_status_outbox(&recovered, "agent-1");
        server.join().unwrap();
        assert!(
            crate::store::plugin_outbox::list(&state_path)
                .unwrap()
                .is_empty(),
            "永久失败必须丢弃记录"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn transient_status_response_keeps_the_record_for_retry() {
        let root = std::env::temp_dir().join(format!(
            "himind-plugin-status-transient-{}",
            super::unique_suffix()
        ));
        fs::create_dir_all(&root).unwrap();
        let state_path = root.join("agent-state.json");
        let offline = status_test_options(&state_path, "http://127.0.0.1:1".to_string());
        assert!(report_status(
            &offline,
            "agent-1",
            "com.himind.replay",
            "install",
            "1.0.0",
            ""
        )
        .is_err());

        // 5xx 属于暂时故障：保留记录等待下一次重放。
        let (address, server) = status_report_server(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        let recovered = status_test_options(&state_path, format!("http://{address}"));
        flush_status_outbox(&recovered, "agent-1");
        server.join().unwrap();
        assert_eq!(
            crate::store::plugin_outbox::list(&state_path)
                .unwrap()
                .len(),
            1,
            "暂时失败必须保留记录"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn queues_failed_status_and_replays_after_dashboard_recovers() {
        let root = std::env::temp_dir().join(format!(
            "himind-plugin-status-replay-test-{}",
            super::unique_suffix()
        ));
        fs::create_dir_all(&root).unwrap();
        let state_path = root.join("agent-state.json");
        let options = crate::Options {
            api_base: crate::api_base_cell("http://127.0.0.1:1"),
            state_path: state_path.clone(),
            workbench_mode: crate::app::runtime_mode::mode_cell(
                crate::app::runtime_mode::AgentMode::Connected,
            ),
            once: false,
            interval_seconds: 10,
            local_app: false,
            hidden: false,
            local_port: 18181,
            reenroll: false,
            enrollment_token: String::new(),
            agent_credential: Arc::new(RwLock::new("credential".to_string())),
            identity_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            platform_access: Arc::new(RwLock::new(None)),
            task_execution: Arc::new(RwLock::new(None)),
            provider_availability_override: Arc::new(std::sync::atomic::AtomicU8::new(2)),
        };

        assert!(report_status(
            &options,
            "agent-1",
            "com.himind.replay",
            "enable",
            "1.0.0",
            ""
        )
        .is_err());
        assert_eq!(
            crate::store::plugin_outbox::list(&state_path)
                .unwrap()
                .len(),
            1
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0_u8; 4096];
            let _ = stream.read(&mut buffer);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        });
        let recovered = crate::Options {
            api_base: crate::api_base_cell(format!("http://{address}")),
            ..options
        };
        flush_status_outbox(&recovered, "agent-1");
        server.join().unwrap();

        assert!(crate::store::plugin_outbox::list(&state_path)
            .unwrap()
            .is_empty());
        let _ = fs::remove_dir_all(root);
    }

    fn status_record(plugin_id: &str) -> crate::store::plugin_outbox::PluginStatusRecord {
        crate::store::plugin_outbox::PluginStatusRecord {
            agent_id: String::new(),
            plugin_id: plugin_id.to_string(),
            action: "install".to_string(),
            from_version: String::new(),
            current_version: "1.0.0".to_string(),
            previous_version: String::new(),
            enabled: true,
            status: "installed".to_string(),
            error: String::new(),
        }
    }

    #[test]
    fn permanent_status_failures_are_dropped_and_queue_continues() {
        let root = env::temp_dir().join(format!("himind-status-outbox-{}", unique_suffix()));
        fs::create_dir_all(&root).unwrap();
        let dropped = root.join("dropped.json");
        let kept = root.join("kept.json");
        fs::write(&dropped, "{}").unwrap();
        fs::write(&kept, "{}").unwrap();
        let mut handled = Vec::new();
        replay_status_outbox(
            vec![
                (dropped.clone(), status_record("com.himind.unknown")),
                (kept.clone(), status_record("com.himind.known")),
            ],
            "agt_test",
            |record| {
                handled.push(record.plugin_id.clone());
                if record.plugin_id == "com.himind.unknown" {
                    // 工作台没有这个产品时返回 404，重试不会改变结果。
                    Err(
                        crate::api::distribution::PluginStatusDeliveryError::Permanent(
                            "HTTP 404".to_string(),
                        ),
                    )
                } else {
                    Ok(())
                }
            },
        );
        // 永久失败不会阻塞后面的记录，两条都已出队。
        assert_eq!(handled.len(), 2);
        assert!(!dropped.exists());
        assert!(!kept.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn transient_status_failures_keep_the_queue_in_order() {
        let root = env::temp_dir().join(format!("himind-status-outbox-t-{}", unique_suffix()));
        fs::create_dir_all(&root).unwrap();
        let first = root.join("first.json");
        let second = root.join("second.json");
        fs::write(&first, "{}").unwrap();
        fs::write(&second, "{}").unwrap();
        let mut handled = Vec::new();
        replay_status_outbox(
            vec![
                (first.clone(), status_record("com.himind.first")),
                (second.clone(), status_record("com.himind.second")),
            ],
            "agt_test",
            |record| {
                handled.push(record.plugin_id.clone());
                Err(
                    crate::api::distribution::PluginStatusDeliveryError::Transient(
                        "HTTP 503".to_string(),
                    ),
                )
            },
        );
        // 暂时失败按顺序停下，两条都保留等待下一次重放。
        assert_eq!(handled, vec!["com.himind.first".to_string()]);
        assert!(first.exists());
        assert!(second.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn builtin_plugins_report_installed_versions_without_a_disk_copy() {
        let development = local_status(crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_ID);
        assert!(development.enabled);
        assert_eq!(development.status, "installed");
        assert_eq!(
            development.current_version,
            crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION
        );
        assert!(development.previous_version.is_empty());

        let distribution = local_status("com.himind.software-distribution");
        assert!(distribution.enabled);
        assert_eq!(
            distribution.current_version,
            crate::distribution_native::SOFTWARE_DISTRIBUTION_PLUGIN_VERSION
        );
    }

    #[test]
    fn builtin_plugin_ids_reject_external_catalog_installation() {
        let client = Client::builder().build().unwrap();
        let options = Options::from_env();
        for plugin_id in [
            "com.himind.extension-development-tools",
            "com.himind.software-distribution",
        ] {
            let item = catalog_plugin(plugin_id, "外置同 ID 副本", "9.9.9", vec![]);
            let error = install_catalog_item(&client, &options, "", &item)
                .expect_err("内置插件 ID 不允许再安装外部副本")
                .to_string();
            assert!(error.contains("内置提供"), "{plugin_id}: {error}");
        }
    }
}
