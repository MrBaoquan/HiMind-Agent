//! A desktop-only read projection. Original conversation and queue commands keep
//! authority over answers, approvals, resume, permission and execution state.
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Request {
    session_ids: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct ConversationPageRequest {
    project_id: Option<String>,
    include_children: bool,
    cursor: Option<String>,
    limit: Option<usize>,
    query: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct ResultLinksRequest {
    limit: Option<usize>,
}

#[tauri::command]
pub(crate) async fn get_work_result_links_snapshot(
    window: tauri::WebviewWindow,
    input: Value,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("WORK_SNAPSHOT_DESKTOP_REQUIRED".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let request: ResultLinksRequest =
            serde_json::from_value(input).map_err(|_| "WORK_SNAPSHOT_INPUT_INVALID")?;
        crate::store::local_runs::LocalRunLedger::open_default()
            .map_err(|error| error.to_string())?
            .session_result_links_metadata(request.limit.unwrap_or(1000))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_work_conversations_page(
    window: tauri::WebviewWindow,
    input: Value,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("WORK_SNAPSHOT_DESKTOP_REQUIRED".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let request: ConversationPageRequest =
            serde_json::from_value(input).map_err(|_| "WORK_SNAPSHOT_INPUT_INVALID")?;
        let projects = if let Some(project) = request.project_id.as_deref() {
            let registry =
                crate::workspace_registry::Registry::load().map_err(|error| error.to_string())?;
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
        crate::store::local_runs::LocalRunLedger::open_default()
            .map_err(|error| error.to_string())?
            .session_catalog_search_page(
                request.limit.unwrap_or(100),
                request.cursor.as_deref(),
                projects.as_deref(),
                request.query.as_deref(),
            )
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

fn question_metadata(value: &Value, turn: &str) -> Result<Vec<Value>, ()> {
    let requests = value.as_array().ok_or(())?;
    if requests.len() > 64 {
        return Err(());
    }
    requests
        .iter()
        .map(|request| {
            let id = request["id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
                .ok_or(())?;
            if request["turn_id"].as_str() != Some(turn) {
                return Err(());
            }
            let kind = if request["approval"].is_object() {
                "approval"
            } else if request["questions"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
            {
                "question"
            } else {
                return Err(());
            };
            Ok(json!({"id":id,"turn_id":turn,"kind":kind}))
        })
        .collect()
}

fn observe(row: &mut Value) {
    // Resolve runtime observations using the current segment. The desktop
    // response uses the stable application conversation id.
    let runtime_session_id = row
        .as_object_mut()
        .and_then(|row| row.remove("runtime_session_id"));
    let provider = row["session"]["runtime_provider"]
        .as_str()
        .unwrap_or_default();
    let id = runtime_session_id
        .as_ref()
        .and_then(Value::as_str)
        .or_else(|| row["session"]["session_id"].as_str())
        .unwrap_or_default();
    let workspace = row["session"]["workspace_ref"].as_str().unwrap_or_default();
    let turn = row["turn_state"]["active_turn"]
        .as_str()
        .unwrap_or_default();
    if turn.is_empty() {
        row["input_state"] = json!("not_active");
        row["requests"] = json!([]);
        return;
    }
    if provider == crate::runtime::PROVIDER_CODEX {
        let requests =
            crate::session_service::runtime::codex::question_snapshot(workspace, id, turn)
                .ok()
                .and_then(|value| question_metadata(&value, turn).ok());
        let available = requests.is_some();
        row["input_state"] = json!(if available { "available" } else { "unknown" });
        row["owner_available"] = json!(available);
        row["requests"] = requests.map_or(Value::Null, |requests| json!(requests));
    } else {
        let available =
            if let Some(backend) = crate::runtime::acp::managed::Backend::for_provider(provider) {
                crate::session_service::runtime::deepseek_harness::owner_available(
                    backend, workspace, id,
                )
            } else {
                crate::session_service::runtime::controller::is_available(provider, workspace)
            };
        row["owner_available"] = json!(available);
        row["input_state"] = json!("not_exposed");
        row["requests"] = Value::Null;
    }
}

fn read(input: Value) -> Result<Value, String> {
    let request: Request =
        serde_json::from_value(input).map_err(|_| "WORK_SNAPSHOT_INPUT_INVALID")?;
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()
        .map_err(|error| error.to_string())?;
    let mut snapshot = ledger
        .session_work_catalog(&request.session_ids, 256)
        .map_err(|error| error.to_string())?;
    let states = snapshot["states"]
        .as_array_mut()
        .ok_or("WORK_SNAPSHOT_INVALID")?;
    let chunk_size = states.len().div_ceil(8).max(1);
    // At most eight metadata readers. They only query already-running owners.
    std::thread::scope(|scope| {
        for chunk in states.chunks_mut(chunk_size) {
            scope.spawn(move || {
                for row in chunk {
                    observe(row);
                }
            });
        }
    });
    let unknown = states
        .iter()
        .filter(|row| matches!(row["input_state"].as_str(), Some("unknown" | "not_exposed")))
        .count();
    if unknown > 0 {
        snapshot["complete"] = json!(false);
    }
    snapshot["unknown_inputs"] = json!(unknown);
    snapshot["schema_version"] = json!("work.actions.v1");
    Ok(snapshot)
}

#[tauri::command]
pub(crate) async fn get_work_actions_snapshot(
    window: tauri::WebviewWindow,
    input: Value,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("WORK_SNAPSHOT_DESKTOP_REQUIRED".into());
    }
    tauri::async_runtime::spawn_blocking(move || read(input))
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn work_snapshot_keeps_the_execution_segment_internal() {
        let mut row = json!({
            "session":{"session_id":"managed:application"},
            "runtime_session_id":"managed:executor",
            "turn_state":{"active_turn":""}
        });
        observe(&mut row);
        assert_eq!(row["session"]["session_id"], "managed:application");
        assert_eq!(row["input_state"], "not_active");
        assert!(row.get("runtime_session_id").is_none());
    }

    #[test]
    fn metadata_search_request_accepts_query_but_not_body_or_private_access() {
        assert!(serde_json::from_value::<ConversationPageRequest>(
            json!({"query":"报告 personal.codex","limit":20})
        )
        .is_ok());
        for input in [
            json!({"include_private":true}),
            json!({"query":"name","body":true}),
            json!({"path":"C:/private"}),
            json!({"execute":true}),
        ] {
            assert!(serde_json::from_value::<ConversationPageRequest>(input).is_err());
        }
    }
    #[test]
    fn result_projection_rejects_path_private_scope_and_execution_inputs() {
        for input in [
            json!({"path":"C:/private"}),
            json!({"include_private":true}),
            json!({"execute":true}),
        ] {
            assert!(serde_json::from_value::<ResultLinksRequest>(input).is_err());
        }
        assert!(serde_json::from_value::<ResultLinksRequest>(json!({"limit":1000})).is_ok());
    }
    #[test]
    fn request_projection_preserves_identity_without_exporting_questions_or_commands() {
        let requests=question_metadata(&json!([
            {"id":"question-1","turn_id":"turn-1","questions":[{"question":"private question","secret":true}]},
            {"id":"approval-1","turn_id":"turn-1","approval":{"detail":"private command","cwd":"private directory"}}
        ]),"turn-1").unwrap();
        assert_eq!(requests,json!([{"id":"question-1","turn_id":"turn-1","kind":"question"},{"id":"approval-1","turn_id":"turn-1","kind":"approval"}]).as_array().unwrap().clone());
        assert!(!json!(requests).to_string().contains("private"));
    }
    #[test]
    fn stale_unknown_and_malformed_requests_are_unknown_instead_of_empty() {
        assert!(question_metadata(
            &json!([{"id":"stale","turn_id":"old","questions":[{}]}]),
            "current"
        )
        .is_err());
        assert!(
            question_metadata(&json!([{"id":"unknown","turn_id":"current"}]), "current").is_err()
        );
        assert!(question_metadata(&json!({}), "current").is_err());
        assert!(question_metadata(
            &json!([{"id":"bad\nid","turn_id":"current","questions":[{}]}]),
            "current"
        )
        .is_err());
        assert_eq!(
            question_metadata(&json!([]), "current").unwrap(),
            Vec::<Value>::new()
        );
        assert!(
            serde_json::from_value::<Request>(json!({"arbitrary_path":"private-store"})).is_err()
        );
    }
}
