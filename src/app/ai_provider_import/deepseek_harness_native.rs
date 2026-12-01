//! Native DeepSeek Harness client wiring.
//!
//! The managed ACP connection gets its route from the Agent at launch. The
//! separately installed client reads `~/.dsh/profiles/<name>/cordis.patch.yml`
//! plus its own credential store instead, so a model distributed to DeepSeek
//! Harness stays invisible there unless this file writes the same shape the
//! client's "Add model provider" page writes: a route under `llm-pi-ai`'s
//! `providers`, the key in `.env` and `.credentials.yaml`, and the start model
//! in `agent-default-model`.
//!
//! Only HiMind's own entries are touched. Other providers, other config keys
//! and the user's comments are preserved, and every file is backed up before a
//! write.
use serde_json::Value;
use serde_yaml::{Mapping, Value as Yaml};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const ROUTE: &str = "himind";
const ROUTE_ENV: &str = "HIMIND_DSH_KEY";
const ROUTE_NAME: &str = "HiMind";
const MCP_SERVER_ID: &str = "himind-mcp";
const MCP_SERVER_NAME: &str = "himind";
const MCP_PLUGIN: &str = "@deepseek-ai/dsh-mcp-client";
const PI_ROW: &str = "llm-pi-ai";
const PI_PLUGIN: &str = "@deepseek-ai/dsh-llm-pi-ai";
const DEFAULT_ROW: &str = "agent-default-model";
const DEFAULT_PLUGIN: &str = "@deepseek-ai/dsh-agent-default-model";
const STREAM_IDLE_MS: u64 = 600_000;

/// DSH home of the separately installed client (`DSH_HOME`, else `~/.dsh`).
pub(crate) fn home() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("DSH_HOME") {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            return Some(path);
        }
    }
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join(".dsh"))
}

/// Whether the separately installed client has HiMind's MCP row in every
/// profile patch, in some of them, or only a stale copy pointing elsewhere.
pub(crate) struct McpStatus {
    pub(crate) state: &'static str,
    pub(crate) error: String,
    pub(crate) profiles: usize,
    pub(crate) configured: usize,
}

fn profile_patches(home: &Path) -> Vec<PathBuf> {
    let mut patches = Vec::new();
    if let Ok(entries) = fs::read_dir(home.join("profiles")) {
        for entry in entries.flatten() {
            let patch = entry.path().join("cordis.patch.yml");
            if patch.is_file() {
                patches.push(patch);
            }
        }
    }
    patches.sort();
    patches
}

fn key(name: &str) -> Yaml {
    Yaml::String(name.to_string())
}

fn ensure_mapping(value: &mut Yaml) -> &mut Mapping {
    if !value.is_mapping() {
        *value = Yaml::Mapping(Mapping::new());
    }
    value.as_mapping_mut().expect("mapping")
}

fn item_mut<'a>(items: &'a mut Vec<Yaml>, id: &str, plugin: &str) -> &'a mut Mapping {
    let position = items.iter().position(|item| {
        item.as_mapping()
            .and_then(|map| map.get(key("id")))
            .and_then(Yaml::as_str)
            == Some(id)
    });
    let index = match position {
        Some(index) => index,
        None => {
            let mut item = Mapping::new();
            item.insert(key("id"), Yaml::String(id.into()));
            item.insert(key("name"), Yaml::String(plugin.into()));
            items.push(Yaml::Mapping(item));
            items.len() - 1
        }
    };
    ensure_mapping(&mut items[index])
}

fn route_models(route: &Value, declared: &[String]) -> Vec<Yaml> {
    let mut models = Vec::new();
    if let Some(items) = route.get("models").and_then(Value::as_array) {
        for item in items {
            let mut model = Mapping::new();
            match item {
                Value::String(id) => {
                    model.insert(key("id"), Yaml::String(id.clone()));
                }
                Value::Object(fields) => {
                    if let Some(id) = fields.get("id").and_then(Value::as_str) {
                        model.insert(key("id"), Yaml::String(id.into()));
                    }
                    for (name, value) in fields {
                        if name == "id" {
                            continue;
                        }
                        if let Some(number) = value.as_u64() {
                            model.insert(key(name), Yaml::Number(number.into()));
                        }
                    }
                }
                _ => continue,
            }
            if model.contains_key(key("id")) {
                models.push(Yaml::Mapping(model));
            }
        }
    }
    if models.is_empty() {
        for id in declared {
            let mut model = Mapping::new();
            model.insert(key("id"), Yaml::String(id.clone()));
            models.push(Yaml::Mapping(model));
        }
    }
    models
}

fn route_value(route: &Value, models: &[String]) -> Result<Yaml, Box<dyn Error>> {
    let api = match route.get("api").and_then(Value::as_str).unwrap_or_default() {
        "openai-chat" => "openai-completions",
        "openai-responses" => "openai-responses",
        "anthropic" => "anthropic-messages",
        other => return Err(format!("DeepSeek Harness 暂不支持该协议：{other}").into()),
    };
    let base_url = route
        .get("baseURL")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if base_url.trim().is_empty() {
        return Err("DeepSeek Harness 的来源缺少 baseURL".into());
    }
    let mut value = Mapping::new();
    value.insert(key("displayName"), Yaml::String(ROUTE_NAME.into()));
    value.insert(key("apiKeyEnv"), Yaml::String(ROUTE_ENV.into()));
    value.insert(key("api"), Yaml::String(api.into()));
    value.insert(key("baseURL"), Yaml::String(base_url.into()));
    value.insert(key("models"), Yaml::Sequence(route_models(route, models)));
    value.insert(
        key("streamIdleTimeoutMs"),
        Yaml::Number(STREAM_IDLE_MS.into()),
    );
    Ok(Yaml::Mapping(value))
}

fn backup_and_write(path: &Path, content: &[u8]) -> Result<(), Box<dyn Error>> {
    if let Ok(previous) = fs::read(path) {
        let backup = crate::store::atomic_file::backup_path(path);
        crate::store::atomic_file::write_without_backup(&backup, &previous)?;
    }
    crate::store::atomic_file::atomic_write(path, content)?;
    Ok(())
}

fn patch_text(items: &[Yaml]) -> Result<String, Box<dyn Error>> {
    let body = serde_yaml::to_string(&items)?;
    Ok(format!(
        "# HiMind: 本文件由 HiMind 维护 hiMind 路由与 MCP 接入；其余条目与用户配置保持原样。\n{body}"
    ))
}

fn write_patch(path: &Path, items: &[Yaml]) -> Result<(), Box<dyn Error>> {
    backup_and_write(path, patch_text(items)?.as_bytes())
}

/// A DSH MCP client row. DSH has no MCP file: each server is a row of the
/// `dsh-mcp-client` plugin inside a top-level `insert` of the patch list.
fn mcp_row(launcher: &str, arguments: &[String]) -> Yaml {
    let mut config = Mapping::new();
    config.insert(key("serverName"), Yaml::String(MCP_SERVER_NAME.into()));
    config.insert(key("transport"), Yaml::String("stdio".into()));
    config.insert(key("command"), Yaml::String(launcher.into()));
    config.insert(
        key("args"),
        Yaml::Sequence(
            arguments
                .iter()
                .map(|argument| Yaml::String(argument.clone()))
                .collect(),
        ),
    );
    let mut row = Mapping::new();
    row.insert(key("id"), Yaml::String(MCP_SERVER_ID.into()));
    row.insert(key("name"), Yaml::String(MCP_PLUGIN.into()));
    row.insert(key("config"), Yaml::Mapping(config));
    Yaml::Mapping(row)
}

fn insert_rows(item: &Yaml) -> Option<&Vec<Yaml>> {
    item.as_mapping()
        .and_then(|item| item.get(&key("insert")))
        .and_then(Yaml::as_sequence)
}

fn is_our_mcp_row(row: &Yaml) -> bool {
    let Some(row) = row.as_mapping() else {
        return false;
    };
    if row.get(&key("id")).and_then(Yaml::as_str) == Some(MCP_SERVER_ID) {
        return true;
    }
    let plugin = row.get(&key("name")).and_then(Yaml::as_str) == Some(MCP_PLUGIN);
    let server = row
        .get(&key("config"))
        .and_then(Yaml::as_mapping)
        .and_then(|config| config.get(&key("serverName")))
        .and_then(Yaml::as_str);
    plugin && server == Some(MCP_SERVER_NAME)
}

/// Drop HiMind's MCP rows from every insert, and inserts left empty. The
/// user's other inserts and rows stay exactly as they were.
fn strip_our_mcp(items: &mut Vec<Yaml>) -> bool {
    let mut changed = false;
    let mut index = 0;
    while index < items.len() {
        let keep = {
            let Some(item) = items[index].as_mapping_mut() else {
                index += 1;
                continue;
            };
            let Some(insert) = item.get_mut(&key("insert")).and_then(Yaml::as_sequence_mut) else {
                index += 1;
                continue;
            };
            let before = insert.len();
            insert.retain(|row| !is_our_mcp_row(row));
            if insert.len() != before {
                changed = true;
            }
            !insert.is_empty()
        };
        if keep {
            index += 1;
        } else {
            items.remove(index);
        }
    }
    changed
}

fn add_mcp_insert(items: &mut Vec<Yaml>, launcher: &str, arguments: &[String]) {
    let mut insert = Mapping::new();
    insert.insert(
        Yaml::String("insert".into()),
        Yaml::Sequence(vec![mcp_row(launcher, arguments)]),
    );
    items.push(Yaml::Mapping(insert));
}

fn our_mcp_row<'a>(items: &'a [Yaml]) -> Option<&'a Yaml> {
    items
        .iter()
        .filter_map(insert_rows)
        .flatten()
        .find(|row| is_our_mcp_row(row))
}

fn mcp_row_matches(row: &Yaml, launcher: &str, arguments: &[String]) -> bool {
    let Some(config) = row
        .as_mapping()
        .and_then(|row| row.get(&key("config")))
        .and_then(Yaml::as_mapping)
    else {
        return false;
    };
    let command_matches = config.get(&key("command")).and_then(Yaml::as_str) == Some(launcher);
    let args_match = config
        .get(&key("args"))
        .and_then(Yaml::as_sequence)
        .is_some_and(|items| {
            items.len() == arguments.len()
                && items
                    .iter()
                    .zip(arguments)
                    .all(|(item, expected)| item.as_str() == Some(expected.as_str()))
        });
    command_matches && args_match
}

pub(crate) fn mcp_status(home: &Path, launcher: &str, arguments: &[String]) -> McpStatus {
    let patches = profile_patches(home);
    if patches.is_empty() {
        return McpStatus {
            state: "not_configured",
            error: String::new(),
            profiles: 0,
            configured: 0,
        };
    }
    let mut configured = 0;
    let mut present = 0;
    for path in &patches {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                return McpStatus {
                    state: "invalid_config",
                    error: format!("{}: {error}", path.display()),
                    profiles: patches.len(),
                    configured,
                }
            }
        };
        let items: Vec<Yaml> = match serde_yaml::from_str(&text) {
            Ok(items) => items,
            Err(error) => {
                return McpStatus {
                    state: "invalid_config",
                    error: format!("{}: {error}", path.display()),
                    profiles: patches.len(),
                    configured,
                }
            }
        };
        if let Some(row) = our_mcp_row(&items) {
            present += 1;
            if mcp_row_matches(row, launcher, arguments) {
                configured += 1;
            }
        }
    }
    let state = if present == 0 {
        "not_configured"
    } else if configured == patches.len() {
        "configured"
    } else {
        "needs_repair"
    };
    McpStatus {
        state,
        error: String::new(),
        profiles: patches.len(),
        configured,
    }
}

/// Add HiMind's MCP row to every existing profile patch without touching the
/// user's other inserts. Only files that actually change are rewritten.
pub(crate) fn configure_mcp(
    home: &Path,
    launcher: &str,
    arguments: &[String],
) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut written = Vec::new();
    for path in profile_patches(home) {
        let previous = fs::read_to_string(&path)?;
        let mut items: Vec<Yaml> = if previous.trim().is_empty() {
            Vec::new()
        } else {
            serde_yaml::from_str(&previous)?
        };
        strip_our_mcp(&mut items);
        add_mcp_insert(&mut items, launcher, arguments);
        let text = patch_text(&items)?;
        if previous.trim_end() == text.trim_end() {
            continue;
        }
        backup_and_write(&path, text.as_bytes())?;
        written.push(path);
    }
    Ok(written)
}

/// Remove only HiMind's MCP row. The route is left alone: model distribution
/// has its own remove path.
pub(crate) fn remove_mcp(home: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut written = Vec::new();
    for path in profile_patches(home) {
        let Ok(previous) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut items) = serde_yaml::from_str::<Vec<Yaml>>(&previous) else {
            continue;
        };
        if !strip_our_mcp(&mut items) {
            continue;
        }
        let text = patch_text(&items)?;
        backup_and_write(&path, text.as_bytes())?;
        written.push(path);
    }
    Ok(written)
}

fn upsert_env(path: &Path, token: &str) -> Result<(), Box<dyn Error>> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let prefix = format!("{ROUTE_ENV}=");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut replaced = false;
    for line in lines.iter_mut() {
        if line.starts_with(&prefix) {
            *line = format!("{prefix}{token}");
            replaced = true;
        }
    }
    if !replaced {
        lines.push(format!("{prefix}{token}"));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    backup_and_write(path, text.as_bytes())
}

fn upsert_credentials(path: &Path, token: &str) -> Result<(), Box<dyn Error>> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut root: Yaml = if text.trim().is_empty() {
        Yaml::Mapping(Mapping::new())
    } else {
        serde_yaml::from_str(&text)?
    };
    let mapping = ensure_mapping(&mut root);
    let refs = mapping
        .entry(key("refs"))
        .or_insert_with(|| Yaml::Mapping(Mapping::new()));
    ensure_mapping(refs).insert(key(ROUTE_ENV), Yaml::String(token.into()));
    let body = serde_yaml::to_string(&root)?;
    backup_and_write(path, body.as_bytes())
}

fn remove_from_text(path: &Path, token: &str) -> Result<(), Box<dyn Error>> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let prefix = format!("{ROUTE_ENV}=");
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !(line.starts_with(&prefix) && &line[prefix.len()..] == token))
        .collect();
    if kept.len() == text.lines().count() {
        return Ok(());
    }
    let mut body = kept.join("\n");
    body.push('\n');
    backup_and_write(path, body.as_bytes())
}

fn remove_from_credentials(path: &Path, token: &str) -> Result<(), Box<dyn Error>> {
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(());
    };
    let Ok(mut root) = serde_yaml::from_str::<Yaml>(&text) else {
        return Ok(());
    };
    let Some(mapping) = root.as_mapping_mut() else {
        return Ok(());
    };
    let Some(refs) = mapping.get_mut(key("refs")) else {
        return Ok(());
    };
    let Some(refs) = refs.as_mapping_mut() else {
        return Ok(());
    };
    if refs.get(key(ROUTE_ENV)).and_then(Yaml::as_str) != Some(token) {
        return Ok(());
    }
    refs.remove(key(ROUTE_ENV));
    let body = serde_yaml::to_string(&root)?;
    backup_and_write(path, body.as_bytes())
}

/// Wire the separately installed client to this source. Returns the patched
/// profile files; an absent DSH home is a no-op.
pub(super) fn apply(
    home: &Path,
    route: &Value,
    models: &[String],
    default_model: &str,
    token: &str,
    launcher: &str,
    arguments: &[String],
) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    if !home.is_dir() {
        return Ok(Vec::new());
    }
    let value = route_value(route, models)?;
    let patches = profile_patches(home);
    let mut written = Vec::new();
    for path in &patches {
        let previous = fs::read_to_string(path)?;
        let mut items: Vec<Yaml> = if previous.trim().is_empty() {
            Vec::new()
        } else {
            serde_yaml::from_str(&previous)?
        };
        {
            let item = item_mut(&mut items, PI_ROW, PI_PLUGIN);
            let config = item
                .entry(key("config"))
                .or_insert_with(|| Yaml::Mapping(Mapping::new()));
            let providers = ensure_mapping(config)
                .entry(key("providers"))
                .or_insert_with(|| Yaml::Mapping(Mapping::new()));
            ensure_mapping(providers).insert(key(ROUTE), value.clone());
        }
        {
            let item = item_mut(&mut items, DEFAULT_ROW, DEFAULT_PLUGIN);
            let config = item
                .entry(key("config"))
                .or_insert_with(|| Yaml::Mapping(Mapping::new()));
            let config = ensure_mapping(config);
            config.insert(key("provider"), Yaml::String(ROUTE.into()));
            config.insert(key("model"), Yaml::String(default_model.into()));
        }
        strip_our_mcp(&mut items);
        if !launcher.trim().is_empty() {
            add_mcp_insert(&mut items, launcher, arguments);
        }
        write_patch(path, &items)?;
        written.push(path.clone());
    }
    upsert_env(&home.join(".env"), token)?;
    upsert_credentials(&home.join(".credentials.yaml"), token)?;
    Ok(written)
}

/// Take HiMind's route back out. User entries and other providers stay.
pub(super) fn remove(home: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut written = Vec::new();
    for path in profile_patches(home) {
        let Ok(previous) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut items) = serde_yaml::from_str::<Vec<Yaml>>(&previous) else {
            continue;
        };
        let mut changed = strip_our_mcp(&mut items);
        if let Some(index) = items.iter().position(|item| {
            item.as_mapping()
                .and_then(|map| map.get(key("id")))
                .and_then(Yaml::as_str)
                == Some(PI_ROW)
        }) {
            if let Some(config) = items[index]
                .as_mapping_mut()
                .and_then(|item| item.get_mut(key("config")))
                .and_then(Yaml::as_mapping_mut)
                .and_then(|config| config.get_mut(key("providers")))
                .and_then(Yaml::as_mapping_mut)
            {
                if config.remove(key(ROUTE)).is_some() {
                    changed = true;
                }
            }
        }
        if let Some(index) = items.iter().position(|item| {
            item.as_mapping()
                .and_then(|map| map.get(key("id")))
                .and_then(Yaml::as_str)
                == Some(DEFAULT_ROW)
        }) {
            if let Some(config) = items[index]
                .as_mapping_mut()
                .and_then(|item| item.get_mut(key("config")))
                .and_then(Yaml::as_mapping_mut)
            {
                if config.get(key("provider")).and_then(Yaml::as_str) == Some(ROUTE) {
                    config.remove(key("provider"));
                    config.remove(key("model"));
                    changed = true;
                }
            }
        }
        if changed {
            write_patch(&path, &items)?;
            written.push(path);
        }
    }
    let token = fs::read_to_string(home.join(".env"))
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix(&format!("{ROUTE_ENV}="))
                    .map(str::to_string)
            })
        })
        .or_else(|| {
            fs::read_to_string(home.join(".credentials.yaml"))
                .ok()
                .and_then(|text| {
                    serde_yaml::from_str::<Yaml>(&text).ok().and_then(|root| {
                        root.as_mapping()
                            .and_then(|map| map.get(key("refs")))
                            .and_then(Yaml::as_mapping)
                            .and_then(|refs| refs.get(key(ROUTE_ENV)))
                            .and_then(Yaml::as_str)
                            .map(str::to_string)
                    })
                })
        });
    if let Some(token) = token {
        remove_from_text(&home.join(".env"), &token)?;
        remove_from_credentials(&home.join(".credentials.yaml"), &token)?;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "himind-dsh-native-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let profile = root.join("profiles/desktop");
        fs::create_dir_all(&profile).unwrap();
        let patch = profile.join("cordis.patch.yml");
        fs::write(
            &patch,
            "- id: llm-pi-ai\n  name: \"@deepseek-ai/dsh-llm-pi-ai\"\n  config:\n    providers:\n      opencode-go:\n        apiKeyEnv: OPENCODE_GO_API_KEY\n- id: agent-default-model\n  config:\n    provider: opencode-go\n    model: deepseek-v4.1-flash\n- id: ui-chat\n  config:\n    transcriptView: detailed\n- insert:\n    - id: user-mcp\n      name: \"@deepseek-ai/dsh-mcp-client\"\n      config:\n        serverName: user\n        transport: stdio\n        command: npx\n",
        )
        .unwrap();
        fs::write(root.join(".env"), "OPENCODE_GO_API_KEY=oc_sk_existing\n").unwrap();
        fs::write(
            root.join(".credentials.yaml"),
            "version: 1\nrefs:\n  OPENCODE_GO_API_KEY: oc_sk_existing\n",
        )
        .unwrap();
        (root, patch)
    }

    #[test]
    fn writes_route_default_and_credentials_without_touching_the_users_entries() {
        let (root, patch) = fixture();
        let route = json!({
            "api": "openai-responses",
            "baseURL": "https://vectide.cn/v1",
            "models": [{"id": "deepseek-v4.1-flash-1017"}, {"id": "deepseek-v4.1-flash"}]
        });
        let written = apply(
            &root,
            &route,
            &["deepseek-v4.1-flash-1017".into()],
            "deepseek-v4.1-flash-1017",
            "sk-test-token",
            "C:/HiMind/himind-agent-launcher.exe",
            &["--mcp".into(), "--state".into(), "state.json".into()],
        )
        .unwrap();
        assert_eq!(written.len(), 1);
        let text = fs::read_to_string(&patch).unwrap();
        assert!(text.contains("opencode-go"));
        assert!(text.contains("OPENCODE_GO_API_KEY"));
        assert!(text.contains("himind"));
        assert!(text.contains("https://vectide.cn/v1"));
        assert!(text.contains("deepseek-v4.1-flash-1017"));
        assert!(text.contains("transcriptView"));
        assert!(text.contains("himind-mcp"));
        assert!(text.contains("serverName: himind"));
        assert!(text.contains("himind-agent-launcher.exe"));
        assert!(text.contains("user-mcp"));
        assert!(fs::read_to_string(root.join(".env"))
            .unwrap()
            .contains("HIMIND_DSH_KEY=sk-test-token"));
        assert!(fs::read_to_string(root.join(".credentials.yaml"))
            .unwrap()
            .contains("HIMIND_DSH_KEY: sk-test-token"));

        remove(&root).unwrap();
        let text = fs::read_to_string(&patch).unwrap();
        assert!(!text.contains("himind-mcp"));
        assert!(!text.contains("serverName: himind"));
        assert!(text.contains("opencode-go"));
        assert!(text.contains("user-mcp"));
        assert!(!fs::read_to_string(root.join(".env"))
            .unwrap()
            .contains("HIMIND_DSH_KEY"));
        assert!(!fs::read_to_string(root.join(".credentials.yaml"))
            .unwrap()
            .contains("HIMIND_DSH_KEY"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mcp_insert_is_idempotent_and_removable_without_touching_user_rows() {
        let (root, patch) = fixture();
        let extra = root.join("profiles/acp/cordis.patch.yml");
        fs::create_dir_all(extra.parent().unwrap()).unwrap();
        fs::write(&extra, "").unwrap();
        let launcher = "C:/HiMind/himind-agent-launcher.exe";
        let arguments = vec![
            "--mcp".to_string(),
            "--state".to_string(),
            "state.json".to_string(),
        ];

        assert_eq!(
            mcp_status(&root, launcher, &arguments).state,
            "not_configured"
        );
        let written = configure_mcp(&root, launcher, &arguments).unwrap();
        assert_eq!(written.len(), 2);
        let status = mcp_status(&root, launcher, &arguments);
        assert_eq!(status.state, "configured");
        assert_eq!(status.profiles, 2);
        assert_eq!(status.configured, 2);

        let text = fs::read_to_string(&patch).unwrap();
        assert!(text.contains("himind-mcp"));
        assert!(text.contains("user-mcp"));
        assert!(configure_mcp(&root, launcher, &arguments)
            .unwrap()
            .is_empty());
        assert_eq!(
            mcp_status(&root, "C:/Other/launcher.exe", &arguments).state,
            "needs_repair"
        );

        let removed = remove_mcp(&root).unwrap();
        assert_eq!(removed.len(), 2);
        let text = fs::read_to_string(&patch).unwrap();
        assert!(!text.contains("himind-mcp"));
        assert!(text.contains("user-mcp"));
        let _ = fs::remove_dir_all(root);
    }
}
