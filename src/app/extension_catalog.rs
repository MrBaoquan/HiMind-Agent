//! Public extension catalog projection.
//!
//! The extension repository's `tooling/catalog` package is the reference for
//! field names, version ordering and generation. This module keeps the Agent
//! publication path on that same JSON contract while preserving catalog-level
//! metadata it does not own.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::error::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogIdentity {
    pub distribution_id: String,
    pub channel: String,
    pub catalog_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogMutation {
    pub bytes: Vec<u8>,
    pub changed: bool,
}

pub(crate) fn upsert(
    raw: Option<&[u8]>,
    identity: &CatalogIdentity,
    kind: &str,
    extension_id: &str,
    version: &str,
    entry: Value,
) -> Result<CatalogMutation, Box<dyn Error>> {
    if identity.distribution_id.trim().is_empty() {
        return Err("public extension catalog requires a repository distribution_id".into());
    }
    let mut catalog = match raw {
        Some(raw) => serde_json::from_slice::<Value>(raw)?,
        None => json!({
            "schema_version": 1,
            "source_id": "",
            "distribution_id": identity.distribution_id,
            "channel": normalized(&identity.channel, "stable"),
            "catalog_id": normalized(&identity.catalog_id, "public"),
            "generation": "",
            "plugins": [],
            "skills": [],
            "workflows": [],
            "feature_packs": [],
        }),
    };
    let object = catalog
        .as_object_mut()
        .ok_or("public extension catalog must be a JSON object")?;
    if object.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err("public extension catalog schema_version must be 1".into());
    }
    let channel = normalized(&identity.channel, "stable");
    let catalog_id = normalized(&identity.catalog_id, "public");
    if raw.is_some() {
        for (field, requested) in [
            ("distribution_id", identity.distribution_id.trim()),
            ("channel", channel),
            ("catalog_id", catalog_id),
        ] {
            if requested.is_empty() {
                continue;
            }
            let existing = object
                .get(field)
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    format!("public extension catalog is missing its declared {field}")
                })?;
            if existing != requested {
                return Err(format!(
                    "public extension catalog {field} does not match the selected distribution"
                )
                .into());
            }
        }
    }

    let (collection, id_field) = match kind {
        "plugin" => ("plugins", "plugin_id"),
        "skill" => ("skills", "skill_id"),
        "workflow" => ("workflows", "workflow_id"),
        _ => return Err(format!("unsupported public catalog kind: {kind}").into()),
    };
    if entry.get(id_field).and_then(Value::as_str) != Some(extension_id)
        || entry.get("version").and_then(Value::as_str) != Some(version)
    {
        return Err("catalog entry identity differs from the selected candidate".into());
    }
    validate_entry(kind, &entry)?;
    if object.get(collection).is_none() {
        object.insert(collection.to_string(), json!([]));
    }
    let items = object
        .get_mut(collection)
        .and_then(Value::as_array_mut)
        .ok_or_else(|| format!("public extension catalog {collection} must be an array"))?;
    let existing_index = items.iter().position(|item| {
        item.get(id_field).and_then(Value::as_str) == Some(extension_id)
            && item.get("version").and_then(Value::as_str) == Some(version)
    });
    match existing_index {
        Some(index) if items[index] == entry => {
            return Ok(CatalogMutation {
                bytes: compact_stable_catalog(catalog)?,
                changed: false,
            });
        }
        Some(index) => {
            let existing = &items[index];
            if existing.get("sha256") != entry.get("sha256")
                || existing.get("release_tag") != entry.get("release_tag")
            {
                return Err(format!("public catalog already contains a different immutable {kind} {extension_id}@{version}").into());
            }
            return Err(format!("public catalog entry {kind} {extension_id}@{version} differs from the immutable Release facts; stop and reconcile before retrying").into());
        }
        None => items.push(entry),
    }

    for name in ["plugins", "skills", "workflows"] {
        if object.get(name).is_none() {
            object.insert(name.to_string(), json!([]));
        }
        let values = object
            .get_mut(name)
            .and_then(Value::as_array_mut)
            .ok_or_else(|| format!("public extension catalog {name} must be an array"))?;
        let field = match name {
            "plugins" => "plugin_id",
            "skills" => "skill_id",
            _ => "workflow_id",
        };
        values.sort_by(|left, right| {
            let left_id = left.get(field).and_then(Value::as_str).unwrap_or_default();
            let right_id = right.get(field).and_then(Value::as_str).unwrap_or_default();
            left_id.cmp(right_id).then_with(|| {
                let left_version = left
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let right_version = right
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                compare_versions(right_version, left_version)
            })
        });
    }
    let generation = generation_for(catalog.as_object().unwrap())?;
    catalog
        .as_object_mut()
        .unwrap()
        .insert("generation".to_string(), json!(generation));
    Ok(CatalogMutation {
        bytes: compact_stable_catalog(catalog)?,
        changed: true,
    })
}

fn validate_entry(kind: &str, entry: &Value) -> Result<(), Box<dyn Error>> {
    for field in [
        "name",
        "version",
        "published_at",
        "file_name",
        "download_url",
        "release_tag",
    ] {
        if entry
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .is_empty()
        {
            return Err(format!("catalog entry is missing {field}").into());
        }
    }
    let id_field = match kind {
        "plugin" => "plugin_id",
        "skill" => "skill_id",
        _ => "workflow_id",
    };
    if entry
        .get(id_field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .is_empty()
    {
        return Err(format!("catalog entry is missing {id_field}").into());
    }
    if !entry
        .get("sha256")
        .and_then(Value::as_str)
        .is_some_and(valid_sha256)
    {
        return Err("catalog entry sha256 must be 64 hexadecimal characters".into());
    }
    if kind == "workflow" && !entry.get("extension_lock").is_some_and(Value::is_object) {
        return Err(
            "Workflow catalog entry must include the verified extension-lock object".into(),
        );
    }
    Ok(())
}

fn generation_for(catalog: &Map<String, Value>) -> Result<String, Box<dyn Error>> {
    let mut lines = Vec::new();
    for collection in ["plugins", "skills", "workflows"] {
        let entries = catalog
            .get(collection)
            .and_then(Value::as_array)
            .ok_or_else(|| format!("public extension catalog {collection} must be an array"))?;
        for entry in entries {
            let id = go_value(entry.get("plugin_id"))
                + &go_value(entry.get("skill_id"))
                + &go_value(entry.get("workflow_id"));
            lines.push(format!(
                "{}|{}|{}|{}",
                id,
                go_value(entry.get("version")),
                go_value(entry.get("published_at")),
                go_value(entry.get("sha256")),
            ));
        }
    }
    lines.sort();
    let digest = Sha256::digest(lines.join("\n").as_bytes());
    Ok(format!("sync-{}", hex_prefix(&digest, 16)))
}

fn go_value(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "<nil>".to_string(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(other) => other.to_string(),
    }
}

fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    let parse = |value: &str| {
        value
            .split(['-', '+'])
            .next()
            .unwrap_or_default()
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or_default())
            .collect::<Vec<_>>()
    };
    let left = parse(left);
    let right = parse(right);
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or_default();
        let b = right.get(index).copied().unwrap_or_default();
        match a.cmp(&b) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn normalized<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.trim().is_empty() {
        fallback
    } else {
        value.trim()
    }
}

fn compact_stable_catalog(value: Value) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = serde_json::to_vec_pretty(&value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn hex_prefix(bytes: &[u8], length: usize) -> String {
    bytes
        .iter()
        .take(length / 2)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> CatalogIdentity {
        CatalogIdentity {
            distribution_id: "owner/extensions".into(),
            channel: "stable".into(),
            catalog_id: "public".into(),
        }
    }

    fn workflow_entry(version: &str, sha: &str) -> Value {
        json!({
            "workflow_id": "com.himind.demo",
            "name": "演示流程",
            "description": "检查发布索引。",
            "version": version,
            "published_at": "2026-12-11T00:00:00Z",
            "min_agent_version": "0.3.95",
            "channel": "stable",
            "artifact_id": "github:workflow/com.himind.demo@1.0.0:com.himind.demo-1.0.0.hmwf",
            "file_name": "com.himind.demo-1.0.0.hmwf",
            "file_size": 10,
            "sha256": sha,
            "download_url": "https://example.invalid/workflow.hmwf",
            "release_tag": format!("workflow/com.himind.demo@{version}"),
            "extension_lock": {"schema_version":"extension_lock.v1"}
        })
    }

    #[test]
    fn upsert_adds_workflow_lock_preserves_root_metadata_and_is_idempotent() {
        let existing = br#"{"schema_version":1,"source_id":"source-1","distribution_id":"owner/extensions","channel":"stable","catalog_id":"public","generation":"old","plugins":[],"skills":[],"workflows":[],"feature_packs":[{"id":"keep"}],"unknown_root":"keep"}"#;
        let entry = workflow_entry("1.0.0", &"a".repeat(64));
        let first = upsert(
            Some(existing),
            &identity(),
            "workflow",
            "com.himind.demo",
            "1.0.0",
            entry.clone(),
        )
        .unwrap();
        assert!(first.changed);
        let parsed: Value = serde_json::from_slice(&first.bytes).unwrap();
        assert_eq!(parsed["unknown_root"], "keep");
        assert_eq!(parsed["source_id"], "source-1");
        assert_eq!(
            parsed["workflows"][0]["extension_lock"]["schema_version"],
            "extension_lock.v1"
        );
        assert!(parsed["generation"].as_str().unwrap().starts_with("sync-"));

        let second = upsert(
            Some(&first.bytes),
            &identity(),
            "workflow",
            "com.himind.demo",
            "1.0.0",
            entry,
        )
        .unwrap();
        assert!(!second.changed);
        assert_eq!(second.bytes, first.bytes);
    }

    #[test]
    fn upsert_rejects_same_immutable_version_with_different_digest_or_catalog_identity() {
        let first = upsert(
            None,
            &identity(),
            "workflow",
            "com.himind.demo",
            "1.0.0",
            workflow_entry("1.0.0", &"a".repeat(64)),
        )
        .unwrap();
        assert!(upsert(
            Some(&first.bytes),
            &identity(),
            "workflow",
            "com.himind.demo",
            "1.0.0",
            workflow_entry("1.0.0", &"b".repeat(64))
        )
        .unwrap_err()
        .to_string()
        .contains("immutable"));
        let mut wrong_identity = identity();
        wrong_identity.distribution_id = "other/distribution".into();
        assert!(upsert(
            Some(&first.bytes),
            &wrong_identity,
            "workflow",
            "com.himind.demo",
            "2.0.0",
            workflow_entry("2.0.0", &"c".repeat(64))
        )
        .is_err());
    }

    #[test]
    fn versions_sort_numerically_for_catalog_order() {
        assert_eq!(
            compare_versions("1.10.0", "1.9.0"),
            std::cmp::Ordering::Greater
        );
    }
}
