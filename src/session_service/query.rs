//! Public, bounded and restartable projections. Cursors contain no conversation text.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

use crate::session_history::{
    SessionSource, SessionSourceStatus, SessionSummary, SessionTranscriptPage,
};
use crate::workspace_registry::Registry;

pub(crate) const CONTRACT_VERSION: &str = "session_history.v1";
const MAX_BODY_PAGES: usize = 64;
const MAX_CONTENT_CHARS: usize = 8_000;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Scope {
    #[default]
    All,
    Project,
    Unassigned,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    scope: Option<Scope>,
    project_id: Option<String>,
    #[serde(default)]
    include_children: bool,
    sources: Option<Vec<SessionSource>>,
    query: Option<String>,
    session_id: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
    from: Option<String>,
    to: Option<String>,
    max_chars: Option<usize>,
    #[serde(skip)]
    metadata_snapshot: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata_snapshot: Option<String>,
    operation: String,
    fingerprint: String,
    session: usize,
    message: Option<String>,
    // A page may yield more messages than fit in one response.
    within_page: usize,
    #[serde(default)]
    page_revision: Option<String>,
}

pub(crate) fn capability_schema(operation: &str) -> Value {
    match operation {
        "managed_create" => {
            return json!({"type":"object","properties":{
                "workspace_root":{"type":"string","minLength":1,"maxLength":4096},
                "runtime_provider":{"type":"string","enum":["personal.codex","personal.claude",super::runtime::deepseek_harness::PROVIDER,crate::runtime::acp::managed::OPENCODE_PROVIDER,crate::runtime::acp::managed::WORKBUDDY_PROVIDER,crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER]},
                "runtime_instance_id":{"type":"string","minLength":1,"maxLength":68,"description":"Immutable creation selection. OpenCode accepts an exact enabled ACP launch profile ID and verifies its native executable and protocol; no fallback. Other providers currently accept only their existing provider ID. Omitted keeps the existing default and request identity. Later operations use the stored executor binding."},
                "execution_access":{"type":"string","enum":["text_suggestions","workspace_tools","workspace_tools_unelevated","read_only","workspace_write","approval_required","full_access"],"description":"Immutable creation choice. Claude Code supports read_only, approval_required and full_access. OpenCode supports read_only and full_access. Operator interaction is available in the main desktop conversation when the executor issues a supported native request."},
                "project_id":{"type":"string","minLength":1,"maxLength":256}
                ,"request_id":{"type":"string","minLength":8,"maxLength":128,"pattern":"^[A-Za-z0-9_.:-]+$"},
                "service_route":{"type":"object","additionalProperties":false,
                    "required":["service_id","model_id","protocol","revision"],
                    "properties":{
                        "service_id":{"type":"string","minLength":1,"maxLength":256},
                        "model_id":{"type":"string","minLength":1,"maxLength":2048},
                        "protocol":{"const":"openai-chat"},
                        "revision":{"type":"string","minLength":1,"maxLength":256}
                    }}
            },"required":["workspace_root"],"additionalProperties":false,
            "allOf":[{"if":{"properties":{"runtime_provider":{"const":"personal.claude"}},"required":["runtime_provider"]},"then":{"properties":{"execution_access":{"enum":["read_only","approval_required","full_access"]}}},"else":{"properties":{"execution_access":{"enum":["text_suggestions","workspace_tools","workspace_tools_unelevated","read_only","workspace_write","full_access"]}}}},
                {"if":{"properties":{"runtime_provider":{"enum":[crate::runtime::acp::managed::OPENCODE_PROVIDER,crate::runtime::acp::managed::WORKBUDDY_PROVIDER]}},"required":["runtime_provider"]},"then":{"properties":{"execution_access":{"enum":["read_only","full_access"]}}}},
                {"if":{"properties":{"runtime_provider":{"const":crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER}},"required":["runtime_provider"]},"then":{"required":["execution_access"],"properties":{"execution_access":{"const":"full_access"}}}}]});
        }
        "managed_get" | "managed_settings" | "managed_snapshot" | "managed_reconcile" => {
            return json!({"type":"object","properties":{
                "session_id":{"type":"string","minLength":44,"maxLength":44}
            },"required":["session_id"],"additionalProperties":false});
        }
        "managed_model_update" => {
            return json!({"type":"object","properties":{
                "session_id":{"type":"string","minLength":44,"maxLength":44},
                "model_id":{"type":"string","minLength":1,"maxLength":2048}
            },"required":["session_id","model_id"],"additionalProperties":false});
        }
        "managed_interrupt" => {
            return json!({"type":"object","properties":{
                "session_id":{"type":"string","minLength":44,"maxLength":44},
                "expected_turn_id":{"type":"string","minLength":1,"maxLength":512}
            },"required":["session_id"],"additionalProperties":false});
        }
        "managed_request_get" | "managed_request_reconcile" => {
            return json!({"type":"object","properties":{
                "request_id":{"type":"string","minLength":8,"maxLength":128,"pattern":"^[A-Za-z0-9_.:-]+$"}
            },"required":["request_id"],"additionalProperties":false});
        }
        "managed_list" => {
            return json!({"type":"object","properties":{
                "cursor":{"type":"string","maxLength":16},
                "limit":{"type":"integer","minimum":1,"maximum":200},
                "project_id":{"type":"string","minLength":1,"maxLength":256},
                "include_children":{"type":"boolean"},
                "query":{"type":"string","maxLength":200},
                "archived":{"type":"boolean"},
                "completed":{"type":"boolean"},
                "deleted":{"type":"boolean","default":false,"description":"When true, list only deleted conversations"},
                "workspace_root":{"type":"string","minLength":1,"maxLength":4096}
            },"additionalProperties":false});
        }
        "managed_update" => {
            return json!({"type":"object","properties":{
                "session_id":{"type":"string","minLength":44,"maxLength":44},
                "title":{"type":"string","maxLength":120,"description":"Empty restores the automatic title"},
                "pinned":{"type":"boolean"},
                "archived":{"type":"boolean"},
                "deleted":{"type":"boolean","description":"Hide or restore in the conversation list while keeping native history"}
            },"required":["session_id"],"anyOf":[{"required":["title"]},{"required":["pinned"]},{"required":["archived"]},{"required":["deleted"]}],"additionalProperties":false});
        }
        "managed_steer" => {
            return json!({"type":"object","properties":{
                "session_id":{"type":"string","minLength":44,"maxLength":44},
                "content":{"type":"string","minLength":1,"maxLength":32000},
                "request_id":{"type":"string","minLength":8,"maxLength":128,"pattern":"^[A-Za-z0-9_.:-]+$"},
                "expected_turn_id":{"type":"string","minLength":1,"maxLength":512}
            },"required":["session_id","content","request_id","expected_turn_id"],"additionalProperties":false});
        }
        "managed_send" => {
            return json!({"type":"object","properties":{
                "session_id":{"type":"string","minLength":44,"maxLength":44},
                "content":{"type":"string","maxLength":32000}
                ,"request_id":{"type":"string","minLength":8,"maxLength":128,"pattern":"^[A-Za-z0-9_.:-]+$"}
                ,"file_grant_id":{"type":"string","minLength":36,"maxLength":36,"description":"One-turn Claude Code file selection issued by the local desktop picker."}
                ,"image_grant_id":{"type":"string","minLength":36,"maxLength":36,"description":"One-turn Codex image selection issued by the local desktop picker."}
                ,"image_grant_ids":{"type":"array","minItems":2,"maxItems":4,"uniqueItems":true,"items":{"type":"string","minLength":36,"maxLength":36},"description":"Ordered one-turn Codex image selections issued by the local desktop."}
                ,"file_references":{"type":"array","minItems":1,"maxItems":8,"items":{
                    "type":"object","properties":{"path":{"type":"string","minLength":1,"maxLength":1024},"identity":{"type":"string","pattern":"^[a-f0-9]{64}$"}},
                    "required":["path","identity"],"additionalProperties":false
                }}
                ,"model_id":{"type":"string","minLength":1,"maxLength":2048,"description":"Optional native model ID selected for this turn."}
                ,"reasoning_effort":{"type":"string","enum":["none","minimal","low","medium","high","xhigh","max","ultra"],"description":"Optional Codex reasoning effort for an explicit native model in the desktop conversation."}
                ,"expected_provider":{"type":"string","enum":["personal.codex","acp.opencode","acp.deepseek-harness","personal.claude","acp.workbuddy","acp.antigravity"],"description":"Expected composer provider for a new send. Existing request replay takes precedence."}
                ,"expected_switch_selection":{"type":"string","minLength":64,"maxLength":64}
                ,"expected_execution_access":{"type":"string","enum":["text_suggestions","read_only","workspace_write","approval_required","full_access","workspace_tools","workspace_tools_unelevated"],"description":"Expected desktop access mode when the first prompt is admitted."}
                ,"expected_service_route":{"type":"string","pattern":"^himind-[a-f0-9]{64}$","description":"Expected desktop AI service snapshot when the first prompt is admitted."}
                ,"skill_references":{"type":"array","minItems":1,"maxItems":8,"items":{
                    "type":"object","properties":{"name":{"type":"string","minLength":1,"maxLength":160},"id":{"type":"string","pattern":"^[a-f0-9]{64}$"},"revision":{"type":"string","pattern":"^[a-f0-9]{64}$"},"package":{"type":"object","properties":{"id":{"type":"string","maxLength":128},"version":{"type":"string","maxLength":128}},"required":["id","version"],"additionalProperties":false}},
                    "required":["name","id","revision"],"additionalProperties":false
                }}
                ,"context":{"type":"object","maxProperties":32}
            },"required":["session_id","content"],"additionalProperties":false});
        }
        "managed_inbox_list" | "managed_inbox_resume" => {
            return json!({"type":"object","properties":{
                "session_id":{"type":"string","minLength":44,"maxLength":44}
            },"required":["session_id"],"additionalProperties":false});
        }
        "managed_inbox_update" | "managed_inbox_cancel" => {
            return json!({"type":"object","properties":{
                "session_id":{"type":"string","minLength":44,"maxLength":44},
                "item_id":{"type":"string","pattern":"^inbox-[a-f0-9]{64}$"},
                "revision":{"type":"integer","minimum":1},
                "content":{"type":"string","minLength":1,"maxLength":32000},
                "model_id":{"type":"string","minLength":1,"maxLength":160}
            },"required":if operation == "managed_inbox_update" {json!(["session_id","item_id","revision","content"])} else {json!(["session_id","item_id","revision"])},"additionalProperties":false});
        }
        "managed_events" => {
            return json!({"type":"object","properties":{
                "session_id":{"type":"string","minLength":44,"maxLength":44},
                "cursor":{"type":"string","maxLength":64},
                "direction":{"type":"string","enum":["after","before","latest"]},
                "limit":{"type":"integer","minimum":1,"maximum":200}
            },"required":["session_id"],"additionalProperties":false});
        }
        _ => {}
    }
    let mut properties = json!({
        "scope":{"type":"string","enum":["all","project","unassigned"]},
        "project_id":{"type":"string","minLength":1},
        "include_children":{"type":"boolean"},
        "sources":{"type":"array","minItems":1,"uniqueItems":true,"maxItems":37,
            "items":{"type":"string","minLength":1,"maxLength":64}},
        "query":{"type":"string","maxLength":200},
        "cursor":{"type":"string","maxLength":8192},
        "limit":{"type":"integer","minimum":1,"maximum":200}
    });
    let required = match operation {
        "messages" => {
            properties["session_id"] = json!({"type":"string","minLength":3,"maxLength":512});
            vec!["session_id"]
        }
        "activity" => {
            properties["from"] = json!({"type":"string","description":"Inclusive RFC3339 instant with explicit UTC offset"});
            properties["to"] = json!({"type":"string","description":"Exclusive RFC3339 instant, at most 31 days after from"});
            properties["max_chars"] =
                json!({"type":"integer","minimum":200,"maximum":MAX_CONTENT_CHARS});
            vec!["from", "to"]
        }
        _ => vec![],
    };
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

#[cfg(test)]
mod native_access_schema_tests {
    use super::*;

    #[test]
    fn native_create_modes_are_explicit_and_not_send_overrides() {
        let create = capability_schema("managed_create");
        let modes = create["properties"]["execution_access"]["enum"]
            .as_array()
            .unwrap();
        for mode in [
            "text_suggestions",
            "workspace_tools",
            "workspace_tools_unelevated",
            "read_only",
            "workspace_write",
            "approval_required",
            "full_access",
        ] {
            assert!(modes.contains(&json!(mode)));
        }
        let send = capability_schema("managed_send");
        assert!(create["properties"]["runtime_provider"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!(crate::runtime::acp::managed::OPENCODE_PROVIDER)));
        let provider_rules = create["allOf"].as_array().unwrap();
        let antigravity = provider_rules
            .iter()
            .find(|rule| {
                rule["if"]["properties"]["runtime_provider"]["const"]
                    == crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER
            })
            .unwrap();
        assert_eq!(
            antigravity["then"]["properties"]["execution_access"]["const"],
            "full_access"
        );
        assert_eq!(antigravity["then"]["required"], json!(["execution_access"]));
        for (provider, modes) in [
            (
                "personal.claude",
                json!(["read_only", "approval_required", "full_access"]),
            ),
            (
                crate::runtime::acp::managed::OPENCODE_PROVIDER,
                json!(["read_only", "full_access"]),
            ),
            (
                crate::runtime::acp::managed::WORKBUDDY_PROVIDER,
                json!(["read_only", "full_access"]),
            ),
        ] {
            let rule = provider_rules
                .iter()
                .find(|rule| {
                    let condition = &rule["if"]["properties"]["runtime_provider"];
                    condition["const"] == provider
                        || condition["enum"]
                            .as_array()
                            .is_some_and(|providers| providers.contains(&json!(provider)))
                })
                .unwrap();
            assert_eq!(
                rule["then"]["properties"]["execution_access"]["enum"],
                modes
            );
        }
        assert!(send["properties"].get("execution_access").is_none());
        assert_eq!(send["additionalProperties"], false);
    }
}

fn selected_sources(request: &Request) -> Result<Vec<SessionSource>, String> {
    let selected = request
        .sources
        .clone()
        .unwrap_or(super::available_sources()?);
    if selected.is_empty() || selected.len() > 37 {
        return Err("SESSION_SOURCES_INVALID".into());
    }
    let mut seen = HashSet::new();
    let available = super::available_sources()?;
    if !selected
        .iter()
        .all(|source| available.contains(source) && seen.insert(source.clone()))
    {
        return Err("SESSION_SOURCES_INVALID".into());
    }
    Ok(selected)
}

fn scoped_sessions(
    registry: &Registry,
    request: &Request,
    mut sessions: Vec<SessionSummary>,
) -> Result<Vec<SessionSummary>, String> {
    let scope = request.scope.unwrap_or(if request.project_id.is_some() {
        Scope::Project
    } else {
        Scope::All
    });
    if scope != Scope::Project && (request.project_id.is_some() || request.include_children) {
        return Err("SESSION_SCOPE_INVALID".into());
    }
    let ids = if scope == Scope::Project {
        let project = request
            .project_id
            .as_deref()
            .filter(|id| registry.project(id).is_some())
            .ok_or_else(|| "PROJECT_NOT_FOUND".to_string())?;
        registry.scope_ids(project, request.include_children)
    } else {
        HashSet::new()
    };
    let query = request.query.as_deref().unwrap_or("").trim().to_lowercase();
    if query.chars().count() > 200 {
        return Err("SESSION_QUERY_TOO_LONG".into());
    }
    sessions.retain(|s| {
        (match scope {
            Scope::All => true,
            Scope::Unassigned => s.project_id.is_none(),
            Scope::Project => s.project_id.as_ref().is_some_and(|id| ids.contains(id)),
        }) && (query.is_empty()
            || [
                &s.title,
                &s.working_directory,
                s.project_name.as_deref().unwrap_or(""),
            ]
            .iter()
            .any(|v| v.to_lowercase().contains(&query)))
    });
    // Stable ordering makes a cursor reproducible after service restart.
    sessions.sort_by(|a, b| {
        a.id.cmp(&b.id)
            .then(a.working_directory.cmp(&b.working_directory))
    });
    for pair in sessions.windows(2) {
        if pair[0].id == pair[1].id && pair[0].working_directory != pair[1].working_directory {
            // Never choose another profile/project silently for a colliding native ID.
            return Err("SESSION_ID_AMBIGUOUS".into());
        }
    }
    sessions.dedup_by(|a, b| a.id == b.id && a.working_directory == b.working_directory);
    Ok(sessions)
}

fn fingerprint(
    registry: &Registry,
    request: &Request,
    sessions: &[SessionSummary],
) -> Result<String, String> {
    let mut binding = request.clone();
    binding.cursor = None;
    // Binding includes limit/max_chars: resuming uses the same request options.
    let value = json!([registry.revision(), binding, sessions]);
    let bytes = serde_json::to_vec(&value).map_err(|_| "SESSION_CURSOR_INVALID".to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn decode_cursor(
    request: &Request,
    operation: &str,
    fingerprint: &str,
    count: usize,
) -> Result<Cursor, String> {
    let Some(text) = request.cursor.as_deref() else {
        return Ok(Cursor {
            version: 1,
            operation: operation.into(),
            fingerprint: fingerprint.into(),
            ..Default::default()
        });
    };
    if text.len() > 8192 {
        return Err("SESSION_CURSOR_INVALID".into());
    }
    let cursor: Cursor = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(text)
            .map_err(|_| "SESSION_CURSOR_INVALID".to_string())?,
    )
    .map_err(|_| "SESSION_CURSOR_INVALID".to_string())?;
    if cursor.version != 1
        || cursor.operation != operation
        || cursor.session > count
        // Activity adapters can expand one native message into multiple timed
        // items. Its offset is checked against the loaded page before use.
        || (operation != "activity" && cursor.within_page > 50)
    {
        return Err("SESSION_CURSOR_INVALID".into());
    }
    if cursor.fingerprint != fingerprint {
        return Err("SESSION_SNAPSHOT_CHANGED".into());
    }
    Ok(cursor)
}

fn encode_cursor(cursor: &Cursor) -> Result<String, String> {
    Ok(URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(cursor).map_err(|_| "SESSION_CURSOR_INVALID".to_string())?))
}

fn limit(request: &Request) -> Result<usize, String> {
    let limit = request.limit.unwrap_or(100);
    if !(1..=200).contains(&limit) {
        return Err("SESSION_LIMIT_INVALID".into());
    }
    Ok(limit)
}

fn max_chars(request: &Request) -> Result<usize, String> {
    let value = request.max_chars.unwrap_or(4_000);
    if !(200..=MAX_CONTENT_CHARS).contains(&value) {
        return Err("SESSION_MAX_CHARS_INVALID".into());
    }
    Ok(value)
}

fn bounded_message(
    message: &crate::session_history::SessionTranscriptMessage,
    max_chars: usize,
    activity: bool,
) -> (crate::session_history::SessionTranscriptMessage, bool) {
    let mut visible = message.clone();
    visible.content = visible.content.chars().take(max_chars).collect();
    let mut truncated = visible.content.len() != message.content.len() || visible.files.len() > 4;
    visible.files.truncate(4);
    for file in &mut visible.files {
        let path: String = file.path.chars().take(1024).collect();
        truncated |= path.len() != file.path.len();
        file.path = path;
        for value in [&mut file.before, &mut file.after, &mut file.patch] {
            if let Some(text) = value {
                let clipped: String = text.chars().take(if activity { 0 } else { 512 }).collect();
                let omitted = clipped.len() != text.len();
                file.truncated |= omitted;
                truncated |= omitted;
                *value = if activity { None } else { Some(clipped) };
            }
        }
    }
    (visible, truncated)
}

fn window(request: &Request) -> Result<(DateTime<FixedOffset>, DateTime<FixedOffset>), String> {
    let parse = |value: &Option<String>| {
        value
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .ok_or_else(|| "SESSION_TIME_RANGE_INVALID".to_string())
    };
    let from = parse(&request.from)?;
    let to = parse(&request.to)?;
    if to <= from || to.signed_duration_since(from).num_seconds() > 31 * 86400 {
        return Err("SESSION_TIME_RANGE_INVALID".into());
    }
    Ok((from, to))
}

pub(crate) fn invoke(operation: &str, input: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    if operation == "source.configure" {
        return crate::session_history_sources::external::configure(input).map_err(Into::into);
    }
    if operation == "source.get" {
        return crate::session_history_sources::external::config_get().map_err(Into::into);
    }
    let mut request: Request = serde_json::from_value(input.clone())?;
    // Validate before opening any source.
    limit(&request)?;
    if operation == "activity" {
        window(&request)?;
        max_chars(&request)?;
    }
    if request
        .query
        .as_ref()
        .is_some_and(|q| q.chars().count() > 200)
    {
        return Err("SESSION_QUERY_TOO_LONG".into());
    }
    if request.cursor.as_ref().is_some_and(|c| c.len() > 8192) {
        return Err("SESSION_CURSOR_INVALID".into());
    }
    let selected = selected_sources(&request)?;
    let registry = Registry::load()?;
    // Reject a foreign/invalid scope before touching client storage.
    scoped_sessions(&registry, &request, Vec::new())?;
    let (sessions, sources) = if operation == "activity" {
        let mut binding = request.clone();
        binding.cursor = None;
        let roots = [
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "OPENCODE_DB",
            "OPENCODE_DATA_DIR",
            "XDG_DATA_HOME",
        ]
        .map(|name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()));
        let config = crate::session_history_sources::external::config_get()?;
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&json!([binding, roots, config]))?)
        );
        let previous = request
            .cursor
            .as_ref()
            .map(|c| {
                URL_SAFE_NO_PAD
                    .decode(c)
                    .map_err(|_| "SESSION_CURSOR_INVALID")
                    .and_then(|b| {
                        serde_json::from_slice::<Cursor>(&b).map_err(|_| "SESSION_CURSOR_INVALID")
                    })
            })
            .transpose()?;
        if let Some(id) = previous.as_ref().and_then(|c| c.metadata_snapshot.clone()) {
            let result = super::snapshots::load(&id, &digest, &registry.revision())?;
            request.metadata_snapshot = Some(id);
            result
        } else {
            let (sessions, sources) = super::scan_sources(&registry, &selected)?;
            if request.cursor.is_none() {
                request.metadata_snapshot = Some(super::snapshots::save(
                    &digest,
                    &registry.revision(),
                    &sessions,
                    &sources,
                )?);
            }
            (sessions, sources)
        }
    } else {
        super::scan_sources(&registry, &selected)?
    };
    project(
        &registry,
        operation,
        &request,
        sessions,
        sources,
        |session, cursor| {
            super::transcript_page_for(
                &registry,
                session.project_id.as_deref(),
                session.id.clone(),
                cursor,
                operation == "activity",
            )
        },
    )
    .map_err(Into::into)
}

fn project(
    registry: &Registry,
    operation: &str,
    request: &Request,
    sessions: Vec<SessionSummary>,
    sources: Vec<SessionSourceStatus>,
    mut load: impl FnMut(&SessionSummary, Option<String>) -> Result<SessionTranscriptPage, String>,
) -> Result<Value, String> {
    let sessions = scoped_sessions(registry, request, sessions)?;
    let fingerprint = fingerprint(registry, request, &sessions)?;
    let mut cursor = decode_cursor(request, operation, &fingerprint, sessions.len())?;
    if request.metadata_snapshot.is_some() {
        cursor.metadata_snapshot = request.metadata_snapshot.clone();
    }
    let limit = limit(request)?;
    let complete = sources.iter().all(|s| {
        matches!(
            s.availability,
            crate::session_history::SourceAvailability::Available
        )
    });
    let mut response = json!({"schema_version":CONTRACT_VERSION,"snapshot_revision":fingerprint,
        "sources":sources,"complete":complete,"next_cursor":null});
    match operation {
        "sources" => {
            response["total"] = json!(sessions.len());
        }
        "list" => {
            let end = cursor.session.saturating_add(limit).min(sessions.len());
            response["sessions"] = json!(&sessions[cursor.session..end]);
            response["total"] = json!(sessions.len());
            cursor.session = end;
            if end < sessions.len() {
                response["next_cursor"] = json!(encode_cursor(&cursor)?);
            }
        }
        "messages" => {
            let session = sessions
                .iter()
                .find(|s| Some(&s.id) == request.session_id.as_ref())
                .ok_or_else(|| "SESSION_NOT_FOUND".to_string())?;
            let page = load(session, cursor.message.clone())?;
            response["session"] = json!(session);
            if cursor.within_page > page.messages.len() {
                return Err("SESSION_SNAPSHOT_CHANGED".into());
            }
            let revision = format!(
                "{:x}",
                Sha256::digest(
                    serde_json::to_vec(&page).map_err(|_| "SESSION_PAGE_INVALID".to_string())?
                )
            );
            if cursor
                .page_revision
                .as_ref()
                .is_some_and(|r| r != &revision)
            {
                return Err("SESSION_SNAPSHOT_CHANGED".into());
            }
            let end = cursor
                .within_page
                .saturating_add(limit)
                .min(page.messages.len());
            let mut truncated = false;
            let messages: Vec<_> = page.messages[cursor.within_page..end]
                .iter()
                .map(|message| {
                    let (message, clipped) = bounded_message(message, MAX_CONTENT_CHARS, false);
                    truncated |= clipped;
                    message
                })
                .collect();
            response["messages"] = json!(messages);
            response["truncated"] = json!(truncated);
            response["through_seq"] = json!(page.through_seq);
            response["usage"] = Value::Null;
            response["usage_status"] = json!("not_projected");
            if end < page.messages.len() {
                cursor.within_page = end;
                cursor.page_revision = Some(revision);
                response["next_cursor"] = json!(encode_cursor(&cursor)?);
            } else {
                if page.next_cursor.is_some() && page.next_cursor == cursor.message {
                    return Err("SESSION_CURSOR_NOT_ADVANCING".into());
                }
                cursor.message = page.next_cursor;
                cursor.within_page = 0;
                cursor.page_revision = None;
                if cursor.message.is_some() {
                    response["next_cursor"] = json!(encode_cursor(&cursor)?);
                }
            }
        }
        "activity" => {
            let (from, to) = window(request)?;
            let max_chars = max_chars(request)?;
            let mut rows = Vec::new();
            let mut skipped = Vec::new();
            let mut undated = 0;
            let mut pages = 0;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while cursor.session < sessions.len()
                && rows.len() < limit
                && pages < MAX_BODY_PAGES
                && std::time::Instant::now() < deadline
            {
                let session = &sessions[cursor.session];
                let page = match load(session, cursor.message.clone()) {
                    Ok(page) => page,
                    Err(error) => {
                        skipped.push(json!({"session_id":session.id,"reason":error}));
                        cursor.session += 1;
                        cursor.message = None;
                        cursor.within_page = 0;
                        cursor.page_revision = None;
                        pages += 1;
                        continue;
                    }
                };
                pages += 1;
                if cursor.within_page > page.messages.len() {
                    return Err("SESSION_SNAPSHOT_CHANGED".into());
                }
                let page_revision = format!(
                    "{:x}",
                    Sha256::digest(
                        serde_json::to_vec(&page).map_err(|_| "SESSION_PAGE_INVALID".to_string())?
                    )
                );
                if cursor
                    .page_revision
                    .as_ref()
                    .is_some_and(|expected| expected != &page_revision)
                {
                    return Err("SESSION_SNAPSHOT_CHANGED".into());
                }
                let mut consumed = cursor.within_page;
                for message in page.messages.iter().skip(cursor.within_page) {
                    consumed += 1;
                    if let Some(execution) = &message.execution {
                        let start = DateTime::from_timestamp_millis(execution.started_at_ms);
                        let end = DateTime::from_timestamp_millis(execution.completed_at_ms);
                        if let (Some(start), Some(end)) = (start, end) {
                            if start < to && end > from {
                                let from = start.fixed_offset().max(from);
                                let to = end.fixed_offset().min(to);
                                rows.push(json!({"session":session,"kind":"agent_execution",
                                    "message":{"id":message.id},"execution":{"from":from.to_rfc3339(),"to":to.to_rfc3339()},
                                    "evidence":{"session_id":session.id,"message_id":message.id,
                                        "snapshot_revision":fingerprint,"basis":execution.basis}}));
                                if rows.len() >= limit {
                                    break;
                                }
                            }
                        }
                        continue;
                    }
                    if !matches!(message.role.as_str(), "user" | "assistant") {
                        continue;
                    }
                    let Some(time) = message
                        .timestamp
                        .as_deref()
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    else {
                        undated += 1;
                        continue;
                    };
                    if time < from || time >= to {
                        continue;
                    }
                    let (visible, truncated) = bounded_message(message, max_chars, true);
                    let content_sha256 =
                        format!("{:x}", Sha256::digest(message.content.as_bytes()));
                    let kind = if !message.files.is_empty() {
                        "file_request"
                    } else {
                        "dialogue"
                    };
                    rows.push(json!({"session":session,"message":visible,"kind":kind,"truncated":truncated,
                        "evidence":{"session_id":session.id,"message_id":message.id,"snapshot_revision":fingerprint,"content_sha256":content_sha256}}));
                    if rows.len() >= limit {
                        break;
                    }
                }
                if consumed < page.messages.len() {
                    // Freeze the provider's native page boundary before returning a
                    // partial page, so new appends do not shift the page on resume.
                    if let Some(boundary) = &page.snapshot_cursor {
                        cursor.message = Some(boundary.clone());
                    }
                    cursor.within_page = consumed;
                    cursor.page_revision = Some(page_revision);
                } else {
                    cursor.within_page = 0;
                    cursor.page_revision = None;
                    if page.next_cursor.is_some() && page.next_cursor == cursor.message {
                        return Err("SESSION_CURSOR_NOT_ADVANCING".into());
                    }
                    cursor.message = page.next_cursor;
                    if cursor.message.is_none() {
                        cursor.session += 1;
                    }
                }
            }
            response["activities"] = json!(rows);
            response["skipped"] = json!(skipped);
            response["undated_messages"] = json!(undated);
            response["usage_status"] = json!("not_projected");
            response["budget_exhausted"] = json!(
                (pages >= MAX_BODY_PAGES || std::time::Instant::now() >= deadline)
                    && cursor.session < sessions.len()
            );
            response["complete"] = json!(complete && skipped.is_empty() && undated == 0);
            if cursor.session < sessions.len() {
                response["next_cursor"] = json!(encode_cursor(&cursor)?);
            }
        }
        _ => return Err("SESSION_OPERATION_INVALID".into()),
    }
    if serde_json::to_vec(&response)
        .map_err(|_| "SESSION_RESPONSE_INVALID".to_string())?
        .len()
        > 12 * 1024 * 1024
    {
        return Err("SESSION_RESPONSE_TOO_LARGE".into());
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_history::{
        SessionCapabilities, SessionTranscriptMessage, SourceAvailability,
    };
    use crate::workspace_registry::RegistryProject;

    #[test]
    fn harness_activity_keeps_offline_identity_page_boundaries_and_unknown_times() {
        use crate::session_service::runtime::{
            control::SessionRuntimeReference, events::SessionRuntimeEvent,
        };
        let root = std::env::temp_dir().join(format!("harness-activity-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let ledger = crate::store::local_runs::LocalRunLedger::new(root.join("ledger.sqlite3"));
        let provider = crate::session_service::runtime::deepseek_harness::PROVIDER;
        let reference = SessionRuntimeReference::new_managed(
            provider,
            "native-activity",
            Some(root.to_string_lossy().into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let date = chrono::DateTime::parse_from_rfc3339("2026-11-20T00:00:00Z")
            .unwrap()
            .timestamp_millis();
        let mut event = SessionRuntimeEvent {
            runtime_provider: provider.into(),
            provider_session_id: reference.provider_session_id.clone(),
            provider_event_id: String::new(),
            provider_sequence: None,
            turn_id: Some("turn".into()),
            event_type: "message.user".into(),
            occurred_at_ms: Some(date),
            payload: json!({"content":"first request"}),
        };
        for (index, kind, content, time) in [
            (1, "message.user", "first request", Some(date)),
            (2, "message.assistant", "first result", Some(date + 1000)),
            (3, "message.user", "unknown time", None),
        ] {
            event.provider_event_id = format!("event-{index}");
            event.event_type = kind.into();
            event.payload = json!({"content":content});
            event.occurred_at_ms = time;
            ledger.append_session_event(&event).unwrap();
        }
        let registry = Registry::default();
        let scan = crate::session_service::managed_history::scan_with(&ledger, &registry).unwrap();
        let mut request: Request = serde_json::from_value(json!({
            "sources":["deepseek-harness"],"from":"2026-11-20T00:00:00Z","to":"2026-11-21T00:00:00Z","limit":1,
        })).unwrap();
        let mut rows = Vec::new();
        let mut undated = 0;
        for iteration in 0..4 {
            let reopened = crate::store::local_runs::LocalRunLedger::new(ledger.path());
            let value = project(
                &registry,
                "activity",
                &request,
                scan.sessions.clone(),
                vec![scan.status.clone()],
                |session, cursor| {
                    crate::session_service::managed_history::transcript_with(
                        &reopened,
                        &registry,
                        None,
                        &session.native_id,
                        cursor.as_deref(),
                        32,
                    )
                },
            )
            .unwrap();
            undated += value["undated_messages"].as_u64().unwrap();
            rows.extend(value["activities"].as_array().unwrap().clone());
            if iteration == 0 {
                // A later append cannot shift the frozen body page on resume.
                event.provider_event_id = "late".into();
                event.occurred_at_ms = Some(date + 2000);
                event.payload = json!({"content":"not part of this page"});
                ledger.append_session_event(&event).unwrap();
            }
            request.cursor = value["next_cursor"].as_str().map(str::to_string);
            if request.cursor.is_none() {
                break;
            }
        }
        assert!(request.cursor.is_none());
        assert_eq!(
            undated, 1,
            "observation time must never become message activity time"
        );
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|row| row["session"]["source"] == "deepseek-harness"
                && row["session"]["native_id"] == "native-activity"));
        let content: Vec<_> = rows
            .iter()
            .map(|row| row["message"]["content"].as_str().unwrap())
            .collect();
        assert_eq!(content, vec!["first request", "first result"]);
        drop(ledger);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn registry() -> Registry {
        Registry {
            projects: vec![
                RegistryProject {
                    id: "root".into(),
                    name: "设备平台".into(),
                    ..Default::default()
                },
                RegistryProject {
                    id: "child".into(),
                    name: "设备配置".into(),
                    parent_id: "root".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }
    fn session(id: &str, owner: Option<&str>) -> SessionSummary {
        SessionSummary::new(
            SessionSource::Codex,
            id.into(),
            format!("G:/synthetic/{id}"),
            "工作".into(),
            Some("2026-11-17T00:00:00Z".into()),
            None,
            SessionCapabilities::default(),
            owner.map(|id| crate::session_history::WorkspaceAssociation {
                project_id: id.into(),
                project_name: "别名".into(),
                binding_path: "G:/synthetic".into(),
            }),
        )
        .unwrap()
    }
    fn status() -> Vec<SessionSourceStatus> {
        vec![SessionSourceStatus {
            source: SessionSource::Codex,
            availability: SourceAvailability::Available,
            session_count: 1,
            error_code: None,
        }]
    }
    fn page(times: &[Option<&str>]) -> SessionTranscriptPage {
        SessionTranscriptPage {
            snapshot_cursor: None,
            session_id: "codex:a".into(),
            through_seq: None,
            next_cursor: None,
            messages: times
                .iter()
                .enumerate()
                .map(|(i, time)| SessionTranscriptMessage {
                    execution: None,
                    id: i.to_string(),
                    role: "user".into(),
                    content: format!("实现功能 {i}"),
                    timestamp: time.map(Into::into),
                    files: vec![],
                })
                .collect(),
        }
    }
    fn request(input: Value) -> Request {
        serde_json::from_value(input).unwrap()
    }

    #[test]
    fn messages_limit_resumes_without_skipping_the_rest_of_a_native_page() {
        let mut r = request(json!({"session_id":"codex:a","limit":1}));
        let load = |_: &SessionSummary, _| Ok(page(&[None, None]));
        let one = project(
            &registry(),
            "messages",
            &r,
            vec![session("a", None)],
            status(),
            load,
        )
        .unwrap();
        assert_eq!(one["messages"].as_array().unwrap().len(), 1);
        r.cursor = one["next_cursor"].as_str().map(Into::into);
        let two = project(
            &registry(),
            "messages",
            &r,
            vec![session("a", None)],
            status(),
            load,
        )
        .unwrap();
        assert_eq!(two["messages"][0]["id"], "1");
        assert!(two["next_cursor"].is_null());
    }

    #[test]
    fn scopes_preserve_child_ownership_and_unassigned_sessions() {
        let data = vec![
            session("a", Some("root")),
            session("b", Some("child")),
            session("c", None),
        ];
        let run = |r: Request| {
            project(&registry(), "list", &r, data.clone(), status(), |_, _| {
                panic!("metadata must not read body")
            })
            .unwrap()
        };
        assert_eq!(run(request(json!({})))["total"], 3);
        let result = run(request(
            json!({"scope":"project","project_id":"root","include_children":true}),
        ));
        assert_eq!(result["total"], 2);
        assert_eq!(result["sessions"][1]["project_id"], "child");
        assert_eq!(
            run(request(json!({"scope":"unassigned"})))["sessions"][0]["native_id"],
            "c"
        );
        assert!(scoped_sessions(
            &registry(),
            &request(json!({"scope":"all","project_id":"root"})),
            data
        )
        .is_err());
    }

    #[test]
    fn date_window_is_half_open_and_not_based_on_session_update() {
        let r =
            request(json!({"from":"2026-11-16T00:00:00-07:00","to":"2026-11-17T00:00:00-07:00"}));
        let result = project(
            &registry(),
            "activity",
            &r,
            vec![session("a", None)],
            status(),
            |_, _| {
                Ok(page(&[
                    Some("2026-11-16T06:59:59Z"),
                    Some("2026-11-16T07:00:00Z"),
                    Some("2026-11-17T06:59:59Z"),
                    Some("2026-11-17T07:00:00Z"),
                    None,
                ]))
            },
        )
        .unwrap();
        let rows = result["activities"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["message"]["id"], "1");
        assert_eq!(result["undated_messages"], 1);
        assert_eq!(result["complete"], false);
        assert_eq!(
            rows[0]["evidence"]["content_sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
    }

    #[test]
    fn activity_cursor_resumes_within_page_across_service_restart() {
        let mut r =
            request(json!({"from":"2026-11-16T00:00:00Z","to":"2026-11-17T00:00:00Z","limit":1}));
        let load = |_: &SessionSummary, _| {
            Ok(page(&[
                Some("2026-11-16T10:00:00Z"),
                Some("2026-11-16T11:00:00Z"),
            ]))
        };
        let one = project(
            &registry(),
            "activity",
            &r,
            vec![session("a", None)],
            status(),
            load,
        )
        .unwrap();
        r.cursor = one["next_cursor"].as_str().map(Into::into);
        let two = project(
            &registry(),
            "activity",
            &r,
            vec![session("a", None)],
            status(),
            load,
        )
        .unwrap();
        assert_eq!(one["activities"][0]["message"]["id"], "0");
        assert_eq!(two["activities"][0]["message"]["id"], "1");
        assert!(two["next_cursor"].is_null());
        let mut changed = session("a", None);
        changed.updated_at = Some("2026-11-18T00:00:00Z".into());
        assert_eq!(
            project(&registry(), "activity", &r, vec![changed], status(), load).unwrap_err(),
            "SESSION_SNAPSHOT_CHANGED"
        );
        let changed_page = |_: &SessionSummary, _| {
            let mut p = page(&[Some("2026-11-16T10:00:00Z"), Some("2026-11-16T11:00:00Z")]);
            p.messages[0].content = "changed".into();
            Ok(p)
        };
        assert_eq!(
            project(
                &registry(),
                "activity",
                &r,
                vec![session("a", None)],
                status(),
                changed_page
            )
            .unwrap_err(),
            "SESSION_SNAPSHOT_CHANGED"
        );
    }

    #[test]
    fn activity_cursor_resumes_expanded_execution_page_past_fifty_items() {
        let mut request = request(json!({
            "from":"2026-11-16T00:00:00Z", "to":"2026-11-17T00:00:00Z", "limit":200
        }));
        let started_at_ms = DateTime::parse_from_rfc3339("2026-11-16T10:00:00Z")
            .unwrap()
            .timestamp_millis();
        let load = |_: &SessionSummary, boundary: Option<String>| {
            assert!(boundary.is_none() || boundary.as_deref() == Some("50"));
            Ok(SessionTranscriptPage {
                session_id: "codex:a".into(),
                snapshot_cursor: Some("50".into()),
                through_seq: Some(49),
                next_cursor: None,
                // A native page of 50 messages expands into more activity items.
                messages: (0..250)
                    .map(|i| SessionTranscriptMessage {
                        execution: Some(crate::session_history::SessionExecutionTiming {
                            basis: "opencode_item_timing_v1".into(),
                            started_at_ms,
                            completed_at_ms: started_at_ms + 1000,
                        }),
                        id: format!("execution:{i}"),
                        role: "execution".into(),
                        content: String::new(),
                        timestamp: None,
                        files: vec![],
                    })
                    .collect(),
            })
        };
        let first = project(
            &registry(),
            "activity",
            &request,
            vec![session("a", None)],
            status(),
            load,
        )
        .unwrap();
        assert_eq!(first["activities"].as_array().unwrap().len(), 200);
        request.cursor = first["next_cursor"].as_str().map(Into::into);
        let second = project(
            &registry(),
            "activity",
            &request,
            vec![session("a", None)],
            status(),
            load,
        )
        .unwrap();
        assert_eq!(second["activities"].as_array().unwrap().len(), 50);
        assert_eq!(second["activities"][0]["message"]["id"], "execution:200");
        assert!(second["next_cursor"].is_null());
        let ids: HashSet<_> = first["activities"]
            .as_array()
            .unwrap()
            .iter()
            .chain(second["activities"].as_array().unwrap())
            .map(|row| row["message"]["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 250);
    }

    #[test]
    fn page_budget_returns_restartable_cursor_even_without_matching_rows() {
        let r = request(json!({"from":"2026-11-16T00:00:00Z","to":"2026-11-17T00:00:00Z"}));
        let data = (0..MAX_BODY_PAGES + 4)
            .map(|i| session(&format!("a{i:02}"), None))
            .collect();
        let result = project(&registry(), "activity", &r, data, status(), |_, _| {
            Ok(page(&[Some("2026-11-10T00:00:00Z")]))
        })
        .unwrap();
        assert!(result["activities"].as_array().unwrap().is_empty());
        assert_eq!(result["budget_exhausted"], true);
        assert!(result["next_cursor"].is_string());
    }

    #[test]
    fn failures_are_reported_and_cursor_advances_past_bad_session() {
        let r = request(json!({"from":"2026-11-16T00:00:00Z","to":"2026-11-17T00:00:00Z"}));
        let result = project(
            &registry(),
            "activity",
            &r,
            vec![session("a", None), session("b", None)],
            status(),
            |s, _| {
                if s.native_id == "a" {
                    Err("source_unreadable".into())
                } else {
                    Ok(page(&[Some("2026-11-16T00:00:00Z")]))
                }
            },
        )
        .unwrap();
        assert_eq!(result["complete"], false);
        assert_eq!(result["skipped"][0]["reason"], "source_unreadable");
        assert_eq!(result["activities"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn rejects_ambiguous_ids_invalid_windows_and_foreign_scope_reads() {
        let mut twin = session("a", Some("root"));
        twin.working_directory = "G:/other".into();
        assert_eq!(
            scoped_sessions(
                &registry(),
                &Request::default(),
                vec![session("a", None), twin]
            )
            .unwrap_err(),
            "SESSION_ID_AMBIGUOUS"
        );
        assert!(window(&request(json!({"from":"2026-11-16","to":"2026-11-17"}))).is_err());
        assert!(window(&request(
            json!({"from":"2026-09-16T00:00:00Z","to":"2026-11-17T00:00:00Z"})
        ))
        .is_err());
        let r = request(json!({"scope":"project","project_id":"root","session_id":"codex:a"}));
        assert_eq!(
            project(
                &registry(),
                "messages",
                &r,
                vec![session("a", Some("child"))],
                status(),
                |_, _| panic!("out of scope")
            )
            .unwrap_err(),
            "SESSION_NOT_FOUND"
        );
    }
}
