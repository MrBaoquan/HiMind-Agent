//! Versioned, package-owned help. Reading or rendering never invokes a task.
use crate::capability::plugin::{
    parse_plugin_manifest, plugin_execution_dir, scan_plugins, PluginManifest,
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
const CORE_INDEX: &str = include_str!("../resources/help/index.json");

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HelpContribution {
    pub schema_version: u32,
    pub entry: String,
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
    #[serde(rename(serialize = "local_id", deserialize = "id"))]
    id: String,
    kind: String,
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
    expected_output: String,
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
    let Some(contribution) = &manifest.contributes.help else {
        return Ok(());
    };
    if contribution.schema_version != 1 {
        return Err("不支持的插件帮助协议版本".into());
    }
    let index = parse_index(&read_package_text(root, &contribution.entry)?)?;
    let declared: BTreeSet<_> = manifest
        .capabilities
        .iter()
        .map(|capability| capability.id.as_str())
        .chain(manifest.capability_dependencies.iter().map(String::as_str))
        .collect();
    for entry in index.entries {
        if entry
            .required_capabilities
            .iter()
            .any(|id| !declared.contains(id.as_str()))
        {
            return Err(format!("指南引用了插件未声明的能力：{}", entry.id).into());
        }
        read_package_text(root, &entry.content_path)?;
    }
    Ok(())
}

fn make_item(
    entry: HelpEntry,
    content: String,
    source_id: &str,
    source_name: &str,
    source_version: &str,
    source_kind: &str,
    source_blocker: Option<&str>,
    capabilities: &[CapabilityDescriptor],
) -> HelpItem {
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
    let digest = format!(
        "{:x}",
        Sha256::digest(
            format!(
                "{}\n{}",
                serde_json::to_string(&entry).unwrap_or_default(),
                content
            )
            .as_bytes()
        )
    );
    HelpItem {
        id: format!("help:{source_id}:{}", entry.id),
        source_id: source_id.to_string(),
        source_name: source_name.to_string(),
        source_version: source_version.to_string(),
        source_kind: source_kind.to_string(),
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
            capabilities,
        ));
    }
    for plugin in scan_plugins()? {
        let root = plugin_execution_dir(&plugin);
        let manifest = match read_package_text(&root, "plugin.json")
            .and_then(|text| parse_plugin_manifest(&text).map_err(Into::into))
        {
            Ok(manifest) => manifest,
            // Virtual providers do not necessarily have a package on disk.
            Err(_) => continue,
        };
        let Some(contribution) = &manifest.contributes.help else {
            continue;
        };
        let loaded = (|| -> Result<Vec<HelpItem>, Box<dyn Error>> {
            validate_plugin_help(&root, &manifest)?;
            let index = parse_index(&read_package_text(&root, &contribution.entry)?)?;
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
            index
                .entries
                .into_iter()
                .map(|entry| {
                    let content = read_package_text(&root, &entry.content_path)?;
                    Ok(make_item(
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
                        blocker,
                        capabilities,
                    ))
                })
                .collect()
        })();
        match loaded {
            Ok(mut entries) => items.append(&mut entries),
            Err(error) => issues.push(json!({"source_id":plugin.id,"source_name":plugin.name,"message":error.to_string()})),
        }
    }
    let generation = format!(
        "sha256:{:x}",
        Sha256::digest(serde_json::to_vec(&json!({"items":items,"issues":issues}))?)
    );
    Ok(HelpCatalog {
        schema_version: 1,
        generation,
        items,
        issues,
    })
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
            "{} {} {} {} {}",
            item.entry.title,
            item.entry.summary,
            item.source_name,
            item.entry.keywords.join(" "),
            item.entry.required_capabilities.join(" ")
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
        "required_capabilities":item.entry.required_capabilities,"executed":false}),
    )
}

pub(crate) fn mcp_prompts(
    capabilities: &[CapabilityDescriptor],
) -> Result<Vec<Value>, Box<dyn Error>> {
    Ok(catalog(capabilities)?.items.into_iter().filter(|item| item.entry.kind == "task").map(|item| {
        let required = item.entry.arguments_schema["required"].as_array().cloned().unwrap_or_default();
        let arguments: Vec<_> = item.entry.arguments_schema["properties"].as_object().into_iter()
            .flat_map(|fields| fields.iter()).map(|(name, schema)| json!({
                "name":name,"description":schema["title"].as_str().unwrap_or(name),
                "required":required.iter().any(|value| value.as_str() == Some(name.as_str()))
            })).collect();
        json!({"name":item.id,"title":item.entry.title,"description":item.entry.summary,"arguments":arguments,
            "_meta":{"himind":{"sourceId":item.source_id,"sourceVersion":item.source_version,
                "status":item.status,"contentSha256":item.content_sha256}}})
    }).collect())
}

pub(crate) fn mcp_prompt_get(
    capabilities: &[CapabilityDescriptor],
    name: &str,
    arguments: &Value,
) -> Result<Value, Box<dyn Error>> {
    let item = find_item(capabilities, name)?;
    let text = render_item(&item, arguments)?;
    Ok(json!({"description":item.entry.summary,
        "messages":[{"role":"user","content":{"type":"text","text":text}}],
        "_meta":{"himind":{"sourceId":item.source_id,"sourceVersion":item.source_version,
            "status":item.status,"contentSha256":item.content_sha256}}}))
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
