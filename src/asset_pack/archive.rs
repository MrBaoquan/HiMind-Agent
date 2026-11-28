//! Deterministic .hmpack archives and atomic, immutable version installation.
use super::*;
use fs4::fs_std::FileExt;
use std::collections::BTreeSet;
use std::io::{Seek, Write};
use zip::write::FileOptions;
use zip::{ZipArchive, ZipWriter};

#[derive(Serialize, Deserialize)]
struct PackageManifest {
    schema: String,
    id: String,
    version: String,
    files: Vec<catalog::FileRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_rights: Vec<Value>,
}

pub(super) struct Stage(pub(super) PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn stage(parent: &Path) -> Result<Stage> {
    let path = parent.join(format!(".asset-stage-{:016x}", rand::random::<u64>()));
    fs::create_dir(&path)?;
    Ok(Stage(path))
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.sync_all()?;
    Ok(())
}

fn rights(manifest: &Manifest, snapshots: &[Value]) -> Result<()> {
    let refs: BTreeSet<_> = manifest
        .resources
        .iter()
        .flat_map(|r| {
            r.extra
                .get("source_manifest_refs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let mut by_ref = BTreeMap::new();
    for right in snapshots {
        let reference = required(right, "source_manifest_ref")?;
        let sha = required(right, "source_manifest_sha256")?;
        if right["rights_status"] != "verified"
            || right["checked_scope"] != "asset_redistribution"
            || right["permissions"]["asset_redistribution"] != "allowed"
            || sha.len() != 64
            || !sha.bytes().all(|b| b.is_ascii_hexdigit())
            || by_ref.insert(reference, right).is_some()
        {
            return Err("素材包来源的再分发证据无效".into());
        }
    }
    if refs.len() != by_ref.len() || refs.iter().any(|r| !by_ref.contains_key(r.as_str())) {
        return Err("素材包来源缺少完整的再分发证据；请在来源工具中核验".into());
    }
    Ok(())
}

impl Store {
    pub(super) fn candidate(&self, input: &Value) -> Result<Value> {
        let path = PathBuf::from(required(input, "package_path")?).canonicalize()?;
        if path
            .extension()
            .and_then(|v| v.to_str())
            .is_none_or(|value| !value.eq_ignore_ascii_case("hmpack"))
        {
            return Err("请选择 .hmpack 候选制品".into());
        }
        let (sha, _) = catalog::file_digest(&path)?;
        if input
            .get("package_sha256")
            .and_then(Value::as_str)
            .is_some_and(|expected| expected != sha)
        {
            return Err("候选制品摘要不匹配".into());
        }
        let staging = stage(&std::env::temp_dir())?;
        let package = extract(&mut ZipArchive::new(fs::File::open(&path)?)?, &staging.0)?;
        let manifest: Manifest = serde_json::from_slice(&read_limited(
            &staging.0.join("asset-pack.json"),
            1024 * 1024,
        )?)?;
        if manifest.id != package.id
            || manifest.version != package.version
            || input
                .get("pack_id")
                .and_then(Value::as_str)
                .is_some_and(|id| id != manifest.id)
            || input
                .get("version")
                .and_then(Value::as_str)
                .is_some_and(|version| version != manifest.version)
        {
            return Err("候选制品身份不匹配".into());
        }
        let checks = validate(&manifest, &staging.0)?;
        rights(&manifest, &package.source_rights)?;
        let digest = catalog::content_digest(&staging.0)?;
        if input
            .get("content_sha256")
            .and_then(Value::as_str)
            .is_some_and(|expected| expected != digest)
            || catalog::file_digest(&path)?.0 != sha
        {
            return Err("候选制品内容已变化".into());
        }
        Ok(
            json!({"valid":true,"state":"tested","pack_id":manifest.id,"version":manifest.version,"package_path":path,"package_sha256":sha,"content_sha256":digest,"checks":checks,"issues":[],"installed":false,"executed":false}),
        )
    }

    fn write_lock(&self) -> Result<fs::File> {
        fs::create_dir_all(&self.install_root)?;
        if is_link(&fs::symlink_metadata(&self.install_root)?) {
            return Err("安装目录不允许链接".into());
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.install_root.join(".asset-pack.lock"))?;
        lock.try_lock_exclusive()
            .map_err(|_| "素材包管理正在执行其他写操作，请稍后重试")?;
        Ok(lock)
    }

    pub(super) fn install(&self, input: &Value) -> Result<Value> {
        let path = PathBuf::from(required(input, "package_path")?).canonicalize()?;
        if path
            .extension()
            .and_then(|v| v.to_str())
            .is_none_or(|s| !s.eq_ignore_ascii_case("hmpack"))
        {
            return Err("请选择 .hmpack 素材包文件".into());
        }
        let (package_sha, _) = catalog::file_digest(&path)?;
        if let Some(expected) = input.get("package_sha256").and_then(Value::as_str) {
            if expected != package_sha {
                return Err("素材包文件摘要与预期不符".into());
            }
        }
        let _lock = self.write_lock()?;
        let staging = stage(&self.install_root)?;
        let file = fs::File::open(&path)?;
        let mut zip = ZipArchive::new(file)?;
        let package = extract(&mut zip, &staging.0)?;
        let manifest: Manifest = serde_json::from_slice(&read_limited(
            &staging.0.join("asset-pack.json"),
            1024 * 1024,
        )?)?;
        if manifest.id != package.id || manifest.version != package.version {
            return Err("包清单与素材清单的身份不一致".into());
        }
        if input
            .get("pack_id")
            .and_then(Value::as_str)
            .is_some_and(|id| id != manifest.id)
            || input
                .get("version")
                .and_then(Value::as_str)
                .is_some_and(|version| version != manifest.version)
        {
            return Err("制品身份与所选目录项不同".into());
        }
        validate(&manifest, &staging.0)?;
        rights(&manifest, &package.source_rights)?;
        let content_sha = catalog::content_digest(&staging.0)?;
        let parent = self.install_root.join(&package.id);
        if parent.exists() && is_link(&fs::symlink_metadata(&parent)?) {
            return Err("素材包版本目录不允许链接".into());
        }
        fs::create_dir_all(&parent)?;
        let target = parent.join(&package.version);
        if target.exists() {
            if is_link(&fs::symlink_metadata(&target)?) || !target.is_dir() {
                return Err("素材包安装目标无效".into());
            }
            if catalog::content_digest(&target)? != content_sha {
                return Err("该版本已安装其他内容；请发布新版本，不能覆盖".into());
            }
            return Ok(
                json!({"state":"already_installed","pack_id":package.id,"version":package.version,
                "installed_path":target,"package_sha256":package_sha,"content_sha256":content_sha}),
            );
        }
        if catalog::file_digest(&path)?.0 != package_sha {
            return Err("安装过程中素材包文件发生变化".into());
        }
        write_json(&staging.0.join("package.json"), &package)?;
        if !package.source_rights.is_empty() {
            write_json(
                &staging.0.join("rights-provenance.json"),
                &json!({
                    "schema":"himind.asset-rights-provenance.v1", "pack_id":package.id,
                    "version":package.version, "source_rights":package.source_rights
                }),
            )?;
        }
        write_json(
            &staging.0.join("install.json"),
            &json!({"schema":"himind.asset-install.v1","pack_id":package.id,
            "version":package.version,"package_sha256":package_sha,"content_sha256":content_sha,
            "installed_at":chrono::Utc::now().to_rfc3339(),"files":package.files.len(),"source":"local_import"}),
        )?;
        fs::rename(&staging.0, &target)?;
        Ok(
            json!({"state":"installed","pack_id":package.id,"version":package.version,"installed_path":target,
            "package_sha256":package_sha,"content_sha256":content_sha,"files":package.files.len()}),
        )
    }

    pub(super) fn package(&self, input: &Value) -> Result<Value> {
        let pack = self.resolve(input)?;
        validate(&pack.manifest, &pack.root)?;
        // Source rights are domain-owned. A source-bearing pack must be prepared
        // by its owner with current evidence; a generic packager cannot invent it.
        // Historical installation evidence cannot grant new redistribution.
        // The consuming domain must check its current source authority and
        // explicitly supply the resulting evidence for this package operation.
        let snapshots = input
            .get("source_rights")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        rights(&pack.manifest, &snapshots)?;
        let workspace = PathBuf::from(required(input, "workspace_root")?).canonicalize()?;
        let raw = PathBuf::from(required(input, "output")?);
        let output = if raw.is_absolute() {
            if raw
                .components()
                .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
            {
                return Err("打包输出路径无效".into());
            }
            // Windows canonical paths have a verbatim prefix. Normalize an
            // existing ancestor before comparing an ordinary absolute path.
            let mut ancestor = raw.parent().ok_or("输出目录无效")?;
            while !ancestor.exists() {
                ancestor = ancestor.parent().ok_or("输出目录无效")?;
            }
            ancestor.canonicalize()?.join(raw.strip_prefix(ancestor)?)
        } else {
            workspace.join(relative(raw.to_str().ok_or("输出路径无效")?)?)
        };
        if !output.starts_with(&workspace)
            || output.extension().and_then(|v| v.to_str()) != Some("hmpack")
        {
            return Err("打包输出必须是工作区内的 .hmpack 文件".into());
        }
        // Check the existing ancestor before creating directories; no traversal
        // through a junction/symlink can create files outside the workspace.
        let mut ancestor = output.parent().ok_or("输出目录无效")?;
        while !ancestor.exists() {
            ancestor = ancestor.parent().ok_or("输出目录无效")?;
        }
        if !ancestor.canonicalize()?.starts_with(&workspace) {
            return Err("打包输出目录越界".into());
        }
        for part in output.strip_prefix(&workspace)?.components() {
            if !matches!(part, Component::Normal(_)) {
                return Err("打包输出路径无效".into());
            }
        }
        if output.exists() {
            return Err("打包输出已存在，请使用新的输出路径".into());
        }
        fs::create_dir_all(output.parent().unwrap())?;
        let staging = stage(output.parent().unwrap())?;
        let temporary = staging.0.join("package.hmpack");
        let files = catalog::records(&pack.root)?;
        let package = PackageManifest {
            schema: "himind.asset-package.v1".into(),
            id: pack.manifest.id.clone(),
            version: pack.manifest.version.clone(),
            files,
            source_rights: snapshots,
        };
        let mut zip = ZipWriter::new(fs::File::create(&temporary)?);
        let options = FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(0o644);
        zip.start_file("package.json", options)?;
        zip.write_all(&serde_json::to_vec_pretty(&package)?)?;
        for record in &package.files {
            let source = resource_path(&pack.root, &record.path)?;
            if catalog::file_digest(&source)? != (record.sha256.clone(), record.size) {
                return Err("打包时源文件发生变化".into());
            }
            zip.start_file(&record.path, options)?;
            std::io::copy(&mut fs::File::open(&source)?, &mut zip)?;
        }
        zip.finish()?.sync_all()?;
        if catalog::content_digest(&pack.root)? != pack.digest {
            return Err("打包期间素材包内容发生变化".into());
        }
        // Hard-link creates the destination only when absent; never overwrite a
        // concurrently created package. Both paths are on the same volume.
        fs::hard_link(&temporary, &output)?;
        let (sha, size) = catalog::file_digest(&output)?;
        Ok(
            json!({"state":"packaged","pack_id":package.id,"version":package.version,
            "package_path":output,"sha256":sha,"package_sha256":sha,"size":size,"files":package.files.len()}),
        )
    }

    pub(super) fn uninstall(&self, input: &Value) -> Result<Value> {
        let id = required(input, "pack_id")?;
        let version = required(input, "version")?;
        identity(id, version)?;
        let expected = required(input, "content_sha256")?;
        let _lock = self.write_lock()?;
        let parent = self.install_root.join(id);
        let target = parent.join(version);
        if !target.exists() {
            return Err("该素材包版本未安装".into());
        }
        if is_link(&fs::symlink_metadata(&parent)?)
            || is_link(&fs::symlink_metadata(&target)?)
            || !target
                .canonicalize()?
                .starts_with(self.install_root.canonicalize()?)
        {
            return Err("卸载目录无效".into());
        }
        if catalog::content_digest(&target)? != expected {
            return Err("素材包内容已变化，请刷新后重试".into());
        }
        let retired = self
            .install_root
            .join(format!(".asset-retired-{:016x}", rand::random::<u64>()));
        fs::rename(&target, &retired)?;
        fs::remove_dir_all(&retired)?;
        Ok(
            json!({"state":"uninstalled","pack_id":id,"version":version,"project_outputs_preserved":true}),
        )
    }
}

fn extract<R: Read + Seek>(zip: &mut ZipArchive<R>, target: &Path) -> Result<PackageManifest> {
    if zip.len() > MAX_FILES + 1 {
        return Err("素材包包含过多文件".into());
    }
    let mut entries = BTreeMap::new();
    let mut total = 0_u64;
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        if entry.is_dir() {
            relative(entry.name().trim_end_matches('/'))?;
            continue;
        }
        let path = relative(entry.name())?;
        let name = path.to_str().ok_or("素材包文件名无效")?.replace('\\', "/");
        if entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err("素材包不允许符号链接".into());
        }
        if entry.size() > MAX_FILE {
            return Err("素材包单个文件过大".into());
        }
        total = total.checked_add(entry.size()).ok_or("素材包大小溢出")?;
        if total > MAX_TOTAL || entries.insert(name.to_lowercase(), (name, i)).is_some() {
            return Err("素材包大小超限或包含重名文件".into());
        }
    }
    let (_, index) = entries
        .get("package.json")
        .ok_or("素材包缺少 package.json")?;
    let mut data = Vec::new();
    zip.by_index(*index)?
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut data)?;
    if data.len() > 4 * 1024 * 1024 {
        return Err("素材包文件清单过大".into());
    }
    let manifest: PackageManifest = serde_json::from_slice(&data)?;
    identity(&manifest.id, &manifest.version)?;
    if manifest.schema != "himind.asset-package.v1" || manifest.files.is_empty() {
        return Err("素材包文件清单无效".into());
    }
    let mut declared = BTreeSet::new();
    for record in &manifest.files {
        let rel = relative(&record.path)?;
        let key = record.path.to_lowercase();
        if ["package.json", "install.json", "rights-provenance.json"].contains(&key.as_str())
            || !declared.insert(key.clone())
        {
            return Err("素材包声明保留或重复文件".into());
        }
        let (name, index) = entries.get(&key).ok_or("素材包缺少声明的文件")?;
        if name != &record.path {
            return Err("素材包声明与文件大小写不一致".into());
        }
        let mut entry = zip.by_index(*index)?;
        if entry.size() != record.size {
            return Err("素材包文件大小与清单不符".into());
        }
        let output = target.join(rel);
        fs::create_dir_all(output.parent().unwrap())?;
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&output)?;
        let size = std::io::copy(&mut entry.by_ref().take(record.size + 1), &mut file)?;
        if size != record.size || catalog::file_digest(&output)?.0 != record.sha256 {
            return Err("素材包文件完整性校验失败".into());
        }
    }
    if entries
        .keys()
        .any(|key| key != "package.json" && !declared.contains(key))
    {
        return Err("素材包包含未声明文件".into());
    }
    Ok(manifest)
}
