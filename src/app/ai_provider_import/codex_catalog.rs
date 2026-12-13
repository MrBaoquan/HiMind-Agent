//! Project the installed Codex bundle, never the last provider's models_cache.json.
use super::{custom_codex_model, is_codex_native_model};
use crate::api::ai::{
    choose_default_reasoning_effort, normalize_reasoning_efforts, AIModelMetadata,
};
use crate::runtime::{acp::Executable, codex, codex_candidate};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::error::Error;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Bundle {
    rows: BTreeMap<String, Value>,
    extended: HashSet<String>,
}

pub(super) struct Contract {
    pub efforts: Vec<String>,
    pub default: String,
}

pub(super) struct Projection {
    pub catalog: Option<String>,
    pub contracts: BTreeMap<String, Contract>,
}

fn levels(row: &Value) -> Vec<String> {
    row["supported_reasoning_levels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["effort"].as_str().map(str::to_owned))
        .collect()
}

impl Bundle {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut result = Self::default();
        let root: Value = serde_json::from_slice(bytes).ok()?;
        for row in root.get("models")?.as_array()? {
            let slug = row["slug"].as_str()?.trim();
            if slug.is_empty() || result.rows.contains_key(slug) {
                return None;
            }
            for effort in levels(row) {
                if matches!(effort.as_str(), "max" | "ultra") {
                    result.extended.insert(effort);
                }
            }
            result.rows.insert(slug.to_owned(), row.clone());
        }
        (!result.rows.is_empty()).then_some(result)
    }

    fn contract(&self, native: Option<&Value>, metadata: Option<&AIModelMetadata>) -> Contract {
        let native_levels = native.map(levels).unwrap_or_default();
        let declared = metadata.filter(|m| {
            !m.reasoning_efforts.is_empty() && (!m.reasoning_inferred || native.is_none())
        });
        let mut efforts = match declared {
            Some(m) => normalize_reasoning_efforts(&m.reasoning_efforts)
                .into_iter()
                .filter(|level| {
                    if native.is_some() {
                        return native_levels.contains(level);
                    }
                    // Older parsers reject the whole file on one unknown enum value.
                    matches!(
                        level.as_str(),
                        "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
                    ) || self.extended.contains(level)
                })
                .collect(),
            None => native_levels,
        };
        if efforts.is_empty() {
            efforts.push("none".into());
        }
        let requested = declared
            .map(|m| m.default_reasoning_effort.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| native?.get("default_reasoning_level")?.as_str())
            .unwrap_or("");
        let default = choose_default_reasoning_effort(&efforts, requested);
        Contract { efforts, default }
    }

    pub(super) fn project(
        &self,
        models: &[String],
        metadata: &BTreeMap<String, AIModelMetadata>,
    ) -> Result<Projection, Box<dyn Error>> {
        let mut rows = Vec::new();
        let mut contracts = BTreeMap::new();
        let mut replace = false;
        for (index, model) in models.iter().enumerate() {
            let info = metadata.get(model).or_else(|| {
                metadata
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(model))
                    .map(|(_, m)| m)
            });
            let upstream = info
                .and_then(|m| m.upstream_model.as_ref())
                .unwrap_or(model);
            let native = self.rows.get(upstream);
            let contract = self.contract(native, info);
            if let Some(row) = native {
                let mut entry = row.clone();
                if model != upstream {
                    entry["slug"] = json!(model);
                    entry["display_name"] = json!(model);
                    replace = true;
                }
                if contract.efforts != levels(row)
                    || row["default_reasoning_level"] != contract.default
                {
                    replace = true;
                    entry["default_reasoning_level"] = json!(contract.default);
                    let items = row["supported_reasoning_levels"].as_array();
                    let selected =
                        contract
                            .efforts
                            .iter()
                            .map(|effort| {
                                items.and_then(|rows| rows.iter().find(|v| v["effort"] == *effort))
                            .cloned().unwrap_or_else(|| json!({
                                "effort": effort,
                                "description": super::codex_reasoning_description(effort)
                            }))
                            })
                            .collect();
                    entry["supported_reasoning_levels"] = Value::Array(selected);
                }
                rows.push(entry);
            } else {
                let legacy_native =
                    self.rows.is_empty() && model == upstream && is_codex_native_model(model);
                replace |= !legacy_native
                    || info
                        .is_some_and(|m| !m.reasoning_inferred && !m.reasoning_efforts.is_empty());
                rows.push(custom_codex_model(model, index, info, &contract));
            }
            contracts.insert(model.clone(), contract);
        }
        if !replace && self.rows.is_empty() {
            contracts.clear();
        }
        let catalog = if replace {
            Some(serde_json::to_string_pretty(&json!({"models":rows}))?)
        } else {
            None
        };
        Ok(Projection { catalog, contracts })
    }
}

// Register Desktop against its own bundle. The runtime selection cache and npm
// CLI can both be older than the installed MSIX, even on the same machine.
#[cfg(windows)]
fn desktop_executable() -> Option<Executable> {
    let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let path = crate::runtime::process::verify_command(shell.as_os_str(), &[
        "-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-AppxPackage -Name OpenAI.Codex -ErrorAction Stop | Where-Object PackageFamilyName -eq 'OpenAI.Codex_2p2nqsd0c76g0' | Select-Object -First 1 -ExpandProperty InstallLocation",
    ]).ok()?;
    let root = std::path::Path::new(path.trim());
    if !root.is_absolute() {
        return None;
    }
    Executable::capture(root.join("app/resources/codex.exe").to_str()?).ok()
}

fn probe() -> Option<Bundle> {
    let start = Instant::now();
    let canceled = || Ok(start.elapsed() >= Duration::from_secs(8));
    #[cfg(windows)]
    let desktop = if std::env::var_os("HIMIND_CODEX_EXECUTABLE").is_none_or(|v| v.is_empty()) {
        desktop_executable()
    } else {
        None
    };
    #[cfg(not(windows))]
    let desktop: Option<Executable> = None;
    let executable = match desktop {
        Some(exe) => exe,
        None => {
            codex::resolve_codex_installation_with_cancel(&canceled)
                .ok()?
                .executable
        }
    };
    let bytes =
        codex_candidate::read_bundled_catalog(executable.path().as_os_str(), &canceled).ok()?;
    executable.validate().ok()?;
    Bundle::parse(&bytes)
}

pub(super) fn installed_bundle() -> Arc<Bundle> {
    // Ordinary store/adapter tests must not depend on the host's installation.
    if cfg!(test) {
        return Arc::new(Bundle::default());
    }
    static CACHE: OnceLock<Mutex<Option<(Instant, Arc<Bundle>)>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((checked, bundle)) = cache.as_ref() {
        if checked.elapsed() < Duration::from_secs(30) {
            return Arc::clone(bundle);
        }
    }
    let bundle = Arc::new(probe().unwrap_or_default());
    *cache = Some((Instant::now(), Arc::clone(&bundle)));
    bundle
}

pub(super) fn reasoning_preview(
    bundle: &Bundle,
    models: &[String],
    configured: &BTreeMap<String, AIModelMetadata>,
    discovered: &BTreeMap<String, AIModelMetadata>,
) -> Result<Value, Box<dyn Error>> {
    let mut metadata = configured.clone();
    super::merge_discovered_metadata(models, &mut metadata, discovered.clone());
    super::fill_known_model_metadata(models, &mut metadata);
    let projection = bundle.project(models, &metadata)?;
    let rows = projection.contracts.into_iter().map(|(model, contract)| {
        let source = if configured.get(&model).is_some_and(|info| info.supports_reasoning()) {
            "manual"
        } else if discovered.get(&model).is_some_and(|info| info.supports_reasoning()) {
            "provider"
        } else if bundle.rows.get(&model).is_some_and(|row| !levels(row).is_empty())
            || metadata.get(&model).is_some_and(|info| info.supports_reasoning())
        {
            "recognized"
        } else {
            "undeclared"
        };
        (model, json!({ "source": source, "efforts": contract.efforts, "default": contract.default }))
    }).collect::<BTreeMap<_, _>>();
    Ok(json!({ "models": rows }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle() -> Bundle {
        let levels = ["low", "medium", "high", "xhigh", "max", "ultra"]
            .map(|effort| json!({"effort":effort, "description":"native"}));
        let root = json!({"models":[
            {"slug":"gpt-6.2-sol", "default_reasoning_level":"low", "supported_reasoning_levels":levels, "tool_mode":"code_mode_only", "context_window":500000, "future":{"keep":true}},
            {"slug":"other", "default_reasoning_level":"low", "supported_reasoning_levels":[{"effort":"low"}]}
        ]});
        Bundle::parse(&serde_json::to_vec(&root).unwrap()).unwrap()
    }

    #[test]
    fn mixed_keeps_native_row_and_only_declared_models() {
        let b = bundle();
        let models = ["gpt-6.2-sol".to_owned(), "gpt-6.3-astra".to_owned()];
        let info = AIModelMetadata {
            reasoning_inferred: true,
            reasoning_efforts: vec!["low".into(), "high".into()],
            ..Default::default()
        };
        let metadata = [(models[0].clone(), info)].into();
        assert!(b
            .project(&models[..1], &metadata)
            .unwrap()
            .catalog
            .is_none());
        let p = b.project(&models, &metadata).unwrap();
        let doc: Value = serde_json::from_str(&p.catalog.unwrap()).unwrap();
        assert_eq!(doc["models"].as_array().unwrap().len(), 2);
        assert_eq!(doc["models"][0], b.rows[&models[0]]);
        assert_eq!(p.contracts[&models[0]].efforts.len(), 6);
        assert_eq!(p.contracts[&models[1]].efforts, ["none"]);
        assert!(Bundle::parse(br#"{"models":[{"slug":"x"},{"slug":"x"}]}"#).is_none());
    }

    #[test]
    fn reasoning_preview_uses_same_contract_as_codex_registration() {
        let bundle = bundle();
        let models = ["gpt-6.2-sol".to_owned(), "gpt-6.3-astra".to_owned()];
        let configured = crate::api::ai::parse_provider_model_metadata(&json!({"data":[{
            "id": models[0], "reasoning_efforts": ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"],
        }]}));
        let preview = reasoning_preview(&bundle, &models, &configured, &BTreeMap::new()).unwrap();
        assert_eq!(preview["models"][&models[0]]["source"], "manual");
        assert_eq!(
            preview["models"][&models[0]]["efforts"],
            json!(["low", "medium", "high", "xhigh", "max", "ultra"])
        );
        assert_eq!(preview["models"][&models[1]]["source"], "undeclared");
        assert_eq!(preview["models"][&models[1]]["efforts"], json!(["none"]));

        let discovered = crate::api::ai::parse_provider_model_metadata(&json!({"data":[{
            "id": models[1], "supported_reasoning_efforts": ["high", "future"], "default_reasoning_effort": "high",
        }]}));
        let preview = reasoning_preview(&bundle, &models, &BTreeMap::new(), &discovered).unwrap();
        assert_eq!(preview["models"][&models[0]]["source"], "recognized");
        assert_eq!(
            preview["models"][&models[1]],
            json!({"source":"provider", "efforts":["high"], "default":"high"})
        );
    }

    #[test]
    fn provider_limits_native_and_explicit_alias_preserves_upstream() {
        let b = bundle();
        let mut metadata = crate::api::ai::parse_provider_model_metadata(&json!({"data":[{
            "id":"gpt-6.2-sol", "supportedReasoningEfforts":[{"reasoningEffort":"high"},{"reasoningEffort":"max"},{"reasoningEffort":"unknown"}], "defaultReasoningEffort":"max", "reasoningEffort":"low"
        }]}));
        let p = b.project(&["gpt-6.2-sol".into()], &metadata).unwrap();
        let root: Value = serde_json::from_str(&p.catalog.unwrap()).unwrap();
        assert_eq!(levels(&root["models"][0]), ["high", "max"]);
        assert_eq!(root["models"][0]["default_reasoning_level"], "max");
        assert_eq!(
            root["models"][0]["supported_reasoning_levels"][0]["description"],
            "native"
        );
        metadata.insert(
            "service/alias".into(),
            AIModelMetadata {
                upstream_model: Some("gpt-6.2-sol".into()),
                ..Default::default()
            },
        );
        let alias = b.project(&["service/alias".into()], &metadata).unwrap();
        let root: Value = serde_json::from_str(&alias.catalog.unwrap()).unwrap();
        assert_eq!(root["models"][0]["slug"], "service/alias");
        assert_eq!(root["models"][0]["tool_mode"], "code_mode_only");
        assert_eq!(levels(&root["models"][0]).len(), 6);
    }

    #[test]
    fn custom_extended_levels_require_parser_evidence() {
        let metadata = crate::api::ai::parse_provider_model_metadata(&json!({"models":[{
            "id":"new", "capabilities":{"supported_reasoning_efforts":["max","ultra","future"]}, "default_reasoning_effort":"max"
        }]}));
        let current = bundle().project(&["new".into()], &metadata).unwrap();
        assert_eq!(current.contracts["new"].efforts, ["max", "ultra"]);
        let legacy = Bundle::default()
            .project(&["new".into()], &metadata)
            .unwrap();
        assert_eq!(legacy.contracts["new"].efforts, ["none"]);
        assert_eq!(legacy.contracts["new"].default, "none");
    }

    #[test]
    #[ignore = "requires the installed Desktop CLI and an explicit empty evidence directory"]
    fn installed_desktop_projection() {
        let dir =
            std::path::PathBuf::from(std::env::var_os("HIMIND_CODEX_CATALOG_EVIDENCE").unwrap());
        assert!(dir.is_absolute() && dir.read_dir().unwrap().next().is_none());
        let b = probe().expect("read installed Codex bundle");
        let models = ["gpt-6.2-sol".to_owned(), "gpt-6.3-astra".to_owned()];
        let p = b.project(&models, &BTreeMap::new()).unwrap();
        assert_eq!(
            p.contracts[&models[0]].efforts,
            ["low", "medium", "high", "xhigh", "max", "ultra"]
        );
        std::fs::write(dir.join("mixed.json"), p.catalog.unwrap()).unwrap();
        let metadata = crate::api::ai::parse_provider_model_metadata(
            &json!({"data":[{"id":models[1], "supported_reasoning_efforts":["low","medium","high","xhigh"]}]}),
        );
        let p = b.project(&models, &metadata).unwrap();
        std::fs::write(dir.join("declared.json"), p.catalog.unwrap()).unwrap();
    }
}
