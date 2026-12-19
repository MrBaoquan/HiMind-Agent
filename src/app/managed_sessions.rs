//! Desktop access uses the same capability policy and implementation as MCP.
use crate::app::commands::AgentState;
use crate::capability::types::InvocationContext;
use serde_json::{json, Value};
use tauri::State;

#[path = "managed_sessions/snapshot_restore.rs"]
mod snapshot_restore;
#[path = "managed_sessions/workspace_queries.rs"]
mod workspace_queries;

fn first_submission_capability(
    operation: &str,
    input: Value,
    invoke: impl FnOnce(&InvocationContext, &str, Value) -> Result<Value, String>,
) -> Result<Value, String> {
    // The first submission has durable create and send keys, but each
    // capability dispatch owns a distinct LocalRun.
    invoke(
        &InvocationContext::tauri(),
        &format!("workspace.session.managed.{operation}"),
        input,
    )
}

pub(super) fn registered_workspace(requested: &str) -> Result<String, String> {
    let workspace = crate::workspace_registry::normalize_path(requested)?;
    let registry =
        crate::workspace_registry::Registry::load().map_err(|error| error.to_string())?;
    let binding = crate::workspace_registry::resolve_path(&registry, &workspace)?
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    if !crate::workspace_registry::paths_equal(&binding.workspace.path, &workspace) {
        return Err("SESSION_WORKSPACE_REQUIRED".into());
    }
    Ok(workspace)
}

#[tauri::command]
pub(crate) async fn invoke_managed_session(
    state: State<'_, AgentState>,
    window: tauri::WebviewWindow,
    operation: String,
    input: Value,
) -> Result<Value, String> {
    if operation == "browser.native" {
        #[cfg(windows)]
        return super::workspace_browser_native::invoke(window, input).await;
        #[cfg(not(windows))]
        return Err("WORKBENCH_BROWSER_UNAVAILABLE".into());
    }
    if !matches!(
        operation.as_str(),
        "create"
            | "first-send"
            | "first-send.get"
            | "first-send.check"
            | "get"
            | "settings"
            | "codex.models"
            | "acp.models"
            | "model.set"
            | "result.reveal"
            | "result.locate"
            | "artifact.list"
            | "artifact.link"
            | "artifact.source"
            | "artifact.preview"
            | "list"
            | "update"
            | "send"
            | "inbox.list"
            | "inbox.update"
            | "inbox.cancel"
            | "inbox.dismiss_failed"
            | "inbox.reorder"
            | "inbox.steer"
            | "side-chat.create"
            | "side-chat.result"
            | "native-fork.create"
            | "native-revert.start"
            | "native-revert.check"
            | "inbox.resume"
            | "steer"
            | "select_files"
            | "select_image"
            | "paste_image"
            | "restore_image"
            | "list_draft_images"
            | "release_image"
            | "snapshot"
            | "interrupt"
            | "events"
            | "messages.search"
            | "messages.search.session"
            | "context.handoff"
            | "workspace.git.list"
            | "workspace.git.status"
            | "workspace.writer"
            | "workspace.git.review"
            | "workspace.git.integrate"
            | "workspace.git.resume"
            | "workspace.git.reprepare"
            | "workspace.git.pr.create"
            | "workspace.git.pr.refresh"
            | "workspace.git.pr.sync"
            | "workspace.git.create"
            | "workspace.git.finish-create"
            | "workspace.git.reclaim"
            | "workspace.git.restore"
            | "workspace.git.submodules.list"
            | "workspace.git.submodules.stage"
            | "tools.inspect"
            | "tools.probe"
            | "service.catalog"
            | "service.workbuddy-draft"
            | "service.select"
            | "service.apply"
            | "executor.preview"
            | "executor.select"
            | "executor.cancel"
            | "executor.handoff"
            | "executor.reconcile"
            | "executor.receipt"
            | "executor.repair"
            | "execution-access.select"
            | "organize.complete"
            | "organize.delivery"
            | "organize.archive-candidates"
            | "organize.archive-batch"
            | "preview.live"
            | "background.list"
            | "background.stop"
            | "reconcile"
            | "recovery.delete"
            | "request.get"
            | "request.reconcile"
            | "question.answer"
            | "files.search"
            | "workspace.directory"
            | "workspace.read"
            | "workspace.preview_media"
            | "workspace.reveal"
            | "workspace.changes"
            | "workspace.diff"
            | "workspace.search_text"
            | "workspace.branch_diff"
            | "workspace.snapshots"
            | "workspace.restore"
            | "terminal.open"
            | "terminal.write"
            | "terminal.resize"
            | "terminal.poll"
            | "terminal.close"
            | "references.file"
            | "skills.list"
            | "skills.refresh"
            | "skills.select"
            | "capabilities.list"
            | "capabilities.invoke"
            | "commands.context"
            | "usage.read"
            | "commands.compact"
            | "commands.acp.list"
            | "commands.acp.run"
    ) {
        return Err("SESSION_OPERATION_UNSUPPORTED".into());
    }
    let gateway = state.capability_gateway.clone();
    let state_path = state.state_path.clone();
    let main_window = window.label() == "main";
    tauri::async_runtime::spawn_blocking(move || {
        if operation == "create" && input.get("service_route").is_some() && !main_window {
            return Err("SESSION_AI_SERVICE_DESKTOP_REQUIRED".into());
        }
        if matches!(operation.as_str(), "first-send" | "first-send.get" | "first-send.check") {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return crate::session_service::first_submission::invoke(&operation, input, |name, args| {
                first_submission_capability(name, args, |context, capability, input| {
                    gateway
                        .invoke(context, capability, input)
                        .map_err(|error| error.to_string())
                })
            });
        }
        if matches!(
            operation.as_str(),
            "organize.complete"
                | "organize.delivery"
                | "organize.archive-batch"
                | "organize.archive-candidates"
        ) {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return organize(&operation, input);
        }
        if matches!(operation.as_str(), "tools.inspect" | "tools.probe") {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return crate::session_service::desktop_conversation_tools(
                &operation,
                input,
                &state_path,
            );
        }
        if matches!(
            operation.as_str(),
            "service.catalog" | "service.workbuddy-draft" | "service.select" | "service.apply"
        ) {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return crate::session_service::desktop_session_service(&operation, input);
        }
        if matches!(
            operation.as_str(),
            "executor.preview"
                | "executor.select"
                | "executor.cancel"
                | "executor.handoff"
                | "executor.reconcile"
                | "executor.receipt"
                | "executor.repair"
                | "execution-access.select"
        ) {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return crate::session_service::select_desktop_executor(&operation, input);
        }
        if operation == "inbox.dismiss_failed" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return crate::session_service::dismiss_failed_inbox_item(input);
        }
        if operation == "recovery.delete" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return crate::session_service::desktop_delete_unresolved_session(input);
        }
        if matches!(
            operation.as_str(),
            "workspace.git.submodules.list" | "workspace.git.submodules.stage"
        ) {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return super::git_workspaces::submodules::invoke(&operation, input);
        }
        if matches!(
            operation.as_str(),
            "workspace.git.create"
                | "workspace.git.finish-create"
                | "workspace.git.reclaim"
                | "workspace.git.restore"
        ) {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return super::git_workspaces::lifecycle::invoke(&operation, input);
        }
        if matches!(
            operation.as_str(),
            "workspace.git.review"
                | "workspace.git.integrate"
                | "workspace.git.resume"
                | "workspace.git.reprepare"
                | "workspace.git.pr.create"
                | "workspace.git.pr.refresh"
                | "workspace.git.pr.sync"
        ) {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return super::git_workspaces::integration::invoke(&operation, input);
        }
        if matches!(operation.as_str(), "background.list" | "background.stop") {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            return crate::session_service::desktop_background_activity(input, operation == "background.stop");
        }
        if operation == "preview.live" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            let id = input["session_id"].as_str().ok_or("SESSION_NOT_FOUND")?;
            let known = input["stream_id"].as_str().zip(
                input["size"]
                    .as_u64()
                    .and_then(|size| usize::try_from(size).ok()),
            );
            return crate::session_service::desktop_preview(id, known);
        }
        if matches!(
            operation.as_str(),
            "workspace.git.list" | "workspace.git.status"
        ) {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct WorkspaceGitRequest {
                project_id: String,
                workspace_root: Option<String>,
            }
            let request: WorkspaceGitRequest =
                serde_json::from_value(input).map_err(|_| "SESSION_WORKSPACE_REQUEST_INVALID")?;
            return match (operation.as_str(), request.workspace_root.as_deref()) {
                ("workspace.git.list", None) => {
                    serde_json::to_value(super::git_workspaces::list(&request.project_id)?)
                }
                ("workspace.git.status", Some(path)) => {
                    serde_json::to_value(super::git_workspaces::status(&request.project_id, path)?)
                }
                _ => return Err("SESSION_WORKSPACE_REQUEST_INVALID".into()),
            }
            .map_err(|error| error.to_string());
        }
        if operation == "messages.search" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Search {
                project_id: Option<String>,
                #[serde(default)]
                all_projects: bool,
                query: String,
                before: Option<i64>,
            }
            let search: Search =
                serde_json::from_value(input).map_err(|_| "SESSION_MESSAGE_SEARCH_INVALID")?;
            let registry =
                crate::workspace_registry::Registry::load().map_err(|error| error.to_string())?;
            let ledger = crate::store::local_runs::LocalRunLedger::open_default()
                .map_err(|error| error.to_string())?;
            return match (search.project_id, search.all_projects) {
                (Some(project), false) if registry.project(&project).is_some() => {
                    ledger.search_project_messages(&project, &search.query, search.before)
                }
                (None, true) => {
                    let projects: Vec<&str> = registry
                        .projects
                        .iter()
                        .map(|project| project.id.as_str())
                        .collect();
                    ledger.search_registered_messages(&projects, &search.query, search.before)
                }
                (Some(_), false) => return Err("PROJECT_NOT_FOUND".into()),
                _ => return Err("SESSION_MESSAGE_SEARCH_INVALID".into()),
            }
            .map_err(|error| error.to_string());
        }
        if operation == "workspace.writer" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            let id = input["session_id"].as_str().ok_or("SESSION_NOT_FOUND")?;
            return workspace_writer(id).map_err(|error| error.to_string());
        }
        if operation == "context.handoff" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct HandoffRequest {
                session_id: String,
                before: Option<(u64, String)>,
            }
            let request: HandoffRequest =
                serde_json::from_value(input).map_err(|_| "SESSION_HANDOFF_BOUNDARY_INVALID")?;
            return crate::session_service::desktop_handoff(&request.session_id, request.before);
        }
        if operation == "messages.search.session" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Search {
                session_id: String,
                query: Option<String>,
                before: Option<i64>,
                history_revision: u64,
            }
            let search: Search =
                serde_json::from_value(input).map_err(|_| "SESSION_MESSAGE_SEARCH_INVALID")?;
            let status = gateway
                .invoke(
                    &InvocationContext::tauri(),
                    "workspace.session.managed.get",
                    json!({"session_id":search.session_id}),
                )
                .map_err(|error| error.to_string())?;
            if status["deleted"] == true {
                return Err("SESSION_NOT_FOUND".into());
            }
            let ledger = crate::store::local_runs::LocalRunLedger::open_default()
                .map_err(|error| error.to_string())?;
            return ledger
                .search_session_messages(
                    &search.session_id,
                    search.query.as_deref(),
                    search.before,
                    search.history_revision,
                )
                .map_err(|error| error.to_string());
        }
        if matches!(
            operation.as_str(),
            "native-revert.start" | "native-revert.check"
        ) {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Revert {
                session_id: String,
                request_id: String,
                before_turn_id: Option<String>,
            }
            let request: Revert =
                serde_json::from_value(input).map_err(|_| "SESSION_REQUEST_INVALID")?;
            if (operation == "native-revert.start") != request.before_turn_id.is_some() {
                return Err("SESSION_REQUEST_INVALID".into());
            }
            return crate::session_service::revert_conversation(
                &request.session_id,
                &request.request_id,
                request.before_turn_id.as_deref(),
            );
        }
        if operation == "native-fork.create" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct NativeFork {
                session_id: String,
                request_id: String,
                turn_id: String,
            }
            let request: NativeFork =
                serde_json::from_value(input).map_err(|_| "SESSION_REQUEST_INVALID")?;
            return crate::session_service::fork_conversation(
                &request.session_id,
                &request.request_id,
                &request.turn_id,
            );
        }
        if matches!(operation.as_str(), "side-chat.create" | "side-chat.result") {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct SideChat {
                session_id: String,
                request_id: Option<String>,
                sequence: Option<u64>,
            }
            let request: SideChat =
                serde_json::from_value(input).map_err(|_| "SESSION_SIDE_CHAT_INVALID")?;
            return match (operation.as_str(), request.request_id, request.sequence) {
                ("side-chat.create", Some(id), None) => {
                    crate::session_service::create_conversation_side_chat(&request.session_id, &id)
                }
                ("side-chat.result", None, Some(sequence)) => {
                    crate::session_service::conversation_side_chat_result(
                        &request.session_id,
                        sequence,
                    )
                }
                _ => Err("SESSION_SIDE_CHAT_INVALID".into()),
            };
        }
        if operation == "inbox.steer" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Promote {
                session_id: String,
                item_id: String,
                revision: u64,
                expected_turn_id: String,
            }
            let request: Promote =
                serde_json::from_value(input).map_err(|_| "SESSION_INBOX_INPUT_INVALID")?;
            return crate::session_service::promote_conversation_inbox_steer(
                &request.session_id,
                &request.item_id,
                request.revision,
                &request.expected_turn_id,
            )
            .map_err(|error| error.to_string());
        }
        if operation == "inbox.reorder" {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Reorder {
                session_id: String,
                item_id: String,
                revision: u64,
                neighbor_id: String,
                neighbor_revision: u64,
            }
            let request: Reorder =
                serde_json::from_value(input).map_err(|_| "SESSION_INBOX_STATE_CHANGED")?;
            return crate::session_service::reorder_conversation_inbox(
                &request.session_id,
                (&request.item_id, request.revision),
                (&request.neighbor_id, request.neighbor_revision),
            )
            .map_err(|error| error.to_string());
        }
        if operation.starts_with("terminal.") {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[cfg(windows)]
            {
                let request =
                    serde_json::from_value(input).map_err(|_| "SESSION_TERMINAL_INVALID")?;
                return super::workspace_terminal::invoke(&operation, request)
                    .map_err(String::from);
            }
            #[cfg(not(windows))]
            return Err("SESSION_TERMINAL_UNAVAILABLE".into());
        }
        if operation == "commands.compact" {
            if !main_window {
                return Err("SESSION_COMMAND_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct CompactRequest {
                session_id: String,
                request_id: String,
                history_revision: Option<u64>,
            }
            let request: CompactRequest =
                serde_json::from_value(input).map_err(|_| "SESSION_COMMAND_INVALID")?;
            return crate::session_service::compact_conversation_with_revision(
                &request.session_id,
                &request.request_id,
                request.history_revision,
            )
            .map_err(|error| error.to_string());
        }
        if matches!(operation.as_str(), "commands.acp.list" | "commands.acp.run") {
            if !main_window {
                return Err("SESSION_COMMAND_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct CommandRequest {
                session_id: String,
                request_id: Option<String>,
                content: Option<String>,
                catalog_revision: Option<String>,
                model_id: Option<String>,
            }
            let request: CommandRequest =
                serde_json::from_value(input).map_err(|_| "SESSION_COMMAND_INVALID")?;
            let invocation = match (
                operation.as_str(),
                request.request_id.as_deref(),
                request.content.as_deref(),
                request.catalog_revision.as_deref(),
                request.model_id.as_deref(),
            ) {
                ("commands.acp.list", None, None, None, None) => None,
                ("commands.acp.run", Some(id), Some(content), Some(revision), model_id) => {
                    Some((id, content, revision, model_id))
                }
                _ => return Err("SESSION_COMMAND_INVALID".into()),
            };
            return crate::session_service::conversation_acp_command(
                &request.session_id,
                invocation,
            );
        }
        if matches!(operation.as_str(), "workspace.snapshots" | "workspace.restore") {
            if !main_window {
                return Err("SESSION_WORKSPACE_REQUIRED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct SnapshotRequest {
                workspace_root: String,
                session_id: String,
                turn: Option<String>,
                path: Option<String>,
                confirm: Option<String>,
            }
            let request: SnapshotRequest = serde_json::from_value(input).map_err(|_| "SESSION_COMMAND_INVALID")?;
            let workspace = registered_workspace(&request.workspace_root)?;
            let ledger = crate::store::local_runs::LocalRunLedger::open_default().map_err(|e| e.to_string())?;
            let owner = ledger.session_segment_root(&request.session_id).map_err(|e| e.to_string())?.unwrap_or(request.session_id);
            let binding = ledger.get_public_session_binding(&owner).map_err(|e| e.to_string())?.ok_or("SESSION_NOT_FOUND")?;
            if ledger.session_is_deleted(&owner).map_err(|e| e.to_string())?
                || !binding.workspace_ref.as_deref().is_some_and(|root| crate::workspace_registry::paths_equal(root, &workspace)) {
                return Err("SESSION_WORKSPACE_REQUIRED".into());
            }
            let root = std::path::Path::new(&workspace);
            if operation == "workspace.snapshots" {
                return Ok(crate::session_service::turn_snapshots::read(&owner, root));
            }
            let turn = request.turn.as_deref().filter(|t| !t.is_empty()).ok_or("SESSION_COMMAND_INVALID")?;
            match (request.confirm.as_deref(), request.path.as_deref()) {
                (Some("file"), Some(path)) if !path.is_empty() => snapshot_restore::restore(root, &owner, turn, Some(path)),
                (Some("turn"), None) => snapshot_restore::restore(root, &owner, turn, None),
                _ => Err("SESSION_COMMAND_INVALID".into()),
            }?;
            return Ok(json!({"restored":true}));
        }
        if matches!(operation.as_str(), "commands.context" | "usage.read") {
            if !main_window {
                return Err("SESSION_COMMAND_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ContextRequest {
                session_id: String,
            }
            let request: ContextRequest =
                serde_json::from_value(input).map_err(|_| "SESSION_COMMAND_INVALID")?;
            let read = if operation == "usage.read" {
                crate::session_service::desktop_conversation_usage
            } else {
                crate::session_service::conversation_context_usage
            };
            return read(&request.session_id)
                .map_err(|error| error.to_string());
        }
        if matches!(
            operation.as_str(),
            "files.search"
                | "references.file"
                | "workspace.directory"
                | "workspace.read"
                | "workspace.preview_media"
                | "workspace.reveal"
                | "workspace.changes"
                | "workspace.diff"
                | "workspace.search_text"
                | "workspace.branch_diff"
        ) {
            if !main_window {
                return Err("SESSION_WORKSPACE_REQUIRED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Search {
                workspace_root: String,
                query: String,
            }
            let request: Search =
                serde_json::from_value(input).map_err(|_| "SESSION_FILE_QUERY_INVALID")?;
            let workspace = registered_workspace(&request.workspace_root)?;
            use crate::session_service::workspace_browser;
            let value = match operation.as_str() {
                "workspace.directory" => Some(serde_json::to_value(workspace_browser::directory(
                    &workspace,
                    &request.query,
                )?)),
                "workspace.read" => Some(serde_json::to_value(workspace_browser::read(
                    &workspace,
                    &request.query,
                )?)),
                "workspace.preview_media" => {
                    return workspace_browser::preview_media(&workspace, &request.query)
                }
                "workspace.search_text" => return workspace_queries::search_text(&workspace, &request.query),
                "workspace.branch_diff" => return workspace_queries::branch_diff(&workspace, &request.query),
                "workspace.changes" => Some(serde_json::to_value(
                    workspace_browser::changes_with_summary(&workspace, request.query == "summary")?,
                )),
                "workspace.diff" => Some(serde_json::to_value(workspace_browser::diff(
                    &workspace,
                    &request.query,
                )?)),
                "workspace.reveal" => {
                    let directory = workspace_browser::reveal(&workspace, &request.query)?;
                    crate::app::system::open_folder(&crate::extension_workspace::display_path(
                        &directory,
                    ))
                    .map_err(|error| error.to_string())?;
                    return Ok(json!({"revealed":true}));
                }
                _ => None,
            };
            if let Some(value) = value {
                return value.map_err(|error| error.to_string());
            }
            if operation == "references.file" {
                let reference = crate::session_service::local_results::reference_workspace_file(
                    &workspace,
                    &request.query,
                )
                .map_err(|_| "SESSION_FILE_REFERENCE_STALE")?;
                return serde_json::to_value(reference).map_err(|error| error.to_string());
            }
            return crate::session_service::local_results::search_workspace_files(
                &workspace,
                &request.query,
            )
            .map(|files| json!(files))
            .map_err(|error| error.to_string());
        }
        if matches!(operation.as_str(), "capabilities.list" | "capabilities.invoke") {
            if !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            let workspace = registered_workspace(input["workspace_root"].as_str().ok_or("SESSION_WORKSPACE_REQUIRED")?)?;
            return crate::session_service::conversation_capabilities::desktop_operation(&gateway, &operation, &workspace, input);
        }
        if matches!(
            operation.as_str(),
            "skills.list" | "skills.refresh" | "skills.select"
        ) {
            if !main_window {
                return Err("SESSION_WORKSPACE_REQUIRED".into());
            }
            let workspace = registered_workspace(input["workspace_root"].as_str().ok_or("SESSION_WORKSPACE_REQUIRED")?)?;
            return crate::session_service::skill_catalog(&gateway, &operation, &workspace, input);
        }
        if matches!(operation.as_str(), "codex.models" | "acp.models") {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct CatalogRequest {
                workspace_root: String,
                runtime_provider: Option<String>,
                runtime_instance_id: Option<String>,
            }
            let request: CatalogRequest =
                serde_json::from_value(input).map_err(|error| error.to_string())?;
            let workspace = crate::workspace_registry::normalize_path(&request.workspace_root)?;
            let registry =
                crate::workspace_registry::Registry::load().map_err(|error| error.to_string())?;
            if crate::workspace_registry::resolve_path(&registry, &workspace)?.is_none() {
                return Err("SESSION_WORKSPACE_REQUIRED".into());
            }
            if operation == "acp.models" {
                let backend = request
                    .runtime_provider
                    .as_deref()
                    .and_then(crate::runtime::acp::managed::Backend::for_provider)
                    .ok_or("SESSION_RUNTIME_PROVIDER_UNSUPPORTED")?;
                return crate::session_service::runtime::deepseek_harness::discover_models(
                    backend,
                    &workspace,
                    request.runtime_instance_id.as_deref(),
                );
            }
            let models = crate::session_service::runtime::codex_models::discover(&workspace)?;
            return Ok(json!(models
                .into_iter()
                .map(|model| json!({
                    "id": model.model, "label": model.label, "reasoning_efforts": model.reasoning_efforts
                }))
                .collect::<Vec<_>>()));
        }
        if matches!(
            operation.as_str(),
            "artifact.list" | "artifact.link" | "artifact.source" | "artifact.preview"
        ) {
            if operation == "artifact.preview" && !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            let id = input["session_id"].as_str().ok_or("SESSION_NOT_FOUND")?;
            let session = gateway
                .invoke(
                    &InvocationContext::tauri(),
                    "workspace.session.managed.get",
                    json!({"session_id":id}),
                )
                .map_err(|error| error.to_string())?;
            let reference = serde_json::from_value(session["session"].clone())
                .map_err(|error| error.to_string())?;
            return crate::session_service::workflow_artifacts::invoke(
                &operation, input, reference,
            )
            .map_err(|error| error.to_string());
        }
        if matches!(operation.as_str(), "result.reveal" | "result.locate") {
            if operation == "result.locate" && !main_window {
                return Err("SESSION_OPERATION_UNSUPPORTED".into());
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Reveal {
                session_id: String,
                path: String,
            }
            let request: Reveal =
                serde_json::from_value(input).map_err(|error| error.to_string())?;
            let session = gateway
                .invoke(
                    &InvocationContext::tauri(),
                    "workspace.session.managed.get",
                    json!({"session_id":request.session_id}),
                )
                .map_err(|error| error.to_string())?;
            let workspace = session
                .pointer("/session/workspace_ref")
                .and_then(Value::as_str)
                .ok_or("SESSION_WORKSPACE_REQUIRED")?;
            if operation == "result.locate" {
                let workspace = registered_workspace(workspace)?;
                let result =
                    crate::session_service::local_results::locate(&workspace, &request.path)
                        .map_err(|error| error.to_string())?;
                return serde_json::to_value(result).map_err(|error| error.to_string());
            }
            let directory =
                crate::session_service::local_results::resolve(workspace, &request.path)
                    .map_err(|error| error.to_string())?;
            crate::app::system::open_folder(&crate::extension_workspace::display_path(&directory))
                .map_err(|error| error.to_string())?;
            return Ok(json!({"revealed":true}));
        }
        if operation == "select_files" {
            let id = input["session_id"].as_str().ok_or("SESSION_NOT_FOUND")?;
            let writable = input["writable"]
                .as_bool()
                .ok_or("CLAUDE_FILE_SELECTION_INVALID")?;
            let session = gateway
                .invoke(
                    &InvocationContext::tauri(),
                    "workspace.session.managed.get",
                    json!({"session_id":id}),
                )
                .map_err(|error| error.to_string())?;
            if session["runtime_capabilities"]["supports_file_context"] != true {
                return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
            }
            let session = &session["session"];
            if session["runtime_provider"] != crate::session_service::runtime::claude::PROVIDER {
                return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
            }
            let workspace = session["workspace_ref"]
                .as_str()
                .ok_or("SESSION_WORKSPACE_REQUIRED")?;
            let Some(files) = rfd::FileDialog::new()
                .set_title(if writable {
                    "选择本轮允许读取和修改的文件"
                } else {
                    "选择本轮允许读取的文件"
                })
                .set_directory(workspace)
                .pick_files()
            else {
                return Ok(Value::Null);
            };
            return crate::session_service::runtime::claude::select_files(
                id,
                std::path::Path::new(workspace),
                files,
                writable,
            );
        }
        if matches!(
            operation.as_str(),
            "select_image" | "paste_image" | "restore_image" | "list_draft_images" | "release_image"
        ) {
            if !main_window {
                return Err("CODEX_IMAGE_DESKTOP_REQUIRED".into());
            }
            use crate::session_service::runtime::codex_images;
            let id = input["session_id"].as_str().ok_or("SESSION_NOT_FOUND")?;
            if operation == "list_draft_images" || operation == "release_image" {
                let ledger = crate::store::local_runs::LocalRunLedger::open_default()
                    .map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")?;
                if ledger.get_public_session_binding(id).map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")?.is_none()
                    || ledger.session_is_deleted(id).map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")?
                    || ledger.session_segment_root(id).map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")?.is_some()
                    || ledger.is_plugin_proposal_session(id).map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")?
                {
                    return Err("SESSION_NOT_FOUND".into());
                }
                if operation == "list_draft_images" {
                    return crate::session_service::desktop_image_drafts(&ledger, id);
                }
                let grant = input["image_grant_id"].as_str().filter(|grant| grant.len() == 36)
                    .ok_or("CODEX_IMAGE_SELECTION_EXPIRED")?;
                ledger.remove_session_image_draft(id, grant).map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")?;
                codex_images::revoke(id, grant).map_err(str::to_owned)?;
                return Ok(json!({"released":true}));
            }
            let status = gateway
                .invoke(
                    &InvocationContext::tauri(),
                    "workspace.session.managed.get",
                    json!({"session_id":id}),
                )
                .map_err(|error| error.to_string())?;
            let session = &status["session"];
            if status["deleted"] == true || session["session_id"].as_str() != Some(id) {
                return Err("SESSION_NOT_FOUND".into());
            }
            if session["runtime_provider"] != crate::runtime::PROVIDER_CODEX {
                return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
            }
            if operation == "restore_image" {
                let item = input["item_id"]
                    .as_str()
                    .ok_or("SESSION_INBOX_ITEM_MISSING")?;
                let revision = input["revision"]
                    .as_u64()
                    .ok_or("SESSION_INBOX_REVISION_INVALID")?;
                let restored = crate::session_service::restore_desktop_inbox_image(id, item, revision)?;
                let grants = restored["images"].as_array().map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(&restored));
                crate::session_service::persist_desktop_images(id, grants)?;
                return Ok(restored);
            }
            if status.pointer("/runtime_capabilities/supports_image_context")
                != Some(&Value::Bool(true))
            {
                return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
            }
            let workspace = session["workspace_ref"]
                .as_str()
                .ok_or("SESSION_WORKSPACE_REQUIRED")?;
            if operation == "paste_image" {
                let encoded = input["image_base64"]
                    .as_str()
                    .ok_or("CODEX_IMAGE_INVALID")?;
                let grant = codex_images::paste(id, encoded)?;
                crate::session_service::persist_desktop_images(id, std::slice::from_ref(&grant))?;
                return Ok(grant);
            }
            let Some(path) = rfd::FileDialog::new()
                .set_title("选择本轮发送给 Codex 的图片")
                .add_filter("PNG 或 JPEG", &["png", "jpg", "jpeg"])
                .set_directory(workspace)
                .pick_file()
            else {
                return Ok(Value::Null);
            };
            let grant = codex_images::select_file(id, std::path::Path::new(workspace), &path)?;
            crate::session_service::persist_desktop_images(id, std::slice::from_ref(&grant))?;
            return Ok(grant);
        }
        let context = InvocationContext::tauri();
        if operation == "send"
            && (input.get("image_grant_id").is_some() || input.get("image_grant_ids").is_some())
            && !main_window
        {
            return Err("CODEX_IMAGE_DESKTOP_REQUIRED".into());
        }
        if operation == "send" && input.get("file_references").is_some() && !main_window {
            return Err("SESSION_FILE_REFERENCE_DESKTOP_REQUIRED".into());
        }
        if operation == "send" && input.get("skill_references").is_some() && !main_window {
            return Err("SESSION_SKILL_REFERENCE_DESKTOP_REQUIRED".into());
        }
        if operation == "send" && input.get("reasoning_effort").is_some() && !main_window {
            return Err("CODEX_MODEL_INVALID".into());
        }
        if operation == "question.answer" {
            if !main_window {
                return Err("SESSION_INTERACTION_UNAVAILABLE".into());
            }
            let mut input = input;
            let id = input["session_id"].as_str().ok_or("SESSION_NOT_FOUND")?;
            let status = gateway
                .invoke(
                    &context,
                    "workspace.session.managed.get",
                    json!({"session_id":id}),
                )
                .map_err(|error| error.to_string())?;
            let workspace = status["session"]["workspace_ref"]
                .as_str()
                .ok_or("SESSION_WORKSPACE_REQUIRED")?;
            if status["deleted"] == true {
                return Err("SESSION_INTERACTION_UNAVAILABLE".into());
            }
            input["session_id"] = json!(crate::session_service::active_desktop_session(id)?);
            input["operation"] = json!(operation);
            return match status["session"]["runtime_provider"].as_str() {
                Some(crate::runtime::PROVIDER_CODEX) => {
                    crate::session_service::runtime::codex::question_control(workspace, input)
                }
                Some(crate::session_service::runtime::claude::PROVIDER) => {
                    crate::session_service::runtime::claude::question_control(workspace, input)
                }
                Some(crate::runtime::acp::managed::OPENCODE_PROVIDER) => {
                    crate::session_service::runtime::deepseek_harness::question_control(
                        workspace, input,
                    )
                }
                _ => Err("SESSION_INTERACTION_UNAVAILABLE".into()),
            };
        }
        let mut result = gateway
            .invoke(
                &context,
                &format!("workspace.session.managed.{operation}"),
                input,
            )
            .map_err(|e| e.to_string())?;
        if main_window && operation == "get" && result["deleted"] != true {
            if let (Some(workspace), Some(id), Some(turn)) = (
                result["session"]["workspace_ref"].as_str(),
                result["session"]["session_id"].as_str(),
                result["turn_state"]["active_turn"]
                    .as_str()
                    .filter(|turn| !turn.is_empty()),
            ) {
                let id = crate::session_service::active_desktop_session(id)?;
                let input = json!({"operation":"question.list","session_id":id,"turn_id":turn});
                let questions = match result["session"]["runtime_provider"].as_str() {
                    Some(crate::runtime::PROVIDER_CODEX) => {
                        crate::session_service::runtime::codex::question_control(workspace, input)
                    }
                    Some(crate::session_service::runtime::claude::PROVIDER) => {
                        crate::session_service::runtime::claude::question_control(workspace, input)
                    }
                    Some(crate::runtime::acp::managed::OPENCODE_PROVIDER) => {
                        crate::session_service::runtime::deepseek_harness::question_control(
                            workspace, input,
                        )
                    }
                    _ => Err("SESSION_INTERACTION_UNAVAILABLE".into()),
                };
                if let Ok(questions) = questions {
                    result["questions"] = questions;
                }
            }
        }
        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn workspace_writer(id: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let source = ledger
        .get_public_session_binding(id)?
        .ok_or("SESSION_NOT_FOUND")?;
    let workspace = source
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    registered_workspace(workspace)?;
    if ledger.session_is_deleted(id)? || ledger.is_plugin_proposal_session(id)? {
        return Err("SESSION_NOT_FOUND".into());
    }
    let leases = crate::workspace_lease::list(&json!({"workspace_root":workspace}))?;
    let writer = leases["leases"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|lease| lease["mode"] == "write");
    let Some(writer) = writer else {
        return Ok(json!({"state":"free"}));
    };
    if writer["runtime_managed"] == true && writer["owner_client"] == "himind-runtime" {
        let target = writer["target_id"].as_str().unwrap_or_default();
        if let Some(session) = target.strip_prefix("conversation:") {
            let root = ledger
                .session_segment_root(session)?
                .unwrap_or_else(|| session.into());
            if let Some(owner) = ledger.get_public_session_binding(&root)? {
                if owner.project_id == source.project_id
                    && !ledger.session_is_deleted(&root)?
                    && !ledger.is_plugin_proposal_session(&root)?
                    && owner
                        .workspace_ref
                        .as_deref()
                        .is_some_and(|path| crate::workspace_registry::paths_equal(path, workspace))
                {
                    return Ok(json!({"state":"conversation","session":owner}));
                }
            }
        } else if let Some(id) = target.strip_prefix("mission:") {
            if let Ok(mission) =
                crate::mission::MissionStore::open_default().and_then(|store| store.get(id))
            {
                if crate::workspace_registry::paths_equal(&mission.workspace.root, workspace) {
                    return Ok(
                        json!({"state":"mission","mission_id":mission.mission_id,"title":mission.title}),
                    );
                }
            }
        }
    }
    Ok(json!({"state":"occupied"}))
}

fn organize(operation: &str, input: Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Complete {
        session_id: String,
        completed: Option<bool>,
        summary: Option<String>,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Batch {
        session_ids: Vec<String>,
        #[serde(default)]
        draft_sessions: Vec<String>,
        apply: bool,
        archive_after_days: Option<u8>,
    }
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()
        .map_err(|error| error.to_string())?;
    if operation == "organize.archive-candidates" {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Candidates {
            days: u8,
            after: Option<String>,
        }
        let request: Candidates =
            serde_json::from_value(input).map_err(|_| "SESSION_ORGANIZATION_INVALID")?;
        let after = request.after.as_deref().unwrap_or_default();
        if !matches!(request.days, 7 | 30) || after.len() > 512 {
            return Err("SESSION_ORGANIZATION_INVALID".into());
        }
        let ids = ledger
            .completed_archive_candidates(request.days, after)
            .map_err(|error| error.to_string())?;
        return Ok(json!({"session_ids":ids}));
    }
    if matches!(operation, "organize.complete" | "organize.delivery") {
        let request: Complete =
            serde_json::from_value(input).map_err(|_| "SESSION_ORGANIZATION_INVALID")?;
        if ledger
            .get_public_session_binding(&request.session_id)
            .map_err(|error| error.to_string())?
            .is_none()
            || ledger
                .session_segment_root(&request.session_id)
                .map_err(|error| error.to_string())?
                .is_some()
            || ledger
                .is_plugin_proposal_session(&request.session_id)
                .map_err(|error| error.to_string())?
            || ledger
                .session_is_deleted(&request.session_id)
                .map_err(|error| error.to_string())?
        {
            return Err("SESSION_NOT_FOUND".into());
        }
        if operation == "organize.complete" {
            let completed = request.completed.ok_or("SESSION_ORGANIZATION_INVALID")?;
            ledger
                .complete_session_with_delivery(
                    &request.session_id,
                    completed,
                    request.summary.as_deref(),
                )
                .map_err(|error| error.to_string())?;
        }
        return ledger
            .session_delivery(&request.session_id)
            .map_err(|error| error.to_string());
    }
    let request: Batch =
        serde_json::from_value(input).map_err(|_| "SESSION_ORGANIZATION_INVALID")?;
    if request.session_ids.len() > 100
        || request.draft_sessions.len() > 500
        || request
            .archive_after_days
            .is_some_and(|days| !matches!(days, 7 | 30))
    {
        return Err("SESSION_ORGANIZATION_INVALID".into());
    }
    let drafts: std::collections::HashSet<_> =
        request.draft_sessions.iter().map(String::as_str).collect();
    let mut seen = std::collections::HashSet::new();
    let mut eligible = Vec::new();
    let mut protected = Vec::new();
    let mut workspaces = std::collections::HashMap::new();
    for id in &request.session_ids {
        if !seen.insert(id) {
            continue;
        }
        let Some(reference) = ledger
            .get_public_session_binding(id)
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        if drafts.contains(id.as_str())
            || ledger
                .is_plugin_proposal_session(id)
                .map_err(|error| error.to_string())?
            || !ledger
                .organize_completed_session(id, false, request.archive_after_days)
                .map_err(|error| error.to_string())?
        {
            protected.push(id);
            continue;
        }
        let key = (reference.project_id, reference.workspace_ref);
        let safe = *workspaces.entry(key.clone()).or_insert_with(|| {
            super::git_workspaces::archive_safe(key.0.as_deref(), key.1.as_deref()).unwrap_or(false)
        });
        if safe
            && (!request.apply
                || ledger
                    .organize_completed_session(id, true, request.archive_after_days)
                    .map_err(|error| error.to_string())?)
        {
            eligible.push(id);
        } else {
            protected.push(id);
        }
    }
    Ok(json!({"eligible":eligible,"protected":protected}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_core_service::AgentCoreRunRecorder;
    use crate::store::local_runs::LocalRunLedger;

    #[test]
    fn first_submission_creates_distinct_auditable_capability_runs() {
        let root = std::env::temp_dir().join(format!(
            "himind-first-submission-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let recorder = AgentCoreRunRecorder::with_ledger(ledger.clone());

        let invoke = |operation: &str| {
            first_submission_capability(
                operation,
                json!({"request_id":"business-request"}),
                |context, capability_id, _| {
                    let run = recorder
                        .begin("local-agent", context, capability_id)
                        .map_err(|error| error.to_string())?;
                    serde_json::to_value(run).map_err(|error| error.to_string())
                },
            )
        };

        let create = invoke("create").unwrap();
        let send = invoke("send").unwrap();

        assert_ne!(create["run_id"], send["run_id"]);
        assert_ne!(create["interaction_id"], send["interaction_id"]);
        assert_eq!(
            ledger
                .get_run(create["run_id"].as_str().unwrap())
                .unwrap()
                .unwrap()
                .status,
            crate::agent_core_contracts::LocalRunStatus::Running
        );
        assert_eq!(
            ledger
                .get_run(send["run_id"].as_str().unwrap())
                .unwrap()
                .unwrap()
                .status,
            crate::agent_core_contracts::LocalRunStatus::Running
        );

        drop(recorder);
        drop(ledger);
        std::fs::remove_dir_all(root).unwrap();
    }
}
