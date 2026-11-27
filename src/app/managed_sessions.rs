//! Desktop access uses the same capability policy and implementation as MCP.
use crate::app::commands::AgentState;
use crate::capability::types::InvocationContext;
use serde_json::{json, Value};
use tauri::State;

#[tauri::command]
pub(crate) async fn invoke_managed_session(
    state: State<'_, AgentState>,
    operation: String,
    input: Value,
) -> Result<Value, String> {
    if !matches!(
        operation.as_str(),
        "create"
            | "get"
            | "settings"
            | "model.set"
            | "result.reveal"
            | "artifact.list"
            | "artifact.link"
            | "artifact.source"
            | "list"
            | "update"
            | "send"
            | "steer"
            | "select_files"
            | "select_image"
            | "paste_image"
            | "release_image"
            | "snapshot"
            | "interrupt"
            | "events"
            | "reconcile"
            | "request.get"
            | "request.reconcile"
    ) {
        return Err("SESSION_OPERATION_UNSUPPORTED".into());
    }
    let gateway = state.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if matches!(
            operation.as_str(),
            "artifact.list" | "artifact.link" | "artifact.source"
        ) {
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
        if operation == "result.reveal" {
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
            "select_image" | "paste_image" | "release_image"
        ) {
            use crate::session_service::runtime::codex_images;
            let id = input["session_id"].as_str().ok_or("SESSION_NOT_FOUND")?;
            let status = gateway
                .invoke(
                    &InvocationContext::tauri(),
                    "workspace.session.managed.get",
                    json!({"session_id":id}),
                )
                .map_err(|error| error.to_string())?;
            let session = &status["session"];
            if session["runtime_provider"] != crate::runtime::PROVIDER_CODEX {
                return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
            }
            if operation == "release_image" {
                let grant = input["image_grant_id"]
                    .as_str()
                    .filter(|grant| grant.len() == 36)
                    .ok_or("CODEX_IMAGE_SELECTION_EXPIRED")?;
                codex_images::revoke(id, grant).map_err(str::to_owned)?;
                return Ok(json!({"released":true}));
            }
            if status["deleted"] == true {
                return Err("SESSION_DELETED".into());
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
                return codex_images::paste(id, encoded).map_err(str::to_owned);
            }
            let Some(path) = rfd::FileDialog::new()
                .set_title("选择本轮发送给 Codex 的图片")
                .add_filter("PNG 或 JPEG", &["png", "jpg", "jpeg"])
                .set_directory(workspace)
                .pick_file()
            else {
                return Ok(Value::Null);
            };
            return codex_images::select_file(id, std::path::Path::new(workspace), &path)
                .map_err(str::to_owned);
        }
        let include_preview = input["direction"] != "before";
        let mut result = gateway
            .invoke(
                &InvocationContext::tauri(),
                &format!("workspace.session.managed.{operation}"),
                input,
            )
            .map_err(|e| e.to_string())?;
        if operation == "events" && include_preview && result["has_more"] == false {
            let session = &result["session"];
            use crate::session_service::runtime::{claude, codex, deepseek_harness, preview};
            let current = session["session_id"].as_str().and_then(|id| {
                match session["runtime_provider"].as_str() {
                    Some(crate::runtime::PROVIDER_BUILTIN) => preview::snapshot(id),
                    Some(crate::runtime::PROVIDER_CODEX) => {
                        codex::read_preview(session["workspace_ref"].as_str()?, id)
                    }
                    Some(crate::session_service::runtime::claude::PROVIDER) => {
                        claude::read_preview(session["workspace_ref"].as_str()?, id)
                    }
                    Some(deepseek_harness::PROVIDER) => {
                        deepseek_harness::read_preview(session["workspace_ref"].as_str()?, id)
                    }
                    Some(crate::runtime::acp::managed::OPENCODE_PROVIDER) => {
                        deepseek_harness::read_preview_for(
                            crate::runtime::acp::managed::Backend::OpenCode,
                            session["workspace_ref"].as_str()?,
                            id,
                        )
                    }
                    _ => None,
                }
            });
            if current.is_some() && std::env::var_os("HIMIND_SESSION_STREAM_DIAGNOSTICS").is_some()
            {
                use std::sync::atomic::{AtomicBool, Ordering};
                static DSH: AtomicBool = AtomicBool::new(false);
                static CODEX: AtomicBool = AtomicBool::new(false);
                let provider = session["runtime_provider"].as_str();
                let reported = match provider {
                    Some(crate::runtime::PROVIDER_BUILTIN) => Some(&DSH),
                    Some(crate::runtime::PROVIDER_CODEX) => Some(&CODEX),
                    _ => None,
                };
                if reported.is_some_and(|reported| !reported.swap(true, Ordering::Relaxed)) {
                    eprintln!("managed preview reached desktop bridge: {provider:?}");
                }
            }
            result["preview"] = json!(current);
        }
        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?
}
