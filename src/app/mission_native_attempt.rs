//! Desktop facades use the same passive reader and formal Gateway approval as
//! external clients. They never invoke the disposition store write directly.
use crate::capability::types::InvocationContext;
use crate::mission::{
    MissionAttemptAbandon, MissionAttemptTakeoverInput, MissionEvent, MissionStore,
};
use serde_json::{json, Value};

fn receipt(mission_id: &str) -> Result<Option<MissionEvent>, String> {
    MissionStore::new(crate::store::paths::agent_home().join("mission-runs.sqlite3"))
        .native_attempt_disposition_receipt(mission_id)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn read_mission_executor_events(input: Value) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::mission::executor_events::read(&input).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn get_mission_attempt_disposition(
    mission_id: String,
) -> Result<Option<MissionEvent>, String> {
    tauri::async_runtime::spawn_blocking(move || receipt(&mission_id))
        .await
        .map_err(|error| error.to_string())?
}

/// Only after this synchronous Gateway call has returned, and a fresh read has
/// succeeded, may the UI distinguish a rejected/no-record result from a lost
/// transport acknowledgement. No detached work is started by this capability.
fn completed_outcome(
    result: Result<Value, String>,
    recorded: Option<MissionEvent>,
) -> Result<Value, String> {
    match (result, recorded) {
        (_, Some(disposition)) => Ok(json!({"status":"recorded","disposition":disposition})),
        (Err(error), None) => Ok(json!({"status":"not_recorded","disposition":null,"error":error})),
        (Ok(_), None) => Err("处置调用已返回，但未能核对处置收据；请保留原请求并只读核对".into()),
    }
}

#[tauri::command]
pub(crate) async fn abandon_mission_attempt(
    input: MissionAttemptAbandon,
    options: tauri::State<'_, crate::app::commands::AgentState>,
) -> Result<Value, String> {
    input.validate().map_err(|error| error.to_string())?;
    let gateway = options.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = gateway
            .invoke(
                &InvocationContext::tauri(),
                "mission.attempt.abandon",
                json!(&input),
            )
            .map_err(|error| error.to_string());
        completed_request_outcome(result, receipt(&input.mission_id)?, &input)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// A different request's receipt cannot acknowledge the pending transport.
fn completed_request_outcome(
    result: Result<Value, String>,
    recorded: Option<MissionEvent>,
    request: &MissionAttemptAbandon,
) -> Result<Value, String> {
    if let Some(event) = &recorded {
        let expected_event = if request.schema_version == "mission.attempt.takeover.v2" {
            "mission_attempt_takeover_recorded"
        } else {
            "mission_attempt_abandoned"
        };
        if event.mission_id != request.mission_id
            || event.task_id != request.task_id
            || event.event_type != expected_event
            || event.payload["request"] != json!(request)
        {
            return Err("处置收据与原请求不符；请保留原请求并只读核对".into());
        }
    }
    completed_outcome(result, recorded)
}

#[tauri::command]
pub(crate) async fn takeover_mission_attempt(
    input: MissionAttemptAbandon,
    options: tauri::State<'_, crate::app::commands::AgentState>,
) -> Result<Value, String> {
    MissionAttemptTakeoverInput::Native(input.clone())
        .validate()
        .map_err(|error| error.to_string())?;
    let gateway = options.capability_gateway.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = gateway
            .invoke(
                &InvocationContext::tauri(),
                "mission.attempt.takeover",
                json!(&input),
            )
            .map_err(|error| error.to_string());
        completed_request_outcome(result, receipt(&input.mission_id)?, &input)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_abandonment_ui_distinguishes_completed_rejection_from_missing_receipt() {
        let refused = completed_outcome(Err("formal approval refused".into()), None).unwrap();
        assert_eq!(refused["status"], "not_recorded");
        assert_eq!(refused["disposition"], Value::Null);
        assert!(completed_outcome(Ok(json!({})), None).is_err());
        let event: MissionEvent = serde_json::from_value(json!({
            "event_id":"decision-1","mission_id":"mission-1","sequence":7,
            "event_type":"mission_attempt_abandoned","task_id":"work","summary":"fixture",
            "payload":{"delivery_state":"unknown"},"occurred_at":"2026-11-25T00:00:00Z"
        }))
        .unwrap();
        for result in [Ok(json!({})), Err("post-handler response failure".into())] {
            let observed = completed_outcome(result, Some(event.clone())).unwrap();
            assert_eq!(observed["status"], "recorded");
            assert_eq!(observed["disposition"]["event_id"], "decision-1");
        }
    }

    #[test]
    fn native_abandonment_ui_receipt_read_does_not_create_missing_storage() {
        let _lock = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("missing-disposition-{}", rand::random::<u64>()));
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let result = receipt("mission-1");
        if let Some(previous) = previous {
            std::env::set_var("HIMIND_AGENT_HOME", previous);
        } else {
            std::env::remove_var("HIMIND_AGENT_HOME");
        }
        assert!(result.is_err());
        assert!(!root.exists());
    }

    #[test]
    fn native_disposition_ui_only_acknowledges_the_exact_request_and_kind() {
        let request: MissionAttemptAbandon = serde_json::from_value(json!({
            "schema_version":"mission.attempt.takeover.v2","mission_id":"mission-1",
            "request_id":"request-1","expected_plan_revision":1,"expected_plan_sha256":"a".repeat(64),
            "task_id":"work","run_id":"run-1","step_id":"work","attempt":1,
            "expected_native_thread_id":"thread-1","expected_observed_through_sequence":7,
            "acknowledge_delivery_unknown":true,"acknowledge_native_stop_unproven":true,
            "acknowledge_no_automatic_retry":true,"acknowledge_workspace_claim_retained":true,
            "reason":"retain unknown"
        })).unwrap();
        let event: MissionEvent = serde_json::from_value(json!({
            "event_id":"decision-1","mission_id":"mission-1","sequence":7,
            "event_type":"mission_attempt_takeover_recorded","task_id":"work","summary":"fixture",
            "payload":{"request":&request,"delivery_state":"unknown","native_stop_proven":false,
                "business_completion_proven":false,"automatic_retry_allowed":false,"workspace_claim_retained":true},
            "occurred_at":"2026-11-27T00:00:00Z"
        })).unwrap();
        for result in [Ok(json!({})), Err("response lost after handler".into())] {
            assert_eq!(
                completed_request_outcome(result, Some(event.clone()), &request).unwrap()["status"],
                "recorded"
            );
        }
        for (key, value) in [
            ("request_id", json!("different")),
            ("expected_observed_through_sequence", json!(8)),
            ("reason", json!("changed")),
        ] {
            let mut wrong = event.clone();
            wrong.payload["request"][key] = value;
            assert!(completed_request_outcome(Ok(json!({})), Some(wrong), &request).is_err());
        }
        let mut wrong_task = event.clone();
        wrong_task.task_id = "other".into();
        assert!(completed_request_outcome(Ok(json!({})), Some(wrong_task), &request).is_err());
        let mut wrong_kind = event.clone();
        wrong_kind.event_type = "mission_attempt_abandoned".into();
        assert!(completed_request_outcome(Ok(json!({})), Some(wrong_kind), &request).is_err());
        assert_eq!(
            completed_request_outcome(Err("denied".into()), None, &request).unwrap()["status"],
            "not_recorded"
        );
        assert!(completed_request_outcome(Ok(json!({})), None, &request).is_err());
    }
}
