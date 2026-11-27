//! Host projection of a native bundled Code Mode model. This checks directory
//! semantics; executable/bundle provenance remains the host launcher's duty.
use serde_json::{json, Value};

const REJECTED: &str = "CODEX_PROPOSAL_MODEL_CATALOG_REJECTED";
const MAX_BYTES: usize = 2 * 1024 * 1024;
const DISABLED_INSTRUCTIONS: [&str; 3] = [
    "include_skills_usage_instructions",
    "include_plugin_usage_instructions",
    "include_apps_usage_instructions",
];

/// Take metadata only from the host's bounded native --bundled response. Do
/// not change the approved model or claim this projection proves its origin.
pub(in crate::runtime::codex_candidate) fn project(
    native_bundle: &[u8],
    model: &str,
) -> Result<Vec<u8>, &'static str> {
    let bundle = parse(native_bundle)?;
    let models = bundle["models"].as_array().ok_or(REJECTED)?;
    let mut matching = models.iter().filter(|row| row["slug"] == model);
    let mut selected = matching.next().cloned().ok_or(REJECTED)?;
    if matching.next().is_some()
        || selected["tool_mode"] != "code_mode_only"
        || selected["shell_type"] != "unified_exec"
    {
        return Err(REJECTED);
    }
    selected["apply_patch_tool_type"] = Value::Null;
    // This native metadata is a non-nullable format enum, not an enable flag.
    // Preserve it; effective web_search and supports_search_tool disable search.
    selected["experimental_supported_tools"] = json!([]);
    selected["supports_search_tool"] = json!(false);
    for key in DISABLED_INSTRUCTIONS {
        selected[key] = json!(false);
    }
    let bytes = serde_json::to_vec(&json!({"models":[selected]})).map_err(|_| REJECTED)?;
    validate(&bytes, model)?;
    Ok(bytes)
}

fn parse(bytes: &[u8]) -> Result<Value, &'static str> {
    if bytes.len() > MAX_BYTES {
        return Err(REJECTED);
    }
    serde_json::from_slice(bytes).map_err(|_| REJECTED)
}

pub(super) fn validate(bytes: &[u8], model: &str) -> Result<(), &'static str> {
    let bundle = parse(bytes)?;
    if bundle.as_object().is_none_or(|object| object.len() != 1) || !super::super::bounded_id(model)
    {
        return Err(REJECTED);
    }
    let rows = bundle["models"].as_array().ok_or(REJECTED)?;
    let [row] = rows.as_slice() else {
        return Err(REJECTED);
    };
    if row["slug"] != model
        || row["tool_mode"] != "code_mode_only"
        || row["shell_type"] != "unified_exec"
        || !row.get("apply_patch_tool_type").is_some_and(Value::is_null)
        || !row["web_search_tool_type"]
            .as_str()
            .is_some_and(|kind| matches!(kind, "text" | "text_and_image"))
        || row["experimental_supported_tools"]
            .as_array()
            .is_none_or(|tools| !tools.is_empty())
        || row["supports_search_tool"].as_bool() != Some(false)
        || DISABLED_INSTRUCTIONS
            .iter()
            .any(|key| row[*key].as_bool() != Some(false))
    {
        return Err(REJECTED);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle() -> Value {
        json!({"models":[{"slug":"approved-model","tool_mode":"code_mode_only",
            "shell_type":"unified_exec","display_name":"Keep native metadata",
            "context_window":1000,"apply_patch_tool_type":"freeform",
            "web_search_tool_type":"text_and_image","experimental_supported_tools":["extra"],
            "supports_search_tool":true,"include_skills_usage_instructions":true}]})
    }

    #[test]
    fn projection_preserves_metadata_and_removes_extra_model_tools() {
        let native = serde_json::to_vec(&bundle()).unwrap();
        let projection = project(&native, "approved-model").unwrap();
        validate(&projection, "approved-model").unwrap();
        let projected: Value = serde_json::from_slice(&projection).unwrap();
        assert_eq!(projected["models"][0]["context_window"], 1000);
        assert_eq!(
            projected["models"][0]["web_search_tool_type"],
            "text_and_image"
        );
        assert_eq!(
            projected["models"][0]["display_name"],
            "Keep native metadata"
        );
        assert!(validate(&native, "approved-model").is_err());
    }

    #[test]
    fn native_selection_must_be_unique_and_already_code_mode_only() {
        for native in [
            json!({"models":[]}),
            json!({"models":[bundle()["models"][0].clone(),bundle()["models"][0].clone()]}),
            json!({"models":[{"slug":"approved-model","tool_mode":"direct","shell_type":"unified_exec"}]}),
            json!({"models":[{"slug":"approved-model","tool_mode":"code_mode_only","shell_type":"shell_command"}]}),
            json!({"models":[{"slug":"other-model","tool_mode":"code_mode_only","shell_type":"unified_exec"}]}),
        ] {
            assert!(project(&serde_json::to_vec(&native).unwrap(), "approved-model").is_err());
        }
    }

    #[test]
    fn capture_rejects_wrong_model_extra_rows_and_reenabled_capabilities() {
        let projected = project(&serde_json::to_vec(&bundle()).unwrap(), "approved-model").unwrap();
        let good: Value = serde_json::from_slice(&projected).unwrap();
        assert!(validate(&projected, "other-model").is_err());
        for (key, value) in [
            ("slug", json!("other-model")),
            ("tool_mode", json!("direct")),
            ("shell_type", json!("shell_command")),
            ("apply_patch_tool_type", json!("freeform")),
            ("web_search_tool_type", Value::Null),
            ("experimental_supported_tools", json!(["extra"])),
            ("supports_search_tool", json!(true)),
            ("include_skills_usage_instructions", json!(true)),
            ("include_plugin_usage_instructions", json!(true)),
            ("include_apps_usage_instructions", json!(true)),
        ] {
            let mut changed = good.clone();
            changed["models"][0][key] = value;
            assert!(
                validate(&serde_json::to_vec(&changed).unwrap(), "approved-model").is_err(),
                "{key}"
            );
        }
        let mut extra = good.clone();
        extra["models"]
            .as_array_mut()
            .unwrap()
            .push(good["models"][0].clone());
        assert!(validate(&serde_json::to_vec(&extra).unwrap(), "approved-model").is_err());
        assert!(validate(&vec![b' '; MAX_BYTES + 1], "approved-model").is_err());
    }
}
