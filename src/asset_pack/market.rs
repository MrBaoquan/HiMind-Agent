//! Projection of configured local catalogs. Prepared releases remain unavailable.
use super::*;
use std::io::Write;

impl Store {
    pub(super) fn catalog(&self, input: &Value) -> Result<Value> {
        let mut paths = vec![
            self.install_root
                .parent()
                .unwrap_or(&self.install_root)
                .join("asset-packs-catalog.json"),
            self.install_root.join("catalog.json"),
        ];
        if let Some(custom) =
            std::env::var_os("HIMIND_ASSET_CATALOG").filter(|path| !path.is_empty())
        {
            paths.insert(0, PathBuf::from(custom));
        }
        for (root, source) in &self.roots {
            if source == "workspace" {
                if let Some(parent) = root.parent() {
                    paths.push(parent.join("catalog/asset-packs.json"));
                }
            }
        }
        let (packs, mut warnings) = self.discover();
        let mut seen = std::collections::BTreeSet::new();
        let mut items = Vec::new();
        let query = input
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        for path in paths {
            if !path.is_file() || !seen.insert(path.clone()) {
                continue;
            }
            let loaded = (|| -> Result<Vec<Value>> {
                let catalog: Value =
                    serde_json::from_slice(&read_limited(&path, 4 * 1024 * 1024)?)?;
                if catalog["schema"] != "himind.asset-catalog.v1" {
                    return Err("素材包目录格式不兼容".into());
                }
                let assets = catalog["assets"]
                    .as_array()
                    .ok_or("素材包目录缺少 assets")?;
                let mut values = Vec::new();
                for asset in assets {
                    let id = required(asset, "id")?;
                    let version = required(asset, "version")?;
                    identity(id, version)?;
                    if !query.is_empty() && !asset.to_string().to_lowercase().contains(&query) {
                        continue;
                    }
                    let mut item = asset.clone();
                    let installed = packs.iter().find(|p| {
                        p.installed && p.manifest.id == id && p.manifest.version == version
                    });
                    let latest = packs
                        .iter()
                        .filter(|p| p.installed && p.manifest.id == id)
                        .max_by_key(|p| semver::Version::parse(&p.manifest.version).ok());
                    item["installed"] = json!(installed.is_some());
                    item["installed_version"] = json!(latest.map(|p| p.manifest.version.as_str()));
                    item["update_available"] = json!(latest
                        .is_some_and(|p| semver::Version::parse(version).ok()
                            > semver::Version::parse(&p.manifest.version).ok()));
                    item["available"] = json!(
                        asset["status"] == "published"
                            && asset["download_url"]
                                .as_str()
                                .is_some_and(|s| s.starts_with("https://"))
                            && asset["sha256"].as_str().is_some_and(valid_sha)
                    );
                    item["catalog_path"] = json!(path);
                    item["source_name"] = catalog["name"].clone();
                    values.push(item);
                }
                Ok(values)
            })();
            match loaded {
                Ok(values) => items.extend(values),
                Err(error) => warnings.push(json!({"path":path,"message":error.to_string()})),
            }
        }
        Ok(
            json!({"schema":"himind.asset-catalog.v1","assets":items,"total":items.len(),"warnings":warnings}),
        )
    }

    pub(super) fn catalog_install(&self, input: &Value) -> Result<Value> {
        let id = required(input, "pack_id")?;
        let version = required(input, "version")?;
        let catalog = self.catalog(&json!({}))?;
        let matches: Vec<_> = catalog["assets"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["id"] == id && item["version"] == version)
            .collect();
        let item = matches.first().ok_or("目录中没有指定素材包版本")?;
        if input
            .get("package_sha256")
            .and_then(Value::as_str)
            .is_some_and(|expected| item["sha256"] != expected)
        {
            return Err("目录制品摘要已变化，请刷新后重试".into());
        }
        if matches.iter().any(|other| {
            other["sha256"] != item["sha256"]
                || other["download_url"] != item["download_url"]
                || other["status"] != item["status"]
        }) {
            return Err("目录中存在同版本制品冲突，请修复来源后重试".into());
        }
        if item["available"] != true {
            return Err("该素材包尚未发布或缺少有效制品摘要".into());
        }
        let url = reqwest::Url::parse(required(item, "download_url")?)?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err("素材包下载地址无效".into());
        }
        let redirects = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5
                || attempt.url().scheme() != "https"
                || !attempt.url().username().is_empty()
                || attempt.url().password().is_some()
            {
                attempt.error("素材包下载重定向无效")
            } else {
                attempt.follow()
            }
        });
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .redirect(redirects)
            .build()?;
        let mut response = client.get(url).send()?.error_for_status()?;
        if response
            .content_length()
            .is_some_and(|size| size > MAX_FILE)
        {
            return Err("素材包下载超过大小限制".into());
        }
        fs::create_dir_all(&self.install_root)?;
        let staging = super::archive::stage(&self.install_root)?;
        let path = staging.0.join("download.hmpack");
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)?;
        let size = std::io::copy(&mut response.by_ref().take(MAX_FILE + 1), &mut file)?;
        file.flush()?;
        if size > MAX_FILE
            || item["file_size"]
                .as_u64()
                .is_some_and(|expected| expected != size)
        {
            return Err("下载制品大小与目录不符".into());
        }
        drop(file);
        // Installation rechecks all hashes before committing the version.
        let mut install_input = json!({"package_path":path,"package_sha256":item["sha256"]});
        install_input["pack_id"] = json!(id);
        install_input["version"] = json!(version);
        self.install(&install_input)
    }
}

fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
