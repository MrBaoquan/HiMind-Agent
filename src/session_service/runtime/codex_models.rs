//! Native Codex model discovery without creating a thread or requesting inference.
//! All pages share one deadline and owned process. No personal files are read here.
use super::codex_rpc::{CodexProcess, Rpc};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

const TOTAL_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_PAGES: usize = 10;
const MAX_MODELS: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeModel {
    pub model: String,
    pub label: String,
    pub is_default: bool,
    pub image_input: Option<bool>,
    pub reasoning_efforts: Vec<String>,
}

#[cfg(test)]
#[path = "codex_models_test_support.rs"]
pub(crate) mod test_support;

pub(crate) fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:/+".contains(&c))
        && !value.starts_with("cli:")
}

pub(crate) fn valid_reasoning_effort(value: &str) -> bool {
    matches!(
        value,
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
    )
}

fn remaining(start: Instant, timeout: Duration) -> Result<Duration, String> {
    timeout
        .checked_sub(start.elapsed())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| "CODEX_MODEL_CATALOG_TIMEOUT".into())
}

pub(crate) fn discover(workspace: &str) -> Result<Vec<NativeModel>, String> {
    if !std::path::Path::new(workspace).is_absolute() || !std::path::Path::new(workspace).is_dir() {
        return Err("CODEX_MODEL_WORKSPACE_INVALID".into());
    }
    let workspace = crate::workspace_registry::normalize_path(workspace)?;
    let start = Instant::now();
    let (executable, _) = crate::runtime::codex::resolve_codex_executable_with_cancel(&|| {
        Ok(start.elapsed() >= TOTAL_TIMEOUT)
    })
    .map_err(|_| "CODEX_MODEL_RUNTIME_UNAVAILABLE")?;
    let command = super::codex::managed_command(&executable, &workspace);
    discover_with_command(command, start, TOTAL_TIMEOUT)
}

fn discover_with_command(
    mut command: Command,
    start: Instant,
    timeout: Duration,
) -> Result<Vec<NativeModel>, String> {
    let process = CodexProcess::start_with_timeout(
        &mut command,
        Arc::new(|_| Ok(())),
        remaining(start, timeout)?,
    )?;
    list(&process.rpc, start, timeout)
}

pub(super) fn image_input(rpc: &Rpc, model: &str) -> Option<bool> {
    list(rpc, Instant::now(), Duration::from_secs(2))
        .ok()?
        .into_iter()
        .find(|entry| entry.model == model)?
        .image_input
}

fn list(rpc: &Rpc, start: Instant, timeout: Duration) -> Result<Vec<NativeModel>, String> {
    let mut cursor = Value::Null;
    let mut seen_cursors = HashSet::new();
    let mut models = BTreeMap::<String, NativeModel>::new();
    let mut received = 0;
    for _ in 0..MAX_PAGES {
        let page = rpc.call_with_timeout(
            "model/list",
            json!({"cursor":cursor,"limit":100,"includeHidden":false}),
            remaining(start, timeout)?,
        )?;
        let items = page["data"]
            .as_array()
            .filter(|items| items.len() <= 100)
            .ok_or("CODEX_MODEL_CATALOG_INVALID")?;
        received += items.len();
        if received > MAX_MODELS {
            return Err("CODEX_MODEL_CATALOG_LIMIT".into());
        }
        for item in items {
            let hidden = item["hidden"]
                .as_bool()
                .ok_or("CODEX_MODEL_CATALOG_INVALID")?;
            if hidden {
                continue;
            }
            let Some(model) = item["model"]
                .as_str()
                .filter(|model| valid_identifier(model))
            else {
                return Err("CODEX_MODEL_CATALOG_INVALID".into());
            };
            let label = item["displayName"]
                .as_str()
                .filter(|label| !label.trim().is_empty() && label.len() <= 512)
                .filter(|label| !label.chars().any(char::is_control))
                .ok_or("CODEX_MODEL_CATALOG_INVALID")?;
            let entry = NativeModel {
                model: model.into(),
                label: label.into(),
                is_default: item["isDefault"]
                    .as_bool()
                    .ok_or("CODEX_MODEL_CATALOG_INVALID")?,
                image_input: item["inputModalities"].as_array().and_then(|modalities| {
                    modalities
                        .iter()
                        .any(|value| value == "text" || value == "image")
                        .then(|| modalities.iter().any(|value| value == "image"))
                }),
                reasoning_efforts: item["supportedReasoningEfforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|option| option["reasoningEffort"].as_str())
                    .filter(|effort| valid_reasoning_effort(effort))
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            };
            if let Some(previous) = models.insert(model.into(), entry.clone()) {
                if previous != entry {
                    return Err("CODEX_MODEL_CATALOG_CONFLICT".into());
                }
            }
        }
        // The official protocol permits omitting this optional terminal cursor.
        cursor = page.get("nextCursor").cloned().unwrap_or(Value::Null);
        if cursor.is_null() {
            if models.is_empty() {
                return Err("CODEX_MODEL_CATALOG_EMPTY".into());
            }
            let mut result = models.into_values().collect::<Vec<_>>();
            if result.iter().filter(|entry| entry.is_default).count() > 1 {
                return Err("CODEX_MODEL_CATALOG_CONFLICT".into());
            }
            result.sort_by(|a, b| {
                b.is_default
                    .cmp(&a.is_default)
                    .then_with(|| a.model.cmp(&b.model))
            });
            return Ok(result);
        }
        let next = cursor
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= 4096)
            .ok_or("CODEX_MODEL_CATALOG_INVALID")?;
        if !seen_cursors.insert(next.to_owned()) {
            return Err("CODEX_MODEL_CATALOG_CURSOR_REPEATED".into());
        }
    }
    Err("CODEX_MODEL_CATALOG_LIMIT".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
const scenario=process.argv[1];
const readline=require('readline').createInterface({input:process.stdin});
let page=0;
const a={model:'native-a',displayName:'Native A',hidden:false,isDefault:false};
const b={model:'native-b',displayName:'Native B',hidden:false,isDefault:true,supportedReasoningEfforts:[{reasoningEffort:'low'},{reasoningEffort:'unsupported'},{reasoningEffort:'high'},{reasoningEffort:'low'}]};
readline.on('line',line=>{
 const m=JSON.parse(line);
 if(m.method==='initialized')return;
 let result;
 if(m.method==='initialize'){
   if(scenario==='initialize-timeout')return;
   result={userAgent:'catalog-fixture'};
 }else if(m.method==='model/list'){
   if(scenario==='timeout')return;
   if(m.params.includeHidden!==false||m.params.limit!==100)process.exit(31);
   if(scenario==='invalid')result={data:[{...a,model:'cli:codex:foreign'}],nextCursor:null};
   else if(scenario==='conflict')result={data:[a,{...a,displayName:'Other'}],nextCursor:null};
   else if(scenario==='empty')result={data:[],nextCursor:null};
   else if(scenario==='omitted-cursor')result={data:[a,b]};
   else if(scenario==='cursor')result={data:[a],nextCursor:'repeat'};
   else if(scenario==='limit')result={data:[a],nextCursor:String(++page)};
   else if(scenario==='deadline'){result={data:[a],nextCursor:String(++page)};setTimeout(()=>process.stdout.write(JSON.stringify({id:m.id,result})+'\n'),80);return;}
   else result=page++===0 ? {data:[a,{...a,model:'hidden',hidden:true}],nextCursor:'page-two'}:{data:[a,b],nextCursor:null};
 }else process.exit(32); // Discovery must never start/resume a thread or turn.
 process.stdout.write(JSON.stringify({id:m.id,result})+'\n');
});
"#;

    fn discover_fixture(scenario: &str, timeout: Duration) -> Result<Vec<NativeModel>, String> {
        let node = crate::runtime::process::resolve_executable("node").unwrap();
        let mut command = Command::new(node);
        command.args(["-e", FIXTURE, scenario]);
        discover_with_command(command, Instant::now(), timeout)
    }

    #[test]
    fn native_catalog_paginates_filters_hidden_and_deduplicates_before_default_ordering() {
        let result = discover_fixture("pages", Duration::from_secs(5)).unwrap();
        assert_eq!(
            result
                .iter()
                .map(|entry| entry.model.as_str())
                .collect::<Vec<_>>(),
            ["native-b", "native-a"]
        );
        assert_eq!(result[0].label, "Native B");
        assert_eq!(result[0].reasoning_efforts, ["high", "low"]);
        assert!(result[1].reasoning_efforts.is_empty());
    }

    #[test]
    fn native_catalog_accepts_an_omitted_terminal_cursor() {
        let result = discover_fixture("omitted-cursor", Duration::from_secs(5)).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].model, "native-b");
    }

    #[test]
    fn native_catalog_rejects_untrusted_model_ids_conflicts_empty_and_unbounded_pagination() {
        for (scenario, expected) in [
            ("invalid", "CODEX_MODEL_CATALOG_INVALID"),
            ("conflict", "CODEX_MODEL_CATALOG_CONFLICT"),
            ("empty", "CODEX_MODEL_CATALOG_EMPTY"),
            ("cursor", "CODEX_MODEL_CATALOG_CURSOR_REPEATED"),
            ("limit", "CODEX_MODEL_CATALOG_LIMIT"),
        ] {
            assert_eq!(
                discover_fixture(scenario, Duration::from_secs(5)).unwrap_err(),
                expected
            );
        }
    }

    #[test]
    fn native_catalog_deadline_bounds_initialization_pages_and_owned_process_cleanup() {
        for scenario in ["initialize-timeout", "timeout", "deadline"] {
            let start = Instant::now();
            assert!(discover_fixture(scenario, Duration::from_millis(350)).is_err());
            assert!(start.elapsed() < Duration::from_secs(3));
        }
    }

    #[test]
    fn native_catalog_never_queries_an_unbound_workspace() {
        assert!(discover("").is_err());
        assert!(discover("relative/workspace").is_err());
        assert!(discover("C:/nonexistent-himind-catalog-workspace").is_err());
    }
}
