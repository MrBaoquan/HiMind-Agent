use crate::app::extension_activation::{
    resolve_activation_target, ActivationKind, ActivationReceipt, ActivationStatus,
    ActivationStore, ActivationSurface,
};
use crate::app::plugin_manager::verify_plugin_checksums;
use crate::capability::plugin::{
    parse_plugin_manifest, validate_development_entry, validate_manifest_contributions,
    PluginManifest,
};
use crate::{Options, VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::ZipArchive;

const MAX_PLUGIN_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PluginDraftInput {
    pub package_path: PathBuf,
    #[serde(default)]
    pub revision_of_version: Option<String>,
    #[serde(default)]
    pub parent_submission_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PluginDraft {
    pub manifest: PluginManifest,
    pub candidate_path: PathBuf,
    pub candidate_sha256: String,
    #[serde(default)]
    pub development_path: Option<PathBuf>,
    #[serde(default)]
    pub workspace_path: Option<PathBuf>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub revision_of: Option<String>,
    #[serde(default)]
    pub parent_submission_id: Option<String>,
    pub tested_at: Option<String>,
    pub confirmed_at: Option<String>,
    pub submitted_at: Option<String>,
    pub dashboard_submission_id: Option<String>,
    #[serde(default)]
    pub test_report: Option<Value>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginActivationResult {
    pub draft: PluginDraft,
    pub activation: ActivationReceipt,
}

pub(crate) fn list() -> Result<Vec<PluginDraft>, Box<dyn Error>> {
    let root = drafts_root();
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut drafts = Vec::new();
    for entry in walkdir::WalkDir::new(root).min_depth(3).max_depth(3) {
        let entry = entry?;
        if entry.file_type().is_file() && entry.file_name() == "draft.json" {
            if let Ok(draft) =
                serde_json::from_str::<PluginDraft>(&fs::read_to_string(entry.path())?)
            {
                drafts.push(draft);
            }
        }
    }
    drafts.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
    Ok(drafts)
}

pub(crate) fn save(input: PluginDraftInput) -> Result<PluginDraft, Box<dyn Error>> {
    save_in_workspace(input, None)
}

pub(crate) fn save_in_workspace(input: PluginDraftInput, workspace: Option<&Path>) -> Result<PluginDraft, Box<dyn Error>> {
    let source = input.package_path.canonicalize()?;
    if source.extension().and_then(|value| value.to_str()) != Some("hmpkg") {
        return Err("插件候选包必须使用 .hmpkg 扩展名".into());
    }
    if fs::metadata(&source)?.len() > MAX_PLUGIN_ARCHIVE_BYTES {
        return Err("插件候选包超过 512 MiB".into());
    }
    let manifest = read_archive_manifest(&source)?;
    validate_identity(&manifest)?;
    let _candidate = crate::app::extension_lifecycle::candidate_lock("plugin", &manifest.id)?;
    let workspace = workspace.unwrap_or_else(|| source.parent().unwrap_or(source.as_path())).canonicalize()?;
    let root = draft_version_root(&manifest.id, &manifest.version);
    let candidate_sha256 = sha256_file(&source)?;
    let previous = read(&manifest.id, &manifest.version).ok();
    let can_rebind = previous.as_ref().is_some_and(|draft| {
        crate::app::extension_activation::can_rebind_authoring_workspace(
            &draft.source,
            draft.submitted_at.is_some(),
            draft.dashboard_submission_id.is_some(),
            draft.workspace_path.as_deref(),
        )
    });
    if !can_rebind {
        crate::app::extension_activation::ensure_workspace_identity(
            previous
                .as_ref()
                .and_then(|draft| draft.workspace_path.as_deref()),
            &workspace,
            crate::app::extension_activation::ActivationKind::Plugin,
        )?;
    }
    let unchanged = previous
        .as_ref()
        .map(|draft| draft.candidate_sha256 == candidate_sha256)
        .unwrap_or(false);
    fs::create_dir_all(&root).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("创建插件候选目录失败 {}: {error}", root.display()),
        )
    })?;
    let candidate_path = root.join(format!("{}-{}.hmpkg", manifest.id, manifest.version));
    fs::copy(&source, &candidate_path).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!(
                "复制插件候选包失败 {} -> {}: {error}",
                source.display(),
                candidate_path.display()
            ),
        )
    })?;
    let package_root = root.join("package");
    if package_root.exists() {
        fs::remove_dir_all(&package_root).map_err(|error| {
            std::io::Error::new(
                error.kind(),
                format!("清理插件候选目录失败 {}: {error}", package_root.display()),
            )
        })?;
    }
    extract_and_validate(&candidate_path, &package_root, &manifest).map_err(
        |error| -> Box<dyn Error> {
            format!("解包并校验插件候选失败 {}: {error}", package_root.display()).into()
        },
    )?;
    let draft = PluginDraft {
        manifest,
        candidate_path,
        candidate_sha256,
        development_path: Some(package_root),
        workspace_path: Some(workspace),
        source: "local_package".to_string(),
        revision_of: input
            .revision_of_version
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
        parent_submission_id: input
            .parent_submission_id
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
        tested_at: previous
            .as_ref()
            .filter(|_| unchanged)
            .and_then(|value| value.tested_at.clone()),
        confirmed_at: previous
            .as_ref()
            .filter(|_| unchanged)
            .and_then(|value| value.confirmed_at.clone()),
        submitted_at: previous
            .as_ref()
            .filter(|_| unchanged)
            .and_then(|value| value.submitted_at.clone()),
        dashboard_submission_id: previous
            .as_ref()
            .filter(|_| unchanged)
            .and_then(|value| value.dashboard_submission_id.clone()),
        test_report: previous
            .as_ref()
            .filter(|_| unchanged)
            .and_then(|value| value.test_report.clone()),
        updated_at: now_stamp(),
    };
    persist(&draft)?;
    Ok(draft)
}

pub(crate) fn read(plugin_id: &str, version: &str) -> Result<PluginDraft, Box<dyn Error>> {
    validate_identifier(plugin_id)?;
    validate_version(version)?;
    Ok(serde_json::from_str(&fs::read_to_string(
        draft_version_root(plugin_id, version).join("draft.json"),
    )?)?)
}

pub(crate) fn associate_workspace(
    mut draft: PluginDraft,
    workspace: &Path,
) -> Result<PluginDraft, Box<dyn Error>> {
    draft.workspace_path = Some(workspace.canonicalize()?);
    draft.source = "workspace".to_string();
    draft.updated_at = now_stamp();
    persist(&draft)?;
    Ok(draft)
}

pub(crate) fn create_revision(
    plugin_id: &str,
    version: &str,
) -> Result<PluginDraft, Box<dyn Error>> {
    let previous = read(plugin_id, version)?;
    let next_version = bump_patch(version);
    if read(plugin_id, &next_version).is_ok() {
        return Err(format!("插件版本已存在: {next_version}").into());
    }
    let source = previous
        .development_path
        .ok_or("原版本没有可复制的工作区")?;
    let root = draft_version_root(plugin_id, &next_version);
    let package_root = root.join("package");
    copy_directory(&source, &package_root)?;
    let manifest_path = package_root.join("plugin.json");
    let mut manifest = parse_plugin_manifest(&fs::read_to_string(&manifest_path)?)?;
    manifest.version = next_version.clone();
    manifest.release_notes = format!("基于 v{version} 的功能改进与问题修复。");
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    write_checksums(&package_root)?;
    let candidate_path = root.join(format!("{plugin_id}-{next_version}.hmpkg"));
    archive_directory(&package_root, &candidate_path)?;
    let draft = PluginDraft {
        manifest,
        candidate_sha256: sha256_file(&candidate_path)?,
        candidate_path,
        development_path: Some(package_root.clone()),
        workspace_path: Some(package_root),
        source: "revision".to_string(),
        revision_of: Some(version.to_string()),
        parent_submission_id: previous.dashboard_submission_id,
        tested_at: None,
        confirmed_at: None,
        submitted_at: None,
        dashboard_submission_id: None,
        test_report: None,
        updated_at: now_stamp(),
    };
    persist(&draft)?;
    Ok(draft)
}

fn bump_patch(version: &str) -> String {
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0));
    format!(
        "{}.{}.{}",
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0) + 1
    )
}

fn copy_directory(source: &Path, target: &Path) -> Result<(), Box<dyn Error>> {
    for entry in walkdir::WalkDir::new(source).min_depth(1) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(source)?;
        let destination = target.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&destination)?;
        } else {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

fn write_checksums(root: &Path) -> Result<(), Box<dyn Error>> {
    let mut content = String::new();
    for entry in walkdir::WalkDir::new(root).min_depth(1) {
        let entry = entry?;
        if entry.file_type().is_file()
            && !crate::app::local_package::is_checksums_file(&entry.file_name().to_string_lossy())
        {
            let relative = entry
                .path()
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            content.push_str(&format!(
                "{:x}  {relative}\n",
                Sha256::digest(fs::read(entry.path())?)
            ));
        }
    }
    fs::write(
        root.join(crate::app::local_package::CHECKSUMS_FILE),
        content,
    )?;
    Ok(())
}

fn archive_directory(root: &Path, target: &Path) -> Result<(), Box<dyn Error>> {
    let mut archive = zip::ZipWriter::new(File::create(target)?);
    let options =
        zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for entry in walkdir::WalkDir::new(root).min_depth(1) {
        let entry = entry?;
        if entry.file_type().is_file() {
            let relative = entry
                .path()
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            archive.start_file(relative, options)?;
            std::io::copy(&mut File::open(entry.path())?, &mut archive)?;
        }
    }
    archive.finish()?;
    Ok(())
}

pub(crate) fn test(plugin_id: &str, version: &str) -> Result<PluginDraft, Box<dyn Error>> {
    let _candidate = crate::app::extension_lifecycle::candidate_lock("plugin", plugin_id)?;
    let mut draft = read(plugin_id, version)?;
    ensure_candidate_unchanged(&draft)?;
    let dependency_issues =
        crate::capability::plugin::plugin_manifest_dependency_issues(&draft.manifest);
    if !dependency_issues.is_empty() {
        return Err(format!("插件候选包依赖预检未通过: {}", dependency_issues.join("; ")).into());
    }
    let naming_issues = crate::capability::plugin::plugin_capability_naming_issues(&draft.manifest);
    if !naming_issues.is_empty() {
        return Err(format!(
            "插件候选包能力 ID 命名未通过（ADR 0119）: {}",
            naming_issues.join("; ")
        )
        .into());
    }
    // 重名不用等到运行期才暴露：内核按「先到者胜」注册，后到的会变成装了却
    // 调不到的幽灵能力。占用集 = 内核内置 + 其它已装插件（候选自身排除）。
    let conflict_issues =
        crate::capability::plugin::plugin_install_conflict_issues(&draft.manifest)?;
    if !conflict_issues.is_empty() {
        return Err(format!(
            "插件候选包能力 ID 冲突（ADR 0119）: {}",
            conflict_issues.join("; ")
        )
        .into());
    }
    let root = draft_version_root(plugin_id, version).join("test-package");
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    extract_and_validate(&draft.candidate_path, &root, &draft.manifest)?;
    let mut registry_snapshot = DevelopmentRegistrySnapshot::capture(&draft.manifest.id)?;
    crate::capability::plugin::register_development_plugin(&root)?;
    // Candidate tests use an isolated development registration only for the
    // duration of validation.  Do not leave a stale registry entry after the
    // report has been persisted.
    let runtime = run_runtime_contract_test(&draft.manifest, &root)?;
    let registered_before_cleanup = development_registry_contains(&draft.manifest.id);
    let registration_cleanup =
        crate::capability::plugin::unregister_development_plugin(&draft.manifest.id);
    let absent_after_cleanup = !development_registry_contains(&draft.manifest.id);
    let re_registration = crate::capability::plugin::register_development_plugin(&root).map(|_| ());
    let present_after_restore = development_registry_contains(&draft.manifest.id);
    let final_cleanup =
        crate::capability::plugin::unregister_development_plugin(&draft.manifest.id);
    let cleanup_errors = [registration_cleanup, re_registration, final_cleanup]
        .into_iter()
        .filter_map(Result::err)
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    if !registered_before_cleanup || !absent_after_cleanup || !present_after_restore {
        return Err("插件候选测试注册生命周期未通过".into());
    }
    if !cleanup_errors.is_empty() {
        return Err(format!("插件候选测试注册清理失败: {}", cleanup_errors.join("; ")).into());
    }
    if runtime.get("state").and_then(Value::as_str) == Some("failed") {
        return Err(format!(
            "插件候选测试运行时契约未通过: {}",
            runtime
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown runtime contract failure")
        )
        .into());
    }
    registry_snapshot.restore()?;
    // 测试副本只是从归档重新解包的一次性校验产物；保留指向 package/ 的开发路径，
    // 让 `create_revision` 仍能复制工作区，同时不再多占一份完整构建（约 40+ MB）。
    draft.development_path = Some(draft_version_root(plugin_id, version).join("package"));
    draft.tested_at = Some(now_stamp());
    draft.confirmed_at = None;
    draft.submitted_at = None;
    draft.dashboard_submission_id = None;
    draft.test_report = Some(json!({
        "manifest": "passed",
        "dependencies": "passed",
        "package": "passed",
        "capability_naming": "passed",
        "capability_conflicts": "passed",
        "runtime": runtime,
        "lifecycle": {
            "registered": registered_before_cleanup,
            "unregistered": absent_after_cleanup,
            "re_registered": present_after_restore,
            "state": "passed"
        },
        "cleanup": { "development_registry": "passed" }
    }));
    draft.updated_at = now_stamp();
    persist(&draft)?;
    // `test-package/` 已经从归档重新解包校验过，报告与 `package/` 都还在；不保留它。
    if root.exists() {
        let _ = fs::remove_dir_all(&root);
    }
    Ok(draft)
}

fn development_registry_contains(plugin_id: &str) -> bool {
    let path = development_registry_path_for_test();
    fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str::<Vec<Value>>(&content).ok())
        .map(|items| {
            items
                .iter()
                .any(|item| item.get("id").and_then(Value::as_str) == Some(plugin_id))
        })
        .unwrap_or(false)
}

fn development_registry_path_for_test() -> PathBuf {
    env::var_os("HIMIND_PLUGIN_DEVELOPMENT_REGISTRY")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            crate::capability::plugin::plugin_registry_dir()
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("plugin-development.json")
        })
}

struct DevelopmentRegistrySnapshot {
    path: PathBuf,
    content: Option<Vec<u8>>,
    health_path: PathBuf,
    health_content: Option<Vec<u8>>,
    armed: bool,
}

impl DevelopmentRegistrySnapshot {
    fn capture(plugin_id: &str) -> Result<Self, Box<dyn Error>> {
        Self::capture_at(plugin_id, &development_registry_path_for_test())
    }

    fn capture_at(plugin_id: &str, registry_path: &Path) -> Result<Self, Box<dyn Error>> {
        let path = registry_path.to_path_buf();
        // A candidate test registers the draft as a development plugin.  Any
        // health record left behind by that attempt would otherwise make the
        // next real activation look like a previously failing plugin, so it is
        // captured and restored together with the registry file.
        let health_path = path
            .with_file_name("plugin-development-health")
            .join(format!("{plugin_id}.json"));
        Ok(Self {
            content: fs::read(&path).ok(),
            health_content: fs::read(&health_path).ok(),
            health_path,
            path,
            armed: true,
        })
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn restore(&mut self) -> Result<(), Box<dyn Error>> {
        self.restore_inner()?;
        self.armed = false;
        Ok(())
    }

    fn restore_inner(&self) -> Result<(), Box<dyn Error>> {
        match self.content.as_deref() {
            Some(content) => {
                if let Some(parent) = self.path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&self.path, content)?;
            }
            None => {
                if self.path.exists() {
                    fs::remove_file(&self.path)?;
                }
            }
        }
        match self.health_content.as_deref() {
            Some(content) => {
                if let Some(parent) = self.health_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&self.health_path, content)?;
            }
            None => {
                if self.health_path.exists() {
                    fs::remove_file(&self.health_path)?;
                }
            }
        }
        Ok(())
    }
}

impl Drop for DevelopmentRegistrySnapshot {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.restore_inner();
        }
    }
}

fn run_runtime_contract_test(
    manifest: &PluginManifest,
    package: &Path,
) -> Result<Value, Box<dyn Error>> {
    if manifest.capabilities.is_empty() {
        return Ok(json!({ "state": "skipped", "reason": "插件未声明 Capability" }));
    }
    let scratch = package.with_file_name(format!("probe-{:016x}", rand::random::<u64>()));
    let result = crate::capability::plugin::probe_plugin_transport(package, &scratch);
    if scratch.exists() {
        fs::remove_dir_all(&scratch)?;
    }
    match result {
        Ok(report) => Ok(report),
        Err(error) if is_runtime_transport_failure(&error.to_string()) => Ok(json!({
            "state": "failed",
            "probe": "transport",
            "error": error.to_string()
        })),
        Err(error) => Err(error),
    }
}

fn is_runtime_transport_failure(error: &str) -> bool {
    let normalized = error.to_ascii_lowercase();
    [
        "failed to start plugin",
        "plugin timed out",
        "plugin output channel closed",
        "plugin returned empty response",
        "plugin exited with status",
        "invalid json",
        "plugin input",
        "plugin capability not found",
        "plugin not found or unavailable",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
}

pub(crate) fn confirm(plugin_id: &str, version: &str) -> Result<PluginDraft, Box<dyn Error>> {
    let _candidate = crate::app::extension_lifecycle::candidate_lock("plugin", plugin_id)?;
    let mut draft = read(plugin_id, version)?;
    ensure_candidate_unchanged(&draft)?;
    if draft.tested_at.is_none() {
        return Err("请先完成插件候选包测试".into());
    }
    draft.confirmed_at = Some(now_stamp());
    draft.updated_at = now_stamp();
    persist(&draft)?;
    Ok(draft)
}

/// Activate a tested plugin candidate as the current development build.
///
/// This is deliberately separate from `confirm`: candidate review and runtime
/// activation are different lifecycles. The candidate is copied to a
/// SHA-addressed slot, the explicit development registry entry is switched, and
/// only then is the activation ledger committed.
pub(crate) fn activate(
    plugin_id: &str,
    version: &str,
) -> Result<PluginActivationResult, Box<dyn Error>> {
    activate_pinned_draft(read(plugin_id, version)?)
}

pub(crate) fn activate_draft(draft: PluginDraft) -> Result<PluginActivationResult, Box<dyn Error>> {
    let versions_root = development_versions_root();
    let registry_path = activation_registry_path();
    let store = ActivationStore::new(activation_store_path());
    let mut result = activate_draft_with_paths(draft, &versions_root, &registry_path, &store)?;
    result.draft.updated_at = now_stamp();
    persist(&result.draft)?;
    Ok(result)
}

/// Use archive bytes for capability activation, never trust a writable test directory.
pub(crate) fn activate_pinned_draft(
    mut draft: PluginDraft,
) -> Result<PluginActivationResult, Box<dyn Error>> {
    let _operation_lock = crate::app::extension_lifecycle::operation_lock(
        ActivationKind::Plugin,
        &draft.manifest.id,
    )?;
    ensure_candidate_unchanged(&draft)?;
    let source = draft
        .candidate_path
        .parent()
        .ok_or("plugin candidate storage is unavailable")?
        .join(format!(
            ".activate-source-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
    let result = (|| {
        extract_and_validate(&draft.candidate_path, &source, &draft.manifest)?;
        ensure_candidate_unchanged(&draft)?;
        draft.development_path = Some(source.clone());
        activate_draft(draft)
    })();
    let _ = fs::remove_dir_all(source);
    result
}

pub(crate) fn rollback(
    plugin_id: &str,
    workspace_root: &Path,
) -> Result<crate::app::extension_activation::ActivationRollbackResult, Box<dyn Error>> {
    let _operation_lock =
        crate::app::extension_lifecycle::operation_lock(ActivationKind::Plugin, plugin_id)?;
    let store = ActivationStore::new(activation_store_path());
    let target = resolve_activation_target(
        &crate::store::paths::profile_name(),
        workspace_root,
        &[],
        None,
    )?;
    let active = store
        .active_for(&target, ActivationKind::Plugin, plugin_id)?
        .filter(|receipt| receipt.status == ActivationStatus::Active)
        .ok_or("插件没有可回滚的开发激活记录")?;
    crate::app::extension_activation::ensure_receipt_workspace(&active, workspace_root)?;
    let previous_sha = active
        .previous_sha256
        .clone()
        .ok_or("插件没有可回滚的上一开发版")?;
    let slot = development_versions_root()
        .join(plugin_id)
        .join(&previous_sha);
    let manifest = parse_plugin_manifest(&fs::read_to_string(slot.join("plugin.json"))?)?;
    verify_plugin_checksums(&slot)?;
    let registry_path = activation_registry_path();
    let mut registry_snapshot = DevelopmentRegistrySnapshot::capture_at(plugin_id, &registry_path)?;
    let timestamp = now_stamp();
    let receipt = ActivationReceipt {
        schema_version: crate::app::extension_activation::EXTENSION_ACTIVATION_SCHEMA_VERSION
            .to_string(),
        kind: ActivationKind::Plugin,
        extension_id: plugin_id.to_string(),
        version: manifest.version,
        candidate_sha256: previous_sha,
        project_id: active.project_id.clone(),
        workspace_key: active.workspace_key.clone(),
        target: active.target.clone(),
        status: ActivationStatus::Active,
        previous_sha256: Some(active.candidate_sha256.clone()),
        surfaces: vec![
            ActivationSurface::visible("runtime"),
            ActivationSurface::visible("mcp"),
        ],
        activated_at: timestamp.clone(),
        updated_at: timestamp,
    };
    let mut transaction = store.stage(&receipt)?;
    if let Err(error) =
        crate::capability::plugin::activate_development_plugin_at(&slot, &registry_path)
    {
        let _ = store.rollback(&mut transaction);
        let _ = registry_snapshot.restore();
        return Err(error);
    }
    if let Err(error) = store.commit(&mut transaction) {
        let _ = store.rollback(&mut transaction);
        let _ = registry_snapshot.restore();
        return Err(error);
    }
    registry_snapshot.disarm();
    Ok(crate::app::extension_activation::ActivationRollbackResult {
        activation: receipt,
    })
}

fn activate_draft_with_paths(
    mut draft: PluginDraft,
    versions_root: &Path,
    registry_path: &Path,
    activation_store: &ActivationStore,
) -> Result<PluginActivationResult, Box<dyn Error>> {
    ensure_candidate_unchanged(&draft)?;
    if draft.tested_at.is_none() {
        return Err("请先完成插件候选包测试".into());
    }
    if draft.confirmed_at.is_none() {
        return Err("插件 Candidate 尚未确认".into());
    }
    let source = draft
        .development_path
        .as_deref()
        .filter(|path| path.is_dir())
        .ok_or("插件候选没有可启动的开发目录")?;
    verify_plugin_checksums(source)?;
    validate_manifest_contributions(source, &draft.manifest)?;
    crate::help::validate_plugin_help(source, &draft.manifest)?;
    validate_development_entry(source, &draft.manifest)?;

    let slot = versions_root
        .join(&draft.manifest.id)
        .join(&draft.candidate_sha256);
    let slot_existed = slot.exists();
    let staging = versions_root
        .join(&draft.manifest.id)
        .join(format!(".staging-{}", now_stamp()));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    let stage_result = (|| -> Result<(), Box<dyn Error>> {
        copy_directory(source, &staging)?;
        verify_plugin_checksums(&staging)?;
        validate_manifest_contributions(&staging, &draft.manifest)?;
        crate::help::validate_plugin_help(&staging, &draft.manifest)?;
        validate_development_entry(&staging, &draft.manifest)?;
        if slot_existed {
            verify_plugin_checksums(&slot)?;
            if fs::read(slot.join("checksums.sha256"))?
                != fs::read(staging.join("checksums.sha256"))?
            {
                return Err("插件 SHA 开发槽内容与候选不一致".into());
            }
            // Keep an already active executable intact, including while a call owns it.
            fs::remove_dir_all(&staging)?;
        } else {
            if let Some(parent) = slot.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(&staging, &slot)?;
        }
        Ok(())
    })();
    if let Err(error) = stage_result {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    let workspace = draft
        .workspace_path
        .as_deref()
        .or_else(|| source.parent())
        .ok_or("插件候选缺少工作区")?;
    let workspace_key = crate::extension_projects::workspace_key_of(workspace);
    let target =
        resolve_activation_target(&crate::store::paths::profile_name(), workspace, &[], None)?;
    let previous = activation_store
        .active_for(&target, ActivationKind::Plugin, &draft.manifest.id)?
        .filter(|receipt| receipt.status == ActivationStatus::Active);
    let now = now_stamp();
    let receipt = ActivationReceipt {
        schema_version: crate::app::extension_activation::EXTENSION_ACTIVATION_SCHEMA_VERSION
            .to_string(),
        kind: ActivationKind::Plugin,
        extension_id: draft.manifest.id.clone(),
        version: draft.manifest.version.clone(),
        candidate_sha256: draft.candidate_sha256.clone(),
        project_id: format!("plugin:{}@{}", draft.manifest.id, workspace_key),
        workspace_key,
        target,
        status: ActivationStatus::Active,
        previous_sha256: previous.and_then(|item| {
            if item.candidate_sha256 == draft.candidate_sha256 {
                item.previous_sha256
            } else {
                Some(item.candidate_sha256)
            }
        }),
        surfaces: vec![
            ActivationSurface::visible("runtime"),
            ActivationSurface::visible("mcp"),
        ],
        activated_at: now.clone(),
        updated_at: now,
    };
    let mut transaction = activation_store.stage(&receipt)?;
    let mut registry_snapshot =
        DevelopmentRegistrySnapshot::capture_at(&draft.manifest.id, registry_path)?;
    let activation_result =
        crate::capability::plugin::activate_development_plugin_at(&slot, registry_path);
    if let Err(error) = activation_result {
        let rollback = activation_store.rollback(&mut transaction);
        let restore = registry_snapshot.restore();
        if !slot_existed {
            let _ = fs::remove_dir_all(&slot);
        }
        return match (rollback, restore) {
            (Ok(()), Ok(())) => Err(error),
            (rollback, restore) => Err(format!(
                "插件激活失败且回滚不完整: {error}; ledger={rollback:?}; registry={restore:?}"
            )
            .into()),
        };
    }
    if let Err(error) = activation_store.commit(&mut transaction) {
        let rollback = activation_store.rollback(&mut transaction);
        let restore = registry_snapshot.restore();
        if !slot_existed {
            let _ = fs::remove_dir_all(&slot);
        }
        return match (rollback, restore) {
            (Ok(()), Ok(())) => Err(error),
            (rollback, restore) => Err(format!(
                "插件激活台账提交失败且回滚不完整: {error}; ledger={rollback:?}; registry={restore:?}"
            )
            .into()),
        };
    }
    registry_snapshot.disarm();
    draft.development_path = Some(slot);
    draft.updated_at = now_stamp();
    // 历史激活槽位没有别的回收路径会一直堆：激活成功后顺手清掉同一插件的旧槽位。
    // 尽力而为，失败不影响激活结果；台账引用的槽位由 prune 内部保护。
    let _ = crate::app::storage::prune_development_versions(
        &draft.manifest.id,
        crate::app::storage::DEVELOPMENT_VERSION_KEEP_DEFAULT,
    );
    Ok(PluginActivationResult {
        draft,
        activation: receipt,
    })
}

pub(crate) fn submit(
    options: &Options,
    agent_id: &str,
    plugin_id: &str,
    version: &str,
) -> Result<PluginDraft, Box<dyn Error>> {
    submit_with_scope(options, agent_id, plugin_id, version, None)
}

pub(crate) fn submit_with_scope(
    options: &Options,
    agent_id: &str,
    plugin_id: &str,
    version: &str,
    scope: Option<&crate::api::distribution::WorkbenchSubmissionScope>,
) -> Result<PluginDraft, Box<dyn Error>> {
    let mut draft = read(plugin_id, version)?;
    ensure_ready_to_submit(&draft)?;
    // 分发目标门禁：只有把工件交给组织工作台的项目才允许提审。
    crate::extension_projects::ensure_distribution_target(
        crate::extension_projects::ExtensionProjectKind::Plugin,
        plugin_id,
        crate::extension_contracts::DistributionTarget::Workbench,
    )?;
    if agent_id.trim().is_empty() {
        return Err("HiMind 账号尚未授权".into());
    }
    let access = crate::api::oauth::platform_access_token(
        options,
        crate::api::oauth::CREATIVE_SUBMIT_SCOPE,
    )?;
    let mut report = draft.test_report.clone().unwrap_or_else(|| json!({}));
    report["candidate_sha256"] = json!(draft.candidate_sha256);
    report["agent_version"] = json!(VERSION);
    report["tested_at"] = json!(draft.tested_at);
    report["built_at"] = json!(draft.updated_at);
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()?;
    let source = crate::extension_projects::submission_source(
        crate::extension_projects::ExtensionProjectKind::Plugin,
        plugin_id,
    )?;
    let submitted = crate::api::distribution::submit_plugin(
        &client,
        &options.api_base(),
        agent_id,
        &access.token,
        &draft.candidate_path,
        &report,
        draft.revision_of.as_deref(),
        &source,
        scope,
    )?;
    draft.dashboard_submission_id = submitted
        .get("id")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    draft.submitted_at = Some(now_stamp());
    draft.updated_at = now_stamp();
    persist(&draft)?;
    Ok(draft)
}

fn ensure_ready_to_submit(draft: &PluginDraft) -> Result<(), Box<dyn Error>> {
    ensure_candidate_unchanged(draft)?;
    if draft.tested_at.is_none() {
        return Err("插件候选包尚未完成测试".into());
    }
    if draft.confirmed_at.is_none() {
        return Err("插件 Candidate 尚未确认".into());
    }
    Ok(())
}

fn read_archive_manifest(path: &Path) -> Result<PluginManifest, Box<dyn Error>> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    let mut entry = archive.by_name("plugin.json")?;
    let mut content = String::new();
    std::io::Read::read_to_string(&mut entry, &mut content)?;
    Ok(parse_plugin_manifest(&content)?)
}

fn extract_and_validate(
    path: &Path,
    root: &Path,
    manifest: &PluginManifest,
) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(root)?;
    let mut archive = ZipArchive::new(File::open(path)?)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let relative = entry
            .enclosed_name()
            .ok_or("插件 ZIP 包含非法路径")?
            .to_path_buf();
        let output = root.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(output)?;
            continue;
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        std::io::copy(&mut entry, &mut File::create(output)?)?;
    }
    verify_plugin_checksums(root)?;
    let parsed = parse_plugin_manifest(&fs::read_to_string(root.join("plugin.json"))?)?;
    if parsed.id != manifest.id || parsed.version != manifest.version {
        return Err("插件候选包 Manifest 在测试期间发生变化".into());
    }
    validate_manifest_contributions(root, &parsed)?;
    crate::help::validate_plugin_help(root, &parsed)?;
    validate_development_entry(root, &parsed)?;
    Ok(())
}

fn validate_identity(manifest: &PluginManifest) -> Result<(), Box<dyn Error>> {
    validate_identifier(&manifest.id)?;
    validate_version(&manifest.version)?;
    if manifest.name.trim().is_empty() {
        return Err("插件中文名称不能为空".into());
    }
    if manifest.release_notes.trim().is_empty() {
        return Err("请在 plugin.json 中填写本版本更新说明 release_notes".into());
    }
    for dependency in &manifest.plugin_dependencies {
        validate_identifier(&dependency.plugin_id)?;
        if dependency.plugin_id == manifest.id {
            return Err("插件不能依赖自身".into());
        }
        if !dependency.min_version.trim().is_empty() {
            validate_version(&dependency.min_version)?;
        }
    }
    Ok(())
}

fn validate_identifier(value: &str) -> Result<(), Box<dyn Error>> {
    if value.trim().is_empty()
        || value.split('.').any(|segment| {
            segment.is_empty()
                || !segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    {
        return Err(format!("插件 ID 无效: {value}").into());
    }
    Ok(())
}

fn validate_version(value: &str) -> Result<(), Box<dyn Error>> {
    let parts = value.split('.').collect::<Vec<_>>();
    if parts.len() != 3 || parts.iter().any(|part| part.parse::<u64>().is_err()) {
        return Err(format!("插件版本无效: {value}").into());
    }
    Ok(())
}

fn ensure_candidate_unchanged(draft: &PluginDraft) -> Result<(), Box<dyn Error>> {
    if sha256_file(&draft.candidate_path)? != draft.candidate_sha256 {
        return Err("插件候选包已变化，请重新保存并测试".into());
    }
    Ok(())
}

fn persist(draft: &PluginDraft) -> Result<(), Box<dyn Error>> {
    let root = draft_version_root(&draft.manifest.id, &draft.manifest.version);
    fs::create_dir_all(&root)?;
    fs::write(root.join("draft.json"), serde_json::to_vec_pretty(draft)?)?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, Box<dyn Error>> {
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}

fn drafts_root() -> PathBuf {
    if let Some(root) = env::var_os("HIMIND_PLUGIN_DRAFTS_DIR") {
        return PathBuf::from(root);
    }
    crate::store::paths::agent_home().join("plugin-drafts")
}

pub(crate) fn development_versions_root() -> PathBuf {
    if let Some(root) = env::var_os("HIMIND_PLUGIN_DEVELOPMENT_VERSIONS_DIR") {
        return PathBuf::from(root);
    }
    crate::store::paths::agent_home().join("plugin-development-versions")
}

/// 存储清理必须保留的槽位：当前开发注册表指向的目录，加上激活台账里登记的
/// `candidate_sha256` / `previous_sha256`。其余 SHA 槽位删掉不影响回滚。
pub(crate) fn protected_development_slots() -> Vec<PathBuf> {
    let mut slots: Vec<PathBuf> = crate::capability::plugin::development_plugin_entries()
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    let root = development_versions_root();
    let Ok(content) = fs::read_to_string(activation_store_path()) else {
        return slots;
    };
    let Ok(value) = serde_json::from_str::<Value>(&content) else {
        return slots;
    };
    let Some(activations) = value.get("activations").and_then(Value::as_object) else {
        return slots;
    };
    for receipt in activations.values() {
        let Some(plugin_id) = receipt.get("extension_id").and_then(Value::as_str) else {
            continue;
        };
        for key in ["candidate_sha256", "previous_sha256"] {
            if let Some(sha) = receipt.get(key).and_then(Value::as_str) {
                slots.push(root.join(plugin_id).join(sha));
            }
        }
    }
    slots
}

fn activation_registry_path() -> PathBuf {
    if let Some(path) = env::var_os("HIMIND_PLUGIN_DEVELOPMENT_REGISTRY") {
        return PathBuf::from(path);
    }
    crate::store::paths::agent_home().join("plugin-development.json")
}

fn activation_store_path() -> PathBuf {
    if let Some(path) = env::var_os("HIMIND_EXTENSION_ACTIVATION_STORE") {
        return PathBuf::from(path);
    }
    crate::store::paths::agent_home()
        .join("data")
        .join("extension-activations.json")
}

fn draft_version_root(plugin_id: &str, version: &str) -> PathBuf {
    drafts_root().join(plugin_id).join(version)
}

fn now_stamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::paths::test_env_lock;
    use std::io::Write;
    use zip::write::FileOptions;

    #[test]
    fn rejects_invalid_plugin_identity_and_version() {
        assert!(validate_identifier("../plugin").is_err());
        assert!(validate_identifier("com.himind.valid-plugin").is_ok());
        assert!(validate_version("1.2.3").is_ok());
        assert!(validate_version("1.2").is_err());
    }

    #[test]
    fn activation_writes_sha_slot_explicit_registry_and_ledger() {
        let _guard = test_env_lock();
        let root = env::temp_dir().join(format!("himind-plugin-activation-test-{}", now_stamp()));
        let previous_home = env::var_os("HIMIND_AGENT_HOME");
        let home = root.join("home");
        env::set_var("HIMIND_AGENT_HOME", &home);
        let distribution_state = home.join("data/distribution-state.json");
        fs::create_dir_all(distribution_state.parent().unwrap()).unwrap();
        fs::write(&distribution_state, b"{\"sentinel\":true}").unwrap();
        let package = root.join("package");
        fs::create_dir_all(package.join("bin")).unwrap();
        let manifest_text = r#"{"id":"com.himind.activation-test","name":"激活测试插件","author":"测试用户","description":"验证开发版激活","release_notes":"验证激活链路。","version":"1.0.0","entry":"bin/plugin.exe","runtime":"process-jsonrpc-stdio","storage":"managed-v1","min_agent_version":"0.3.0","governance":"optional","capabilities":[],"permissions":[],"contributes":{"commands":[],"views":[]}}"#;
        fs::write(package.join("plugin.json"), manifest_text).unwrap();
        fs::write(package.join("bin/plugin.exe"), "test-binary").unwrap();
        write_checksums(&package).unwrap();
        let candidate = root.join("candidate.hmpkg");
        fs::write(&candidate, "candidate-archive").unwrap();
        let manifest = parse_plugin_manifest(manifest_text).unwrap();
        let draft = PluginDraft {
            candidate_sha256: sha256_file(&candidate).unwrap(),
            candidate_path: candidate,
            manifest,
            development_path: Some(package),
            workspace_path: Some(root.clone()),
            source: "workspace".to_string(),
            revision_of: None,
            parent_submission_id: None,
            tested_at: Some(now_stamp()),
            confirmed_at: Some(now_stamp()),
            submitted_at: None,
            dashboard_submission_id: None,
            test_report: Some(json!({"state":"passed"})),
            updated_at: now_stamp(),
        };
        let store = ActivationStore::new(root.join("activations.json"));
        let result = activate_draft_with_paths(
            draft,
            &root.join("development-versions"),
            &root.join("plugin-development.json"),
            &store,
        )
        .unwrap();
        assert_eq!(result.activation.status, ActivationStatus::Active);
        assert!(result.draft.submitted_at.is_none());
        assert!(result.draft.dashboard_submission_id.is_none());
        assert_eq!(
            fs::read(&distribution_state).unwrap(),
            b"{\"sentinel\":true}"
        );
        assert!(result.draft.development_path.as_ref().unwrap().is_dir());
        let registry: Value =
            serde_json::from_slice(&fs::read(root.join("plugin-development.json")).unwrap())
                .unwrap();
        assert_eq!(registry[0]["explicit_active"], true);
        assert_eq!(
            store
                .active_for(
                    &result.activation.target,
                    ActivationKind::Plugin,
                    "com.himind.activation-test"
                )
                .unwrap()
                .unwrap()
                .candidate_sha256,
            result.activation.candidate_sha256
        );
        match previous_home {
            Some(value) => env::set_var("HIMIND_AGENT_HOME", value),
            None => env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn saves_tests_and_confirms_complete_plugin_candidate() {
        let _guard = test_env_lock();
        let root = env::temp_dir().join(format!("himind-plugin-authoring-test-{}", now_stamp()));
        let drafts = root.join("drafts");
        let development_registry = root.join("plugin-development.json");
        fs::create_dir_all(&root).unwrap();
        env::set_var("HIMIND_PLUGIN_DRAFTS_DIR", &drafts);
        env::set_var("HIMIND_PLUGIN_DEVELOPMENT_REGISTRY", &development_registry);
        let active_registry = serde_json::to_vec_pretty(&json!([{
            "id": "com.himind.authoring-test",
            "path": root.join("previous-active-build"),
            "explicit_active": true
        }]))
        .unwrap();
        fs::write(&development_registry, &active_registry).unwrap();
        let package = root.join("candidate.hmpkg");
        let manifest = r#"{"id":"com.himind.authoring-test","name":"候选测试插件","author":"测试用户","description":"测试插件候选链路","release_notes":"新增候选包保存、测试与修订验证。","version":"1.0.0","entry":"plugin.exe","runtime":"process-jsonrpc-stdio","storage":"managed-v1","min_agent_version":"0.3.0","governance":"optional","capabilities":[],"permissions":[],"contributes":{"commands":[],"views":[]}}"#
            .as_bytes();
        let entry = b"test-binary";
        let checksums = format!(
            "{:x}  plugin.exe\n{:x}  plugin.json\n",
            Sha256::digest(entry),
            Sha256::digest(manifest)
        );
        let file = File::create(&package).unwrap();
        let mut archive = zip::ZipWriter::new(file);
        let options = FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, content) in [
            ("plugin.exe", entry.as_slice()),
            ("plugin.json", manifest),
            ("checksums.sha256", checksums.as_bytes()),
        ] {
            archive.start_file(name, options).unwrap();
            archive.write_all(content).unwrap();
        }
        archive.finish().unwrap();

        let saved = save(PluginDraftInput {
            package_path: package,
            revision_of_version: None,
            parent_submission_id: None,
        })
        .unwrap();
        assert!(saved.candidate_path.exists());
        assert!(saved
            .development_path
            .as_ref()
            .is_some_and(|path| path.exists()));
        assert_eq!(fs::read(&development_registry).unwrap(), active_registry);
        assert!(ensure_ready_to_submit(&saved).is_err());
        let tested = test(&saved.manifest.id, &saved.manifest.version).unwrap();
        assert!(tested.tested_at.is_some());
        assert_eq!(fs::read(&development_registry).unwrap(), active_registry);
        assert!(ensure_ready_to_submit(&tested).is_err());
        let confirmed = confirm(&saved.manifest.id, &saved.manifest.version).unwrap();
        assert!(confirmed.confirmed_at.is_some());
        assert!(ensure_ready_to_submit(&confirmed).is_ok());
        let revision = create_revision(&saved.manifest.id, &saved.manifest.version).unwrap();
        assert_eq!(revision.manifest.version, "1.0.1");
        assert_eq!(revision.revision_of.as_deref(), Some("1.0.0"));
        assert!(revision.tested_at.is_none());
        assert_eq!(fs::read(&development_registry).unwrap(), active_registry);
        extract_and_validate(
            &revision.candidate_path,
            &root.join("revision-check"),
            &revision.manifest,
        )
        .unwrap();

        env::remove_var("HIMIND_PLUGIN_DRAFTS_DIR");
        env::remove_var("HIMIND_PLUGIN_DEVELOPMENT_REGISTRY");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rollback_restores_previous_sha_and_development_registry() {
        let _guard = test_env_lock();
        let root = env::temp_dir().join(format!("himind-plugin-rollback-test-{}", now_stamp()));
        let drafts = root.join("drafts");
        let versions = root.join("development-versions");
        let registry = root.join("plugin-development.json");
        let activation_store = root.join("activations.json");
        env::set_var("HIMIND_PLUGIN_DRAFTS_DIR", &drafts);
        env::set_var("HIMIND_PLUGIN_DEVELOPMENT_VERSIONS_DIR", &versions);
        env::set_var("HIMIND_PLUGIN_DEVELOPMENT_REGISTRY", &registry);
        env::set_var("HIMIND_EXTENSION_ACTIVATION_STORE", &activation_store);

        let manifest_text = r#"{"id":"com.himind.rollback-test","name":"回滚测试插件","author":"测试用户","description":"验证开发版回滚","release_notes":"验证回滚。","version":"1.0.0","entry":"plugin.exe","runtime":"process-jsonrpc-stdio","storage":"managed-v1","min_agent_version":"0.3.0","governance":"optional","capabilities":[],"permissions":[],"contributes":{"commands":[],"views":[]}}"#;
        let manifest = parse_plugin_manifest(manifest_text).unwrap();
        let store = ActivationStore::new(&activation_store);
        let mut shas = Vec::new();
        for marker in ["first-build", "second-build"] {
            let package = root.join(marker).join("package");
            fs::create_dir_all(&package).unwrap();
            fs::write(package.join("plugin.json"), manifest_text).unwrap();
            fs::write(package.join("plugin.exe"), marker).unwrap();
            write_checksums(&package).unwrap();
            let candidate = root.join(format!("{marker}.hmpkg"));
            fs::write(&candidate, marker).unwrap();
            let sha = sha256_file(&candidate).unwrap();
            shas.push(sha.clone());
            let draft = PluginDraft {
                candidate_sha256: sha,
                candidate_path: candidate,
                manifest: manifest.clone(),
                development_path: Some(package),
                workspace_path: Some(root.clone()),
                source: "workspace".to_string(),
                revision_of: None,
                parent_submission_id: None,
                tested_at: Some(now_stamp()),
                confirmed_at: Some(now_stamp()),
                submitted_at: None,
                dashboard_submission_id: None,
                test_report: Some(json!({"state":"passed"})),
                updated_at: now_stamp(),
            };
            activate_draft_with_paths(draft, &versions, &registry, &store).unwrap();
        }

        let target =
            resolve_activation_target(&crate::store::paths::profile_name(), &root, &[], None)
                .unwrap();
        assert_eq!(
            store
                .active_for(&target, ActivationKind::Plugin, &manifest.id)
                .unwrap()
                .unwrap()
                .candidate_sha256,
            shas[1]
        );

        let rolled_back = rollback(&manifest.id, &root).unwrap();
        assert_eq!(rolled_back.activation.candidate_sha256, shas[0]);
        assert!(versions.join(&manifest.id).join(&shas[0]).is_dir());
        let registry_value: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let active_path = PathBuf::from(registry_value[0]["path"].as_str().unwrap());
        assert_eq!(
            active_path.canonicalize().unwrap(),
            versions
                .join(&manifest.id)
                .join(&shas[0])
                .canonicalize()
                .unwrap()
        );

        for key in [
            "HIMIND_PLUGIN_DRAFTS_DIR",
            "HIMIND_PLUGIN_DEVELOPMENT_VERSIONS_DIR",
            "HIMIND_PLUGIN_DEVELOPMENT_REGISTRY",
            "HIMIND_EXTENSION_ACTIVATION_STORE",
        ] {
            env::remove_var(key);
        }
        let _ = fs::remove_dir_all(root);
    }
}
