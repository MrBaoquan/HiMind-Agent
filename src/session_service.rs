//! Shared history and managed-session service for desktop commands and the capability gateway.

use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;

pub(crate) mod host;
pub(crate) mod local_results;
mod managed_history;
mod pending_input;
pub(crate) mod personal_chat;
pub(crate) mod personal_chat_reply;
mod provider;
mod query;
mod requests;
pub(crate) mod runtime;
mod settings;
mod snapshots;
pub(crate) mod workflow_artifacts;
pub(crate) use query::capability_schema;

#[cfg(test)]
mod managed_integration_tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedCreateRequest {
    workspace_root: String,
    project_id: Option<String>,
    request_id: Option<String>,
    runtime_provider: Option<String>,
    runtime_instance_id: Option<String>,
    execution_access: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedGetRequest {
    session_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedListRequest {
    cursor: Option<String>,
    limit: Option<usize>,
    project_id: Option<String>,
    #[serde(default)]
    include_children: bool,
    workspace_root: Option<String>,
    query: Option<String>,
    archived: Option<bool>,
    #[serde(default)]
    deleted: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedUpdateRequest {
    session_id: String,
    title: Option<String>,
    pinned: Option<bool>,
    archived: Option<bool>,
    deleted: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedSendRequest {
    session_id: String,
    content: String,
    request_id: Option<String>,
    file_grant_id: Option<String>,
    image_grant_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedSteerRequest {
    session_id: String,
    content: String,
    request_id: String,
    expected_turn_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedInterruptRequest {
    session_id: String,
    expected_turn_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedRequestQuery {
    request_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedEventsRequest {
    session_id: String,
    cursor: Option<String>,
    limit: Option<usize>,
    direction: Option<String>,
}

fn managed_ledger() -> Result<crate::store::local_runs::LocalRunLedger, String> {
    crate::store::local_runs::LocalRunLedger::open_default().map_err(|error| error.to_string())
}

fn register_managed_session(
    ledger: &crate::store::local_runs::LocalRunLedger,
    provider: &str,
    workspace_ref: &str,
    project_id: Option<String>,
    provider_session_id: &str,
    execution_access: Option<&str>,
) -> Result<runtime::control::SessionRuntimeReference, String> {
    register_managed_session_with_executor(
        ledger,
        provider,
        workspace_ref,
        project_id,
        provider_session_id,
        execution_access,
        None,
    )
}

fn register_managed_session_with_executor(
    ledger: &crate::store::local_runs::LocalRunLedger,
    provider: &str,
    workspace_ref: &str,
    project_id: Option<String>,
    provider_session_id: &str,
    execution_access: Option<&str>,
    executor: Option<&crate::store::local_runs::session_executor::SessionExecutorBinding>,
) -> Result<runtime::control::SessionRuntimeReference, String> {
    use crate::session_history::SessionSource;
    let source = match provider {
        crate::runtime::PROVIDER_BUILTIN => Some(SessionSource::Dsh),
        crate::runtime::PROVIDER_CODEX => Some(SessionSource::Codex),
        runtime::claude::PROVIDER => Some(SessionSource::ClaudeCode),
        crate::runtime::acp::managed::OPENCODE_PROVIDER => Some(SessionSource::OpenCode),
        runtime::deepseek_harness::PROVIDER => None,
        _ => return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into()),
    };
    let mut reference = runtime::control::SessionRuntimeReference::new_managed(
        provider,
        &provider_session_id,
        Some(workspace_ref.to_string()),
        project_id,
    )?;
    reference.history_session_id = source
        .map(|source| source.stable_session_id(provider_session_id))
        .transpose()?;
    reference.validate()?;
    ledger
        .register_session_binding_with_executor(&reference, execution_access, executor)
        .map_err(|error| error.to_string())
}

fn managed_reference(
    session_id: &str,
) -> Result<runtime::control::SessionRuntimeReference, Box<dyn std::error::Error>> {
    if !session_id.starts_with("managed:") {
        return Err("SESSION_MANAGED_ID_REQUIRED".into());
    }
    let reference = managed_ledger()
        .map_err(std::io::Error::other)?
        .get_public_session_binding(session_id)?
        .ok_or("SESSION_NOT_FOUND")?;
    if !provider::supported(&reference.runtime_provider) {
        return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
    }
    if reference.workspace_ref.is_none() {
        return Err("SESSION_WORKSPACE_REQUIRED".into());
    }
    Ok(reference)
}

fn invoke_managed(operation: &str, input: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    if matches!(
        operation,
        "managed_create"
            | "managed_send"
            | "managed_steer"
            | "managed_request_get"
            | "managed_request_reconcile"
    ) && input["request_id"]
        .as_str()
        .is_some_and(|id| id.starts_with(crate::channels::contracts::CHANNEL_REQUEST_ID_PREFIX))
    {
        return Err("SESSION_REQUEST_NAMESPACE_RESERVED".into());
    }
    let result: Result<Value, Box<dyn std::error::Error>> = match operation {
        "managed_create" => {
            let request: ManagedCreateRequest = serde_json::from_value(input.clone())?;
            let runtime_provider = request
                .runtime_provider
                .as_deref()
                .unwrap_or(crate::runtime::PROVIDER_CODEX);
            if runtime_provider == crate::runtime::PROVIDER_BUILTIN {
                return Err("SESSION_RUNTIME_RETIRED".into());
            }
            if !provider::supported(runtime_provider) {
                return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
            }
            let execution_access =
                provider::creation_access(runtime_provider, request.execution_access.as_deref())?;
            let raw_workspace = request.workspace_root.trim();
            let path = Path::new(raw_workspace);
            if raw_workspace.is_empty()
                || raw_workspace.len() > 4096
                || !path.is_absolute()
                || !path.is_dir()
            {
                return Err(std::io::Error::other("SESSION_WORKSPACE_INVALID").into());
            }
            let workspace_ref = crate::extension_workspace::display_path(path);
            let normalized = crate::workspace_registry::normalize_path(&workspace_ref)
                .map_err(std::io::Error::other)?;
            let registry = crate::workspace_registry::Registry::load()
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            let owner = crate::workspace_registry::resolve_path(&registry, &normalized)
                .map_err(std::io::Error::other)?;
            let requested_project = request.project_id.map(|id| id.trim().to_string());
            if requested_project.as_deref().is_some_and(str::is_empty) {
                return Err(std::io::Error::other("SESSION_PROJECT_INVALID").into());
            }
            let project_id =
                requested_project.or_else(|| owner.as_ref().map(|hit| hit.project.id.clone()));
            if let Some(project_id) = project_id.as_deref() {
                if registry.project(project_id).is_none() {
                    return Err("PROJECT_NOT_FOUND".into());
                }
                if owner.as_ref().map(|hit| hit.project.id.as_str()) != Some(project_id) {
                    return Err("SESSION_PROJECT_WORKSPACE_MISMATCH".into());
                }
            }
            let response = requests::create_for_instance(
                &managed_ledger().map_err(std::io::Error::other)?,
                &workspace_ref,
                project_id,
                request.request_id.as_deref(),
                runtime_provider,
                execution_access.as_deref(),
                request.runtime_instance_id.as_deref(),
            )
            .map_err(std::io::Error::other)?;
            Ok(response)
        }
        "managed_settings" => {
            let request: ManagedGetRequest = serde_json::from_value(input.clone())?;
            let reference = managed_reference(&request.session_id)?;
            Ok(settings::read(&reference))
        }
        "managed_model_update" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Selection {
                session_id: String,
                model_id: String,
            }
            let request: Selection = serde_json::from_value(input.clone())?;
            if request.model_id.is_empty() || request.model_id.len() > 2048 {
                return Err("SESSION_MODEL_INVALID".into());
            }
            let reference = managed_reference(&request.session_id)?;
            provider::set_model(&reference, &request.model_id).map_err(std::io::Error::other)?;
            Ok(settings::read(&reference))
        }
        "managed_get" => {
            let request: ManagedGetRequest = serde_json::from_value(input.clone())?;
            if !request.session_id.starts_with("managed:") {
                return Err("SESSION_MANAGED_ID_REQUIRED".into());
            }
            let ledger = managed_ledger().map_err(std::io::Error::other)?;
            let reference = ledger
                .get_public_session_binding(&request.session_id)?
                .ok_or_else(|| std::io::Error::other("SESSION_NOT_FOUND"))?;
            let deleted = ledger.session_is_deleted(&reference.session_id)?;
            let pending_input = pending_input::read(&reference);
            let subscription = ledger.session_stream_state(&reference.session_id)?;
            let turn_state = ledger.session_turn_state(&reference.session_id)?;
            let turn_interrupt = matches!(
                reference.runtime_provider.as_str(),
                crate::runtime::PROVIDER_CODEX
                    | runtime::claude::PROVIDER
                    | runtime::deepseek_harness::PROVIDER
                    | crate::runtime::acp::managed::OPENCODE_PROVIDER
            ) && reference.workspace_ref.as_deref().is_some_and(|workspace| {
                if let Some(backend) =
                    crate::runtime::acp::managed::Backend::for_provider(&reference.runtime_provider)
                {
                    runtime::deepseek_harness::owner_available(
                        backend,
                        workspace,
                        &reference.session_id,
                    )
                } else {
                    runtime::controller::is_available(&reference.runtime_provider, workspace)
                }
            });
            let access = match reference.runtime_provider.as_str() {
                crate::runtime::PROVIDER_CODEX => ledger
                    .session_execution_access(&reference.session_id)?
                    .unwrap_or_else(|| "text_suggestions".into()),
                runtime::claude::PROVIDER => ledger
                    .session_execution_access(&reference.session_id)?
                    .unwrap_or_else(|| runtime::claude::EXECUTION_ACCESS.into()),
                runtime::deepseek_harness::PROVIDER
                | crate::runtime::acp::managed::OPENCODE_PROVIDER => ledger
                    .session_execution_access(&reference.session_id)?
                    .unwrap_or_else(|| runtime::deepseek_harness::EXECUTION_ACCESS.into()),
                crate::runtime::PROVIDER_BUILTIN => "read_only_history".into(),
                _ => "native_runtime".into(),
            };
            let supports_image_context =
                reference.runtime_provider == crate::runtime::PROVIDER_CODEX && cfg!(windows);
            let supports_turn_steer = reference.runtime_provider == crate::runtime::PROVIDER_CODEX
                && reference
                    .workspace_ref
                    .as_deref()
                    .is_some_and(runtime::codex::supports_steer);
            let executor = settings::executor_record(&ledger, &reference.session_id);
            Ok(
                json!({"session": reference,"executor":executor,"deleted":deleted,"subscription":subscription,"turn_state":turn_state,"pending_input":pending_input,"runtime_capabilities":{"supports_turn_interrupt":turn_interrupt,"supports_turn_steer":supports_turn_steer,"supports_message_queue":false,"supports_image_context":supports_image_context,"execution_access":access}}),
            )
        }
        "managed_list" => {
            let request: ManagedListRequest = serde_json::from_value(input.clone())?;
            let limit = request.limit.unwrap_or(100);
            if !(1..=200).contains(&limit) {
                return Err("SESSION_LIMIT_INVALID".into());
            }
            let offset = request
                .cursor
                .as_deref()
                .filter(|cursor| !cursor.trim().is_empty())
                .map(|cursor| {
                    cursor
                        .parse::<usize>()
                        .map_err(|_| "SESSION_CURSOR_INVALID")
                })
                .transpose()?
                .unwrap_or(0);
            if offset > 1_000_000 {
                return Err("SESSION_CURSOR_INVALID".into());
            }
            let projects = if let Some(project) = request.project_id.as_deref() {
                let registry = crate::workspace_registry::Registry::load()?;
                if registry.project(project).is_none() {
                    return Err("PROJECT_NOT_FOUND".into());
                }
                Some(
                    registry
                        .scope_ids(project, request.include_children)
                        .into_iter()
                        .collect::<Vec<_>>(),
                )
            } else {
                if request.include_children {
                    return Err("SESSION_SCOPE_INVALID".into());
                }
                None
            };
            let workspace = request
                .workspace_root
                .as_deref()
                .map(crate::workspace_registry::normalize_path)
                .transpose()
                .map_err(std::io::Error::other)?;
            managed_ledger()
                .map_err(std::io::Error::other)?
                .session_catalog(
                    limit,
                    offset,
                    projects.as_deref(),
                    workspace.as_deref(),
                    request.query.as_deref(),
                    request.archived,
                    request.deleted,
                )
        }
        "managed_update" => {
            let request: ManagedUpdateRequest = serde_json::from_value(input.clone())?;
            managed_ledger()
                .map_err(std::io::Error::other)?
                .update_session_organization(
                    &request.session_id,
                    request.title.as_deref(),
                    request.pinned,
                    request.archived,
                    request.deleted,
                )
        }
        "managed_steer" => {
            let request: ManagedSteerRequest = serde_json::from_value(input.clone())?;
            if request.content.trim().is_empty() || request.content.encode_utf16().count() > 32_000
            {
                return Err("SESSION_MESSAGE_INVALID".into());
            }
            if runtime::events::native_item_id(&request.expected_turn_id).is_none() {
                return Err("SESSION_TURN_INVALID".into());
            }
            let reference = managed_reference(&request.session_id)?;
            requests::steer(
                &managed_ledger().map_err(std::io::Error::other)?,
                &reference,
                &request.content,
                &request.request_id,
                &request.expected_turn_id,
            )
            .map_err(|e| std::io::Error::other(e).into())
        }
        "managed_send" => {
            let request: ManagedSendRequest = serde_json::from_value(input.clone())?;
            if !request.session_id.starts_with("managed:") {
                return Err("SESSION_MANAGED_ID_REQUIRED".into());
            }
            let content = request.content.as_str();
            if content.trim().is_empty() || content.chars().count() > 32_000 {
                return Err("SESSION_MESSAGE_INVALID".into());
            }
            let ledger = managed_ledger().map_err(std::io::Error::other)?;
            let reference = ledger
                .get_public_session_binding(&request.session_id)?
                .ok_or("SESSION_NOT_FOUND")?;
            if !provider::supported(&reference.runtime_provider) {
                return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
            }
            if reference.workspace_ref.is_none() {
                return Err("SESSION_WORKSPACE_REQUIRED".into());
            }
            requests::send(
                &ledger,
                &reference,
                content,
                request.request_id.as_deref(),
                request.file_grant_id.as_deref(),
                request.image_grant_id.as_deref(),
            )
            .map_err(|e| std::io::Error::other(e).into())
        }
        "managed_snapshot" | "managed_interrupt" => {
            let (session_id, payload) = if operation == "managed_interrupt" {
                let request: ManagedInterruptRequest = serde_json::from_value(input.clone())?;
                if request.expected_turn_id.as_ref().is_some_and(|id| {
                    id.is_empty() || id.len() > 512 || id.chars().any(char::is_control)
                }) {
                    return Err("SESSION_TURN_INVALID".into());
                }
                let payload = request
                    .expected_turn_id
                    .map(|id| json!({"expected_turn_id":id}))
                    .unwrap_or_else(|| json!({}));
                (request.session_id, payload)
            } else {
                let request: ManagedGetRequest = serde_json::from_value(input.clone())?;
                (request.session_id, json!({}))
            };
            let reference = managed_reference(&session_id)?;
            let command_type = if operation == "managed_snapshot" {
                "session.snapshot"
            } else {
                "session.interrupt"
            };
            let response = provider::command(&reference, command_type, &payload)
                .map_err(std::io::Error::other)?;
            if operation == "managed_snapshot" {
                Ok(json!({"session": reference, "snapshot": response}))
            } else {
                Ok(json!({"session": reference, "acknowledgement": response}))
            }
        }
        "managed_reconcile" => {
            let request: ManagedGetRequest = serde_json::from_value(input.clone())?;
            let reference = managed_reference(&request.session_id)?;
            let result = provider::reconcile(
                &managed_ledger().map_err(std::io::Error::other)?,
                &reference,
            )
            .map_err(std::io::Error::other)?;
            Ok(json!({"session": reference, "reconciliation": result}))
        }
        "managed_request_get" | "managed_request_reconcile" => {
            let request: ManagedRequestQuery = serde_json::from_value(input.clone())?;
            if !(8..=128).contains(&request.request_id.len())
                || !request
                    .request_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
            {
                return Err("SESSION_REQUEST_INVALID".into());
            }
            let ledger = managed_ledger().map_err(std::io::Error::other)?;
            if operation == "managed_request_get" {
                requests::get(&ledger, &request.request_id)
                    .map_err(|e| std::io::Error::other(e).into())
            } else {
                requests::reconcile(&ledger, &request.request_id)
                    .map_err(|e| std::io::Error::other(e).into())
            }
        }
        "managed_events" => {
            let request: ManagedEventsRequest = serde_json::from_value(input.clone())?;
            if !request.session_id.starts_with("managed:") {
                return Err("SESSION_MANAGED_ID_REQUIRED".into());
            }
            let limit = request.limit.unwrap_or(100);
            if !(1..=200).contains(&limit) {
                return Err("SESSION_LIMIT_INVALID".into());
            }
            let cursor_prefix = format!("{}:", request.session_id);
            let direction = request.direction.as_deref().unwrap_or("after");
            if !matches!(direction, "after" | "before" | "latest")
                || (direction == "before" && request.cursor.is_none())
                || (direction == "latest" && request.cursor.is_some())
            {
                return Err("SESSION_CURSOR_INVALID".into());
            }
            let after = match request.cursor.as_deref() {
                Some(cursor) if cursor.len() <= 64 => cursor
                    .strip_prefix(&cursor_prefix)
                    .ok_or("SESSION_CURSOR_INVALID")?
                    .parse::<u64>()
                    .map_err(|_| "SESSION_CURSOR_INVALID")?,
                Some(_) => return Err("SESSION_CURSOR_INVALID".into()),
                None => 0,
            };
            if after > i64::MAX as u64 {
                return Err("SESSION_CURSOR_INVALID".into());
            }
            let ledger = managed_ledger().map_err(std::io::Error::other)?;
            let reference = ledger
                .get_public_session_binding(&request.session_id)?
                .ok_or("SESSION_NOT_FOUND")?;
            let mut page =
                ledger.session_event_window(&request.session_id, after, direction, limit)?;
            page["session"] = serde_json::to_value(reference)?;
            Ok(page)
        }
        _ => Err(std::io::Error::other("SESSION_OPERATION_INVALID").into()),
    };
    result
}

pub(crate) fn invoke(operation: &str, input: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    if operation.starts_with("managed_") {
        return invoke_managed(operation, input);
    }
    query::invoke(operation, input)
}

pub(crate) fn available_sources() -> Result<Vec<crate::session_history::SessionSource>, String> {
    let mut sources = crate::session_history::SessionSource::ALL.to_vec();
    sources.extend(crate::session_history_sources::external::sources()?);
    Ok(sources)
}

pub(crate) fn workspace_history_snapshot_scoped(
    project_id: String,
    cursor: Option<String>,
    query: Option<String>,
    source: Option<String>,
    sort: Option<String>,
    page_size: usize,
    include_children: bool,
) -> Result<crate::session_history::SessionHistorySnapshot, String> {
    const MAX_OFFSET: usize = 1_000_000;
    let offset = cursor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| "SESSION_CURSOR_INVALID".to_string())
        })
        .transpose()?
        .unwrap_or(0);
    if offset > MAX_OFFSET {
        return Err("SESSION_CURSOR_INVALID".to_string());
    }
    let query = query
        .as_deref()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(200)
        .collect::<String>()
        .to_lowercase();
    let source_filter = source
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| crate::session_history::SessionSource::try_from(s.to_string()))
        .transpose()?;
    let sort = match sort.as_deref().unwrap_or("recent") {
        "recent" => crate::session_history::SessionHistorySort::Recent,
        "oldest" => crate::session_history::SessionHistorySort::Oldest,
        "title" => crate::session_history::SessionHistorySort::Title,
        _ => return Err("SESSION_SORT_INVALID".to_string()),
    };
    let registry =
        crate::workspace_registry::Registry::load().map_err(|error| error.to_string())?;
    if registry.project(&project_id).is_none() {
        return Err("PROJECT_NOT_FOUND".to_string());
    }

    let (sessions, sources) = scan_sources(&registry, &available_sources()?)?;
    Ok(crate::session_history::scoped_project_history_snapshot(
        &registry,
        &project_id,
        include_children,
        &query,
        source_filter,
        sort,
        offset,
        page_size,
        sessions,
        sources,
    ))
}

pub(crate) fn workspace_transcript_page(
    project_id: String,
    session_id: String,
    cursor: Option<String>,
) -> Result<crate::session_history::SessionTranscriptPage, String> {
    let registry =
        crate::workspace_registry::Registry::load().map_err(|error| error.to_string())?;
    transcript_page(&registry, Some(&project_id), session_id, cursor)
}

pub(crate) fn transcript_page(
    registry: &crate::workspace_registry::Registry,
    project_id: Option<&str>,
    session_id: String,
    cursor: Option<String>,
) -> Result<crate::session_history::SessionTranscriptPage, String> {
    transcript_page_for(registry, project_id, session_id, cursor, false)
}

fn transcript_page_for(
    registry: &crate::workspace_registry::Registry,
    project_id: Option<&str>,
    session_id: String,
    cursor: Option<String>,
    activity: bool,
) -> Result<crate::session_history::SessionTranscriptPage, String> {
    const PAGE_SIZE: usize = 50;
    let (source_id, native_id) = session_id
        .split_once(':')
        .ok_or_else(|| "SESSION_ID_INVALID".to_string())?;
    let source = crate::session_history::SessionSource::try_from(source_id.to_string())?;
    if source.stable_session_id(native_id)? != session_id {
        return Err("SESSION_ID_INVALID".to_string());
    }
    if project_id.is_some_and(|id| registry.project(id).is_none()) {
        return Err("PROJECT_NOT_FOUND".to_string());
    }
    if source == crate::session_history::SessionSource::DeepSeekHarness {
        return managed_history::transcript(
            registry,
            project_id,
            native_id,
            cursor.as_deref(),
            PAGE_SIZE.min(32),
        );
    }
    let requested_cursor = cursor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<u64>()
                .ok()
                .ok_or_else(|| "SESSION_CURSOR_INVALID".to_string())
        })
        .transpose()?;
    if matches!(&source, crate::session_history::SessionSource::External(_)) {
        return crate::session_history_sources::external::transcript(
            registry,
            &source,
            project_id,
            native_id,
            requested_cursor,
            PAGE_SIZE,
        );
    }
    if source == crate::session_history::SessionSource::Acp {
        let stored = crate::store::acp_sessions::load_for_history(native_id)
            .map_err(|_| "ACP_SESSION_UNAVAILABLE".to_string())?
            .ok_or_else(|| "SESSION_NOT_FOUND".to_string())?;
        let turns = stored
            .turns
            .iter()
            .map(|turn| (turn.user.clone(), turn.assistant.clone()))
            .collect::<Vec<_>>();
        let end_offset = requested_cursor
            .map(|value| usize::try_from(value).map_err(|_| "SESSION_CURSOR_INVALID".to_string()))
            .transpose()?;
        let owner = crate::session_history::associate_workspace(registry, &stored.cwd)
            .map_err(|_| "SESSION_NOT_FOUND".to_string())?;
        if project_id.is_some_and(|id| owner.as_ref().map(|a| a.project_id.as_str()) != Some(id)) {
            return Err("SESSION_NOT_FOUND".to_string());
        }
        let mut page = crate::session_history::paired_transcript_page(
            &session_id,
            &turns,
            end_offset,
            PAGE_SIZE,
        )?;
        for message in &mut page.messages {
            let Some((index, role)) = message.id.split_once(':') else {
                continue;
            };
            if let Some(turn) = index
                .parse::<usize>()
                .ok()
                .and_then(|i| stored.turns.get(i))
            {
                let at = if role == "user" {
                    turn.user_at
                } else {
                    turn.assistant_at
                };
                message.timestamp = at
                    .and_then(|at| i64::try_from(at).ok())
                    .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
                    .map(|at| at.to_rfc3339());
            }
        }
        return Ok(page);
    }

    if matches!(
        source,
        crate::session_history::SessionSource::ClaudeCode
            | crate::session_history::SessionSource::Codex
    ) {
        return match source {
            crate::session_history::SessionSource::ClaudeCode => {
                crate::session_history_sources::claude_transcript_page(
                    registry,
                    project_id,
                    native_id,
                    requested_cursor,
                    PAGE_SIZE,
                )
            }
            crate::session_history::SessionSource::Codex => {
                crate::session_history_sources::codex_transcript_page(
                    registry,
                    project_id,
                    native_id,
                    requested_cursor,
                    PAGE_SIZE,
                    activity,
                )
            }
            _ => unreachable!(),
        };
    }

    if source == crate::session_history::SessionSource::OpenCode {
        let end_offset = requested_cursor
            .map(|value| usize::try_from(value).map_err(|_| "SESSION_CURSOR_INVALID".to_string()))
            .transpose()?;
        return crate::session_history_sources::opencode_transcript_page(
            registry, project_id, native_id, end_offset, PAGE_SIZE, activity,
        );
    }

    let controls = host::controls()?;
    if controls.is_empty() {
        return Err("runtime_not_running".to_string());
    }
    let mut failures = 0usize;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    for (_, control) in controls {
        if std::time::Instant::now() >= deadline {
            failures += 1;
            break;
        }
        let listing = control
            .probe_runtime_api("session/list", json!({ "_request": {} }))
            .and_then(|response| {
                crate::app::builtin_ai_proxy::runtime_result_value(
                    &response,
                    "读取 HiMind AI 会话列表",
                )
                .map(serde_json::Value::clone)
            });
        let listing = match listing {
            Ok(value) => value,
            Err(_) => {
                failures += 1;
                continue;
            }
        };
        let latest_seq = match crate::session_history::dsh_session_as_of_seq(
            registry, &listing, native_id, project_id,
        ) {
            Ok(Some(sequence)) => sequence,
            Ok(None) => continue,
            Err(_) => {
                failures += 1;
                continue;
            }
        };
        let through_seq = requested_cursor
            .map(|value| i64::try_from(value).map_err(|_| "SESSION_CURSOR_INVALID".to_string()))
            .transpose()?
            .unwrap_or(latest_seq);
        if through_seq > latest_seq {
            return Err("SESSION_CURSOR_INVALID".to_string());
        }
        let response = control
            .probe_runtime_api(
                "session/page",
                json!({
                    "request": {
                        "address": {"kind": "session", "sessionId": native_id},
                        "throughSeq": through_seq,
                        "maxMessages": PAGE_SIZE + 1
                    }
                }),
            )
            .and_then(|response| {
                crate::app::builtin_ai_proxy::runtime_result_value(
                    &response,
                    "读取 HiMind AI 会话消息页",
                )
                .map(serde_json::Value::clone)
            });
        match response.and_then(|value| {
            crate::session_history::dsh_transcript_page(&session_id, through_seq, &value, PAGE_SIZE)
        }) {
            Ok(page) => return Ok(page),
            Err(_) => failures += 1,
        }
    }
    if failures > 0 {
        Err("runtime_query_failed".to_string())
    } else {
        Err("SESSION_NOT_FOUND".to_string())
    }
}

pub(crate) fn scan_sources(
    registry: &crate::workspace_registry::Registry,
    selected: &[crate::session_history::SessionSource],
) -> Result<
    (
        Vec<crate::session_history::SessionSummary>,
        Vec<crate::session_history::SessionSourceStatus>,
    ),
    String,
> {
    let controls = if selected.contains(&crate::session_history::SessionSource::Dsh) {
        host::controls()?
    } else {
        Vec::new()
    };
    let mut sessions = Vec::new();
    let mut successes = 0usize;
    let mut failures = 0usize;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    for (_, control) in &controls {
        if std::time::Instant::now() >= deadline {
            failures += 1;
            break;
        }
        let result = control
            .probe_runtime_api("session/list", json!({ "_request": {} }))
            .and_then(|response| {
                crate::app::builtin_ai_proxy::runtime_result_value(
                    &response,
                    "读取 HiMind AI 会话列表",
                )
                .map(serde_json::Value::clone)
            })
            .and_then(|value| crate::session_history::dsh_session_summaries(&registry, &value));
        match result {
            Ok(items) => {
                successes += 1;
                sessions.extend(items);
            }
            Err(_) => failures += 1,
        }
    }

    let (availability, error_code) = if controls.is_empty() {
        (
            crate::session_history::SourceAvailability::Unavailable,
            Some("runtime_retired".to_string()),
        )
    } else if failures == 0 {
        (crate::session_history::SourceAvailability::Available, None)
    } else if successes == 0 {
        (
            crate::session_history::SourceAvailability::Error,
            Some("runtime_query_failed".to_string()),
        )
    } else {
        (
            crate::session_history::SourceAvailability::Partial,
            Some("runtime_query_partial".to_string()),
        )
    };

    let mut sources = vec![crate::session_history::SessionSourceStatus {
        source: crate::session_history::SessionSource::Dsh,
        availability,
        session_count: 0,
        error_code,
    }];
    if !selected.contains(&crate::session_history::SessionSource::Dsh) {
        sources.clear();
    }
    for source in selected {
        let scan = match source {
            crate::session_history::SessionSource::ClaudeCode => {
                crate::session_history_sources::scan_claude_code(registry)
            }
            crate::session_history::SessionSource::Acp => {
                crate::session_history_sources::scan_acp(registry)
            }
            crate::session_history::SessionSource::Codex => {
                crate::session_history_sources::scan_codex(registry)
            }
            crate::session_history::SessionSource::OpenCode => {
                crate::session_history_sources::scan_opencode(registry)
            }
            crate::session_history::SessionSource::DeepSeekHarness => {
                managed_history::scan(registry)
            }
            crate::session_history::SessionSource::Dsh => continue,
            crate::session_history::SessionSource::External(_) => {
                crate::session_history_sources::external::scan(registry, source)
            }
        };
        sessions.extend(scan.sessions);
        sources.push(scan.status);
    }

    let claude_available = crate::session_history_actions::available(
        crate::session_history::SessionSource::ClaudeCode,
        "probe",
    );
    let codex_available = crate::session_history_actions::available(
        crate::session_history::SessionSource::Codex,
        "probe",
    );
    for session in &mut sessions {
        session.capabilities.can_resume =
            crate::session_history_actions::valid_resume_id(&session.native_id)
                && match session.source {
                    crate::session_history::SessionSource::ClaudeCode => claude_available,
                    crate::session_history::SessionSource::Codex => codex_available,
                    _ => false,
                };
    }
    for status in &mut sources {
        status.session_count = sessions
            .iter()
            .filter(|s| s.source == status.source)
            .count();
    }
    Ok((sessions, sources))
}

#[cfg(test)]
mod managed_tests {
    use super::*;

    #[test]
    fn public_operations_cannot_reserve_or_read_channel_requests() {
        let id = crate::channels::contracts::inbound_request_id("account", "event").unwrap();
        for (operation, input) in [
            (
                "managed_create",
                json!({"workspace_root":".","request_id":id}),
            ),
            (
                "managed_send",
                json!({"session_id":"managed:fixture","content":"hello","request_id":id}),
            ),
            (
                "managed_steer",
                json!({"session_id":"managed:fixture","expected_turn_id":"turn","content":"hello","request_id":id}),
            ),
            ("managed_request_get", json!({"request_id":id})),
            ("managed_request_reconcile", json!({"request_id":id})),
        ] {
            assert_eq!(
                invoke(operation, &input).unwrap_err().to_string(),
                "SESSION_REQUEST_NAMESPACE_RESERVED"
            );
        }
    }

    #[test]
    fn managed_public_entry_rejects_invalid_requests_before_runtime_access() {
        for (operation, input, expected) in [
            (
                "managed_create",
                json!({"workspace_root":"."}),
                "SESSION_WORKSPACE_INVALID",
            ),
            (
                "managed_get",
                json!({"session_id":"dsh:native"}),
                "SESSION_MANAGED_ID_REQUIRED",
            ),
            (
                "managed_list",
                json!({"limit":201}),
                "SESSION_LIMIT_INVALID",
            ),
            (
                "managed_list",
                json!({"cursor":"invalid"}),
                "SESSION_CURSOR_INVALID",
            ),
            (
                "managed_list",
                json!({"cursor":"1000001"}),
                "SESSION_CURSOR_INVALID",
            ),
            (
                "managed_send",
                json!({"session_id":"dsh:native","content":"hello"}),
                "SESSION_MANAGED_ID_REQUIRED",
            ),
            (
                "managed_send",
                json!({"session_id":"managed:00000000-0000-4000-8000-000000000000","content":" \n"}),
                "SESSION_MESSAGE_INVALID",
            ),
            (
                "managed_send",
                json!({"session_id":"managed:00000000-0000-4000-8000-000000000000","content":"x".repeat(32_001)}),
                "SESSION_MESSAGE_INVALID",
            ),
        ] {
            assert!(invoke(operation, &input)
                .unwrap_err()
                .to_string()
                .contains(expected));
        }
        assert!(invoke("managed_list", &json!({"arbitrary_path":"private-store"})).is_err());
    }
}
