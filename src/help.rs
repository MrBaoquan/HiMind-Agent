//! Versioned, package-owned help. Reading or rendering never invokes a task.
use crate::capability::plugin::{
    parse_plugin_manifest, plugin_content_dir, plugin_execution_dir, scan_plugins, PluginManifest,
    PluginRegistryItem,
};
use crate::capability::types::CapabilityDescriptor;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Component, Path};

const MAX_FILE_BYTES: u64 = 262_144;
const MAX_PROMPT_CHARS: usize = 32_000;
const MAX_PACKAGE_DIGEST_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PACKAGE_DIGEST_FILES: usize = 100_000;
const CORE_INDEX: &str = include_str!("../resources/help/index.json");

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct HelpContribution {
    pub schema_version: u32,
    pub entry: String,
}

/// Package-owned contributions for types that do not contribute plugin UI.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct HelpContributions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<HelpContribution>,
}

impl HelpContributions {
    pub(crate) fn is_empty(&self) -> bool {
        self.help.is_none()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HelpIndex {
    schema_version: u32,
    entries: Vec<HelpEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HelpEntry {
    #[serde(skip)]
    schema_version: u32,
    #[serde(rename(serialize = "local_id", deserialize = "id"))]
    id: String,
    #[serde(default)]
    subject_kind: String,
    kind: String,
    #[serde(default)]
    question: String,
    #[serde(default)]
    scenario: String,
    title: String,
    summary: String,
    #[serde(default)]
    keywords: Vec<String>,
    content_path: String,
    #[serde(default)]
    prompt_template: String,
    #[serde(default = "empty_arguments")]
    arguments_schema: Value,
    #[serde(default)]
    required_capabilities: Vec<String>,
    #[serde(default)]
    prerequisites: Vec<String>,
    #[serde(default)]
    limitations: Vec<String>,
    #[serde(default)]
    action: String,
    #[serde(default)]
    capability_refs: Vec<String>,
    #[serde(default)]
    expected_output: String,
    #[serde(default)]
    expected_result: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct HelpIndexV2 {
    schema_version: u32,
    entries: Vec<HelpEntryV2>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct HelpEntryV2 {
    id: String,
    subject_kind: String,
    kind: String,
    title: String,
    question: String,
    scenario: String,
    summary: String,
    #[serde(default)]
    keywords: Vec<String>,
    content_path: String,
    action: String,
    #[serde(default)]
    arguments_schema: Option<Value>,
    #[serde(default)]
    capability_refs: Vec<String>,
    #[serde(default)]
    prerequisites: Vec<String>,
    #[serde(default)]
    limitations: Vec<String>,
    #[serde(default)]
    expected_result: String,
    #[serde(default)]
    prompt_template: String,
}

fn empty_arguments() -> Value {
    json!({"type":"object","properties":{},"additionalProperties":false})
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HelpItem {
    pub id: String,
    pub source_id: String,
    pub source_name: String,
    pub source_version: String,
    pub source_kind: String,
    pub source_state: String,
    /// SHA-256 over the installed Plugin payload using the stable package-tree rule.
    /// This is distinct from `content_sha256`, which covers one guide entry and its text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_sha256_scope: Option<String>,
    pub status: String,
    pub blocked_reasons: Vec<String>,
    pub content_sha256: String,
    pub risk_levels: Vec<String>,
    #[serde(flatten)]
    entry: HelpEntry,
    #[serde(skip)]
    content: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct HelpCatalog {
    pub schema_version: u32,
    pub generation: String,
    pub items: Vec<HelpItem>,
    pub issues: Vec<Value>,
}

pub(crate) fn read_package_text(root: &Path, relative: &str) -> Result<String, Box<dyn Error>> {
    if relative.is_empty()
        || relative.contains(['\\', ':', '\0'])
        || Path::new(relative)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("帮助文件路径必须是包内相对路径".into());
    }
    let root = root.canonicalize()?;
    let path = root.join(relative).canonicalize()?;
    if !path.starts_with(&root) || !path.is_file() {
        return Err("帮助文件必须位于插件包内".into());
    }
    if fs::metadata(&path)?.len() > MAX_FILE_BYTES {
        return Err("帮助文件超过 256 KiB".into());
    }
    // Bound the read as well as metadata: a concurrent writer cannot grow it indefinitely.
    use std::io::Read;
    let mut text = String::new();
    fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err("帮助文件超过 256 KiB".into());
    }
    Ok(text)
}

fn parse_index(text: &str) -> Result<HelpIndex, Box<dyn Error>> {
    let raw: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    let schema: Value =
        serde_json::from_str(include_str!("../contracts/help/v1/help-index.schema.json"))?;
    let validator = jsonschema::validator_for(&schema).map_err(|error| error.to_string())?;
    if let Some(error) = validator.iter_errors(&raw).next() {
        return Err(format!("帮助 v1 目录不符合合同：{error}").into());
    }
    let index: HelpIndex = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    if index.schema_version != 1 || index.entries.len() > 128 {
        return Err("不支持的帮助目录版本或条目超过 128 条".into());
    }
    let mut ids = BTreeSet::new();
    for entry in &index.entries {
        if entry.id.is_empty()
            || entry.id.len() > 64
            || !entry
                .id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            || !ids.insert(entry.id.clone())
        {
            return Err("帮助条目标识无效或重复".into());
        }
        if !matches!(entry.kind.as_str(), "task" | "topic")
            || entry.title.trim().is_empty()
            || entry.title.chars().count() > 40
            || entry.summary.chars().count() > 120
            || entry.keywords.len() > 32
            || entry.prerequisites.len() > 16
            || entry.required_capabilities.len() > 64
            || entry.prompt_template.chars().count() > 16_000
        {
            return Err(format!("帮助条目不符合 v1 契约：{}", entry.id).into());
        }
        let properties = entry
            .arguments_schema
            .get("properties")
            .and_then(Value::as_object)
            .ok_or("帮助参数必须声明 properties")?;
        if entry
            .arguments_schema
            .as_object()
            .ok_or("帮助参数声明无效")?
            .keys()
            .any(|key| {
                !matches!(
                    key.as_str(),
                    "type" | "properties" | "required" | "additionalProperties"
                )
            })
        {
            return Err("帮助 v1 不支持此参数规则".into());
        }
        if entry.arguments_schema["type"] != "object"
            || entry.arguments_schema["additionalProperties"] != false
            || properties.len() > 12
        {
            return Err("帮助参数必须是最多 12 项的封闭对象".into());
        }
        jsonschema::validator_for(&entry.arguments_schema).map_err(|error| error.to_string())?;
        for (name, schema) in properties {
            if name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                || schema["type"] != "string"
                || schema
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .count()
                    > 40
            {
                return Err("帮助 v1 仅支持具名文本参数".into());
            }
            if schema
                .as_object()
                .ok_or("帮助参数声明无效")?
                .keys()
                .any(|key| {
                    !matches!(
                        key.as_str(),
                        "type"
                            | "title"
                            | "format"
                            | "default"
                            | "enum"
                            | "minLength"
                            | "maxLength"
                            | "pattern"
                    )
                })
                || schema.get("title").is_some_and(|value| !value.is_string())
                || schema
                    .get("default")
                    .is_some_and(|value| !value.is_string())
                || schema.get("format").is_some_and(|value| value != "date")
                || schema.get("enum").is_some_and(|value| {
                    value.as_array().is_none_or(|values| {
                        values.is_empty() || values.iter().any(|v| !v.is_string())
                    })
                })
            {
                return Err("帮助 v1 参数规则无效或不受支持".into());
            }
        }
        if let Some(required) = entry.arguments_schema.get("required") {
            let required = required.as_array().ok_or("帮助必填参数必须是数组")?;
            let mut names = BTreeSet::new();
            if required.iter().any(|value| {
                value
                    .as_str()
                    .is_none_or(|name| !properties.contains_key(name) || !names.insert(name))
            }) {
                return Err("帮助必填参数无效或重复".into());
            }
        }
        let variables = template_variables(&entry.prompt_template)?;
        if variables.iter().any(|name| !properties.contains_key(name)) {
            return Err(format!("提示词包含未声明的参数：{}", entry.id).into());
        }
        if entry.kind == "task"
            && (entry.prompt_template.trim().is_empty() || entry.expected_output.trim().is_empty())
        {
            return Err("任务指南必须提供提示词和预期结果".into());
        }
        if entry.kind == "topic" && (!entry.prompt_template.is_empty() || !properties.is_empty()) {
            return Err("手册主题不能声明任务参数或提示词".into());
        }
    }
    let mut index = index;
    for entry in &mut index.entries {
        entry.schema_version = 1;
        entry.subject_kind = "plugin".to_string();
        entry.question = entry.title.clone();
        entry.scenario = entry.summary.clone();
        entry.action = if entry.kind == "task" {
            "draft"
        } else {
            "read"
        }
        .to_string();
        entry.capability_refs = entry.required_capabilities.clone();
        entry.expected_result = entry.expected_output.clone();
    }
    Ok(index)
}

fn parse_index_v2(text: &str, expected_subject_kind: &str) -> Result<HelpIndex, Box<dyn Error>> {
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    if value["schema_version"] != 2 {
        return Err("Plugin Help v2 source 必须指向 v2 index".into());
    }
    let schema: Value = serde_json::from_str(include_str!(
        "../contracts/help/v2/help-contribution.schema.json"
    ))?;
    let validator = jsonschema::validator_for(&schema).map_err(|error| error.to_string())?;
    if let Some(error) = validator.iter_errors(&value).next() {
        return Err(format!("帮助 v2 目录不符合合同：{error}").into());
    }
    let raw: HelpIndexV2 = serde_json::from_value(value)?;
    if raw.schema_version != 2 || raw.entries.len() > 128 {
        return Err("不支持的帮助 v2 目录版本或条目超过 128 条".into());
    }
    let mut ids = BTreeSet::new();
    let mut entries = Vec::with_capacity(raw.entries.len());
    for entry in raw.entries {
        if entry.subject_kind != expected_subject_kind {
            return Err(format!(
                "帮助条目 {} subject_kind 与宿主来源 {} 不一致",
                entry.id, expected_subject_kind
            )
            .into());
        }
        if entry.id.is_empty()
            || entry.id.len() > 64
            || !entry
                .id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            || !ids.insert(entry.id.clone())
        {
            return Err("帮助 v2 条目标识无效或重复".into());
        }
        let (prompt_template, arguments_schema) = match (entry.kind.as_str(), entry.action.as_str())
        {
            ("topic", "read") => {
                if !entry.prompt_template.is_empty() || entry.arguments_schema.is_some() {
                    return Err("topic 不能声明提示词或任务参数".into());
                }
                (String::new(), empty_arguments())
            }
            ("task", "draft") => (
                entry.prompt_template.clone(),
                entry
                    .arguments_schema
                    .clone()
                    .unwrap_or_else(empty_arguments),
            ),
            _ => return Err(format!("帮助 v2 条目 action 与 kind 不匹配：{}", entry.id).into()),
        };
        let normalized = HelpEntry {
            schema_version: 2,
            id: entry.id,
            subject_kind: entry.subject_kind,
            kind: entry.kind,
            question: entry.question,
            scenario: entry.scenario,
            title: entry.title,
            summary: entry.summary,
            keywords: entry.keywords,
            content_path: entry.content_path,
            prompt_template,
            arguments_schema,
            required_capabilities: entry.capability_refs.clone(),
            prerequisites: entry.prerequisites,
            limitations: entry.limitations,
            action: entry.action,
            capability_refs: entry.capability_refs,
            expected_output: entry.expected_result.clone(),
            expected_result: entry.expected_result,
        };
        validate_normalized_entry_contract(&normalized)?;
        entries.push(normalized);
    }
    Ok(HelpIndex {
        schema_version: 2,
        entries,
    })
}

/// V2 uses the same bounded argument and template semantics as legacy Help. The
/// public v1 projection is deliberately reconstructed so newer author fields
/// cannot slip through legacy deserialization or bypass its semantic checks.
fn validate_normalized_entry_contract(entry: &HelpEntry) -> Result<(), Box<dyn Error>> {
    let legacy = json!({
        "schema_version":1,
        "entries":[{
            "id":entry.id,
            "kind":entry.kind,
            "title":entry.title,
            "summary":entry.summary,
            "keywords":entry.keywords,
            "content_path":entry.content_path,
            "prompt_template":entry.prompt_template,
            "arguments_schema":entry.arguments_schema,
            "required_capabilities":entry.required_capabilities,
            "prerequisites":entry.prerequisites,
            "expected_output":entry.expected_output,
        }]
    });
    parse_index(&legacy.to_string()).map(|_| ())
}

fn parse_package_index(
    root: &Path,
    contribution: &HelpContribution,
    subject_kind: &str,
) -> Result<HelpIndex, Box<dyn Error>> {
    let text = read_package_text(root, &contribution.entry)?;
    match contribution.schema_version {
        1 if subject_kind == "plugin" => {
            let index = parse_index(&text)?;
            if index.schema_version != 1 {
                return Err("Plugin Help v1 source 必须指向 v1 index".into());
            }
            Ok(index)
        }
        2 => {
            let index = parse_index_v2(&text, subject_kind)?;
            if index.schema_version != 2 {
                return Err("Plugin Help v2 source 必须指向 v2 index".into());
            }
            Ok(index)
        }
        _ => Err("不支持的插件帮助协议版本".into()),
    }
}

pub(crate) fn validate_skill_help(
    root: &Path,
    manifest: &crate::skill::types::SkillManifest,
) -> Result<(), Box<dyn Error>> {
    let Some(help) = &manifest.contributes.help else {
        return Ok(());
    };
    let declared = manifest
        .capabilities
        .iter()
        .map(|capability| capability.id.as_str())
        .collect();
    let index = validate_typed_help(root, help, "skill", &declared)?;
    for file in std::iter::once(help.entry.as_str()).chain(
        index
            .entries
            .iter()
            .map(|entry| entry.content_path.as_str()),
    ) {
        if !manifest.contents.iter().any(|path| path == file) {
            return Err(format!("Skill contents 未包含帮助文件：{file}").into());
        }
    }
    Ok(())
}

pub(crate) fn validate_workflow_help(
    root: &Path,
    package: &crate::workflow::WorkflowPackage,
) -> Result<(), Box<dyn Error>> {
    if let Some(help) = &package.contributes.help {
        let declared = package.capabilities.iter().map(String::as_str).collect();
        validate_typed_help(root, help, "workflow", &declared)?;
    }
    Ok(())
}

fn validate_typed_help(
    root: &Path,
    contribution: &HelpContribution,
    subject_kind: &str,
    declared: &BTreeSet<&str>,
) -> Result<HelpIndex, Box<dyn Error>> {
    let index = parse_package_index(root, contribution, subject_kind)?;
    for entry in &index.entries {
        if entry
            .required_capabilities
            .iter()
            .any(|id| !declared.contains(id.as_str()))
        {
            return Err(format!("指南引用了 {subject_kind} 未声明的能力：{}", entry.id).into());
        }
        read_package_text(root, &entry.content_path)?;
    }
    Ok(index)
}

fn template_variables(template: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let mut variables = BTreeSet::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        if rest[..start].contains("}}") {
            return Err("提示词参数括号不配对".into());
        }
        let tail = &rest[start + 2..];
        let end = tail.find("}}").ok_or("提示词参数括号不配对")?;
        let name = &tail[..end];
        if name.is_empty() || name.contains('{') {
            return Err("提示词参数无效".into());
        }
        variables.insert(name.to_string());
        rest = &tail[end + 2..];
    }
    if rest.contains("}}") {
        return Err("提示词参数括号不配对".into());
    }
    Ok(variables)
}

pub(crate) fn validate_plugin_help(
    root: &Path,
    manifest: &PluginManifest,
) -> Result<(), Box<dyn Error>> {
    plugin_help_index(root, manifest).map(|_| ())
}

fn plugin_help_index(
    root: &Path,
    manifest: &PluginManifest,
) -> Result<Option<HelpIndex>, Box<dyn Error>> {
    let Some(contribution) = &manifest.contributes.help else {
        return Ok(None);
    };
    let index = parse_package_index(root, contribution, "plugin")?;
    let declared: BTreeSet<_> = manifest
        .capabilities
        .iter()
        .map(|capability| capability.id.as_str())
        .chain(manifest.capability_dependencies.iter().map(String::as_str))
        .collect();
    for entry in &index.entries {
        if entry
            .capability_refs
            .iter()
            .any(|id| !declared.contains(id.as_str()))
        {
            return Err(format!("指南引用了插件未声明的能力：{}", entry.id).into());
        }
        read_package_text(root, &entry.content_path)?;
    }
    Ok(Some(index))
}

/// Hash the installed Plugin payload in a stable order. This is host-derived
/// package identity, distinct from the per-guide `content_sha256`.
fn plugin_package_sha256(plugin: &PluginRegistryItem) -> Result<(String, String), Box<dyn Error>> {
    let package_root = plugin_execution_dir(plugin);
    let root = package_root.canonicalize()?;
    if !root.is_dir() {
        return Err("Plugin package root is not a directory".into());
    }
    if root.join("checksums.sha256").is_file() {
        let immutable = plugin_content_dir(plugin);
        if immutable != root && immutable.join("plugin.json").is_file() {
            crate::app::plugin_manager::verify_plugin_checksums(&immutable)?;
            let immutable_payload = package_payload_sha256(&immutable)?;
            let actual_payload = package_payload_sha256(&root)?;
            if actual_payload != immutable_payload {
                return Err("Plugin 当前投影与已安装不可变版本内容不一致".into());
            }
            // The lock's archive SHA is provenance, not proof of these current
            // unpacked bytes. Keep the host-observed payload identity explicit.
            return Ok((actual_payload, "installed_payload".into()));
        }
        // Development directories and legacy installs may not retain an archive.
        // In that case expose the current payload-tree SHA without claiming it is
        // the original Release archive digest.
        if !root.join("policy.json").is_file() {
            crate::app::plugin_manager::verify_plugin_checksums(&root)?;
        }
    }
    Ok((package_payload_sha256(&root)?, "installed_payload".into()))
}

fn package_payload_sha256(root: &Path) -> Result<String, Box<dyn Error>> {
    let root = root.canonicalize()?;
    if !root.is_dir() {
        return Err("Plugin package root is not a directory".into());
    }
    let mut files = Vec::new();
    let mut total = 0_u64;
    let mut scanned_files = 0_usize;
    for entry in walkdir::WalkDir::new(&root).follow_links(false) {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() {
            return Err("Plugin package contains a symbolic link".into());
        }
        if !metadata.is_file() {
            continue;
        }
        scanned_files += 1;
        if scanned_files > MAX_PACKAGE_DIGEST_FILES {
            return Err("Plugin package exceeds the help identity file limit".into());
        }
        let relative = entry
            .path()
            .strip_prefix(&root)?
            .to_string_lossy()
            .replace('\\', "/");
        if relative == "policy.json"
            || crate::app::local_package::is_packaging_metadata(&relative)
            || !crate::app::local_package::is_portable_payload_path(&relative)
        {
            continue;
        }
        let canonical = entry.path().canonicalize()?;
        if !canonical.starts_with(&root) {
            return Err("Plugin package file escapes its package root".into());
        }
        total = total
            .checked_add(metadata.len())
            .ok_or("Plugin package byte count overflow")?;
        if total > MAX_PACKAGE_DIGEST_BYTES || files.len() >= MAX_PACKAGE_DIGEST_FILES {
            return Err("Plugin package exceeds the help identity limits".into());
        }
        files.push((relative, canonical, metadata.len()));
    }
    if files.is_empty() {
        return Err("Plugin package has no portable files".into());
    }
    let digest = crate::workflow::package_payload_digest(&root)?;
    for (_, path, size) in files {
        if fs::metadata(path)?.len() != size {
            return Err("Plugin package changed during Help identity calculation".into());
        }
    }
    Ok(digest)
}

fn make_item(
    mut entry: HelpEntry,
    content: String,
    source_id: &str,
    source_name: &str,
    source_version: &str,
    source_kind: &str,
    package_sha256: Option<String>,
    source_blocker: Option<&str>,
    capabilities: &[CapabilityDescriptor],
) -> HelpItem {
    if source_kind == "core" {
        entry.subject_kind = "core".into();
    }
    let mut blockers = Vec::new();
    if let Some(reason) = source_blocker {
        blockers.push(reason.to_string());
    }
    let mut risks = BTreeSet::new();
    for id in &entry.required_capabilities {
        if let Some(capability) = capabilities.iter().find(|capability| &capability.id == id) {
            risks.insert(capability.risk_level.clone());
        } else {
            blockers.push(format!("当前上下文未发现能力：{id}"));
        }
    }
    let item_id = if entry.schema_version == 2 {
        format!("help:{}:{source_id}:{}", entry.subject_kind, entry.id)
    } else {
        format!("help:{source_id}:{}", entry.id)
    };
    let digest_input = format!(
        "{}\n{}",
        serde_json::to_string(&entry).unwrap_or_default(),
        content
    );
    let digest_input = format!(
        "{}\nsource={source_id}\nversion={source_version}\npackage_sha256={}",
        digest_input,
        package_sha256.as_deref().unwrap_or("")
    );
    let digest = format!("{:x}", Sha256::digest(digest_input.as_bytes()));
    HelpItem {
        id: item_id,
        source_id: source_id.to_string(),
        source_name: source_name.to_string(),
        source_version: source_version.to_string(),
        source_kind: source_kind.to_string(),
        source_state: if source_kind == "core" {
            "builtin"
        } else {
            "installed"
        }
        .into(),
        package_sha256_scope: package_sha256
            .as_ref()
            .map(|_| "installed_payload".to_string()),
        package_sha256,
        // Registration proves discovery, not credentials, runtime readiness or client exposure.
        status: if !blockers.is_empty() {
            "blocked"
        } else if entry.kind == "task" {
            "needs_check"
        } else {
            "readable"
        }
        .to_string(),
        blocked_reasons: blockers,
        content_sha256: digest,
        risk_levels: risks.into_iter().collect(),
        entry,
        content,
    }
}

fn core_content(path: &str) -> Result<String, Box<dyn Error>> {
    let text = match path {
        "getting-started.md" => include_str!("../resources/help/getting-started.md"),
        "projects.md" => include_str!("../resources/help/projects.md"),
        "ai-and-plugins.md" => include_str!("../resources/help/ai-and-plugins.md"),
        "approvals-and-results.md" => include_str!("../resources/help/approvals-and-results.md"),
        "troubleshooting.md" => include_str!("../resources/help/troubleshooting.md"),
        _ => return Err("内置帮助文件不存在".into()),
    };
    Ok(text.to_string())
}

pub(crate) fn catalog(
    capabilities: &[CapabilityDescriptor],
) -> Result<HelpCatalog, Box<dyn Error>> {
    let mut catalog = catalog_with_plugins(capabilities, scan_plugins()?)?;
    append_skill_help(&mut catalog, capabilities);
    append_workflow_help(&mut catalog, capabilities);
    catalog.generation = catalog_generation(&catalog.items, &catalog.issues)?;
    Ok(catalog)
}

fn catalog_with_plugins(
    capabilities: &[CapabilityDescriptor],
    plugins: Vec<PluginRegistryItem>,
) -> Result<HelpCatalog, Box<dyn Error>> {
    let mut items = Vec::new();
    let mut issues = Vec::new();
    for entry in parse_index(CORE_INDEX)?.entries {
        let content = core_content(&entry.content_path)?;
        items.push(make_item(
            entry,
            content,
            "core",
            "HiMind Agent",
            crate::VERSION,
            "core",
            None,
            None,
            capabilities,
        ));
    }
    for plugin in plugins {
        let root = plugin_execution_dir(&plugin);
        let manifest = match read_package_text(&root, "plugin.json")
            .and_then(|text| parse_plugin_manifest(&text).map_err(Into::into))
        {
            Ok(manifest) => manifest,
            // Virtual providers and built-in entries may not have package files.
            // A discovered installed/development Plugin with a bad package is an
            // issue, never a silently empty Help source.
            Err(_) if plugin.kind == "provider" || plugin.source == "builtin" => continue,
            Err(error) => {
                issues.push(json!({
                    "code":"plugin_manifest_invalid",
                    "subject_kind":"plugin",
                    "source_id":plugin.id,
                    "source_name":plugin.name,
                    "message":error.to_string()
                }));
                continue;
            }
        };
        if manifest.id != plugin.id || manifest.version != plugin.version {
            issues.push(json!({
                "code":"plugin_package_identity_changed",
                "subject_kind":"plugin",
                "source_id":plugin.id,
                "source_name":plugin.name,
                "message":"Plugin 当前包身份或版本与运行时快照不一致，请重试读取"
            }));
            continue;
        }
        let index = match plugin_help_index(&root, &manifest) {
            Ok(Some(index)) => index,
            Ok(None) => continue,
            Err(error) => {
                issues.push(json!({
                    "code":"plugin_help_contribution_invalid",
                    "subject_kind":"plugin",
                    "source_id":plugin.id,
                    "source_name":plugin.name,
                    "message":error.to_string()
                }));
                continue;
            }
        };
        let (package_sha256, package_sha256_scope) = match plugin_package_sha256(&plugin) {
            Ok(identity) => identity,
            Err(error) => {
                issues.push(json!({
                    "code":"plugin_package_identity_unavailable",
                    "subject_kind":"plugin",
                    "source_id":plugin.id,
                    "source_name":plugin.name,
                    "message":error.to_string()
                }));
                continue;
            }
        };
        let blocker = if !plugin.enabled {
            Some("插件未启用")
        } else if plugin.circuit_open {
            Some("插件调用暂被保护机制暂停")
        } else if plugin.error.is_some()
            || matches!(plugin.status.as_str(), "blocked" | "error" | "invalid")
        {
            Some("插件当前不可用，请查看插件详情")
        } else {
            None
        };
        let loaded = (|| -> Result<Vec<HelpItem>, Box<dyn Error>> {
            index
                .entries
                .into_iter()
                .map(|entry| {
                    let content = read_package_text(&root, &entry.content_path)?;
                    let mut item = make_item(
                        entry,
                        content,
                        &plugin.id,
                        &plugin.name,
                        &plugin.version,
                        if plugin.package_role == "application" {
                            "app"
                        } else {
                            "extension"
                        },
                        Some(package_sha256.clone()),
                        blocker,
                        capabilities,
                    );
                    item.package_sha256_scope = Some(package_sha256_scope.clone());
                    if plugin.development {
                        item.source_state = "development".into();
                        item.package_sha256_scope = Some("development_payload".into());
                    }
                    Ok(item)
                })
                .collect()
        })();
        match loaded {
            Ok(mut entries) => items.append(&mut entries),
            Err(error) => issues.push(json!({
                "code":"plugin_help_content_invalid",
                "subject_kind":"plugin",
                "source_id":plugin.id,
                "source_name":plugin.name,
                "message":error.to_string()
            })),
        }
    }
    let generation = catalog_generation(&items, &issues)?;
    Ok(HelpCatalog {
        schema_version: 1,
        generation,
        items,
        issues,
    })
}

fn catalog_generation(items: &[HelpItem], issues: &[Value]) -> Result<String, Box<dyn Error>> {
    Ok(format!(
        "sha256:{:x}",
        Sha256::digest(serde_json::to_vec(&json!({"items":items,"issues":issues}))?)
    ))
}

fn source_issue(catalog: &mut HelpCatalog, kind: &str, id: &str, error: impl std::fmt::Display) {
    catalog.issues.push(json!({"code":"help_source_invalid","subject_kind":kind,"source_id":id,"message":error.to_string()}));
}

fn append_package_help(
    catalog: &mut HelpCatalog,
    capabilities: &[CapabilityDescriptor],
    root: &Path,
    contribution: &HelpContribution,
    kind: &str,
    id: &str,
    name: &str,
    version: &str,
    development: bool,
    blocker: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let index = parse_package_index(root, contribution, kind)?;
    let package_sha = package_payload_sha256(root)?;
    let entries = index
        .entries
        .into_iter()
        .map(|entry| {
            let content = read_package_text(root, &entry.content_path)?;
            let mut item = make_item(
                entry,
                content,
                id,
                name,
                version,
                "extension",
                Some(package_sha.clone()),
                blocker,
                capabilities,
            );
            if development {
                item.source_state = "development".into();
                item.package_sha256_scope = Some("development_payload".into());
            }
            Ok(item)
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    // Do not retain a partially read package or race an update into an old identity.
    if package_payload_sha256(root)? != package_sha {
        return Err("帮助来源在读取时改变，请重试".into());
    }
    catalog.items.extend(entries);
    Ok(())
}

fn append_skill_help(catalog: &mut HelpCatalog, capabilities: &[CapabilityDescriptor]) {
    let store = crate::skill::store::SkillStore::new();
    let (records, issues) = match store.help_records() {
        Ok(records) => records,
        Err(error) => {
            source_issue(catalog, "skill", "", error);
            return;
        }
    };
    for (id, error) in issues {
        source_issue(catalog, "skill", &id, error);
    }
    for record in records {
        let manifest = &record.manifest;
        let Some(help) = &manifest.contributes.help else {
            continue;
        };
        let loaded = (|| -> Result<(), Box<dyn Error>> {
            let current =
                crate::skill::manifest::validate_skill_package_root(&record.version_root)?;
            if current.id != manifest.id || current.version != manifest.version {
                return Err("Skill 帮助来源与当前安装身份不一致".into());
            }
            if !record.development {
                crate::app::skill_manager::verify_checksums(&record.version_root)?;
                crate::app::skill_manager::verify_declared_contents(&record.version_root)?;
            }
            append_package_help(
                catalog,
                capabilities,
                &record.version_root,
                help,
                "skill",
                &manifest.id,
                &manifest.name,
                &manifest.version,
                record.development,
                None,
            )
        })();
        if let Err(error) = loaded {
            source_issue(catalog, "skill", &manifest.id, error);
        }
    }
}

fn append_workflow_help(catalog: &mut HelpCatalog, capabilities: &[CapabilityDescriptor]) {
    match crate::workflow::WorkflowStore::open_default_read_only() {
        Ok(store) => append_workflow_store(catalog, capabilities, &store),
        Err(error) => source_issue(catalog, "workflow", "", error),
    }
}

fn append_workflow_store(
    catalog: &mut HelpCatalog,
    capabilities: &[CapabilityDescriptor],
    store: &crate::workflow::WorkflowStore,
) {
    let loaded = store.list_with_issues();
    let (records, issues) = match loaded {
        Ok(records) => records,
        Err(error) => {
            source_issue(catalog, "workflow", "", error);
            return;
        }
    };
    for issue in issues {
        source_issue(catalog, "workflow", &issue.package_id, issue.message);
    }
    for record in records {
        let package = &record.package;
        let Some(help) = &package.contributes.help else {
            continue;
        };
        match crate::workflow::package_digest(&package.source_root) {
            Ok(digest) if digest == record.package_digest => {}
            _ => {
                source_issue(
                    catalog,
                    "workflow",
                    &package.id,
                    "当前工作流载荷与安装时冻结摘要不一致",
                );
                continue;
            }
        }
        let blocker = (!record.enabled).then_some("工作流未启用");
        if let Err(error) = append_package_help(
            catalog,
            capabilities,
            &package.source_root,
            help,
            "workflow",
            &package.id,
            &package.name,
            &package.version,
            record.development,
            blocker,
        ) {
            source_issue(catalog, "workflow", &package.id, error);
        }
    }
}

pub(crate) fn search(
    capabilities: &[CapabilityDescriptor],
    input: &Value,
) -> Result<Value, Box<dyn Error>> {
    let mut catalog = catalog(capabilities)?;
    let query = input["query"].as_str().unwrap_or("").trim().to_lowercase();
    let kind = input["kind"].as_str().unwrap_or("");
    let source = input["source"].as_str().unwrap_or("");
    catalog.items.retain(|item| {
        let haystack = format!(
            "{} {} {} {} {} {} {} {} {}",
            item.entry.title,
            item.entry.summary,
            item.source_name,
            item.entry.keywords.join(" "),
            item.entry.required_capabilities.join(" "),
            item.entry.question,
            item.entry.scenario,
            item.entry.expected_result,
            item.entry.limitations.join(" ")
        )
        .to_lowercase();
        (kind.is_empty() || item.entry.kind == kind)
            && (source.is_empty() || item.source_id == source)
            && query.split_whitespace().all(|word| haystack.contains(word))
    });
    let total = catalog.items.len();
    let limit = input["limit"].as_u64().unwrap_or(100).clamp(1, 200) as usize;
    let offset = input["offset"].as_u64().unwrap_or(0) as usize;
    let mut items = Vec::new();
    for item in catalog.items.into_iter().skip(offset).take(limit) {
        let mut summary = serde_json::to_value(item)?;
        for field in [
            "content_path",
            "prompt_template",
            "arguments_schema",
            "prerequisites",
            "expected_output",
        ] {
            summary.as_object_mut().unwrap().remove(field);
        }
        items.push(summary);
    }
    Ok(
        json!({"schema_version":1,"generation":catalog.generation,"items":items,"total":total,
        "next_offset":if offset.saturating_add(limit) < total { Some(offset + limit) } else { None },
        "issues":catalog.issues}),
    )
}

fn find_item(capabilities: &[CapabilityDescriptor], id: &str) -> Result<HelpItem, Box<dyn Error>> {
    catalog(capabilities)?
        .items
        .into_iter()
        .find(|item| item.id == id)
        .ok_or_else(|| "帮助条目不存在或已移除，请重新搜索".into())
}

pub(crate) fn get(
    capabilities: &[CapabilityDescriptor],
    input: &Value,
) -> Result<Value, Box<dyn Error>> {
    let item = find_item(
        capabilities,
        input["id"].as_str().ok_or("缺少帮助条目标识")?,
    )?;
    let content = item.content.clone();
    let mut result = serde_json::to_value(item)?;
    result["content"] = json!(content);
    Ok(result)
}

fn render_item(item: &HelpItem, arguments: &Value) -> Result<String, Box<dyn Error>> {
    if item.entry.kind != "task" {
        return Err("此帮助条目不是任务模板".into());
    }
    if serde_json::to_vec(arguments)?.len() > 64_000 {
        return Err("模板参数过长".into());
    }
    let validator = jsonschema::validator_for(&item.entry.arguments_schema)
        .map_err(|error| error.to_string())?;
    if !validator.is_valid(arguments) {
        return Err("请检查必填参数、格式和长度".into());
    }
    let properties = item.entry.arguments_schema["properties"]
        .as_object()
        .ok_or("模板参数声明无效")?;
    for (name, schema) in properties {
        if schema["format"] == "date" {
            if let Some(date) = arguments.get(name).and_then(Value::as_str) {
                chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
                    .map_err(|_| "日期无效，请使用 YYYY-MM-DD")?;
            }
        }
    }
    let values: BTreeMap<String, String> = properties
        .iter()
        .map(|(name, schema)| {
            let value = arguments
                .get(name)
                .or_else(|| schema.get("default"))
                .and_then(Value::as_str)
                .unwrap_or("");
            (name.clone(), value.to_string())
        })
        .collect();
    let mut text = String::new();
    let mut rest = item.entry.prompt_template.as_str();
    while let Some(start) = rest.find("{{") {
        text.push_str(&rest[..start]);
        let tail = &rest[start + 2..];
        let end = tail.find("}}").ok_or("提示词参数无效")?;
        // Substitute once. User text containing template syntax stays literal.
        text.push_str(values.get(&tail[..end]).ok_or("缺少模板参数")?);
        rest = &tail[end + 2..];
    }
    text.push_str(rest);
    if !item.entry.required_capabilities.is_empty() {
        text.push_str(&format!("\n\n参考指南：{}（{} v{}）。\n执行前请检查当前会话能否使用这些能力：{}。缺少条件时说明原因；按现有权限和审批执行。",
            item.entry.title, item.source_name, item.source_version, item.entry.required_capabilities.join("、")));
    }
    if text.chars().count() > MAX_PROMPT_CHARS {
        return Err("生成的提示词超过长度限制".into());
    }
    Ok(text)
}

fn requires_extension_workspace(item: &HelpItem) -> bool {
    item.entry
        .capability_refs
        .iter()
        .any(|id| id.starts_with("extension."))
}

fn mcp_prompt_visible(item: &HelpItem) -> bool {
    item.entry.kind == "task" && item.status != "blocked" && !requires_extension_workspace(item)
}

pub(crate) fn mcp_prompt_get_item(
    item: HelpItem,
    arguments: &Value,
) -> Result<Value, Box<dyn Error>> {
    if requires_extension_workspace(&item) {
        return Err("外部 MCP 客户端无法核实本次扩展工作区绑定；请复制指南到已绑定的 HiMind 扩展对话中，或按客户端能力自行适配。".into());
    }
    if item.entry.kind == "task" && item.status == "blocked" {
        return Err(format!("帮助任务当前不可用：{}", item.blocked_reasons.join("；")).into());
    }
    let text = render_item(&item, arguments)?;
    Ok(json!({"description":item.entry.summary,
        "messages":[{"role":"user","content":{"type":"text","text":text}}],
        "_meta":{"himind":{"sourceId":item.source_id,"sourceVersion":item.source_version,
            "packageSha256":item.package_sha256,"status":item.status,"contentSha256":item.content_sha256}}}))
}

pub(crate) fn render(
    capabilities: &[CapabilityDescriptor],
    input: &Value,
) -> Result<Value, Box<dyn Error>> {
    let item = find_item(
        capabilities,
        input["id"].as_str().ok_or("缺少帮助条目标识")?,
    )?;
    if let Some(expected) = input["expected_sha256"].as_str() {
        if expected != item.content_sha256 {
            return Err("指南版本已变化，请重新打开后生成".into());
        }
    }
    let text = render_item(&item, input.get("arguments").unwrap_or(&json!({})))?;
    Ok(
        json!({"id":item.id,"text":text,"status":item.status,"blocked_reasons":item.blocked_reasons,
        "source_id":item.source_id,"source_version":item.source_version,"content_sha256":item.content_sha256,
        "package_sha256":item.package_sha256,
        "package_sha256_scope":item.package_sha256_scope,
        "required_capabilities":item.entry.required_capabilities,"executed":false}),
    )
}

pub(crate) fn mcp_prompts(
    capabilities: &[CapabilityDescriptor],
) -> Result<Vec<Value>, Box<dyn Error>> {
    Ok(catalog(capabilities)?.items.into_iter().filter(mcp_prompt_visible).map(|item| {
        let required = item.entry.arguments_schema["required"].as_array().cloned().unwrap_or_default();
        let arguments: Vec<_> = item.entry.arguments_schema["properties"].as_object().into_iter()
            .flat_map(|fields| fields.iter()).map(|(name, schema)| json!({
                "name":name,"description":schema["title"].as_str().unwrap_or(name),
                "required":required.iter().any(|value| value.as_str() == Some(name.as_str()))
            })).collect();
        json!({"name":item.id,"title":item.entry.title,"description":item.entry.summary,"arguments":arguments,
            "_meta":{"himind":{"sourceId":item.source_id,"sourceVersion":item.source_version,
                "packageSha256":item.package_sha256,"status":item.status,"contentSha256":item.content_sha256}}})
    }).collect())
}

pub(crate) fn mcp_prompt_get(
    capabilities: &[CapabilityDescriptor],
    name: &str,
    arguments: &Value,
) -> Result<Value, Box<dyn Error>> {
    let item = find_item(capabilities, name)?;
    mcp_prompt_get_item(item, arguments)
}

#[tauri::command]
pub(crate) async fn help_request(
    state: tauri::State<'_, crate::app::commands::AgentState>,
    operation: String,
    input: Value,
) -> Result<Value, String> {
    if !matches!(operation.as_str(), "search" | "get" | "render") {
        return Err("不支持的帮助操作".to_string());
    }
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        gateway
            .invoke(
                &crate::capability::types::InvocationContext::tauri(),
                &format!("system.help.{operation}"),
                input,
            )
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests;
