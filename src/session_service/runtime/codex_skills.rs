//! Active Codex CLI skills come from the owning app-server, never a local guess.
use super::codex_rpc::Rpc;
use crate::session_service::conversation_skills::SkillReference;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

#[derive(Clone, Debug)]
pub(crate) struct Skill {
    pub name: String,
    pub path: String,
    pub description: String,
    pub display_name: String,
    pub scope: String,
    pub mcp_dependencies: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SkillSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub display_name: String,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<crate::session_service::conversation_skills::PackageReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
}

impl From<&Skill> for SkillSummary {
    fn from(skill: &Skill) -> Self {
        Self {
            id: skill.id(),
            name: skill.name.clone(),
            description: skill.description.clone(),
            display_name: skill.display_name.clone(),
            scope: skill.scope.clone(),
            package: None,
            version: None,
            source: None,
            blocked_reason: None,
        }
    }
}

impl Skill {
    fn id(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(json!([self.scope, self.name, self.path]).to_string())
        )
    }

    pub(in crate::session_service) fn revision(&self) -> Result<String, String> {
        const MAX_SKILL_BYTES: u64 = 512 * 1024;
        let error = "CODEX_SKILL_REFERENCE_STALE";
        let path = Path::new(&self.path).canonicalize().map_err(|_| error)?;
        let metadata = path.metadata().map_err(|_| error)?;
        if path.file_name().and_then(|name| name.to_str()) != Some("SKILL.md")
            || !metadata.is_file()
            || metadata.len() > MAX_SKILL_BYTES
        {
            return Err(error.into());
        }
        let file = std::fs::File::open(&path).map_err(|_| error)?;
        let mut body = Vec::new();
        file.take(MAX_SKILL_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|_| error)?;
        if body.len() as u64 > MAX_SKILL_BYTES {
            return Err(error.into());
        }
        let mut hash = Sha256::new();
        hash.update(path.to_string_lossy().as_bytes());
        hash.update([0]);
        hash.update(body);
        Ok(format!("{:x}", hash.finalize()))
    }
}

pub(crate) fn valid_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn validate_references(references: &[SkillReference]) -> Result<(), String> {
    let mut ids = HashSet::new();
    if references.len() > 8
        || references.iter().any(|reference| {
            !reference.is_native()
                || !valid_id(&reference.id)
                || !valid_id(&reference.revision)
                || !valid_skill_name(&reference.name)
                || !ids.insert(&reference.id)
        })
    {
        return Err("CODEX_SKILL_REFERENCE_INVALID".into());
    }
    Ok(())
}

pub(super) fn select(rpc: &Rpc, workspace: &str, id: &str) -> Result<SkillReference, String> {
    if !valid_id(id) {
        return Err("CODEX_SKILL_REFERENCE_INVALID".into());
    }
    let skill = available(rpc, workspace, true)?
        .into_iter()
        .find(|skill| skill.id() == id)
        .ok_or("CODEX_SKILL_REFERENCE_STALE")?;
    let (revision, native_package) =
        super::super::conversation_skills::native_identity(workspace, &skill)?;
    Ok(SkillReference {
        id: id.into(),
        name: skill.name,
        revision,
        package: None,
        native_package,
    })
}

fn safe_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

pub(crate) fn valid_skill_name(name: &str) -> bool {
    safe_text(name, 160)
        && name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
}

pub(crate) fn available(
    rpc: &Rpc,
    workspace: &str,
    force_reload: bool,
) -> Result<Vec<Skill>, String> {
    let response = rpc.call(
        "skills/list",
        json!({"cwds":[workspace],"forceReload":force_reload}),
    )?;
    let entries = response["data"]
        .as_array()
        .filter(|items| items.len() <= 16)
        .ok_or("CODEX_SKILL_CATALOG_INVALID")?;
    let mut identities = HashSet::new();
    let mut available = Vec::new();
    for entry in entries {
        if crate::workspace_registry::normalize_path(entry["cwd"].as_str().unwrap_or_default())
            .ok()
            .is_none_or(|cwd| !crate::workspace_registry::paths_equal(&cwd, workspace))
        {
            continue;
        }
        let skills = entry["skills"]
            .as_array()
            .filter(|skills| skills.len() <= 512)
            .ok_or("CODEX_SKILL_CATALOG_INVALID")?;
        for skill in skills
            .iter()
            .filter(|skill| skill["enabled"] == true && skill["userInvocable"] != false)
        {
            let (Some(name), Some(path)) = (skill["name"].as_str(), skill["path"].as_str()) else {
                return Err("CODEX_SKILL_CATALOG_INVALID".into());
            };
            if !valid_skill_name(name) {
                continue;
            }
            if !safe_text(path, 4096) || !Path::new(path).is_absolute() {
                return Err("CODEX_SKILL_CATALOG_INVALID".into());
            }
            let description = skill
                .pointer("/interface/shortDescription")
                .and_then(Value::as_str)
                .or_else(|| skill["shortDescription"].as_str())
                .or_else(|| skill["description"].as_str())
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let display_name = skill
                .pointer("/interface/displayName")
                .and_then(Value::as_str)
                .filter(|value| safe_text(value, 160))
                .unwrap_or(name);
            let scope = skill["scope"]
                .as_str()
                .filter(|scope| matches!(*scope, "user" | "repo" | "system" | "admin"))
                .ok_or("CODEX_SKILL_CATALOG_INVALID")?
                .to_owned();
            if !identities.insert((scope.clone(), name.to_owned(), path.to_owned())) {
                continue;
            }
            available.push(Skill {
                name: name.to_owned(),
                path: path.to_owned(),
                description: description
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(240)
                    .collect(),
                display_name: display_name.to_owned(),
                scope,
                mcp_dependencies: skill
                    .pointer("/dependencies/tools")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|tool| tool["type"] == "mcp")
                    .filter_map(|tool| {
                        tool["value"]
                            .as_str()
                            .filter(|value| valid_skill_name(value))
                    })
                    .take(32)
                    .map(str::to_owned)
                    .collect(),
            });
        }
    }
    Ok(available)
}

pub(crate) fn catalog(
    rpc: &Rpc,
    workspace: &str,
    force_reload: bool,
) -> Result<Vec<SkillSummary>, String> {
    let skills = available(rpc, workspace, force_reload)?;
    let mut summaries = skills.iter().map(SkillSummary::from).collect::<Vec<_>>();
    super::super::conversation_skills::annotate_native(workspace, &skills, &mut summaries);
    Ok(summaries)
}

pub(crate) fn turn_input(
    rpc: &Rpc,
    workspace: &str,
    content: &str,
    images: &[String],
    references: &[SkillReference],
) -> Result<Value, String> {
    validate_references(references)?;
    let catalog = available(rpc, workspace, true).map_err(|_| "CODEX_SKILL_CATALOG_UNAVAILABLE")?;
    let mut parts = if content.trim().is_empty() && images.is_empty() {
        Vec::new()
    } else {
        super::codex_images::turn_input(content, images)
            .map_err(str::to_owned)?
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    for reference in references {
        let skill = catalog
            .iter()
            .find(|skill| skill.name == reference.name && skill.id() == reference.id)
            .ok_or("CODEX_SKILL_REFERENCE_STALE")?;
        let (revision, package) =
            super::super::conversation_skills::native_identity(workspace, skill)?;
        if revision != reference.revision || package != reference.native_package {
            return Err("CODEX_SKILL_REFERENCE_STALE".into());
        }
        parts.push(json!({"type":"skill","name":skill.name,"path":skill.path}));
    }
    Ok(json!(parts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_summaries_never_include_native_paths() {
        let skill = Skill {
            name: "review".into(),
            path: "C:/users/me/.agents/skills/review/SKILL.md".into(),
            description: "Review changes".into(),
            display_name: "Code review".into(),
            scope: "repo".into(),
            mcp_dependencies: Vec::new(),
        };
        let value = serde_json::to_value(SkillSummary::from(&skill)).unwrap();
        assert_eq!(value["name"], "review");
        assert_eq!(value["display_name"], "Code review");
        assert_eq!(value["scope"], "repo");
        assert!(valid_id(value["id"].as_str().unwrap()));
        assert!(value.get("path").is_none());
    }

    #[test]
    fn skill_names_are_safe_single_tokens() {
        for name in ["review", "multi-step.v2", "skill:review"] {
            assert!(valid_skill_name(name));
        }
        for name in [" spaced", "has space", "path/skill", "line\nbreak"] {
            assert!(!valid_skill_name(name));
        }
    }
}
