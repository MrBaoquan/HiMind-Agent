//! Shared history and managed-session service for desktop commands and the capability gateway.

use crate::store::local_runs::managed_session_inbox::QUEUED_EXECUTION;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;

pub(crate) mod changes;
pub(crate) mod conversation_capabilities;
pub(crate) mod conversation_skills;
mod conversation_tools;
pub(crate) use conversation_tools::desktop_operation as desktop_conversation_tools;
pub(crate) mod first_submission;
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
pub(crate) mod service_routes;
mod settings;
mod switch_executor;
pub(crate) use service_routes::desktop_operation as desktop_session_service;
pub(crate) use switch_executor::{
    active_desktop_session, desktop_handoff, selection as select_desktop_executor,
};
mod snapshots;
pub(crate) mod turn_snapshots;
pub(crate) mod workflow_artifacts;
pub(crate) mod workspace_browser;
pub(crate) use query::capability_schema;

pub(crate) use conversation_skills::desktop_catalog as skill_catalog;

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
    service_route: Option<service_routes::ServiceRoute>,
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
    completed: Option<bool>,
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
    #[serde(default)]
    image_grant_ids: Vec<String>,
    #[serde(default)]
    file_references: Vec<local_results::WorkspaceFileReference>,
    #[serde(default)]
    skill_references: Vec<conversation_skills::SkillReference>,
    model_id: Option<String>,
    reasoning_effort: Option<String>,
    expected_service_route: Option<String>,
    context: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedInboxMutation {
    session_id: String,
    item_id: String,
    revision: u64,
    content: Option<String>,
    model_id: Option<String>,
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

pub(crate) fn inbox_item_view(
    item: &crate::store::local_runs::managed_session_inbox::ManagedSessionInboxItem,
) -> Value {
    let is_plugin = item.context["plugin_id"].is_string();
    let content = if is_plugin {
        item.context["user_message"]
            .as_str()
            .unwrap_or("插件发起的消息")
    } else {
        &item.content
    };
    let image_count = item.context["image_grant_ids"].as_array().map_or_else(
        || usize::from(item.context["image_grant_id"].is_string()),
        |grants| grants.len(),
    );
    let had_attachments = item.context["file_grant_id"].is_string() || image_count > 0;
    let file_references = item.context["file_references"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["path"].as_str())
        .collect::<Vec<_>>();
    let skill_references = item.context["skill_references"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["name"].as_str())
        .collect::<Vec<_>>();
    json!({
        "inbox_id":item.inbox_id,"item_id":item.item_id,"session_id":item.session_id,
        "request_id":item.request_id,"content":content,"model_id":item.model_id,
        "had_attachments":had_attachments,
        "image_count":image_count,
        "execution":item.context[QUEUED_EXECUTION],
        "service_route":item.context["service_route"],
        "file_references":file_references,
        "skill_references":skill_references,
        "skill_reference_details":item.context["skill_references"],
        "native_command":item.context["native_command"].as_str(),
        "command_error":item.context["command_error"].as_str(),
        "delivery_error":item.context["delivery_error"].as_str(),
        "execution_error":item.context["execution_error"].as_str(),
        "editable":!is_plugin && item.context.as_object().is_some_and(|context|context.keys().all(|key| matches!(key.as_str(), "file_references" | "skill_references" | "delivery_error" | "service_route" | QUEUED_EXECUTION))),
        "state":item.state,"revision":item.revision,"turn_id":item.turn_id,
        "created_at":item.created_at,"updated_at":item.updated_at
    })
}

pub(crate) fn restore_desktop_inbox_image(
    session_id: &str,
    item_id: &str,
    revision: u64,
) -> Result<Value, String> {
    let active = active_desktop_session(session_id)?;
    let reference = managed_reference(&active).map_err(|error| error.to_string())?;
    if reference.runtime_provider != crate::runtime::PROVIDER_CODEX {
        return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
    }
    let ledger = managed_ledger()?;
    if ledger
        .session_is_deleted(session_id)
        .map_err(|error| error.to_string())?
    {
        return Err("SESSION_DELETED".into());
    }
    let encrypted = ledger
        .recoverable_inbox_image(&reference.session_id, item_id, revision)
        .map_err(|_| "CODEX_IMAGE_SELECTION_EXPIRED")?
        .ok_or("CODEX_IMAGE_SELECTION_EXPIRED")?;
    let bundle = crate::store::credentials::unprotect_secret_for_current_user(&encrypted)
        .map_err(|_| "CODEX_IMAGE_SELECTION_EXPIRED")?;
    let images = runtime::codex_images::unpack(&bundle)?;
    let mut restored = Vec::with_capacity(images.len());
    for image in images {
        match runtime::codex_images::restore(session_id, &image) {
            Ok(grant) => restored.push(grant),
            Err(error) => {
                for grant in restored {
                    if let Some(id) = grant["id"].as_str() {
                        let _ = runtime::codex_images::revoke(session_id, id);
                    }
                }
                return Err(error.into());
            }
        }
    }
    if restored.len() == 1 {
        Ok(restored.remove(0))
    } else {
        Ok(json!({"images":restored}))
    }
}

pub(crate) fn persist_desktop_images(session: &str, grants: &[Value]) -> Result<(), String> {
    use runtime::codex_images;
    let prepare = || -> Result<(), Box<dyn std::error::Error>> {
        let images = grants
            .iter()
            .map(|grant| {
                let id = grant["id"].as_str().ok_or("CODEX_IMAGE_INVALID")?;
                let data = codex_images::snapshot_for_queue(session, id)?;
                Ok((id, codex_images::save_draft(grant, data)?))
            })
            .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
        managed_ledger()?.save_session_image_drafts(session, &images)?;
        Ok(())
    };
    let result = prepare();
    for grant in grants {
        if let Some(id) = grant["id"].as_str() {
            let _ = codex_images::revoke(session, id);
        }
    }
    result.map_err(|error| match error.to_string().as_str() {
        "CODEX_IMAGE_SELECTION_LIMIT" => "CODEX_IMAGE_SELECTION_LIMIT".into(),
        "SESSION_NOT_FOUND" => "SESSION_NOT_FOUND".into(),
        _ => "CODEX_IMAGE_DRAFT_UNAVAILABLE".into(),
    })
}

pub(crate) fn desktop_image_drafts(
    ledger: &crate::store::local_runs::LocalRunLedger,
    session: &str,
) -> Result<Value, String> {
    let drafts = ledger
        .session_image_drafts(session)
        .map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")?;
    let images = drafts
        .into_iter()
        .map(|(id, encrypted)| {
            runtime::codex_images::read_draft(&encrypted)
                .and_then(|draft| runtime::codex_images::draft_receipt(&id, draft))
                .unwrap_or_else(|_| json!({"id":id,"name":"图片无法读取","unavailable":true}))
        })
        .collect::<Vec<_>>();
    Ok(json!({"images": images}))
}

#[cfg(test)]
mod inbox_item_view_tests {
    use super::*;

    #[test]
    fn failed_attachment_item_exposes_recovery_state_without_grant_identity() {
        let item = crate::store::local_runs::managed_session_inbox::ManagedSessionInboxItem {
            inbox_id: 1,
            item_id: "inbox-attachment-failed".into(),
            session_id: "managed:attachment-test".into(),
            request_id: "attachment-failed-request".into(),
            fingerprint: "f".repeat(64),
            content: "检查这张截图".into(),
            model_id: None,
            context: json!({"image_grant_id":"private-grant-identity"}),
            state: "failed".into(),
            revision: 1,
            turn_id: None,
            created_at: 1,
            updated_at: 1,
        };

        let view = inbox_item_view(&item);
        let serialized = view.to_string();
        assert_eq!(view["had_attachments"], true);
        assert_eq!(view["editable"], false);
        assert!(!serialized.contains("private-grant-identity"));
    }
}

pub(crate) fn advance_queued_session(
    ledger: &crate::store::local_runs::LocalRunLedger,
    reference: &runtime::control::SessionRuntimeReference,
    gateway: &crate::capability::service::CapabilityGateway,
    desktop_attachments: bool,
) -> Result<(), String> {
    ledger
        .touch_managed_session_inbox(&reference.session_id)
        .map_err(|e| e.to_string())?;
    let inbox = ledger
        .managed_session_inbox_snapshot(&reference.session_id)
        .map_err(|e| e.to_string())?;
    let active = inbox["active_item_id"].as_str();
    let active_item = inbox["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["item_id"].as_str() == active));
    if let Some(request) = active_item
        .filter(|item| {
            matches!(
                item["state"].as_str(),
                Some("delivery_unknown" | "accepted")
            )
        })
        .filter(|_| inbox["active_turn_id"].is_null())
        .and_then(|item| item["request_id"].as_str())
    {
        // Reconcile the original request; never send its content again.
        if active_item.is_some_and(|item| item["native_command"] == "compact") {
            if let Ok(Some(record)) = ledger.session_request(request) {
                let refresh = !provider::owner_available(reference);
                let _ = requests::reconcile_compaction(ledger, &record, refresh);
            }
        } else {
            let _ = requests::reconcile(ledger, request);
        }
    }
    if let Some(turn) = inbox["active_turn_id"].as_str() {
        if !provider::owner_available(reference) {
            provider::reconcile(ledger, reference)?;
        }
        settle_observed_inbox_turn(ledger, reference, turn)?;
    }
    requests::dispatch_next(ledger, reference, gateway, desktop_attachments)?;
    Ok(())
}

fn settle_observed_inbox_turn(
    ledger: &crate::store::local_runs::LocalRunLedger,
    reference: &runtime::control::SessionRuntimeReference,
    turn: &str,
) -> Result<(), String> {
    let result = ledger
        .session_turn_result(reference, turn)
        .map_err(|error| error.to_string())?;
    let (outcome, detail) = match result["state"].as_str() {
        Some("completed") => ("turn.completed", None),
        Some("canceled") => ("turn.canceled", None),
        Some("failed") => ("turn.failed", None),
        Some("outcome_unknown") => ("turn.failed", Some("unknown")),
        _ => return Ok(()),
    };
    let state = json!({"turn_id":turn,"outcome":outcome,"outcome_detail":detail,"failure":result["failure"]});
    ledger
        .finish_managed_session_turn_from_state(&reference.session_id, &state)
        .map_err(|error| error.to_string())?;
    Ok(())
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
        // Managed ACP history is recorded by this host. The separate WorkBuddy
        // desktop history source does not identify a WorkBuddy Code CLI session.
        runtime::deepseek_harness::PROVIDER
        | crate::runtime::acp::managed::WORKBUDDY_PROVIDER
        | crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER => None,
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

pub(crate) fn conversation_context_usage(
    session_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let reference = managed_reference(session_id)?;
    let ledger = managed_ledger().map_err(std::io::Error::other)?;
    if reference.runtime_provider != crate::runtime::PROVIDER_CODEX
        || ledger.is_plugin_proposal_session(session_id)?
        || ledger.session_is_deleted(session_id)?
        || settings::executor_record(&ledger, session_id)["state"] != "bound"
    {
        return Err("SESSION_COMMAND_UNSUPPORTED".into());
    }
    Ok(json!({"usage":ledger.latest_session_context_usage(&reference)?}))
}

pub(crate) fn desktop_conversation_usage(root: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let reference = managed_reference(root)?;
    let ledger = managed_ledger().map_err(std::io::Error::other)?;
    if ledger.session_segment_root(root)?.is_some()
        || ledger.is_plugin_proposal_session(root)?
        || ledger.session_is_deleted(root)?
    {
        return Err("SESSION_NOT_FOUND".into());
    }
    let active = match ledger.current_session_segment(root)? {
        Some(segment) => managed_reference(&segment)?,
        None => reference,
    };
    let context = if active.runtime_provider == crate::runtime::PROVIDER_CODEX {
        ledger.latest_session_context_usage(&active)?
    } else {
        None
    };
    Ok(json!({
        "context":context,"tokens":ledger.conversation_token_usage(root)?,
        "performance":ledger.conversation_output_timing(root)?,
    }))
}

pub(crate) fn reorder_conversation_inbox(
    session_id: &str,
    first: (&str, u64),
    second: (&str, u64),
) -> Result<Value, Box<dyn std::error::Error>> {
    let reference = managed_reference(session_id)?;
    let ledger = managed_ledger().map_err(std::io::Error::other)?;
    if ledger.is_plugin_proposal_session(session_id)? || ledger.session_is_deleted(session_id)? {
        return Err("SESSION_NOT_FOUND".into());
    }
    ledger.swap_managed_session_inbox_neighbors(&reference.session_id, first, second)?;
    ledger.managed_session_inbox_snapshot(&reference.session_id)
}

pub(crate) fn promote_conversation_inbox_steer(
    session_id: &str,
    item_id: &str,
    revision: u64,
    expected_turn: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    if revision == 0
        || !item_id.starts_with("inbox-")
        || item_id.len() != 70
        || expected_turn.is_empty()
        || expected_turn.len() > 512
        || expected_turn.chars().any(char::is_control)
    {
        return Err("SESSION_INBOX_INPUT_INVALID".into());
    }
    let reference = managed_reference(session_id)?;
    let ledger = managed_ledger().map_err(std::io::Error::other)?;
    if reference.runtime_provider != crate::runtime::PROVIDER_CODEX
        || ledger.is_plugin_proposal_session(session_id)?
        || settings::executor_record(&ledger, session_id)["state"] != "bound"
    {
        return Err("SESSION_STEER_UNAVAILABLE".into());
    }
    requests::promote_inbox_steer(&ledger, &reference, item_id, revision, expected_turn)
        .map_err(|error| std::io::Error::other(error).into())
}

pub(crate) fn create_conversation_side_chat(
    session_id: &str,
    request_id: &str,
) -> Result<Value, String> {
    create_conversation_child(session_id, request_id, None)
}

pub(crate) fn fork_conversation(
    session_id: &str,
    request_id: &str,
    turn_id: &str,
) -> Result<Value, String> {
    let turn_id = runtime::events::native_item_id(turn_id).ok_or("SESSION_TURN_REQUIRED")?;
    create_conversation_child(session_id, request_id, Some(turn_id))
}

fn create_conversation_child(
    session_id: &str,
    request_id: &str,
    turn_id: Option<&str>,
) -> Result<Value, String> {
    let reference = managed_reference(session_id).map_err(|e| e.to_string())?;
    let ledger = managed_ledger()?;
    if reference.runtime_provider != crate::runtime::PROVIDER_CODEX
        || reference.project_id.is_none()
        || ledger
            .is_plugin_proposal_session(session_id)
            .map_err(|e| e.to_string())?
        || ledger
            .session_is_deleted(session_id)
            .map_err(|e| e.to_string())?
        || settings::executor_record(&ledger, session_id)["state"] != "bound"
    {
        return Err("SESSION_SIDE_CHAT_UNAVAILABLE".into());
    }
    requests::create_codex_child(&ledger, &reference, request_id, turn_id)
}

pub(crate) fn conversation_side_chat_result(
    session_id: &str,
    sequence: u64,
) -> Result<Value, String> {
    let reference = managed_reference(session_id).map_err(|e| e.to_string())?;
    managed_ledger()?
        .side_chat_result(&reference.session_id, sequence)
        .map_err(|e| e.to_string())
}

pub(crate) fn revert_conversation(
    session_id: &str,
    request_id: &str,
    before_turn: Option<&str>,
) -> Result<Value, String> {
    let reference = managed_reference(session_id).map_err(|e| e.to_string())?;
    let ledger = managed_ledger()?;
    if reference.runtime_provider != crate::runtime::PROVIDER_CODEX
        || reference.project_id.is_none()
        || ledger
            .is_plugin_proposal_session(session_id)
            .map_err(|e| e.to_string())?
        || settings::executor_record(&ledger, session_id)["state"] != "bound"
    {
        return Err("SESSION_REVERT_UNAVAILABLE".into());
    }
    requests::revert_codex_conversation(&ledger, &reference, request_id, before_turn)
}

pub(crate) fn compact_conversation(
    session_id: &str,
    request_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    compact_conversation_with_revision(session_id, request_id, None)
}

pub(crate) fn compact_conversation_with_revision(
    session_id: &str,
    request_id: &str,
    history_revision: Option<u64>,
) -> Result<Value, Box<dyn std::error::Error>> {
    let reference = managed_reference(session_id)?;
    let ledger = managed_ledger().map_err(std::io::Error::other)?;
    if reference.runtime_provider != crate::runtime::PROVIDER_CODEX
        || ledger.is_plugin_proposal_session(session_id)?
        || settings::executor_record(&ledger, session_id)["state"] != "bound"
        || request_id.starts_with(crate::channels::contracts::CHANNEL_REQUEST_ID_PREFIX)
        || request_id.starts_with(crate::app::plugin_conversation::REQUEST_PREFIX)
    {
        return Err("SESSION_COMMAND_UNSUPPORTED".into());
    }
    if let Some(revision) = history_revision {
        if ledger.history_revision(session_id)? != revision {
            return Err("SESSION_SWITCH_HANDOFF_HISTORY_CHANGED".into());
        }
    }
    let result = requests::enqueue(
        &ledger,
        &reference,
        "/compact",
        Some(request_id),
        None,
        &json!({"native_command":"compact"}),
    )
    .map_err(std::io::Error::other)?;
    changes::notify(session_id);
    Ok(result)
}

pub(crate) fn conversation_acp_command(
    session_id: &str,
    invocation: Option<(&str, &str, &str, Option<&str>)>,
) -> Result<Value, String> {
    let reference = managed_reference(session_id).map_err(|error| error.to_string())?;
    let ledger = managed_ledger()?;
    if crate::runtime::acp::managed::Backend::for_provider(&reference.runtime_provider).is_none()
        || ledger
            .is_plugin_proposal_session(session_id)
            .map_err(|error| error.to_string())?
        || ledger
            .session_is_deleted(session_id)
            .map_err(|error| error.to_string())?
        || settings::executor_record(&ledger, session_id)["state"] != "bound"
    {
        return Err("SESSION_COMMAND_UNSUPPORTED".into());
    }
    let Some((request_id, content, revision, model_id)) = invocation else {
        return provider::command(&reference, "native.commands", &Value::Null);
    };
    use runtime::deepseek_harness::commands;
    let content = content.trim();
    if content.len() > 8_000
        || commands::invocation(content).is_none()
        || !commands::valid_revision(revision)
        || request_id.starts_with(crate::channels::contracts::CHANNEL_REQUEST_ID_PREFIX)
        || request_id.starts_with(crate::app::plugin_conversation::REQUEST_PREFIX)
    {
        return Err("SESSION_COMMAND_INVALID".into());
    }
    let result = requests::enqueue(
        &ledger,
        &reference,
        content,
        Some(request_id),
        model_id,
        &json!({"native_command":"acp","catalog_revision":revision}),
    )?;
    changes::notify(session_id);
    Ok(result)
}

fn invoke_managed(operation: &str, input: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    invoke_managed_with_switch_handoff(operation, input, None)
}

fn invoke_managed_with_switch_handoff(
    operation: &str,
    input: &Value,
    switch_handoff: Option<&str>,
) -> Result<Value, Box<dyn std::error::Error>> {
    if matches!(
        operation,
        "managed_create"
            | "managed_send"
            | "managed_steer"
            | "managed_request_get"
            | "managed_request_reconcile"
    ) && input["request_id"].as_str().is_some_and(|id| {
        id.starts_with(crate::channels::contracts::CHANNEL_REQUEST_ID_PREFIX)
            || id.starts_with("service-segment-")
    }) {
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
            if request.service_route.is_some()
                && runtime_provider != crate::runtime::acp::managed::WORKBUDDY_PROVIDER
            {
                return Err("SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED".into());
            }
            let response = requests::create_with_service(
                &managed_ledger().map_err(std::io::Error::other)?,
                &workspace_ref,
                project_id,
                request.request_id.as_deref(),
                runtime_provider,
                execution_access.as_deref(),
                request.runtime_instance_id.as_deref(),
                request.service_route.as_ref(),
            )
            .map_err(std::io::Error::other)?;
            Ok(response)
        }
        "managed_settings" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct SettingsRequest {
                session_id: String,
                #[serde(default)]
                refresh_models: bool,
            }
            let request: SettingsRequest = serde_json::from_value(input.clone())?;
            let reference = managed_reference(&request.session_id)?;
            Ok(settings::read_with_model_refresh(
                &reference,
                request.refresh_models,
            ))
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
                    | crate::runtime::acp::managed::WORKBUDDY_PROVIDER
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
                | crate::runtime::acp::managed::OPENCODE_PROVIDER
                | crate::runtime::acp::managed::WORKBUDDY_PROVIDER => ledger
                    .session_execution_access(&reference.session_id)?
                    .unwrap_or_else(|| runtime::deepseek_harness::EXECUTION_ACCESS.into()),
                crate::runtime::PROVIDER_BUILTIN => "read_only_history".into(),
                _ => "native_runtime".into(),
            };
            let proposal_session = ledger.is_plugin_proposal_session(&reference.session_id)?;
            let supports_image_context = !proposal_session
                && reference.runtime_provider == crate::runtime::PROVIDER_CODEX
                && cfg!(windows);
            let supports_file_context = !proposal_session
                && reference.runtime_provider == runtime::claude::PROVIDER
                && access == runtime::claude::EXECUTION_ACCESS;
            let inbox = ledger.managed_session_inbox_snapshot(&reference.session_id)?;
            let supports_turn_steer = !proposal_session
                && reference.runtime_provider == crate::runtime::PROVIDER_CODEX
                && reference
                    .workspace_ref
                    .as_deref()
                    .is_some_and(runtime::codex::supports_steer);
            let executor = settings::executor_record(&ledger, &reference.session_id);
            let bound_codex = !deleted
                && !proposal_session
                && reference.runtime_provider == crate::runtime::PROVIDER_CODEX
                && executor["state"] == "bound";
            let side_chat = ledger.side_chat_status(&reference.session_id)?;
            let supports_side_chat = bound_codex && reference.project_id.is_some();
            let supports_native_fork =
                supports_side_chat && side_chat["source_session_id"].is_null();
            let pending_revert = ledger.history_revert_request(&reference.session_id)?;
            let native_commands = if bound_codex {
                json!(["context", "compact"])
            } else {
                json!([])
            };
            Ok(
                json!({"session": reference,"executor":executor,"deleted":deleted,"subscription":subscription,"turn_state":turn_state,"inbox":inbox,"pending_input":pending_input,"native_commands":native_commands,
                  "side_chat":side_chat,"pending_revert":pending_revert,"history_revision":ledger.history_revision(&reference.session_id)?,
                  "runtime_capabilities":{"supports_side_chat":supports_side_chat,"supports_native_fork":supports_native_fork,"supports_turn_interrupt":turn_interrupt,"supports_turn_steer":supports_turn_steer,"supports_message_queue":provider::supports_queue(&reference.runtime_provider) && reference.workspace_ref.is_some() && !deleted,"supports_image_context":supports_image_context,"supports_file_context":supports_file_context,"execution_access":access}}),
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
                .session_catalog_filtered(
                    limit,
                    offset,
                    projects.as_deref(),
                    workspace.as_deref(),
                    request.query.as_deref(),
                    request.archived,
                    request.deleted,
                    request.completed,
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
            let ledger = managed_ledger().map_err(std::io::Error::other)?;
            if ledger.is_plugin_proposal_session(&reference.session_id)? {
                return Err("SESSION_STEER_UNAVAILABLE".into());
            }
            requests::steer(
                &ledger,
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
            if (content.trim().is_empty() && request.skill_references.is_empty())
                || content.chars().count() > 32_000
            {
                return Err("SESSION_MESSAGE_INVALID".into());
            }
            let ledger = managed_ledger().map_err(std::io::Error::other)?;
            if ledger.session_is_deleted(&request.session_id)? {
                return Err("SESSION_DELETED".into());
            }
            let reference = ledger
                .get_public_session_binding(&request.session_id)?
                .ok_or("SESSION_NOT_FOUND")?;
            if reference.runtime_provider == crate::runtime::PROVIDER_BUILTIN {
                return Err("SESSION_RUNTIME_RETIRED".into());
            }
            if !provider::supported(&reference.runtime_provider) {
                return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
            }
            if reference.workspace_ref.is_none() {
                return Err("SESSION_WORKSPACE_REQUIRED".into());
            }
            let mut context = request.context.unwrap_or_else(|| json!({}));
            if !context.is_object() {
                return Err("SESSION_INBOX_INPUT_INVALID".into());
            }
            if [
                "native_command",
                "durable_image",
                "image_grant_id",
                "image_grant_ids",
                "file_grant_id",
                "file_references",
                "skill_references",
                "service_route",
                "switch_handoff",
                QUEUED_EXECUTION,
            ]
            .iter()
            .any(|key| context.get(*key).is_some())
            {
                return Err("SESSION_COMMAND_UNSUPPORTED".into());
            }
            let plugin_proposal = ledger.is_plugin_proposal_session(&reference.session_id)?;
            if plugin_proposal
                && (!context["plugin_id"].is_string()
                    || !request.request_id.as_deref().is_some_and(|id| {
                        id.starts_with(crate::app::plugin_conversation::REQUEST_PREFIX)
                    }))
            {
                return Err("PLUGIN_CONVERSATION_PERMISSION_REQUIRED".into());
            }
            let has_images =
                request.image_grant_id.is_some() || !request.image_grant_ids.is_empty();
            if request.file_grant_id.is_some() || has_images {
                if !context
                    .as_object()
                    .is_some_and(|context| context.is_empty())
                    || plugin_proposal
                {
                    return Err("PLUGIN_CONVERSATION_ATTACHMENTS_DENIED".into());
                }
                if (request.file_grant_id.is_some()
                    && reference.runtime_provider != runtime::claude::PROVIDER)
                    || (has_images && reference.runtime_provider != crate::runtime::PROVIDER_CODEX)
                {
                    return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
                }
            }
            if !request.file_references.is_empty() || !request.skill_references.is_empty() {
                if plugin_proposal
                    || !context
                        .as_object()
                        .is_some_and(|context| context.is_empty())
                {
                    return Err("SESSION_FILE_REFERENCE_DESKTOP_REQUIRED".into());
                }
            }
            if !request.file_references.is_empty() {
                context["file_references"] = json!(request.file_references);
            }
            if !request.skill_references.is_empty() {
                conversation_skills::validate_references(
                    &request.skill_references,
                    &reference.runtime_provider,
                )?;
                context["skill_references"] = json!(request.skill_references);
            }
            if let Some(grant) = request.file_grant_id {
                context["file_grant_id"] = json!(grant);
            }
            if let Some(grant) = request.image_grant_id {
                context["image_grant_id"] = json!(grant);
                context["durable_image"] = json!(true);
            }
            if !request.image_grant_ids.is_empty() {
                context["image_grant_ids"] = json!(request.image_grant_ids);
                context["durable_image"] = json!(true);
            }
            if service_routes::supported(&reference.runtime_provider) && !plugin_proposal {
                let root = ledger
                    .session_segment_root(&reference.session_id)?
                    .unwrap_or_else(|| reference.session_id.clone());
                let route = ledger.session_service_selection(&root)?;
                if request
                    .expected_service_route
                    .as_ref()
                    .is_some_and(|expected| {
                        route
                            .as_ref()
                            .is_none_or(|route| &route.alias() != expected)
                    })
                {
                    return Err("SESSION_AI_SERVICE_CHANGED".into());
                }
                if let Some(route) = route {
                    context["service_route"] = serde_json::to_value(route)?;
                }
            } else if request.expected_service_route.is_some() {
                return Err("SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED".into());
            }
            if let Some(effort) = request.reasoning_effort.as_deref() {
                let model = request.model_id.as_deref().ok_or("CODEX_MODEL_INVALID")?;
                if plugin_proposal
                    || reference.runtime_provider != crate::runtime::PROVIDER_CODEX
                    || !runtime::codex_models::valid_reasoning_effort(effort)
                {
                    return Err("CODEX_MODEL_INVALID".into());
                }
                context[QUEUED_EXECUTION] =
                    json!({"native_model":{"model":model,"reasoning_effort":effort}});
            }
            if let Some(handoff) = switch_handoff.filter(|text| !text.is_empty()) {
                if switch_executor::with_handoff(content, handoff)
                    .chars()
                    .count()
                    > 32_000
                {
                    return Err("SESSION_SWITCH_HANDOFF_TOO_LONG".into());
                }
                let root = ledger
                    .session_segment_root(&reference.session_id)?
                    .ok_or("SESSION_SWITCH_BINDING_CHANGED")?;
                context["switch_handoff"] =
                    json!({"text":handoff,"history_revision":ledger.history_revision(&root)?});
            }
            requests::enqueue(
                &ledger,
                &reference,
                content,
                request.request_id.as_deref(),
                if reference.runtime_provider == crate::runtime::acp::managed::WORKBUDDY_PROVIDER
                    && context["service_route"].is_object()
                {
                    None
                } else {
                    request.model_id.as_deref()
                },
                &context,
            )
            .map_err(|error| std::io::Error::other(error).into())
        }
        "managed_inbox_list" | "managed_inbox_resume" => {
            let request: ManagedGetRequest = serde_json::from_value(input.clone())?;
            let reference = managed_reference(&request.session_id)?;
            let ledger = managed_ledger().map_err(std::io::Error::other)?;
            if operation == "managed_inbox_resume" {
                ledger.resume_managed_session_inbox(&reference.session_id)?;
            }
            ledger.managed_session_inbox_snapshot(&reference.session_id)
        }
        "managed_inbox_update" | "managed_inbox_cancel" => {
            let request: ManagedInboxMutation = serde_json::from_value(input.clone())?;
            let reference = managed_reference(&request.session_id)?;
            let ledger = managed_ledger().map_err(std::io::Error::other)?;
            if operation == "managed_inbox_cancel" {
                let canceled = ledger.cancel_managed_session_inbox_item(
                    &reference.session_id,
                    &request.item_id,
                    request.revision,
                )?;
                if !canceled {
                    return Err("SESSION_INBOX_STATE_CHANGED".into());
                }
            } else {
                let updated = ledger.edit_managed_session_inbox_item(
                    &reference.session_id,
                    &request.item_id,
                    request.revision,
                    request
                        .content
                        .as_deref()
                        .ok_or("SESSION_MESSAGE_INVALID")?,
                    request.model_id.as_deref(),
                )?;
                if updated.is_none() {
                    return Err("SESSION_INBOX_STATE_CHANGED".into());
                }
            }
            ledger.managed_session_inbox_snapshot(&reference.session_id)
        }
        "managed_snapshot" | "managed_interrupt" => {
            let (session_id, mut payload) = if operation == "managed_interrupt" {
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
            if operation == "managed_interrupt" {
                // Pause before contacting the provider. A terminal notification
                // may race its acknowledgement and must not advance the FIFO.
                let expected = managed_ledger()
                    .map_err(std::io::Error::other)?
                    .pause_managed_session_inbox_for_interrupt(
                        &reference.session_id,
                        payload["expected_turn_id"].as_str(),
                    )?;
                payload["expected_turn_id"] = json!(expected);
            }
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
            let ledger = managed_ledger().map_err(std::io::Error::other)?;
            let result = provider::reconnect(&ledger, &reference).map_err(std::io::Error::other)?;
            let turn_state = ledger.session_turn_state(&reference.session_id)?;
            ledger.finish_managed_session_turn_from_state(&reference.session_id, &turn_state)?;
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
            if direction != "before" && page["has_more"] == false {
                let current = ledger
                    .current_session_segment(&request.session_id)?
                    .and_then(|id| ledger.get_public_session_binding(&id).ok().flatten());
                page["preview"] = provider::preview(current.as_ref().unwrap_or(&reference));
            }
            page["session"] = serde_json::to_value(reference)?;
            Ok(page)
        }
        _ => Err(std::io::Error::other("SESSION_OPERATION_INVALID").into()),
    };
    result
}

pub(crate) fn invoke(operation: &str, input: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    if operation.starts_with("managed_") {
        return switch_executor::invoke(operation, input);
    }
    query::invoke(operation, input)
}

pub(crate) fn desktop_preview(
    session_id: &str,
    known: Option<(&str, usize)>,
) -> Result<Value, String> {
    let ledger = managed_ledger()?;
    let current = ledger
        .current_session_segment(session_id)
        .map_err(|error| error.to_string())?;
    let reference = ledger
        .get_public_session_binding(current.as_deref().unwrap_or(session_id))
        .map_err(|error| error.to_string())?
        .ok_or("SESSION_NOT_FOUND")?;
    Ok(runtime::preview::live(&reference.session_id, known))
}

pub(crate) fn desktop_delete_unresolved_session(input: Value) -> Result<Value, String> {
    fn delete(input: Value) -> Result<Value, Box<dyn std::error::Error>> {
        let request: ManagedGetRequest = serde_json::from_value(input)?;
        let id = request.session_id;
        let ledger = managed_ledger()?;
        let _lock = switch_executor::lock(&id)?;
        let root = managed_reference(&id)?;
        if ledger.session_segment_root(&id)?.is_some() || ledger.is_plugin_proposal_session(&id)? {
            return Err("SESSION_NOT_FOUND".into());
        }
        if ledger.session_is_deleted(&id)? {
            return Ok(json!({"session_id":id,"deleted":true}));
        }
        let workspace = root
            .workspace_ref
            .as_deref()
            .ok_or("SESSION_WORKSPACE_REQUIRED")?;
        let scope = ledger.conversation_session_ids(&id)?;
        let leases = crate::workspace_lease::list(&json!({}))?;
        for lease in leases["leases"]
            .as_array()
            .ok_or("SESSION_RECOVERY_ACTIVITY_UNCONFIRMED")?
        {
            let owner = lease["owner_session"].as_str().unwrap_or_default();
            if scope.iter().any(|session| owner == session) {
                return Err("SESSION_RECOVERY_LEASE".into());
            }
        }
        for session in scope {
            let reference = managed_reference(&session)?;
            let state = ledger.session_turn_state(&session)?;
            if state["active_turn"] != "" {
                return Err("SESSION_RECOVERY_ACTIVE".into());
            }
            if pending_input::read(&reference).is_some_and(|input| !input.is_empty()) {
                return Err("SESSION_RECOVERY_ACTIVE".into());
            }
            if provider::owner_available(&reference) {
                let observed = provider::reconcile(&ledger, &reference)
                    .map_err(|_| "SESSION_RECOVERY_ACTIVITY_UNCONFIRMED")?;
                if observed["live"] != false {
                    return Err("SESSION_RECOVERY_ACTIVE".into());
                }
            }
        }
        if runtime::controller::is_available(crate::runtime::PROVIDER_CODEX, workspace)
            && !ledger.codex_conversation_segments(&id)?.is_empty()
        {
            let background = runtime::codex::conversation_background_terminals(workspace, &id)
                .map_err(|_| "SESSION_RECOVERY_ACTIVITY_UNCONFIRMED")?;
            if !background["groups"]
                .as_array()
                .ok_or("SESSION_RECOVERY_ACTIVITY_UNCONFIRMED")?
                .is_empty()
            {
                return Err("SESSION_RECOVERY_BACKGROUND".into());
            }
        }
        ledger.delete_unresolved_session(&id)?;
        changes::notify(&id);
        Ok(json!({"session_id":id,"deleted":true}))
    }
    delete(input).map_err(|error| error.to_string())
}

pub(crate) fn desktop_background_activity(input: Value, stop: bool) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        session_id: String,
        process_id: Option<String>,
        owner: Option<String>,
        segment: Option<String>,
        #[serde(default)]
        all_segments: bool,
    }
    let request: Request =
        serde_json::from_value(input).map_err(|_| "SESSION_BACKGROUND_UNAVAILABLE")?;
    let ledger = managed_ledger()?;
    let root = request.session_id;
    let _lock = stop
        .then(|| switch_executor::lock(&root))
        .transpose()
        .map_err(|e| e.to_string())?;
    if !root.starts_with("managed:")
        || ledger
            .session_segment_root(&root)
            .map_err(|e| e.to_string())?
            .is_some()
        || ledger
            .session_is_deleted(&root)
            .map_err(|e| e.to_string())?
        || ledger
            .is_plugin_proposal_session(&root)
            .map_err(|e| e.to_string())?
        || stop != request.process_id.is_some()
        || stop != request.owner.is_some()
        || stop != request.segment.is_some()
        || (stop && request.all_segments)
    {
        return Err("SESSION_BACKGROUND_UNAVAILABLE".into());
    }
    let root_reference = managed_reference(&root).map_err(|e| e.to_string())?;
    if request.all_segments {
        return runtime::codex::conversation_background_terminals(
            root_reference
                .workspace_ref
                .as_deref()
                .ok_or("SESSION_WORKSPACE_REQUIRED")?,
            &root,
        );
    }
    let segment = if let Some(segment) = request.segment {
        if segment != root
            && ledger
                .session_segment_root(&segment)
                .map_err(|e| e.to_string())?
                .as_deref()
                != Some(&root)
        {
            return Err("SESSION_BACKGROUND_OWNER_CHANGED".into());
        }
        segment
    } else {
        ledger
            .current_session_segment(&root)
            .map_err(|e| e.to_string())?
            .unwrap_or(root.clone())
    };
    let reference = if segment == root {
        root_reference
    } else {
        managed_reference(&segment).map_err(|e| e.to_string())?
    };
    if reference.runtime_provider != crate::runtime::PROVIDER_CODEX {
        return Err("SESSION_BACKGROUND_UNAVAILABLE".into());
    }
    let workspace = reference
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    let mut result = runtime::codex::background_terminals(
        workspace,
        &reference.session_id,
        request.process_id.as_deref().zip(request.owner.as_deref()),
    )?;
    if !stop {
        result["segment"] = json!(reference.session_id);
    }
    Ok(result)
}

pub(crate) fn dismiss_failed_inbox_item(input: Value) -> Result<Value, String> {
    let mut request: ManagedInboxMutation =
        serde_json::from_value(input).map_err(|_| "SESSION_INBOX_INPUT_INVALID")?;
    request.session_id = active_desktop_session(&request.session_id)?;
    let reference = managed_reference(&request.session_id).map_err(|error| error.to_string())?;
    let ledger = managed_ledger()?;
    if !ledger
        .dismiss_failed_managed_session_inbox_item(
            &reference.session_id,
            &request.item_id,
            request.revision,
        )
        .map_err(|error| error.to_string())?
    {
        return Err("SESSION_INBOX_STATE_CHANGED".into());
    }
    changes::notify(&reference.session_id);
    ledger
        .managed_session_inbox_snapshot(&reference.session_id)
        .map_err(|error| error.to_string())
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
