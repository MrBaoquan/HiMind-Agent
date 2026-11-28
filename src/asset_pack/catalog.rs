use super::*;
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(super) struct FileRecord {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

pub(super) fn file_digest(path: &Path) -> Result<(String, u64)> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > MAX_FILE {
            return Err("素材包单个文件过大".into());
        }
        hash.update(&buffer[..count]);
    }
    Ok((format!("{:x}", hash.finalize()), size))
}

pub(super) fn records(root: &Path) -> Result<Vec<FileRecord>> {
    let mut files = Vec::new();
    let mut total = 0_u64;
    for entry in walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || ![".git", "node_modules", "out", ".cache", "dist"]
                    .contains(&e.file_name().to_str().unwrap_or(""))
        })
    {
        let entry = entry?;
        if is_link(&fs::symlink_metadata(entry.path())?) {
            return Err("素材包不允许链接文件或目录".into());
        }
        if entry.file_type().is_dir() {
            continue;
        }
        if !entry.file_type().is_file() {
            return Err("素材包资源必须是普通文件".into());
        }
        let path = entry
            .path()
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        if ["install.json", "package.json", "rights-provenance.json"].contains(&path.as_str()) {
            continue;
        }
        relative(&path)?;
        let (sha256, size) = file_digest(entry.path())?;
        total = total.checked_add(size).ok_or("素材包大小溢出")?;
        if files.len() >= MAX_FILES || total > MAX_TOTAL {
            return Err("素材包文件数量或总大小超过限制".into());
        }
        files.push(FileRecord { path, size, sha256 });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

pub(super) fn content_digest(root: &Path) -> Result<String> {
    Ok(records_digest(&records(root)?))
}

fn records_digest(files: &[FileRecord]) -> String {
    let mut hash = Sha256::new();
    for file in files {
        hash.update((file.path.len() as u64).to_le_bytes());
        hash.update(file.path.as_bytes());
        hash.update(file.size.to_le_bytes());
        hash.update(file.sha256.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

impl Store {
    pub(super) fn discover(&self) -> (Vec<Pack>, Vec<Value>) {
        self.discover_for(&json!({}))
    }

    fn discover_for(&self, input: &Value) -> (Vec<Pack>, Vec<Value>) {
        let mut result = Vec::new();
        let mut warnings = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for (root, source) in &self.roots {
            let Ok(children) = fs::read_dir(root) else {
                continue;
            };
            for child in children.flatten() {
                if !child.file_type().is_ok_and(|t| t.is_dir())
                    || child.file_name().to_string_lossy().starts_with('.')
                {
                    continue;
                }
                let base = child.path();
                let candidates = if has_manifest(&base) {
                    vec![base]
                } else {
                    fs::read_dir(&base)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                        .map(|e| e.path())
                        .filter(|p| has_manifest(p))
                        .collect()
                };
                for path in candidates {
                    let loaded = (|| -> Result<Option<Pack>> {
                        let canonical = path.canonicalize()?;
                        let manifest = load_manifest(&path)?;
                        identity(&manifest.id, &manifest.version)?;
                        if input
                            .get("pack_id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| id != manifest.id)
                            || input
                                .get("version")
                                .and_then(Value::as_str)
                                .is_some_and(|version| version != manifest.version)
                        {
                            return Ok(None);
                        }
                        if manifest.schema != "himind.asset-pack.v1" {
                            return Err("素材包schema不兼容".into());
                        }
                        let files = records(&path)?;
                        let digest = records_digest(&files);
                        let integrity_error = if source == "installed" {
                            verify_receipt(&path, &digest, &files)
                                .err()
                                .map(|error| error.to_string())
                        } else {
                            None
                        };
                        Ok(Some(Pack {
                            manifest,
                            root: canonical,
                            source: source.clone(),
                            digest,
                            installed: source == "installed",
                            integrity_error,
                        }))
                    })();
                    match loaded {
                        Ok(Some(pack)) if seen.insert(pack.root.clone()) => result.push(pack),
                        Ok(_) => {}
                        Err(error) => {
                            warnings.push(json!({"path":path,"message":error.to_string()}))
                        }
                    }
                }
            }
        }
        result.sort_by(|a, b| {
            a.manifest
                .id
                .cmp(&b.manifest.id)
                .then_with(|| {
                    semver::Version::parse(&b.manifest.version)
                        .ok()
                        .cmp(&semver::Version::parse(&a.manifest.version).ok())
                })
                .then_with(|| b.installed.cmp(&a.installed))
        });
        (result, warnings)
    }

    pub(super) fn resolve(&self, input: &Value) -> Result<Pack> {
        let id = required(input, "pack_id")?;
        let version = required(input, "version")?;
        identity(id, version)?;
        let (items, _) = self.discover_for(input);
        let mut matches: Vec<_> = items
            .into_iter()
            .filter(|p| p.manifest.id == id && p.manifest.version == version)
            .collect();
        if let Some(expected) = input.get("content_sha256").and_then(Value::as_str) {
            matches.retain(|p| p.digest == expected);
        }
        let first = matches
            .first()
            .ok_or("指定素材包版本不存在或内容摘要不匹配")?;
        if matches.iter().any(|p| p.digest != first.digest) {
            return Err("同一素材包版本存在不同内容，请指定内容摘要或修复来源冲突".into());
        }
        if let Some(error) = &first.integrity_error {
            return Err(format!("已安装素材包完整性校验失败：{error}").into());
        }
        Ok(first.clone())
    }

    pub(super) fn list(&self, input: &Value) -> Result<Value> {
        let (items, warnings) = self.discover_for(input);
        let query = input
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let mut groups: BTreeMap<(String, String), Vec<Pack>> = BTreeMap::new();
        for pack in items {
            if input
                .get("source")
                .and_then(Value::as_str)
                .is_some_and(|source| source != pack.source)
            {
                continue;
            }
            groups
                .entry((pack.manifest.id.clone(), pack.manifest.version.clone()))
                .or_default()
                .push(pack);
        }
        let mut views = Vec::new();
        for (_, group) in groups {
            let pack = &group[0];
            if input.get("installed_only").and_then(Value::as_bool) == Some(true)
                && !group.iter().any(|p| p.installed)
            {
                continue;
            }
            if let Some(id) = input.get("pack_id").and_then(Value::as_str) {
                if pack.manifest.id != id {
                    continue;
                }
            }
            if let Some(version) = input.get("version").and_then(Value::as_str) {
                if pack.manifest.version != version {
                    continue;
                }
            }
            if !query.is_empty()
                && !format!(
                    "{} {} {} {}",
                    pack.manifest.id,
                    pack.manifest.name,
                    pack.manifest.description,
                    pack.manifest.tags.join(" ")
                )
                .to_lowercase()
                .contains(&query)
            {
                continue;
            }
            if !pack.manifest.resources.iter().any(|r| {
                [
                    ("type_filter", r.kind.as_str()),
                    ("role", r.role.as_str()),
                    ("runtime", r.runtime.as_str()),
                ]
                .iter()
                .all(|(key, value)| {
                    input
                        .get(*key)
                        .and_then(Value::as_str)
                        .is_none_or(|expected| expected.is_empty() || expected == *value)
                })
            }) {
                continue;
            }
            let mut value = pack.view();
            value["conflicted"] = json!(group.iter().any(|p| p.digest != pack.digest));
            value["locations"] = json!(group
                .iter()
                .map(|p| json!({"path":p.root,"source":p.source,"content_sha256":p.digest}))
                .collect::<Vec<_>>());
            views.push(value);
        }
        views.sort_by(|a, b| {
            a["id"].as_str().cmp(&b["id"].as_str()).then_with(|| {
                semver::Version::parse(b["version"].as_str().unwrap_or(""))
                    .ok()
                    .cmp(&semver::Version::parse(a["version"].as_str().unwrap_or("")).ok())
            })
        });
        Ok(json!({"total":views.len(),"items":views,"warnings":warnings,"service_version":VERSION}))
    }
}

fn has_manifest(path: &Path) -> bool {
    [
        "asset-pack.json",
        "style-pack.json",
        "template/style-pack.json",
    ]
    .iter()
    .any(|name| path.join(name).is_file())
}

fn load_manifest(root: &Path) -> Result<Manifest> {
    if root.join("asset-pack.json").is_file() {
        return Ok(serde_json::from_slice(&read_limited(
            &resource_path(root, "asset-pack.json")?,
            1024 * 1024,
        )?)?);
    }
    // Read-only projection of pre-v1 style folders. Publishing requires a real
    // asset manifest and preview; discovery does not synthesize files on disk.
    let path = if root.join("style-pack.json").is_file() {
        "style-pack.json"
    } else {
        "template/style-pack.json"
    };
    let legacy: Value =
        serde_json::from_slice(&read_limited(&resource_path(root, path)?, 1024 * 1024)?)?;
    let template_path = if path.starts_with("template/") {
        "template"
    } else {
        "."
    };
    let mut manifest = json!({"schema":"himind.asset-pack.v1","id":legacy["id"],"version":legacy["version"],"name":legacy["name"],
        "description":legacy.get("description").and_then(Value::as_str).unwrap_or(""),"license":legacy.get("license").and_then(Value::as_str).unwrap_or(""),
        "resources":[{"id":"template","type":"template","path":template_path,"role":"render-template","runtime":legacy.get("renderer").and_then(Value::as_str).unwrap_or(""),"entry":legacy["entry"]}],
        "tags":["video","style"],"compatibility":"legacy-style-pack"});
    if manifest["version"].as_str().is_none_or(|s| s.is_empty()) {
        manifest["version"] = json!("1.0.0");
    }
    Ok(serde_json::from_value(manifest)?)
}

fn verify_receipt(root: &Path, digest: &str, files: &[FileRecord]) -> Result<()> {
    let receipt_path = resource_path(root, "install.json")?;
    let receipt: Value = serde_json::from_slice(&read_limited(&receipt_path, 1024 * 1024)?)?;
    if let Some(expected) = receipt.get("content_sha256").and_then(Value::as_str) {
        if expected != digest {
            return Err("内容摘要与安装记录不同".into());
        }
    }
    // The original installer kept only install.json. Recover its inventory
    // from the exact archived bytes, without modifying the installed version.
    let package: Value = if root.join("package.json").exists() {
        serde_json::from_slice(&read_limited(
            &resource_path(root, "package.json")?,
            4 * 1024 * 1024,
        )?)?
    } else {
        let archive = receipt
            .get("package_path")
            .and_then(Value::as_str)
            .filter(|path| Path::new(path).is_absolute())
            .ok_or("旧版安装缺少可核验的原始制品路径")?;
        let expected = required(&receipt, "package_sha256")?;
        let file =
            fs::File::open(archive).map_err(|_| "旧版安装的原始制品不可用，无法核验完整性")?;
        if file_digest(Path::new(archive))?.0 != expected {
            return Err("旧版安装的原始制品摘要与安装记录不同".into());
        }
        let mut zip = zip::ZipArchive::new(file)?;
        let mut bytes = Vec::new();
        zip.by_name("package.json")?
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("旧版制品文件清单过大".into());
        }
        serde_json::from_slice(&bytes)?
    };
    let manifest = load_manifest(root)?;
    if receipt["schema"] != "himind.asset-install.v1"
        || receipt["pack_id"] != manifest.id
        || receipt["version"] != manifest.version
        || package["schema"] != "himind.asset-package.v1"
        || package["id"] != manifest.id
        || package["version"] != manifest.version
    {
        return Err("安装记录与素材包身份不同".into());
    }
    let mut expected: Vec<FileRecord> = serde_json::from_value(package["files"].clone())?;
    expected.sort_by(|a, b| a.path.cmp(&b.path));
    if expected.as_slice() != files {
        return Err("文件与安装清单不同".into());
    }
    Ok(())
}
