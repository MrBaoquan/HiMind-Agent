//! 扩展分发编排。
//!
//! 把「目标约束 → 制品解析 → 各落点投递 → 台账记账」收在一处：UI、CLI、MCP
//! 三条入口调用同一实现，避免各自拼装发布顺序。固定顺序是先 GitHub 后工作台，
//! 工作台提审带入 GitHub 的 tag 与摘要作为溯源；任一步失败进入部分完成状态。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::io::Read;
use std::path::PathBuf;

use crate::app::distribution_state::{
    self, DistributionStateEntry, STATUS_CATALOG_PENDING, STATUS_FAILED, STATUS_PENDING,
    STATUS_PUBLISHED, STATUS_RELEASE_PRESENT, STATUS_SUBMITTED,
};
use crate::app::extension_signing;
use crate::app::github_publisher::{self, GithubArtifact, GithubPublishPlan};
use crate::extension_contracts::DistributionTarget;
use crate::extension_projects::{self, ExtensionProjectKind};

/// 一次发布要用到的制品事实。所有字段都来自已确认候选，不做二次推断。
#[derive(Debug, Clone)]
pub(crate) struct DistributionAsset {
    pub kind: String,
    pub id: String,
    pub version: String,
    pub name: String,
    pub release_notes: String,
    pub min_agent_version: String,
    pub package_path: PathBuf,
    /// Workflow locks are separate immutable Release assets and catalog facts.
    pub workflow_lock: Option<DistributionSidecar>,
    pub catalog_entry: Option<Value>,
    /// Optional package icon copied to the verified icon cache and published as a Release sidecar.
    pub icon: Option<DistributionIcon>,
    pub sha256: String,
    pub size_bytes: u64,
    /// 依赖的精确 pin：`version` + `sha256` + 来源定位。
    pub dependencies: Value,
    /// 依赖锁定情况摘要，用于报告与 UI 说明「几项已 pin、几项没有」。
    pub dependency_summary: Value,
    /// 必需依赖无法解析时的阻断原因；非空时不允许发布到 GitHub。
    pub dependency_blocker: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct DistributionSidecar {
    pub name: String,
    pub path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct DistributionIcon {
    path: PathBuf,
    file_name: String,
    sha256: String,
    content_type: String,
    size_bytes: u64,
}

/// 声明层依赖：来自 Plugin/Skill 的 `plugin_dependencies` 或 Workflow 的依赖锁。
#[derive(Debug, Clone)]
struct DeclaredDependency {
    kind: String,
    id: String,
    required: bool,
    /// 声明的最低版本；Workflow 锁里是精确版本。
    min_version: String,
    /// 声明层已有的摘要（Workflow 锁会带）。
    sha256: String,
}

/// 依赖 pin 结果。`blocker` 非空时不允许发布到 GitHub——清单里没有任何可解析的
/// 定位信息，消费侧无法据此取到依赖。
#[derive(Debug, Clone, Default)]
struct PinnedDependencies {
    items: Vec<Value>,
    pinned: usize,
    unpinned: Vec<String>,
    blocker: Option<String>,
}

/// 把声明层依赖解析成精确 pin。
///
/// 优先级：已安装台账（`extension.lock`，含版本、摘要与来源）→ 声明层自带的摘要
/// （Workflow 锁）→ 只有最低版本（标记 `pinned: false`）。必需依赖连版本都无法
/// 确定时视为不可解析，直接阻断发布。
fn pin_dependencies(declared: &[DeclaredDependency]) -> PinnedDependencies {
    let mut result = PinnedDependencies::default();
    let mut unresolved = Vec::new();
    for dependency in declared {
        let lock = crate::app::extension_lock::read(&dependency.kind, &dependency.id)
            .ok()
            .flatten();
        let (version, sha256, source_kind, repository, reference, artifact_url, source_id) =
            match lock {
                Some(entry) => (
                    if entry.version.trim().is_empty() {
                        dependency.min_version.clone()
                    } else {
                        entry.version.clone()
                    },
                    entry.sha256.clone(),
                    entry.source.clone(),
                    entry.repository.clone(),
                    entry.reference.clone(),
                    entry.artifact_url.clone(),
                    entry.source_id.clone(),
                ),
                None => (
                    dependency.min_version.clone(),
                    dependency.sha256.clone(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                ),
            };
        let pinned = !version.trim().is_empty()
            && (!sha256.trim().is_empty() || !repository.trim().is_empty());
        if pinned {
            result.pinned += 1;
        } else {
            result.unpinned.push(dependency.id.clone());
        }
        if dependency.required && !pinned && version.trim().is_empty() {
            unresolved.push(dependency.id.clone());
        }
        result.items.push(json!({
            "kind": dependency.kind,
            "id": dependency.id,
            "required": dependency.required,
            "min_version": dependency.min_version,
            "version": version,
            "sha256": sha256,
            "source": {
                "kind": source_kind,
                "id": source_id,
                "repository": repository,
                "reference": reference,
                "artifact_url": artifact_url,
            },
            "pinned": pinned,
        }));
    }
    if !unresolved.is_empty() {
        result.blocker = Some(format!(
            "必需依赖无法解析到可定位的版本，不能在 GitHub 分发清单里给出精确 pin：{}。请先安装这些依赖（或改用工作台分发）后重试。",
            unresolved.join(", ")
        ));
    }
    result
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct TargetOutcome {
    pub target: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// The preview is an identity check, independent of the local approval posture.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublicationExpectation {
    pub candidate_sha256: String,
    pub preview_revision: String,
}

fn publication_identity(
    source: &extension_projects::ExtensionSubmissionSource,
    targets: &[DistributionTarget],
    asset: &DistributionAsset,
) -> Result<Value, Box<dyn Error>> {
    let account = crate::store::github_credentials::status()?;
    Ok(json!({
        "kind":asset.kind,"id":asset.id,"version":asset.version,
        "candidate_sha256":asset.sha256,"size_bytes":asset.size_bytes,
        "targets":targets,"source":{
            "registered":source.project_registered,"workspace_available":source.workspace_available,
            "repository":source.source_repository,"branch":source.source_default_branch,
            "commit":source.source_commit,"subdirectory":source.source_subdirectory,
            "distribution_id":source.distribution_id,"channel":source.channel,"catalog_id":source.catalog_id
        },
        "signing":publication_signing_identity(targets),
        "account":{"login":account.login,"auth_kind":account.auth_kind,
            "installation_id":account.installation_id,"app_client_id":account.app_client_id,
            "repositories":account.repositories},
        "dependencies":asset.dependencies,
        "workflow_lock":asset.workflow_lock.as_ref().map(|lock| &lock.sha256),
        "icon":asset.icon.as_ref().map(|icon| &icon.sha256)
    }))
}

fn publication_signing_identity(targets: &[DistributionTarget]) -> Value {
    let mut status = extension_signing::status();
    if targets.contains(&DistributionTarget::Github) && status["configured"] == true {
        match extension_signing::configured_key().and_then(|key| {
            key.ok_or_else(|| "签名配置已变化".into())
                .and_then(|key| key.public_key_fingerprint())
        }) {
            Ok(fingerprint) => status["public_key_sha256"] = json!(fingerprint),
            Err(_) => status["error"] = json!("无法加载签名公钥，请检查本机签名配置"),
        }
    }
    status
}

fn publication_revision(identity: &Value) -> Result<String, Box<dyn Error>> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(identity)?)))
}

fn verify_publication_expectation(
    expected: &PublicationExpectation,
    identity: &Value,
) -> Result<(), Box<dyn Error>> {
    crate::extension_contracts::validate_sha256("candidate_sha256", &expected.candidate_sha256)?;
    crate::extension_contracts::validate_sha256("preview_revision", &expected.preview_revision)?;
    if identity["candidate_sha256"].as_str().is_none_or(|sha| !sha.eq_ignore_ascii_case(&expected.candidate_sha256))
        || !publication_revision(identity)?.eq_ignore_ascii_case(&expected.preview_revision)
    {
        return Err("DISTRIBUTION_PREVIEW_CHANGED: 候选、目标或签名身份已变化，请重新预览；未产生远端副作用".into());
    }
    Ok(())
}

/// 解析已确认候选制品。未测试、未确认或产物被改动过都会在这里被拦下。
pub(crate) fn resolve_asset(
    kind: ExtensionProjectKind,
    id: &str,
    version: &str,
) -> Result<DistributionAsset, Box<dyn Error>> {
    match kind {
        ExtensionProjectKind::Plugin => {
            let draft = crate::plugin_authoring::read(id, version)?;
            if draft.tested_at.is_none() {
                return Err("插件候选包尚未完成测试，无法发布".into());
            }
            if draft.confirmed_at.is_none() {
                return Err("插件候选版本尚未确认，无法发布".into());
            }
            let declared = draft
                .manifest
                .plugin_dependencies
                .iter()
                .map(|dependency| DeclaredDependency {
                    kind: "plugin".to_string(),
                    id: dependency.plugin_id.clone(),
                    required: dependency.required,
                    min_version: dependency.min_version.clone(),
                    sha256: String::new(),
                })
                .collect::<Vec<_>>();
            build_asset(
                "plugin",
                id,
                version,
                &draft.manifest.name,
                &draft.manifest.release_notes,
                &draft.manifest.min_agent_version,
                &draft.candidate_path,
                &draft.candidate_sha256,
                &draft.manifest.icon,
                pin_dependencies(&declared),
                None,
            )
        }
        ExtensionProjectKind::Skill => {
            let draft = crate::skill::authoring::read(id, version)?;
            if draft.tested_at.is_none() {
                return Err("Skill 候选包尚未完成测试，无法发布".into());
            }
            if draft.confirmed_at.is_none() {
                return Err("技能候选版本尚未确认，无法发布".into());
            }
            let declared = draft
                .manifest
                .plugin_dependencies
                .iter()
                .map(|dependency| DeclaredDependency {
                    kind: "plugin".to_string(),
                    id: dependency.plugin_id.clone(),
                    required: dependency.required,
                    min_version: dependency.min_version.clone().unwrap_or_default(),
                    sha256: String::new(),
                })
                .collect::<Vec<_>>();
            build_asset(
                "skill",
                id,
                version,
                &draft.manifest.name,
                &draft.manifest.release_notes,
                &draft.manifest.min_agent_version,
                &draft.candidate_path,
                &draft.candidate_sha256,
                &draft.manifest.icon,
                pin_dependencies(&declared),
                None,
            )
        }
        ExtensionProjectKind::Workflow => {
            let draft = crate::workflow::read_authoring_draft(id, version)?;
            if draft.state != crate::extension_contracts::ExtensionCandidateState::Confirmed {
                return Err("工作流候选版本尚未确认，无法发布".into());
            }
            let lock = draft.lock.as_ref().ok_or("Workflow 候选缺少依赖锁")?;
            let package = crate::workflow::load_from_directory(&draft.source_root)?;
            crate::workflow::validate_release_dependency_versions(&package, lock)?;
            crate::workflow::ensure_release_preflight_ready(&draft.test_report)?;
            // Workflow 锁里的依赖已经带精确版本与摘要，直接作为声明层输入。
            let declared = draft
                .lock
                .as_ref()
                .map(|lock| {
                    lock.dependencies
                        .iter()
                        .map(|dependency| DeclaredDependency {
                            kind: dependency.kind.as_str().to_string(),
                            id: dependency.id.clone(),
                            required: dependency.required,
                            min_version: dependency.version.clone(),
                            sha256: dependency.sha256.clone(),
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            build_asset(
                "workflow",
                id,
                version,
                &draft.manifest.name,
                &draft.manifest.release_notes,
                &draft.manifest.min_agent_version,
                &draft.candidate_path,
                &draft.candidate_sha256,
                &draft.manifest.icon,
                pin_dependencies(&declared),
                Some(
                    draft
                        .lock_path
                        .as_deref()
                        .ok_or("Workflow 候选缺少依赖锁路径")?,
                ),
            )
        }
        ExtensionProjectKind::Expert => {
            let draft = crate::expert::read_authoring_draft(id, version)?;
            if draft.tested_at.is_none() {
                return Err("专家候选包尚未完成测试，无法发布".into());
            }
            if draft.confirmed_at.is_none() {
                return Err("专家候选版本尚未确认，无法发布".into());
            }
            build_asset(
                "expert",
                id,
                version,
                &draft.definition.name,
                &draft.definition.release_notes,
                &draft.definition.min_agent_version,
                &draft.candidate_path,
                &draft.candidate_sha256,
                &draft.definition.icon,
                PinnedDependencies::default(),
                None,
            )
        }
        // 项目规则的收敛动作是发布到本机规则库，仓库与工作台分发都还没有对应端点。
        // 这里显式报错，避免落到默认分支后把规则当成插件发出去。
        ExtensionProjectKind::Instruction => {
            Err("项目规则请在「规则库」完成预检、确认和发布；仓库分发暂未接入".into())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_asset(
    kind: &str,
    id: &str,
    version: &str,
    name: &str,
    release_notes: &str,
    min_agent_version: &str,
    package_path: &std::path::Path,
    expected_sha256: &str,
    icon_path: &str,
    dependencies: PinnedDependencies,
    workflow_lock_path: Option<&std::path::Path>,
) -> Result<DistributionAsset, Box<dyn Error>> {
    if !package_path.is_file() {
        return Err(format!("候选制品不存在: {}", package_path.display()).into());
    }
    let bytes = std::fs::read(package_path)?;
    let sha256 = hex_sha256(&bytes);
    let manifest = read_packaged_manifest(package_path, kind)?;
    if manifest.get("id").and_then(Value::as_str) != Some(id.trim())
        || manifest.get("version").and_then(Value::as_str) != Some(version.trim())
    {
        return Err("候选包的清单身份与已确认候选不一致".into());
    }
    let workflow_lock = match workflow_lock_path {
        Some(path) => Some(read_workflow_lock(path, id, version, &sha256)?),
        None => None,
    };
    if kind == "workflow" && workflow_lock.is_none() {
        return Err("Workflow Candidate 缺少独立 extension-lock 资产".into());
    }
    let icon = build_distribution_icon(package_path, icon_path, id, version)?;
    // 产物被改动过就说明候选与测试过的内容不是同一份，必须重新构建。
    if !expected_sha256.trim().is_empty() && !sha256.eq_ignore_ascii_case(expected_sha256.trim()) {
        return Err("候选制品摘要与构建记录不一致，请重新构建后再发布".into());
    }
    let catalog_entry = match kind {
        "plugin" | "skill" | "workflow" => {
            let tag = crate::app::github_publisher::tag_name(kind, id, version)?;
            let asset_name = crate::app::github_publisher::asset_name(kind, id, version)?;
            Some(catalog_entry(
                kind,
                &manifest,
                id,
                version,
                &sha256,
                bytes.len() as u64,
                dependencies.items.as_slice(),
                workflow_lock.as_ref(),
                &tag,
                &asset_name,
            )?)
        }
        _ => None,
    };
    Ok(DistributionAsset {
        kind: kind.to_string(),
        id: id.trim().to_string(),
        version: version.trim().to_string(),
        name: name.trim().to_string(),
        release_notes: release_notes.trim().to_string(),
        min_agent_version: min_agent_version.trim().to_string(),
        package_path: package_path.to_path_buf(),
        workflow_lock,
        catalog_entry,
        icon,
        sha256,
        size_bytes: bytes.len() as u64,
        dependency_summary: json!({
            "total": dependencies.items.len(),
            "pinned": dependencies.pinned,
            "unpinned": dependencies.unpinned,
            "blocked": dependencies.blocker.is_some(),
        }),
        dependency_blocker: dependencies.blocker,
        dependencies: json!(dependencies.items),
    })
}

fn catalog_entry(
    kind: &str,
    manifest: &Value,
    id: &str,
    version: &str,
    sha256: &str,
    size_bytes: u64,
    dependencies: &[Value],
    workflow_lock: Option<&DistributionSidecar>,
    tag: &str,
    asset_name: &str,
) -> Result<Value, Box<dyn Error>> {
    let id_field = match kind {
        "plugin" => "plugin_id",
        "skill" => "skill_id",
        "workflow" => "workflow_id",
        _ => return Err(format!("不支持写入公开 Catalog 的扩展类型: {kind}").into()),
    };
    let capabilities = manifest
        .get("capabilities")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let capability_ids = capabilities
        .iter()
        .filter_map(|capability| capability.get("id").and_then(Value::as_str))
        .collect::<Vec<_>>();
    let mut entry = json!({
        "name": manifest.get("name").and_then(Value::as_str).unwrap_or_default(),
        "description": manifest.get("description").and_then(Value::as_str).unwrap_or_default(),
        "author_name": manifest.get("author").and_then(Value::as_str).unwrap_or_default(),
        "categories": manifest.get("categories").and_then(Value::as_array).cloned().unwrap_or_default(),
        "version": version,
        "release_notes": manifest.get("release_notes").and_then(Value::as_str).unwrap_or_default(),
        "published_at": "",
        "min_agent_version": manifest.get("min_agent_version").and_then(Value::as_str).unwrap_or_default(),
        "channel": "stable",
        "artifact_id": format!("github:{tag}:{asset_name}"),
        "file_name": asset_name,
        "file_size": size_bytes,
        "sha256": sha256,
        "signature": "",
        "signature_key_id": "",
        "signature_algorithm": "",
        "artifact_sha256": sha256,
        "release_tag": tag,
        "download_url": "",
        "source": "github",
        "assignment": "optional",
        "management": "user_managed",
        "install_mode": "prompt",
        "organization_reason": "",
        "managed": false,
        "allow_disable": true,
        "allow_uninstall": true,
        "capability_ids": capability_ids,
        "plugin_dependencies": manifest.get("plugin_dependencies").and_then(Value::as_array).cloned().unwrap_or_default(),
        "dependencies": dependencies,
        "source_commit": "",
        "source_tree": "",
    });
    entry[id_field] = json!(id);
    if kind == "plugin" {
        entry["review_status"] = json!("published");
        entry["governance"] = json!(manifest
            .get("governance")
            .and_then(Value::as_str)
            .unwrap_or("optional"));
        entry["permissions"] = manifest
            .get("permissions")
            .cloned()
            .unwrap_or_else(|| json!([]));
        entry["view_count"] = json!(manifest
            .get("views")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0));
    } else if kind == "skill" {
        entry["supported_clients"] = json!(manifest
            .get("supported_clients")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default());
        entry["risk_summary"] = json!(manifest
            .get("risk_summary")
            .and_then(Value::as_str)
            .unwrap_or("read_only"));
    } else {
        let lock = workflow_lock.ok_or("Workflow catalog entry requires extension-lock")?;
        entry["extension_lock"] = serde_json::from_slice(&std::fs::read(&lock.path)?)?;
    }
    Ok(entry)
}

fn read_packaged_manifest(
    package_path: &std::path::Path,
    kind: &str,
) -> Result<Value, Box<dyn Error>> {
    let file_name = match kind {
        "plugin" => "plugin.json",
        "skill" => "skill.json",
        "workflow" => "workflow.json",
        "expert" => "expert.json",
        _ => return Err(format!("不支持从包读取清单的扩展类型: {kind}").into()),
    };
    let file = std::fs::File::open(package_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut manifest_index = None;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name();
        if name == file_name || name.ends_with(&format!("/{file_name}")) {
            if manifest_index.replace(index).is_some() {
                return Err(format!("候选包不能包含多个 {file_name}").into());
            }
        }
    }
    let Some(manifest_index) = manifest_index else {
        return Err(format!("候选包必须且只能包含一个 {file_name}").into());
    };
    let mut entry = archive.by_index(manifest_index)?;
    let mut bytes = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
    entry.read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn read_workflow_lock(
    path: &std::path::Path,
    id: &str,
    version: &str,
    candidate_sha256: &str,
) -> Result<DistributionSidecar, Box<dyn Error>> {
    let bytes = std::fs::read(path)?;
    let lock: crate::extension_contracts::ExtensionLock = serde_json::from_slice(&bytes)?;
    lock.validate()?;
    if lock.root.kind != crate::extension_contracts::ExtensionAssetKind::Workflow
        || lock.root.id != id.trim()
        || lock.root.version != version.trim()
        || !lock.root.sha256.eq_ignore_ascii_case(candidate_sha256)
    {
        return Err("Workflow extension-lock 与候选 ID、版本或 SHA 不一致".into());
    }
    Ok(DistributionSidecar {
        name: github_publisher::workflow_lock_name(id, version),
        path: path.to_path_buf(),
        sha256: hex_sha256(&bytes),
        size_bytes: bytes.len() as u64,
    })
}

fn build_distribution_icon(
    package_path: &std::path::Path,
    declared: &str,
    id: &str,
    version: &str,
) -> Result<Option<DistributionIcon>, Box<dyn Error>> {
    let declared = declared.trim();
    if declared.is_empty() {
        return Ok(None);
    }
    crate::app::extension_icons::validate_icon_reference(declared)?;
    let file = std::fs::File::open(package_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut entry = match archive.by_name(declared) {
        Ok(entry) => entry,
        Err(_) => return Ok(None),
    };
    if entry.size() > 256 * 1024 {
        return Err("扩展图标不能超过 256 KB".into());
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut bytes)?;
    let icon = crate::app::extension_icons::cache_icon_bytes(&bytes, "author")?
        .ok_or_else(|| "无法解析扩展图标".to_string())?;
    let path = crate::app::extension_icons::icon_artifact_path(&icon)
        .ok_or_else(|| "扩展图标缓存不可用".to_string())?;
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("png")
        .to_string();
    Ok(Some(DistributionIcon {
        path,
        file_name: format!("{}-{}-icon.{extension}", id.trim(), version.trim()),
        sha256: icon.sha256,
        content_type: if extension == "webp" {
            "image/webp"
        } else {
            "image/png"
        }
        .to_string(),
        size_bytes: bytes.len() as u64,
    }))
}

fn hex_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 发布预览：不产生任何远端副作用，用于 UI 展示「这次会发到哪里、发什么」。
fn source_binding_blocker(source: &extension_projects::ExtensionSubmissionSource) -> Option<Value> {
    if !source.project_registered {
        Some(
            json!({"code":"distribution_project_unregistered", "message":"候选尚未登记源码工程，无法确认发布目标。", "next_action":"按仓库合同登记 extensions.json，再调用 extension.distribution.target.get 刷新并核对目标。"}),
        )
    } else if !source.workspace_available {
        Some(
            json!({"code":"distribution_workspace_unavailable", "message":"已登记的扩展源码目录不可用，不能沿用旧发布目标。", "next_action":"恢复源码目录或通过正常工程入口重新关联后，再读取发布预览。"}),
        )
    } else if let Some(error) = &source.catalog_binding_error {
        Some(json!({
            "code": "distribution_catalog_binding_invalid",
            "message": error,
            "next_action": "核对该工作区的 extensions.json，刷新扩展工程后再预览。"
        }))
    } else {
        None
    }
}

fn ensure_source_binding(
    source: &extension_projects::ExtensionSubmissionSource,
) -> Result<(), Box<dyn Error>> {
    if let Some(blocker) = source_binding_blocker(source) {
        return Err(format!(
            "{}: {} {}",
            blocker["code"].as_str().unwrap_or_default(),
            blocker["message"].as_str().unwrap_or_default(),
            blocker["next_action"].as_str().unwrap_or_default()
        )
        .into());
    }
    Ok(())
}

pub(crate) fn preview(
    kind: ExtensionProjectKind,
    id: &str,
    version: &str,
) -> Result<Value, Box<dyn Error>> {
    let source = extension_projects::submission_source(kind, id)?;
    // A legacy default is not an explicit choice of destination. Keep the
    // candidate reviewable, but do not present a guessed workbench target.
    let binding_blocker = source_binding_blocker(&source);
    let targets = if binding_blocker.is_none() {
        extension_projects::effective_distribution_targets(kind, id)
    } else {
        Vec::new()
    };
    let asset = resolve_asset(kind, id, version)?;
    let tag = github_publisher::tag_name(&asset.kind, &asset.id, &asset.version)?;
    let asset_file = github_publisher::asset_name(&asset.kind, &asset.id, &asset.version)?;
    let account = crate::store::github_credentials::status()?;
    // 项目里可能存完整 URL，这里统一展示成 GitHub API 需要的 owner/repo。
    let slug = github_publisher::normalize_repository_slug(&source.source_repository)
        .unwrap_or_else(|_| source.source_repository.clone());
    let github_repository = if targets.contains(&DistributionTarget::Github) && !slug.is_empty() {
        github_publisher::inspect_stored_repository(&slug).ok()
    } else {
        None
    };
    let github_permission_error = if targets.contains(&DistributionTarget::Github)
        && !slug.is_empty()
        && github_repository.is_none()
    {
        Some("无法确认 GitHub 仓库写权限；发布会在权限预检通过前停止。")
    } else {
        None
    };
    let (catalog_preflight, catalog_error) =
        if targets.contains(&DistributionTarget::Github) && !slug.is_empty() {
            match github_publisher::preflight_catalog_with_stored_credential(
                &source.source_repository,
                &source.source_default_branch,
                ".himind/catalog.json",
                &catalog_identity(&source),
                &asset.kind,
                &asset.id,
                &asset.version,
                &asset.sha256,
                &tag,
                &source.source_commit,
                &source.source_subdirectory,
            ) {
                Ok(preflight) => (Some(preflight), None),
                Err(error) => (None, Some(safe_error(&error.to_string()))),
            }
        } else {
            (None, None)
        };
    let signature_required = targets.contains(&DistributionTarget::Github);
    let publication = publication_identity(&source, &targets, &asset)?;
    let signature_status = &publication["signing"];
    let signature_configured = signature_status["public_key_sha256"].is_string();
    let preview_revision = publication_revision(&publication)?;
    let blockers = [
        (signature_required && slug.is_empty()).then_some("github_repository_required"),
        (signature_required && !account.authorized).then_some("github_account_required"),
        (signature_required && source.source_default_branch.trim().is_empty())
            .then_some("github_branch_required"),
        (signature_required && source.source_commit.trim().is_empty())
            .then_some("source_commit_required"),
        github_permission_error.map(|_| "github_permission_unverified"),
        github_repository
            .as_ref()
            .is_some_and(|repository| !repository.can_push)
            .then_some("github_contents_write_denied"),
        catalog_error
            .as_ref()
            .map(|_| "github_catalog_preflight_failed"),
        (signature_required && !signature_configured).then_some("extension_signing_key_required"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    Ok(json!({
        "publication": publication,
        "preview_revision": preview_revision,
        "candidate_sha256": asset.sha256,
        "kind": asset.kind,
        "id": asset.id,
        "version": asset.version,
        "name": asset.name,
        "icon": asset.icon.as_ref().map(|icon| json!({
            "file_name": icon.file_name,
            "sha256": icon.sha256,
            "content_type": icon.content_type,
            "size_bytes": icon.size_bytes,
        })),
        "targets": targets.iter().map(|target| target.as_str()).collect::<Vec<_>>(),
        "source_binding": {"registered":source.project_registered,"workspace_available":source.workspace_available},
        "blockers": binding_blocker.into_iter().collect::<Vec<_>>(),
        "github": {
            "repository": slug,
            "branch": source.source_default_branch,
            "commit": source.source_commit,
            "can_push": github_repository.as_ref().map(|repository| repository.can_push),
            "repository_default_branch": github_repository.as_ref().map(|repository| repository.default_branch.clone()),
            "permission_error": github_permission_error,
            "catalog_preflight": catalog_preflight,
            "catalog_error": catalog_error,
            "catalog_path": ".himind/catalog.json",
            "tag": tag,
            "asset_name": asset_file,
            "manifest_name": github_publisher::manifest_name(&asset.id, &asset.version),
            "sha256": asset.sha256,
            "size_bytes": asset.size_bytes,
            "workflow_lock": asset.workflow_lock.as_ref().map(|lock| json!({
                "file_name": lock.name,
                "sha256": lock.sha256,
                "size_bytes": lock.size_bytes,
            })),
            "authorized": account.authorized,
            "login": account.login,
            "signature": signature_status,
            "signature_required": signature_required,
            "signature_ready": !signature_required || signature_configured,
            "blockers": blockers,
            "dependencies": asset.dependency_summary,
            "dependency_blocker": asset.dependency_blocker,
        },
        "workbench": {
            "distribution_id": source.distribution_id,
            "channel": source.channel,
            "catalog_id": source.catalog_id,
        },
    }))
}

/// 按项目生效目标发布。固定顺序 GitHub → 工作台；任一失败进入部分完成。
pub(crate) fn publish(
    options: &crate::Options,
    agent_id: &str,
    kind: ExtensionProjectKind,
    id: &str,
    version: &str,
    expected: &PublicationExpectation,
) -> Result<Value, Box<dyn Error>> {
    publish_with_scope(options, agent_id, kind, id, version, expected, None)
}

pub(crate) fn publish_with_scope(
    options: &crate::Options,
    agent_id: &str,
    kind: ExtensionProjectKind,
    id: &str,
    version: &str,
    expected: &PublicationExpectation,
    scope: Option<&crate::api::distribution::WorkbenchSubmissionScope>,
) -> Result<Value, Box<dyn Error>> {
    let source = extension_projects::submission_source(kind, id)?;
    // This shared entry point covers CLI, UI and MCP. Reject before resolving
    // candidates, credentials or making any target preflight/network request.
    ensure_source_binding(&source)?;
    let _candidate = crate::app::extension_lifecycle::candidate_lock(kind.as_str(), id)?;
    let targets = extension_projects::effective_distribution_targets(kind, id);
    let asset = resolve_asset(kind, id, version)?;
    let identity = publication_identity(&source, &targets, &asset)?;
    verify_publication_expectation(expected, &identity)?;
    let outcomes = run_distribution_targets(
        &targets,
        || {
            let payload = serde_json::json!({"product_key": id, "scope": scope});
            crate::api::distribution::workbench_submission_request(
                options,
                agent_id,
                "preflight",
                &[],
                Some(&payload),
                None,
            )?;
            Ok(())
        },
        |target| match target {
            DistributionTarget::Github => publish_github(&asset, &source, &identity["signing"]),
            DistributionTarget::Workbench => {
                publish_workbench(options, agent_id, &asset, kind, scope)
            }
        },
    )?;

    if outcomes.is_empty() {
        return Err("当前项目没有可用的分发目标".into());
    }
    let status = distribution_batch_status(&outcomes);
    Ok(json!({
        "kind": asset.kind,
        "id": asset.id,
        "version": asset.version,
        "targets": targets.iter().map(|target| target.as_str()).collect::<Vec<_>>(),
        "status": status,
        "outcomes": outcomes,
    }))
}

// Preflight every selected workbench destination before allowing any external publication.
// Destination callbacks also make the no-network and partial-publication contracts testable.
fn run_distribution_targets(
    targets: &[DistributionTarget],
    preflight: impl FnOnce() -> Result<(), Box<dyn Error>>,
    mut publish_target: impl FnMut(DistributionTarget) -> Result<TargetOutcome, Box<dyn Error>>,
) -> Result<Vec<TargetOutcome>, Box<dyn Error>> {
    if targets.contains(&DistributionTarget::Workbench) {
        preflight()?;
    }
    let mut outcomes = Vec::new();
    for target in [DistributionTarget::Github, DistributionTarget::Workbench] {
        if targets.contains(&target) {
            outcomes.push(publish_target(target)?);
        }
    }
    Ok(outcomes)
}

fn distribution_batch_status(outcomes: &[TargetOutcome]) -> &'static str {
    let succeeded = outcomes
        .iter()
        .filter(|outcome| matches!(outcome.status.as_str(), STATUS_PUBLISHED | STATUS_SUBMITTED))
        .count();
    if succeeded == outcomes.len()
        && outcomes
            .iter()
            .any(|outcome| outcome.status == STATUS_SUBMITTED)
    {
        "awaiting_review"
    } else if succeeded == outcomes.len() {
        "released"
    } else if succeeded == 0 {
        if outcomes.iter().any(|outcome| {
            outcome.status == STATUS_CATALOG_PENDING || outcome.status == STATUS_RELEASE_PRESENT
        }) {
            "catalog_pending"
        } else {
            STATUS_FAILED
        }
    } else {
        "partially_published"
    }
}

fn publish_github(
    asset: &DistributionAsset,
    source: &extension_projects::ExtensionSubmissionSource,
    signing_identity: &Value,
) -> Result<TargetOutcome, Box<dyn Error>> {
    let target = DistributionTarget::Github;
    let tag = github_publisher::tag_name(&asset.kind, &asset.id, &asset.version)?;
    if asset.catalog_entry.is_none() {
        return Err(format!("{} 尚未接入公开 GitHub Catalog 发布合同", asset.kind).into());
    }
    // 依赖无法 pin 时清单对消费侧没有意义，这里就停下，不产生任何远端副作用。
    if let Some(blocker) = asset.dependency_blocker.as_deref() {
        let previous = distribution_state::load()?
            .get(&asset.kind, &asset.id, &asset.version, target)
            .cloned();
        distribution_state::record(failed_entry(
            asset,
            target,
            &tag,
            blocker,
            previous.as_ref(),
        ))?;
        return Ok(TargetOutcome {
            target: target.as_str().to_string(),
            status: STATUS_FAILED.to_string(),
            detail: Some(json!({ "dependency": asset.dependency_summary })),
            error: blocker.to_string(),
        });
    }
    let manifest_name = github_publisher::manifest_name(&asset.id, &asset.version);
    let manifest_path = manifest_scratch_path(&asset.id, &asset.version);
    let asset_file = github_publisher::asset_name(&asset.kind, &asset.id, &asset.version)?;
    let previous = distribution_state::load()?
        .get(&asset.kind, &asset.id, &asset.version, target)
        .cloned();
    // GitHub extension releases must be signed locally before any remote write.
    // Missing signing material or a signing failure blocks this target.
    let (signature, signing_key) = match sign_release_artifact(asset, signing_identity) {
        Ok(value) => value,
        Err(message) => {
            distribution_state::record(failed_entry(
                asset,
                target,
                &tag,
                &message,
                previous.as_ref(),
            ))?;
            return Ok(TargetOutcome {
                target: target.as_str().to_string(),
                status: STATUS_FAILED.to_string(),
                detail: None,
                error: message,
            });
        }
    };
    let plan = GithubPublishPlan {
        kind: asset.kind.clone(),
        id: asset.id.clone(),
        version: asset.version.clone(),
        repository: source.source_repository.clone(),
        commit: source.source_commit.clone(),
        branch: source.source_default_branch.clone(),
        release_name: format!("{} v{}", asset.name, asset.version),
        release_notes: asset.release_notes.clone(),
        channel: if source.channel.trim().is_empty() {
            "stable".to_string()
        } else {
            source.channel.clone()
        },
        prerelease: !source.channel.trim().is_empty() && source.channel.trim() != "stable",
        artifacts: Vec::new(),
        signature: Some(signature.clone()),
    };
    if plan.repository.trim().is_empty() {
        let entry = failed_entry(
            asset,
            target,
            &tag,
            "项目未绑定 GitHub 仓库，无法发布到 GitHub。请在项目设置里填写代码仓库地址。",
            previous.as_ref(),
        );
        distribution_state::record(entry)?;
        return Ok(TargetOutcome {
            target: target.as_str().to_string(),
            status: STATUS_FAILED.to_string(),
            detail: None,
            error: "项目未绑定 GitHub 仓库，无法发布到 GitHub。请在项目设置里填写代码仓库地址。"
                .to_string(),
        });
    }
    let catalog_preflight = github_publisher::preflight_catalog_with_stored_credential(
        &plan.repository,
        &plan.branch,
        ".himind/catalog.json",
        &catalog_identity(&source),
        &asset.kind,
        &asset.id,
        &asset.version,
        &asset.sha256,
        &tag,
        &source.source_commit,
        &source.source_subdirectory,
    );
    let primary = GithubArtifact {
        name: asset_file.clone(),
        path: asset.package_path.clone(),
        sha256: asset.sha256.clone(),
        size_bytes: asset.size_bytes,
        content_type: "application/octet-stream".to_string(),
    };
    let icon_artifact = asset.icon.as_ref().map(|icon| GithubArtifact {
        name: icon.file_name.clone(),
        path: icon.path.clone(),
        sha256: icon.sha256.clone(),
        size_bytes: icon.size_bytes,
        content_type: icon.content_type.clone(),
    });
    // 清单与制品一起上传：消费侧只读清单就能确认摘要与依赖。
    let fresh_manifest_content = {
        let mut resolved_plan = plan.clone();
        resolved_plan.artifacts = vec![primary.clone()];
        if let Some(icon) = icon_artifact.clone() {
            resolved_plan.artifacts.push(icon);
        }
        let manifest = github_publisher::build_release_manifest(
            &resolved_plan,
            &tag,
            &primary,
            icon_artifact.as_ref(),
            &asset.dependencies,
            &asset.min_agent_version,
        );
        serde_json::to_vec_pretty(&manifest)?
    };
    let (manifest_content, signature) = freeze_or_reuse_release_manifest(
        &manifest_path,
        &fresh_manifest_content,
        &asset.package_path,
        &signing_key,
    )?;
    if let Some(parent) = manifest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&manifest_path, &manifest_content)?;
    let manifest_artifact = GithubArtifact {
        name: manifest_name,
        path: manifest_path.clone(),
        sha256: hex_sha256(&manifest_content),
        size_bytes: manifest_content.len() as u64,
        content_type: "application/json".to_string(),
    };
    let mut plan = plan;
    plan.artifacts = vec![primary];
    if let Some(icon) = icon_artifact {
        plan.artifacts.push(icon);
    }
    if let Some(lock) = &asset.workflow_lock {
        plan.artifacts.push(GithubArtifact {
            name: lock.name.clone(),
            path: lock.path.clone(),
            sha256: lock.sha256.clone(),
            size_bytes: lock.size_bytes,
            content_type: "application/json".to_string(),
        });
    }
    plan.artifacts.push(manifest_artifact);
    let previous_release = github_publisher::PreviousRelease {
        asset_name: previous
            .as_ref()
            .map(|entry| entry.asset_name.clone())
            .unwrap_or_default(),
        sha256: previous
            .as_ref()
            .map(|entry| entry.sha256.clone())
            .unwrap_or_default(),
        published: previous.as_ref().is_some_and(|entry| {
            entry.status == STATUS_PUBLISHED
                || entry.release_status == STATUS_RELEASE_PRESENT
                || entry.release_status == STATUS_PUBLISHED
        }),
    };
    let pending = pending_entry(asset, target, &tag, &plan, previous.as_ref());
    let preflight_failed = catalog_preflight.is_err();
    let publish_result = github_publisher::after_catalog_preflight(
        || {
            catalog_preflight
                .as_ref()
                .map(|_| ())
                .map_err(|error| -> Box<dyn Error> { error.to_string().into() })
        },
        || {
            distribution_state::record(pending)?;
            github_publisher::publish_with_stored_credential(&plan, &previous_release)
        },
    );

    match publish_result {
        Ok(outcome) => {
            let mut release_present = entry_shell(asset, target, previous.as_ref());
            release_present.status = STATUS_CATALOG_PENDING.to_string();
            release_present.release_status = STATUS_RELEASE_PRESENT.to_string();
            release_present.catalog_status = STATUS_CATALOG_PENDING.to_string();
            release_present.tag = outcome.tag.clone();
            release_present.release_id = outcome.release_id.clone();
            release_present.html_url = outcome.html_url.clone();
            release_present.sha256 = asset.sha256.clone();
            release_present.asset_name = outcome.asset_name.clone();
            release_present.published_at = outcome.published_at.clone();
            release_present.workflow_lock_sha256 = asset
                .workflow_lock
                .as_ref()
                .map(|lock| lock.sha256.clone())
                .unwrap_or_default();
            distribution_state::record(release_present.clone())?;

            let catalog_result = (|| -> Result<_, Box<dyn Error>> {
                let verified_release =
                    github_publisher::verify_release_assets_with_stored_credential(&plan)?;
                let mut entry = asset
                    .catalog_entry
                    .clone()
                    .ok_or("该扩展类型尚无公开 GitHub Catalog 发布合同")?;
                entry["published_at"] = json!(verified_release.published_at);
                entry["channel"] = json!(plan.channel);
                entry["source_commit"] = json!(outcome.commit);
                let repository = github_publisher::normalize_repository_slug(&plan.repository)?;
                let encoded_tag = github_publisher::urlencode(&outcome.tag);
                let encoded_asset = github_publisher::urlencode(&outcome.asset_name);
                entry["download_url"] = json!(format!(
                    "https://github.com/{repository}/releases/download/{encoded_tag}/{encoded_asset}"
                ));
                if let Some(signature) = signature.clone() {
                    entry["signature"] = signature.get("signature").cloned().unwrap_or(Value::Null);
                    entry["signature_key_id"] = signature
                        .get("signature_key_id")
                        .cloned()
                        .unwrap_or(Value::Null);
                    entry["signature_algorithm"] = signature
                        .get("signature_algorithm")
                        .cloned()
                        .unwrap_or(Value::Null);
                }
                if let Some(icon) = &asset.icon {
                    let encoded_icon = github_publisher::urlencode(&icon.file_name);
                    entry["icon"] = json!({
                        "url": format!("https://github.com/{repository}/releases/download/{encoded_tag}/{encoded_icon}"),
                        "sha256": icon.sha256,
                        "source": "author",
                    });
                }
                let identity = catalog_identity(&source);
                let catalog = github_publisher::upsert_catalog_with_stored_credential(
                    &plan.repository,
                    &plan.branch,
                    ".himind/catalog.json",
                    &identity,
                    &asset.kind,
                    &asset.id,
                    &asset.version,
                    entry,
                    &outcome.commit,
                    &source.source_subdirectory,
                )?;
                Ok((verified_release, catalog))
            })();

            match catalog_result {
                Ok((verified_release, catalog)) => {
                    let mut entry = published_entry(asset, target, &outcome, previous.as_ref());
                    entry.sha256 = asset.sha256.clone();
                    entry.release_status = STATUS_PUBLISHED.to_string();
                    entry.catalog_status = STATUS_PUBLISHED.to_string();
                    entry.catalog_path = catalog.path.clone();
                    entry.catalog_blob_sha = catalog.blob_sha.clone();
                    entry.catalog_commit_sha = catalog.commit_sha.clone();
                    entry.published_at = verified_release.published_at.clone();
                    entry.workflow_lock_sha256 = asset
                        .workflow_lock
                        .as_ref()
                        .map(|lock| lock.sha256.clone())
                        .unwrap_or_default();
                    distribution_state::record(entry)?;
                    Ok(TargetOutcome {
                        target: target.as_str().to_string(),
                        status: STATUS_PUBLISHED.to_string(),
                        detail: Some(json!({
                            "release": outcome,
                            "catalog": catalog,
                            "workflow_lock_sha256": asset.workflow_lock.as_ref().map(|lock| lock.sha256.clone()),
                        })),
                        error: String::new(),
                    })
                }
                Err(error) => {
                    let message = safe_error(&error.to_string());
                    let mut entry = release_present;
                    entry.status = STATUS_CATALOG_PENDING.to_string();
                    entry.catalog_status = STATUS_CATALOG_PENDING.to_string();
                    entry.catalog_path = ".himind/catalog.json".to_string();
                    entry.error = message.clone();
                    distribution_state::record(entry)?;
                    Ok(TargetOutcome {
                        target: target.as_str().to_string(),
                        status: STATUS_CATALOG_PENDING.to_string(),
                        detail: Some(json!({
                            "release_id": outcome.release_id,
                            "release_url": outcome.html_url,
                            "tag": outcome.tag,
                            "release_sha256": asset.sha256,
                            "catalog_path": ".himind/catalog.json",
                            "workflow_lock_sha256": asset.workflow_lock.as_ref().map(|lock| lock.sha256.clone()),
                            "retryable": true,
                        })),
                        error: message,
                    })
                }
            }
        }
        Err(error) => {
            let message = safe_error(&error.to_string());
            distribution_state::record(failed_entry(
                asset,
                target,
                &tag,
                &message,
                previous.as_ref(),
            ))?;
            Ok(TargetOutcome {
                target: target.as_str().to_string(),
                status: STATUS_FAILED.to_string(),
                detail: preflight_failed.then(|| {
                    json!({
                        "preflight": "catalog_conflict_or_permission",
                        "remote_side_effects": false
                    })
                }),
                error: message,
            })
        }
    }
}

fn catalog_identity(
    source: &crate::extension_projects::ExtensionSubmissionSource,
) -> crate::app::extension_catalog::CatalogIdentity {
    crate::app::extension_catalog::CatalogIdentity {
        distribution_id: source.distribution_id.clone(),
        channel: if source.channel.trim().is_empty() {
            "stable".to_string()
        } else {
            source.channel.clone()
        },
        catalog_id: if source.catalog_id.trim().is_empty() {
            "public".to_string()
        } else {
            source.catalog_id.clone()
        },
    }
}

fn publish_workbench(
    options: &crate::Options,
    agent_id: &str,
    asset: &DistributionAsset,
    kind: ExtensionProjectKind,
    scope: Option<&crate::api::distribution::WorkbenchSubmissionScope>,
) -> Result<TargetOutcome, Box<dyn Error>> {
    let target = DistributionTarget::Workbench;
    let previous = distribution_state::load()?
        .get(&asset.kind, &asset.id, &asset.version, target)
        .cloned();
    if let Some(existing) = previous
        .as_ref()
        .filter(|entry| reusable_workbench_submission(entry, &asset.sha256))
    {
        return Ok(TargetOutcome {
            target: target.as_str().to_string(),
            status: STATUS_SUBMITTED.to_string(),
            detail: Some(json!({
                "submission_id": existing.submission_id,
                "reused": true,
                "candidate_sha256": asset.sha256,
            })),
            error: String::new(),
        });
    }
    let result = match kind {
        ExtensionProjectKind::Plugin => crate::plugin_authoring::submit_with_scope(
            options,
            agent_id,
            &asset.id,
            &asset.version,
            scope,
        )
        .map(|draft| draft.dashboard_submission_id.unwrap_or_default()),
        ExtensionProjectKind::Skill => crate::skill::authoring::submit_with_scope(
            options,
            agent_id,
            &asset.id,
            &asset.version,
            scope,
        )
        .map(|draft| draft.dashboard_draft_id.unwrap_or_default()),
        ExtensionProjectKind::Workflow => crate::workflow::submit_authoring_candidate_with_scope(
            options,
            agent_id,
            &asset.id,
            &asset.version,
            scope,
        )
        .map(|draft| draft.dashboard_submission_id.unwrap_or_default()),
        ExtensionProjectKind::Expert => Err("专家扩展暂未接入工作台发布端点".into()),
        ExtensionProjectKind::Instruction => {
            Err("项目规则暂未接入工作台发布端点，请先在「规则库」发布到本机".into())
        }
    };
    match result {
        Ok(submission_id) => {
            distribution_state::record(DistributionStateEntry {
                submission_id,
                status: STATUS_SUBMITTED.to_string(),
                published_at: String::new(),
                error: String::new(),
                ..entry_shell(asset, target, previous.as_ref())
            })?;
            Ok(TargetOutcome {
                target: target.as_str().to_string(),
                status: STATUS_SUBMITTED.to_string(),
                detail: None,
                error: String::new(),
            })
        }
        Err(error) => {
            let message = safe_error(&error.to_string());
            distribution_state::record(DistributionStateEntry {
                status: STATUS_FAILED.to_string(),
                error: message.clone(),
                ..entry_shell(asset, target, previous.as_ref())
            })?;
            Ok(TargetOutcome {
                target: target.as_str().to_string(),
                status: STATUS_FAILED.to_string(),
                detail: None,
                error: message,
            })
        }
    }
}

fn reusable_workbench_submission(entry: &DistributionStateEntry, candidate_sha256: &str) -> bool {
    entry.target == DistributionTarget::Workbench
        && entry.status == STATUS_SUBMITTED
        && entry.sha256.eq_ignore_ascii_case(candidate_sha256)
        && !entry.submission_id.trim().is_empty()
}

/// 台账条目的公共骨架。`published_at` 只由各落点在成功时写入。
fn entry_shell(
    asset: &DistributionAsset,
    target: DistributionTarget,
    previous: Option<&DistributionStateEntry>,
) -> DistributionStateEntry {
    let source = extension_projects::submission_source(
        match asset.kind.as_str() {
            "skill" => ExtensionProjectKind::Skill,
            "workflow" => ExtensionProjectKind::Workflow,
            "expert" => ExtensionProjectKind::Expert,
            "instruction" => ExtensionProjectKind::Instruction,
            _ => ExtensionProjectKind::Plugin,
        },
        &asset.id,
    )
    .unwrap_or_default();
    DistributionStateEntry {
        kind: asset.kind.clone(),
        id: asset.id.clone(),
        version: asset.version.clone(),
        target,
        status: STATUS_PENDING.to_string(),
        tag: String::new(),
        release_id: String::new(),
        html_url: previous
            .map(|entry| entry.html_url.clone())
            .unwrap_or_default(),
        release_status: previous
            .map(|entry| entry.release_status.clone())
            .unwrap_or_default(),
        catalog_status: previous
            .map(|entry| entry.catalog_status.clone())
            .unwrap_or_default(),
        catalog_path: previous
            .map(|entry| entry.catalog_path.clone())
            .unwrap_or_default(),
        catalog_blob_sha: previous
            .map(|entry| entry.catalog_blob_sha.clone())
            .unwrap_or_default(),
        catalog_commit_sha: previous
            .map(|entry| entry.catalog_commit_sha.clone())
            .unwrap_or_default(),
        workflow_lock_sha256: previous
            .map(|entry| entry.workflow_lock_sha256.clone())
            .unwrap_or_default(),
        // 主制品名始终记进台账：即使这次失败，重试时也能据此判断「是不是同一批」。
        asset_name: github_publisher::asset_name(&asset.kind, &asset.id, &asset.version)
            .unwrap_or_default(),
        sha256: asset.sha256.clone(),
        size_bytes: asset.size_bytes,
        submission_id: String::new(),
        release_reference: previous
            .map(|entry| entry.release_reference.clone())
            .unwrap_or_default(),
        channel: source.channel,
        published_at: String::new(),
        error: String::new(),
        attempts: 0,
        updated_at: String::new(),
    }
}

fn pending_entry(
    asset: &DistributionAsset,
    target: DistributionTarget,
    tag: &str,
    plan: &GithubPublishPlan,
    previous: Option<&DistributionStateEntry>,
) -> DistributionStateEntry {
    DistributionStateEntry {
        tag: tag.to_string(),
        asset_name: plan
            .artifacts
            .first()
            .map(|artifact| artifact.name.clone())
            .unwrap_or_default(),
        ..entry_shell(asset, target, previous)
    }
}

fn published_entry(
    asset: &DistributionAsset,
    target: DistributionTarget,
    outcome: &github_publisher::GithubPublishOutcome,
    previous: Option<&DistributionStateEntry>,
) -> DistributionStateEntry {
    DistributionStateEntry {
        status: STATUS_PUBLISHED.to_string(),
        release_status: STATUS_PUBLISHED.to_string(),
        catalog_status: STATUS_PUBLISHED.to_string(),
        tag: outcome.tag.clone(),
        release_id: outcome.release_id.clone(),
        html_url: outcome.html_url.clone(),
        asset_name: outcome.asset_name.clone(),
        sha256: outcome.sha256.clone(),
        size_bytes: outcome.size_bytes,
        published_at: outcome.published_at.clone(),
        error: String::new(),
        ..entry_shell(asset, target, previous)
    }
}

fn failed_entry(
    asset: &DistributionAsset,
    target: DistributionTarget,
    tag: &str,
    error: &str,
    previous: Option<&DistributionStateEntry>,
) -> DistributionStateEntry {
    DistributionStateEntry {
        status: STATUS_FAILED.to_string(),
        tag: tag.to_string(),
        error: error.to_string(),
        ..entry_shell(asset, target, previous)
    }
}

/// 台账与报告里保存的错误信息只来自本机，不含凭据；这里再兜一层截断。
fn safe_error(message: &str) -> String {
    message.trim().chars().take(500).collect()
}

fn manifest_scratch_path(id: &str, version: &str) -> PathBuf {
    crate::store::paths::agent_home()
        .join("data/distribution-manifests")
        .join(github_publisher::manifest_name(id, version))
}

/// Generate required signature metadata. Missing signing material or any signing
/// failure blocks GitHub publication before creating or updating remote resources.
fn sign_release_artifact(
    asset: &DistributionAsset,
    signing_identity: &Value,
) -> Result<(Value, extension_signing::ExtensionSigningKey), String> {
    let key = require_extension_signing_key(
        extension_signing::configured_key().map_err(|error| error.to_string())?,
    )?;
    let fingerprint = key.public_key_fingerprint().map_err(|error| error.to_string())?;
    if signing_identity["key_id"] != key.key_id()
        || signing_identity["public_key_sha256"] != fingerprint
    {
        return Err("发布签名身份已变化，请重新预览".into());
    }
    let signature = extension_signing::sign_artifact(&asset.package_path, &key)
        .map_err(|error| error.to_string())?;
    if signature["sha256"] != asset.sha256 || signature["file_size"] != asset.size_bytes {
        return Err("签名时候选制品已变化，请重新验证和预览".into());
    }
    Ok((signature, key))
}

fn require_extension_signing_key(
    key: Option<extension_signing::ExtensionSigningKey>,
) -> Result<extension_signing::ExtensionSigningKey, String> {
    key.ok_or_else(|| {
        "GitHub 扩展 Release 必须签名；缺少本机签名私钥或 Key ID，未创建远端资源".to_string()
    })
}

fn freeze_or_reuse_release_manifest(
    path: &std::path::Path,
    fresh_bytes: &[u8],
    artifact: &std::path::Path,
    key: &extension_signing::ExtensionSigningKey,
) -> Result<(Vec<u8>, Option<Value>), Box<dyn Error>> {
    let mut fresh: Value = serde_json::from_slice(fresh_bytes)?;
    let fresh_signature = fresh
        .as_object_mut()
        .and_then(|object| object.remove("signature"))
        .ok_or("GitHub Release manifest must contain a signature")?;
    if !path.is_file() {
        return Ok((fresh_bytes.to_vec(), Some(fresh_signature)));
    }

    let existing_bytes = std::fs::read(path)?;
    let mut existing: Value = serde_json::from_slice(&existing_bytes)?;
    let existing_signature = existing
        .as_object_mut()
        .and_then(|object| object.remove("signature"))
        .ok_or("Existing frozen Release manifest is missing its signature")?;
    if existing != fresh {
        return Err("Existing frozen Release manifest facts differ from the current candidate; use a new version instead of replacing the tag".into());
    }
    extension_signing::verify_frozen_signature(artifact, &existing_signature, key)?;
    Ok((existing_bytes, Some(existing_signature)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distribution_source_binding_rejects_missing_and_stale_projects() {
        let missing = extension_projects::ExtensionSubmissionSource::default();
        assert_eq!(
            source_binding_blocker(&missing).unwrap()["code"],
            "distribution_project_unregistered"
        );
        assert!(ensure_source_binding(&missing)
            .unwrap_err()
            .to_string()
            .contains("extensions.json"));
        let stale = extension_projects::ExtensionSubmissionSource {
            project_registered: true,
            ..Default::default()
        };
        assert_eq!(
            source_binding_blocker(&stale).unwrap()["code"],
            "distribution_workspace_unavailable"
        );
        assert!(ensure_source_binding(&stale).is_err());
        let active = extension_projects::ExtensionSubmissionSource {
            workspace_available: true,
            ..stale
        };
        ensure_source_binding(&active).unwrap();

        let changed_catalog = extension_projects::ExtensionSubmissionSource {
            workspace_available: true,
            catalog_binding_error: Some("extensions.json 声明已变化".to_string()),
            ..active
        };
        let blocker = source_binding_blocker(&changed_catalog).unwrap();
        assert_eq!(blocker["code"], "distribution_catalog_binding_invalid");
        assert_eq!(blocker["message"], "extensions.json 声明已变化");
        assert!(ensure_source_binding(&changed_catalog)
            .unwrap_err()
            .to_string()
            .contains("刷新扩展工程"));
    }

    #[test]
    fn publication_expectation_rejects_changed_candidate_or_destination() {
        let identity = json!({"candidate_sha256":"a".repeat(64),"targets":["github"],
            "source":{"repository":"owner/repo","branch":"main","commit":"c".repeat(40),
                "distribution_id":"owner/repo","channel":"stable","catalog_id":"public"},
            "signing":{"key_id":"test-key"},"workflow_lock":"d".repeat(64)});
        let expected = PublicationExpectation {
            candidate_sha256:"a".repeat(64), preview_revision:publication_revision(&identity).unwrap()
        };
        verify_publication_expectation(&expected, &identity).unwrap();
        for pointer in [
            "/candidate_sha256",
            "/targets/0",
            "/source/repository",
            "/source/branch",
            "/source/commit",
            "/source/distribution_id",
            "/source/channel",
            "/source/catalog_id",
            "/signing/key_id",
            "/workflow_lock",
        ] {
            let mut changed = identity.clone();
            *changed.pointer_mut(pointer).unwrap() = json!("changed");
            assert!(verify_publication_expectation(&expected, &changed).is_err(), "{pointer}");
        }
    }

    #[test]
    fn distribution_source_binding_stops_publish_before_candidate_or_destination_access() {
        struct RegistryEnv(Option<std::ffi::OsString>);
        impl Drop for RegistryEnv {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("HIMIND_EXTENSION_PROJECTS_FILE", value),
                    None => std::env::remove_var("HIMIND_EXTENSION_PROJECTS_FILE"),
                }
            }
        }
        let _restore = RegistryEnv(std::env::var_os("HIMIND_EXTENSION_PROJECTS_FILE"));
        let registry = std::env::temp_dir().join(format!(
            "himind-unregistered-distribution-{}.json",
            std::process::id()
        ));
        std::fs::write(&registry, "[]").unwrap();
        std::env::set_var("HIMIND_EXTENSION_PROJECTS_FILE", &registry);
        let options = crate::Options::from_env();
        // No candidate exists, no credentials are provided and the old default
        // would select Workbench. The binding error must win before all three.
        let error = publish(
            &options,
            "",
            ExtensionProjectKind::Plugin,
            "com.example.unregistered-candidate",
            "1.0.0",
            &PublicationExpectation { candidate_sha256:"a".repeat(64), preview_revision:"b".repeat(64) },
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("distribution_project_unregistered"),
            "{error}"
        );
        std::fs::remove_file(registry).unwrap();
    }

    #[test]
    fn github_only_never_requires_workbench_context() {
        let outcome = |target: DistributionTarget| {
            Ok(TargetOutcome {
                target: target.as_str().into(),
                status: STATUS_PUBLISHED.into(),
                detail: None,
                error: String::new(),
            })
        };
        let result = run_distribution_targets(
            &[DistributionTarget::Github],
            || panic!("GitHub publication requested organization context"),
            outcome,
        )
        .unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].target, "github");
    }

    #[test]
    fn failing_workbench_preflight_prevents_github_side_effects() {
        let result = run_distribution_targets(
            &[DistributionTarget::Github, DistributionTarget::Workbench],
            || Err("invalid audience".into()),
            |_| panic!("publication ran before audience validation"),
        );
        assert!(result.unwrap_err().to_string().contains("invalid audience"));
    }

    #[test]
    fn dual_destination_runs_preflight_then_github_then_submission() {
        let visits = std::cell::RefCell::new(Vec::new());
        let result = run_distribution_targets(
            &[DistributionTarget::Workbench, DistributionTarget::Github],
            || {
                visits.borrow_mut().push("preflight");
                Ok(())
            },
            |target| {
                visits.borrow_mut().push(target.as_str());
                Ok(TargetOutcome {
                    target: target.as_str().into(),
                    status: if target == DistributionTarget::Workbench {
                        STATUS_SUBMITTED.into()
                    } else {
                        STATUS_PUBLISHED.into()
                    },
                    detail: None,
                    error: String::new(),
                })
            },
        )
        .unwrap();
        assert_eq!(*visits.borrow(), vec!["preflight", "github", "workbench"]);
        assert_eq!(distribution_batch_status(&result), "awaiting_review");
    }

    #[test]
    fn submitted_workbench_is_not_reported_as_published() {
        let outcome = |target: &str, status: &str| TargetOutcome {
            target: target.into(),
            status: status.into(),
            detail: None,
            error: String::new(),
        };
        assert_eq!(
            distribution_batch_status(&[outcome("github", STATUS_PUBLISHED)]),
            "released"
        );
        assert_eq!(
            distribution_batch_status(&[outcome("workbench", STATUS_SUBMITTED)]),
            "awaiting_review"
        );
        assert_eq!(
            distribution_batch_status(&[
                outcome("github", STATUS_PUBLISHED),
                outcome("workbench", STATUS_SUBMITTED)
            ]),
            "awaiting_review"
        );
        assert_eq!(
            distribution_batch_status(&[
                outcome("github", STATUS_PUBLISHED),
                outcome("workbench", STATUS_FAILED)
            ]),
            "partially_published"
        );
        assert_eq!(
            distribution_batch_status(&[outcome("github", STATUS_CATALOG_PENDING)]),
            "catalog_pending"
        );
        assert_eq!(
            distribution_batch_status(&[
                outcome("github", STATUS_CATALOG_PENDING),
                outcome("workbench", STATUS_SUBMITTED)
            ]),
            "partially_published"
        );
    }

    #[test]
    fn hex_sha256_matches_known_vector() {
        assert_eq!(
            hex_sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn safe_error_truncates_and_keeps_short_messages() {
        assert_eq!(safe_error("  出错了  "), "出错了");
        let long = "x".repeat(800);
        assert_eq!(safe_error(&long).chars().count(), 500);
    }

    #[test]
    fn workbench_retry_reuses_the_same_candidate_submission() {
        let mut existing = DistributionStateEntry {
            kind: "plugin".to_string(),
            id: "com.himind.demo".to_string(),
            version: "1.0.0".to_string(),
            target: DistributionTarget::Workbench,
            status: STATUS_SUBMITTED.to_string(),
            tag: String::new(),
            release_id: String::new(),
            html_url: String::new(),
            release_status: String::new(),
            catalog_status: String::new(),
            catalog_path: String::new(),
            catalog_blob_sha: String::new(),
            catalog_commit_sha: String::new(),
            workflow_lock_sha256: String::new(),
            asset_name: String::new(),
            sha256: "a".repeat(64),
            size_bytes: 10,
            submission_id: "submission-123".to_string(),
            release_reference: String::new(),
            channel: "stable".to_string(),
            published_at: String::new(),
            error: String::new(),
            attempts: 1,
            updated_at: String::new(),
        };
        assert!(reusable_workbench_submission(&existing, &"a".repeat(64)));
        assert!(!reusable_workbench_submission(&existing, &"b".repeat(64)));
        existing.target = DistributionTarget::Github;
        assert!(!reusable_workbench_submission(&existing, &"a".repeat(64)));
    }

    #[test]
    fn workflow_lock_is_a_separate_asset_bound_to_the_candidate_sha() {
        let root = std::env::temp_dir().join(format!(
            "himind-workflow-lock-release-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let candidate_sha = "a".repeat(64);
        let lock = crate::extension_contracts::ExtensionLock {
            schema_version: crate::extension_contracts::EXTENSION_LOCK_SCHEMA_VERSION.to_string(),
            root: crate::extension_contracts::ExtensionAssetIdentity {
                kind: crate::extension_contracts::ExtensionAssetKind::Workflow,
                id: "com.himind.demo".to_string(),
                version: "1.2.3".to_string(),
                sha256: candidate_sha.clone(),
            },
            dependencies: Vec::new(),
            environment: Default::default(),
            generated_at: "2026-12-12T00:00:00Z".to_string(),
        };
        let path = root.join("extension-lock.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&lock).unwrap()).unwrap();
        let sidecar =
            read_workflow_lock(&path, "com.himind.demo", "1.2.3", &candidate_sha).unwrap();
        assert_eq!(sidecar.name, "com.himind.demo-1.2.3.extension-lock.json");
        assert!(read_workflow_lock(&path, "com.himind.other", "1.2.3", &candidate_sha).is_err());
        assert!(read_workflow_lock(&path, "com.himind.demo", "1.2.3", &"b".repeat(64)).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn github_release_signing_fails_closed_without_a_key() {
        let error = match require_extension_signing_key(None) {
            Ok(_) => panic!("GitHub Release must not proceed without a signature key"),
            Err(error) => error,
        };
        assert!(error.contains("必须签名"));
    }

    #[test]
    fn skill_catalog_projection_uses_the_public_market_contract() {
        let manifest = json!({
            "id": "com.himind.demo",
            "name": "操作说明",
            "description": "说明一个场景。",
            "author": "测试作者",
            "categories": ["software-engineering"],
            "version": "1.0.0",
            "release_notes": "初始版",
            "min_agent_version": "0.3.95",
            "supported_clients": ["agent-skills"],
            "capabilities": [{"id":"system.health"}],
            "risk_summary": "read_only",
            "plugin_dependencies": [],
        });
        let entry = catalog_entry(
            "skill",
            &manifest,
            "com.himind.demo",
            "1.0.0",
            &"a".repeat(64),
            128,
            &[],
            None,
            "skill/com.himind.demo@1.0.0",
            "com.himind.demo-1.0.0.hmskill",
        )
        .unwrap();
        assert_eq!(entry["skill_id"], "com.himind.demo");
        assert_eq!(entry["capability_ids"], json!(["system.health"]));
        assert_eq!(entry["supported_clients"], json!(["agent-skills"]));
        assert_eq!(entry["sha256"], "a".repeat(64));
        assert!(entry.get("id").is_none());
    }
}
