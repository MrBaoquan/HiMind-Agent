//! Agent-owned resource registry. Discovery and installation never execute assets.
//! Domain rendering and project-level approval remain with the consuming tool.

mod archive;
mod catalog;
mod market;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub(crate) const VERSION: &str = "1.0.0";
pub(crate) const MAX_FILE: u64 = 1024 * 1024 * 1024;
pub(crate) const MAX_TOTAL: u64 = 4 * MAX_FILE;
pub(crate) const MAX_FILES: usize = 50_000;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Resource {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub path: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub runtime: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub schema: String,
    pub id: String,
    pub version: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub license: String,
    pub resources: Vec<Resource>,
    #[serde(default)]
    pub consumers: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone)]
pub(crate) struct Pack {
    pub manifest: Manifest,
    pub root: PathBuf,
    pub source: String,
    pub digest: String,
    pub installed: bool,
    pub integrity_error: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Store {
    pub install_root: PathBuf,
    pub roots: Vec<(PathBuf, String)>,
}

impl Store {
    pub fn host(input: &Value) -> Result<Self> {
        let install_root = std::env::var_os("HIMIND_ASSET_PACK_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::store::paths::shared_agent_root().join("asset-packs"));
        let mut roots = vec![(install_root.clone(), "installed".into())];
        let workspace = input.get("workspace_root").and_then(Value::as_str);
        for root in crate::extension_workspace::known_authoring_roots(workspace) {
            for sub in ["asset-packs", "style-packs"] {
                let path = root.join(sub);
                if !roots.iter().any(|(p, _)| p == &path) {
                    roots.push((path, "workspace".into()));
                }
            }
        }
        Ok(Self {
            install_root,
            roots,
        })
    }

    pub fn invoke(&self, operation: &str, input: &Value) -> Result<Value> {
        match operation {
            "list" | "search" | "versions" => self.list(input),
            "describe" => {
                let pack = self.resolve(input)?;
                Ok(json!({"pack":pack.view(),"immutable":pack.installed}))
            }
            "read" | "resolve" => {
                let pack = self.resolve(input)?;
                let id = required(input, "resource_id")?;
                let resource = pack
                    .manifest
                    .resources
                    .iter()
                    .find(|r| r.id == id)
                    .ok_or("素材包中没有指定资源")?;
                if input
                    .get("runtime")
                    .and_then(Value::as_str)
                    .is_some_and(|runtime| runtime != resource.runtime)
                {
                    return Err("该资源不支持请求的运行时".into());
                }
                let path = resource_path(&pack.root, &resource.path)?;
                let mut result = json!({"pack_id":pack.manifest.id,"version":pack.manifest.version,
                    "content_sha256":pack.digest,"resource":resource,"path":path,
                    "pack_path":pack.root,"source":pack.source});
                if operation == "read" {
                    let data = read_limited(&path, 10 * 1024 * 1024)?;
                    result["base64"] =
                        json!(base64::engine::general_purpose::STANDARD.encode(&data));
                    result["size"] = json!(data.len());
                }
                Ok(result)
            }
            "candidate.test" if input.get("package_path").is_some() => self.candidate(input),
            "validate" | "candidate.test" => {
                let pack = self.resolve(input)?;
                let checks = validate(&pack.manifest, &pack.root)?;
                Ok(json!({"valid":true,"pack":pack.view(),"checks":checks,"issues":[]}))
            }
            "install" => self.install(input),
            "catalog.list" => self.catalog(input),
            "catalog.install" => self.catalog_install(input),
            "package" => self.package(input),
            "uninstall" => self.uninstall(input),
            _ => Err("未知素材包操作".into()),
        }
    }
}

impl Pack {
    pub fn view(&self) -> Value {
        let mut value = serde_json::to_value(&self.manifest).unwrap_or(Value::Null);
        value["path"] = json!(self.root);
        value["source"] = json!(self.source);
        value["installed"] = json!(self.installed);
        value["content_sha256"] = json!(self.digest);
        value["integrity"] = json!(if self.integrity_error.is_some() {
            "invalid"
        } else {
            "verified"
        });
        value["integrity_error"] = json!(self.integrity_error);
        if self.installed {
            value["install_path"] = json!(self.root);
        }
        value
    }
}

pub(crate) fn invoke(operation: &str, input: &Value) -> Result<Value> {
    Store::host(input)?.invoke(operation, input)
}

pub(crate) fn operations() -> &'static [(&'static str, &'static str, &'static str)] {
    &[
        ("list", "列出素材包", "read_only"),
        ("search", "搜索素材包", "read_only"),
        ("describe", "读取素材包详情", "read_only"),
        ("versions", "列出素材包版本", "read_only"),
        ("read", "读取素材包资源", "read_only"),
        ("resolve", "解析固定版本资源", "read_only"),
        ("validate", "校验素材包", "read_only"),
        ("candidate.test", "验证素材包候选", "read_only"),
        ("package", "打包素材包", "local_write"),
        ("install", "安装素材包", "local_write"),
        ("uninstall", "卸载素材包版本", "local_write"),
        ("catalog.list", "浏览素材包目录", "read_only"),
        ("catalog.install", "从目录安装素材包", "local_write"),
    ]
}

pub(crate) fn schema(operation: &str) -> Value {
    let common = json!({"workspace_root":{"type":"string"},"pack_id":{"type":"string","minLength":2,"maxLength":64},
        "version":{"type":"string","maxLength":80},"content_sha256":{"type":"string","pattern":"^[a-f0-9]{64}$"}});
    let mut properties = common.as_object().unwrap().clone();
    let required = match operation {
        "list" | "search" | "versions" | "catalog.list" => {
            properties.extend(json!({"query":{"type":"string","maxLength":500},"type_filter":{"type":"string"},
                "role":{"type":"string"},"runtime":{"type":"string"},"source":{"type":"string","enum":["workspace","installed"]},"installed_only":{"type":"boolean"}}).as_object().unwrap().clone());
            vec![]
        }
        "read" | "resolve" => {
            properties.insert("resource_id".into(), json!({"type":"string","minLength":1}));
            properties.insert("runtime".into(), json!({"type":"string"}));
            vec!["pack_id", "version", "resource_id"]
        }
        "install" => {
            properties.insert(
                "package_path".into(),
                json!({"type":"string","minLength":1}),
            );
            properties.insert(
                "package_sha256".into(),
                json!({"type":"string","pattern":"^[a-f0-9]{64}$"}),
            );
            vec!["package_path"]
        }
        "catalog.install" => {
            properties.insert(
                "package_sha256".into(),
                json!({"type":"string","pattern":"^[a-f0-9]{64}$"}),
            );
            vec!["pack_id", "version"]
        }
        "candidate.test" => {
            properties.insert(
                "package_path".into(),
                json!({"type":"string","minLength":1}),
            );
            properties.insert(
                "package_sha256".into(),
                json!({"type":"string","pattern":"^[a-f0-9]{64}$"}),
            );
            vec![]
        }
        "package" => {
            properties.insert("output".into(), json!({"type":"string","minLength":1}));
            properties.insert(
                "source_rights".into(),
                json!({"type":"array","maxItems":4096,"items":{"type":"object"}}),
            );
            vec!["workspace_root", "pack_id", "version", "output"]
        }
        "uninstall" => vec!["pack_id", "version", "content_sha256"],
        _ => vec!["pack_id", "version"],
    };
    let mut schema = json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
    if operation == "candidate.test" {
        schema["anyOf"] = json!([{"required":["package_path"]},{"required":["pack_id","version"]}]);
    }
    schema
}

fn required<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("缺少参数：{key}").into())
}

fn valid_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && id.as_bytes()[0] != b'-'
}

fn identity(id: &str, version: &str) -> Result<()> {
    if !valid_id(id) || semver::Version::parse(version).is_err() {
        return Err("素材包 ID 或版本无效".into());
    }
    Ok(())
}

fn relative(raw: &str) -> Result<PathBuf> {
    if raw.is_empty()
        || raw.contains([':', '\\', '\0'])
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.split('/').any(|p| {
            p.is_empty() || p == "." || p == ".." || p.ends_with([' ', '.']) || reserved_name(p)
        })
    {
        return Err(format!("素材包路径无效：{raw}").into());
    }
    let path = PathBuf::from(raw);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("素材包路径越界".into());
    }
    Ok(path)
}

fn reserved_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
        })
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn resource_path(root: &Path, raw: &str) -> Result<PathBuf> {
    if raw == "." {
        if is_link(&fs::symlink_metadata(root)?) {
            return Err("素材包根目录不允许链接".into());
        }
        return Ok(root.canonicalize()?);
    }
    let rel = relative(raw)?;
    let mut current = root.to_path_buf();
    if is_link(&fs::symlink_metadata(root)?) {
        return Err("素材包根目录不允许链接".into());
    }
    for part in rel.components() {
        current.push(part);
        if is_link(&fs::symlink_metadata(&current)?) {
            return Err("素材包资源不允许链接".into());
        }
    }
    let path = current.canonicalize()?;
    if !path.starts_with(root.canonicalize()?) {
        return Err("素材包资源路径越界".into());
    }
    Ok(path)
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err("素材包文件超过大小限制".into());
    }
    Ok(data)
}

fn validate(manifest: &Manifest, root: &Path) -> Result<Vec<Value>> {
    identity(&manifest.id, &manifest.version)?;
    if manifest.schema != "himind.asset-pack.v1"
        || manifest.name.trim().is_empty()
        || manifest.license.trim().is_empty()
        || manifest.resources.is_empty()
        || manifest.resources.len() > 4096
    {
        return Err("素材包清单、名称、许可证或资源列表无效".into());
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut checks = Vec::new();
    let mut preview = false;
    for resource in &manifest.resources {
        if resource.id.is_empty() || resource.kind.is_empty() || !ids.insert(resource.id.clone()) {
            return Err("素材包资源 ID 重复或类型为空".into());
        }
        let path = resource_path(root, &resource.path)?;
        if let Some(entry) = resource.extra.get("entry").and_then(Value::as_str) {
            if !resource_path(&path, entry)?.is_file() {
                return Err("素材包资源入口必须是文件".into());
            }
        }
        if resource.id == "preview" || resource.role == "preview" {
            if resource.kind != "image" || !path.is_file() {
                return Err("素材包预览资源必须是图片文件".into());
            }
            let data = read_limited(&path, 20 * 1024 * 1024)?;
            let (width, height) =
                image::load_from_memory(&data).map(|i| (i.width(), i.height()))?;
            if width == 0 || height == 0 {
                return Err("素材包预览尺寸无效".into());
            }
            preview = true;
        }
        checks.push(
            json!({"id":format!("resource:{}",resource.id),"passed":true,"detail":resource.path}),
        );
    }
    if !preview {
        return Err("素材包缺少预览图片".into());
    }
    if let Some(entries) = manifest.extra.get("entrypoints").and_then(Value::as_array) {
        for entry in entries {
            if !ids.contains(entry.get("resource").and_then(Value::as_str).unwrap_or(""))
                || entry
                    .get("runtime")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .is_empty()
            {
                return Err("素材包执行入口引用无效；安装不会执行入口".into());
            }
            let resource = manifest
                .resources
                .iter()
                .find(|resource| {
                    Some(resource.id.as_str()) == entry.get("resource").and_then(Value::as_str)
                })
                .unwrap();
            if !resource.runtime.is_empty() && entry["runtime"] != resource.runtime {
                return Err("素材包入口与资源运行时不一致".into());
            }
            if let Some(file) = entry.get("entry").and_then(Value::as_str) {
                if !resource_path(&resource_path(root, &resource.path)?, file)?.is_file() {
                    return Err("素材包执行入口必须是文件".into());
                }
            }
        }
    }
    Ok(checks)
}

#[cfg(test)]
mod tests;
