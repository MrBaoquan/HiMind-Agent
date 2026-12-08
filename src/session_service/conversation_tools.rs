use super::runtime::{codex_rpc::Rpc, codex_skills};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolsRequest {
    session_id: String,
    server_id: Option<String>,
}

pub(crate) fn desktop_operation(
    operation: &str,
    value: Value,
    state_path: &Path,
) -> Result<Value, String> {
    inspect(operation, value, state_path).map_err(|error| error.to_string())
}

fn inspect(
    operation: &str,
    value: Value,
    state_path: &Path,
) -> Result<Value, Box<dyn std::error::Error>> {
    let input: ToolsRequest = serde_json::from_value(value)?;
    let id = super::active_desktop_session(&input.session_id)?;
    let ledger = super::managed_ledger()?;
    if ledger.session_is_deleted(&input.session_id)? || ledger.is_plugin_proposal_session(&id)? {
        return Err("SESSION_OPERATION_UNSUPPORTED".into());
    }
    let session = ledger
        .get_public_session_binding(&id)?
        .ok_or("SESSION_NOT_FOUND")?;
    if session.runtime_provider != crate::runtime::PROVIDER_CODEX {
        return Err("SESSION_OPERATION_UNSUPPORTED".into());
    }
    let binding = ledger.session_executor_binding(&id)?;
    let workspace = session
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    let registered = crate::app::mcp_registry::list(state_path);
    if operation == "tools.probe" {
        let server_id = input.server_id.as_deref().ok_or("MCP_SERVER_NOT_FOUND")?;
        let server = registered?
            .into_iter()
            .find(|server| server.stable_id == server_id && server.enabled)
            .ok_or("MCP_SERVER_NOT_FOUND")?;
        let report = crate::app::mcp_probe::probe_report(&server);
        return Ok(
            json!({"id":server_id,"state":if report.ok { "connected" } else { "failed" },
            "tool_count":report.tool_count,"version":clean_identifier(&report.server_version),
            "observed_at":chrono::Utc::now().to_rfc3339()}),
        );
    }
    let mut report = super::provider::command(&session, "tools.inspect", &json!({})).unwrap_or_else(|_| {
        json!({"state":"unavailable","skills":[],"skills_observed":false,"servers":[],"mcp_observed":false})
    });
    report["workspace"] = json!(workspace);
    report["executor"] = json!(binding.map(|value| json!({
        "instance":value.instance.instance_id,"version":value.version.reported_version
    })));
    report["registered_observed"] = json!(registered.is_ok());
    report["downstream"] = json!(registered.unwrap_or_default().into_iter().map(|server|
        json!({"id":server.stable_id,"name":server.display_name,"enabled":server.enabled,
            "permission":"managed_approval"})).collect::<Vec<_>>());
    Ok(report)
}

pub(super) fn inspect_native(
    rpc: &Rpc,
    workspace: &str,
    native: &str,
    thread: Option<&Value>,
    tools_permitted: bool,
) -> Value {
    let native_skills = codex_skills::available(rpc, workspace, false);
    let registered = rpc
        .call_with_timeout(
            "config/read",
            json!({"cwd":workspace,"includeLayers":false}),
            std::time::Duration::from_secs(5),
        )
        .ok()
        .and_then(|value| {
            value
                .pointer("/config/mcp_servers")
                .and_then(Value::as_object)
                .cloned()
        });
    let loaded = thread.is_some_and(|thread| {
        matches!(
            thread["status"]["type"].as_str(),
            Some("idle" | "active" | "systemError")
        )
    });
    let live = if loaded {
        mcp_inventory(rpc, native).ok()
    } else {
        None
    };
    let skills = project_skills(workspace, native_skills.as_deref().ok());
    let mcp_observed = live.is_some();
    let mut servers = live.unwrap_or_default();
    if loaded && !servers.is_empty() {
        attach_recent_calls(rpc, native, &mut servers);
    }
    if let Some(registered) = registered.as_ref() {
        for (name, value) in registered {
            if clean_identifier(name).is_some() {
                servers.entry(name.clone()).or_insert_with(|| {
                    json!({"name":name,"registration":"configured",
                    "state":if value["enabled"] == false { "disabled" } else { "unknown" }})
                });
            }
        }
    }
    json!({"state":if loaded { "loaded" } else { "unknown" }, "skills":skills,
        "skills_observed":native_skills.is_ok(), "mcp_observed":mcp_observed,
        "servers":servers.into_values().collect::<Vec<_>>(),
        "native_permission":if tools_permitted { "native" } else { "restricted" }})
}

fn project_skills(workspace: &str, native: Option<&[codex_skills::Skill]>) -> Vec<Value> {
    let workspace = Path::new(workspace);
    let lock = crate::skill::target::read_workspace_lock(workspace).ok();
    let projection_root = workspace.join(".agents").join("skills");
    let mut matched = HashSet::new();
    let mut result = Vec::new();
    for skill in native.unwrap_or_default() {
        let projected = Path::new(&skill.path)
            .parent()
            .filter(|parent| {
                parent.parent().is_some_and(|path| {
                    super::conversation_skills::same_projection_path(
                        &path.to_string_lossy(),
                        &projection_root.to_string_lossy(),
                    )
                })
            })
            .and_then(|folder| {
                let receipt = crate::skill::codex::read_receipt(folder).ok()?;
                let (id, entry) = lock.as_ref()?.skills.get_key_value(&receipt.skill_id)?;
                (receipt.client == "codex"
                    && receipt.agent_profile == crate::store::paths::profile_name()
                    && entry.version == receipt.version)
                    .then_some((id, entry))
            });
        if let Some((id, _)) = projected {
            matched.insert(id.clone());
        }
        result.push(json!({"name":skill.display_name,"scope":skill.scope,
            "version":projected.map(|(_, entry)| &entry.version),
            "source":projected.map(|(_, entry)| &entry.source),
            "discovery":"discovered","dependencies":skill.mcp_dependencies}));
    }
    if let Some(lock) = lock {
        for (name, entry) in lock.skills {
            if !matched.contains(&name) {
                result.push(json!({"name":name,"scope":"repo","version":entry.version,"source":entry.source,
                    "discovery":if !entry.enabled { "disabled" } else if native.is_some() { "missing" } else { "unknown" },
                    "dependencies":[]}));
            }
        }
    }
    result
}

fn clean_identifier(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_:+ ".contains(&byte)))
    .then_some(value)
}

fn attach_recent_calls(rpc: &Rpc, native: &str, servers: &mut BTreeMap<String, Value>) {
    let Ok(page) = rpc.call_with_timeout(
        "thread/turns/list",
        json!({"threadId":native,"limit":4,"itemsView":"full","sortDirection":"desc"}),
        std::time::Duration::from_secs(4),
    ) else {
        return;
    };
    for turn in page["data"].as_array().into_iter().flatten().take(4) {
        for item in turn["items"].as_array().into_iter().flatten().rev() {
            if item["type"] != "mcpToolCall" {
                continue;
            }
            let Some(server) = item["server"]
                .as_str()
                .and_then(|name| servers.get_mut(name))
            else {
                continue;
            };
            if server.get("recent_call").is_some() {
                continue;
            }
            let Some(tool) = item["tool"].as_str().and_then(clean_identifier) else {
                continue;
            };
            let state = match item["status"].as_str() {
                Some("completed") => "completed",
                Some("failed") => "failed",
                _ => continue,
            };
            server["recent_call"] = json!({"tool":tool,"state":state});
        }
    }
}

fn mcp_inventory(rpc: &Rpc, native: &str) -> Result<BTreeMap<String, Value>, String> {
    let mut cursor = None::<String>;
    let mut seen = HashSet::new();
    let mut servers = BTreeMap::new();
    for _ in 0..8 {
        let page = rpc.call_with_timeout(
            "mcpServerStatus/list",
            json!({
                "threadId":native,"limit":32,"detail":"toolsAndAuthOnly","cursor":cursor
            }),
            std::time::Duration::from_secs(5),
        )?;
        let rows = page["data"]
            .as_array()
            .ok_or("CODEX_MCP_INVENTORY_INVALID")?;
        for row in rows.iter().take(32) {
            let Some(name) = row["name"].as_str().and_then(clean_identifier) else {
                continue;
            };
            let state = row["runtimeStatus"]
                .as_str()
                .filter(|state| {
                    matches!(
                        *state,
                        "notStarted"
                            | "starting"
                            | "connected"
                            | "authenticationRequired"
                            | "failed"
                            | "cancelled"
                            | "disabled"
                    )
                })
                .unwrap_or("unknown");
            let tools = row["tools"].as_object().map(|tools| tools.len());
            servers.insert(name.into(), json!({"name":name,"registration":"reported","state":state,"tools":tools,
                "authentication_required":row["authStatus"] == "notLoggedIn" || state == "authenticationRequired"}));
        }
        match page["nextCursor"].as_str() {
            None => return Ok(servers),
            Some(next) if next.len() <= 512 && seen.insert(next.to_owned()) => {
                cursor = Some(next.into())
            }
            _ => return Err("CODEX_MCP_INVENTORY_INVALID".into()),
        }
    }
    Err("CODEX_MCP_INVENTORY_INVALID".into())
}
