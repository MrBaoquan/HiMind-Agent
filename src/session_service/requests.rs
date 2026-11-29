//! Durable intents and receipts. Uncertain delivery is reconciled, never resent.
use super::runtime::control::SessionRuntimeReference;
use crate::store::local_runs::{LocalRunLedger, SessionRequestRecord};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn fingerprint(value: &Value) -> Result<String, String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).map_err(|_| "SESSION_REQUEST_INVALID")?)
    ))
}

pub(super) fn request_id(supplied: Option<&str>) -> Result<String, String> {
    if let Some(id) = supplied {
        if !(8..=128).contains(&id.len())
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
        {
            return Err("SESSION_REQUEST_INVALID".into());
        }
        return Ok(id.into());
    }
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| "SESSION_REQUEST_ID_UNAVAILABLE")?;
    Ok(format!("request-{:032x}", u128::from_be_bytes(bytes)))
}

fn receipt(reference: &SessionRuntimeReference, id: &str) -> Value {
    let provider_request_id = format!(
        "himind-{:x}",
        Sha256::digest(format!("{}:{id}", reference.session_id).as_bytes())
    );
    json!({"session":reference,"request_id":id,"provider_request_id":provider_request_id,"acknowledgement":{"result":{"ok":true,"value":{"accepted":true}}}})
}

fn prior(record: &SessionRequestRecord) -> Result<Value, String> {
    match record.state.as_str() {
        "accepted" => Ok(record.payload.clone()),
        "rejected" => Err("SESSION_REQUEST_REJECTED".into()),
        _ => Err(format!(
            "SESSION_REQUEST_INDETERMINATE:{}",
            record.request_id
        )),
    }
}

/// Read-only recovery projects an existing durable observation; it never stores
/// another copy of the input or contacts/reconciles the native executor.
pub(super) fn get(ledger: &LocalRunLedger, id: &str) -> Result<Value, String> {
    let record = ledger
        .session_request(id)
        .map_err(|e| e.to_string())?
        .ok_or("SESSION_REQUEST_NOT_FOUND")?;
    if record.operation
        == crate::store::local_runs::channel_session_profiles::PERSONAL_CHAT_CREATE_OPERATION
    {
        return Err("SESSION_REQUEST_NOT_FOUND".into());
    }
    let recovery_message = recovery_message(ledger, &record)?;
    Ok(json!({"request":record,"recovery_message":recovery_message}))
}

fn recovery_message(
    ledger: &LocalRunLedger,
    record: &SessionRequestRecord,
) -> Result<Option<super::runtime::events::SessionEventRecord>, String> {
    if record.operation != "send"
        || record.state != "accepted"
        || record.payload["request_id"].as_str() != Some(record.request_id.as_str())
    {
        return Ok(None);
    }
    let Ok(reference) =
        serde_json::from_value::<SessionRuntimeReference>(record.payload["session"].clone())
    else {
        return Ok(None);
    };
    if reference.validate().is_err()
        || ledger
            .get_session_binding(&reference.session_id)
            .map_err(|e| e.to_string())?
            .as_ref()
            != Some(&reference)
    {
        return Ok(None);
    }
    let expected = receipt(&reference, &record.request_id);
    let provider_request_id = expected["provider_request_id"].as_str().unwrap();
    if record.payload["provider_request_id"].as_str() != Some(provider_request_id) {
        return Ok(None);
    }
    ledger
        .failed_request_message(
            &reference,
            provider_request_id,
            record.payload["turn_id"].as_str(),
        )
        .map_err(|e| e.to_string())
}

pub(super) fn send(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    content: &str,
    supplied: Option<&str>,
    file_grant_id: Option<&str>,
    image_grant_id: Option<&str>,
) -> Result<Value, String> {
    reserve_and_send(
        ledger,
        reference,
        content,
        supplied,
        file_grant_id,
        image_grant_id,
        |provider_id| {
            send_workspace_message(
                reference,
                content,
                provider_id,
                file_grant_id,
                image_grant_id,
            )
        },
    )
}

pub(super) fn send_without_workspace(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    content: &str,
    request_id: &str,
    send: impl FnOnce(&str) -> Result<Value, String>,
) -> Result<Value, String> {
    reserve_and_send(
        ledger,
        reference,
        content,
        Some(request_id),
        None,
        None,
        send,
    )
}

fn send_workspace_message(
    reference: &SessionRuntimeReference,
    content: &str,
    provider_id: &str,
    file_grant_id: Option<&str>,
    image_grant_id: Option<&str>,
) -> Result<Value, String> {
    if file_grant_id.is_some() && reference.runtime_provider != super::runtime::claude::PROVIDER {
        Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into())
    } else if image_grant_id.is_some()
        && (file_grant_id.is_some() || reference.runtime_provider != crate::runtime::PROVIDER_CODEX)
    {
        Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into())
    } else if let Some(grant) = image_grant_id {
        let image = super::runtime::codex_images::take(&reference.session_id, grant)?;
        let payload = json!({"content":content,"request_id":provider_id,"image_data":image});
        super::provider::command(reference, "message.inject", &payload)
    } else {
        let mut payload = json!({"content":content,"request_id":provider_id});
        if let Some(grant) = file_grant_id {
            payload["file_grant_id"] = json!(grant);
        }
        super::provider::command(reference, "message.inject", &payload)
    }
}

fn reserve_and_send(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    content: &str,
    supplied: Option<&str>,
    file_grant_id: Option<&str>,
    image_grant_id: Option<&str>,
    send: impl FnOnce(&str) -> Result<Value, String>,
) -> Result<Value, String> {
    let id = request_id(supplied)?;
    let provider_id = format!(
        "himind-{:x}",
        Sha256::digest(format!("{}:{id}", reference.session_id).as_bytes())
    );
    let mut identity = json!({"operation":"send","session":reference,"content":content});
    if let Some(grant) = file_grant_id {
        identity["file_grant_id"] = json!(grant);
    }
    if let Some(grant) = image_grant_id {
        identity["image_grant_id"] = json!(grant);
    }
    let hash = fingerprint(&identity)?;
    let intent = json!({"session_id":reference.session_id,"provider_request_id":provider_id});
    let (new, record) = ledger
        .reserve_session_request(&id, "send", &hash, &intent)
        .map_err(|e| e.to_string())?;
    if !new {
        return prior(&record);
    }
    match send(&provider_id) {
        Ok(acknowledgement) => {
            let mut response = receipt(reference, &id);
            if let Some(turn) = acknowledgement["result"]["value"]["turn_id"].as_str() {
                response["turn_id"] = json!(turn);
                response["acknowledgement"]["result"]["value"]["turn_id"] = json!(turn);
            }
            ledger
                .update_session_request(&id, "prepared", "accepted", &response)
                .map_err(|e| e.to_string())?;
            Ok(response)
        }
        Err(error) => {
            let known_rejection = matches!(
                error.as_str(),
                "SESSION_RUNTIME_NOT_RUNNING_FOR_WORKSPACE"
                    | "SESSION_RUNTIME_RETIRED"
                    | "SESSION_RUNTIME_AMBIGUOUS_FOR_WORKSPACE"
                    | "SESSION_BUSY"
                    | "DEEPSEEK_HARNESS_REQUEST_BUSY"
                    | "DEEPSEEK_HARNESS_OWNER_BUSY"
                    | "DEEPSEEK_HARNESS_TURN_RECOVERY_REQUIRED"
                    | "CODEX_AUTH_REQUIRED"
                    | "CODEX_THREAD_UNAVAILABLE"
                    | "CODEX_RUNTIME_UNAVAILABLE"
                    | "CODEX_EXECUTION_ACCESS_UNAVAILABLE"
                    | "CODEX_RPC_REJECTED"
                    | "PERSONAL_CHAT_EXECUTION_ACCESS_DENIED"
                    | "PERSONAL_CHAT_SCOPE_DENIED"
                    | "PERSONAL_CHAT_PROFILE_INVALID"
                    | "CODEX_EXECUTION_ACCESS_INVALID"
                    | "CLAUDE_RUNTIME_UNAVAILABLE"
                    | "CLAUDE_OWNER_BUSY"
                    | "CLAUDE_TURN_RECOVERY_REQUIRED"
                    | "CLAUDE_FILE_SELECTION_INVALID"
                    | "CLAUDE_FILE_SELECTION_EXPIRED"
                    | "CLAUDE_FILE_OUTSIDE_WORKSPACE"
                    | "CLAUDE_FILE_UNAVAILABLE"
                    | "CLAUDE_FILE_PLATFORM_UNAVAILABLE"
                    | "CLAUDE_FILE_CONTENT_INVALID"
                    | "CLAUDE_FILE_TOOLS_UNAVAILABLE"
                    | "CLAUDE_WORKSPACE_WRITE_BUSY"
                    | "CODEX_IMAGE_INVALID"
                    | "CODEX_IMAGE_SELECTION_EXPIRED"
                    | "CODEX_IMAGE_MESSAGE_TOO_LONG"
                    | "SESSION_WORKSPACE_MISMATCH"
                    | "SESSION_RUNTIME_PROVIDER_UNSUPPORTED"
                    | "CODEX_WORKSPACE_WRITE_BUSY"
                    | "CODEX_CONTROL_CLOSED"
                    | "OPENCODE_RUNTIME_UNAVAILABLE"
                    | "OPENCODE_PROFILE_UNAVAILABLE"
                    | "OPENCODE_SESSION_BINDING_UNCONFIRMED"
                    | "OPENCODE_SESSION_POLICY_UNAVAILABLE"
                    | "OPENCODE_SESSION_POLICY_TIMED_OUT"
                    | "CLAUDE_EXECUTION_ACCESS_INVALID"
                    | "CLAUDE_EXECUTION_ACCESS_UNAVAILABLE"
                    | "CLAUDE_FILE_GRANT_MODE_MISMATCH"
                    | "DEEPSEEK_HARNESS_EXECUTION_ACCESS_INVALID"
                    | "DEEPSEEK_HARNESS_EXECUTION_ACCESS_UNAVAILABLE"
                    | "DEEPSEEK_HARNESS_WORKSPACE_WRITE_BUSY"
                    | "SESSION_EXECUTION_ACCESS_IMMUTABLE"
                    | "SESSION_EXECUTOR_UNBOUND"
                    | "SESSION_EXECUTOR_BINDING_INVALID"
                    | "SESSION_EXECUTOR_BINDING_CONFLICT"
                    | "SESSION_EXECUTOR_EXECUTABLE_UNAVAILABLE"
                    | "SESSION_EXECUTOR_EXECUTABLE_CHANGED"
            );
            ledger
                .update_session_request(
                    &id,
                    "prepared",
                    if known_rejection {
                        "rejected"
                    } else {
                        "indeterminate"
                    },
                    &intent,
                )
                .map_err(|e| e.to_string())?;
            if known_rejection {
                Err(error)
            } else {
                Err(format!("SESSION_SEND_OUTCOME_UNCERTAIN:{id}:{error}"))
            }
        }
    }
}

pub(super) fn steer(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    content: &str,
    supplied: &str,
    expected_turn: &str,
) -> Result<Value, String> {
    let id = request_id(Some(supplied))?;
    let hash = fingerprint(&json!({"operation":"steer","session":reference,
        "content":content,"expected_turn_id":expected_turn}))?;
    let response = receipt(reference, &id);
    let intent = json!({"session_id":reference.session_id,"provider_request_id":response["provider_request_id"],
        "expected_turn_id":expected_turn});
    let (new, record) = ledger
        .reserve_session_request(&id, "steer", &hash, &intent)
        .map_err(|e| e.to_string())?;
    if !new {
        return prior(&record);
    }
    let outcome = (|| {
        if reference.runtime_provider == crate::runtime::PROVIDER_BUILTIN {
            return Err("SESSION_RUNTIME_RETIRED".into());
        }
        if reference.runtime_provider != crate::runtime::PROVIDER_CODEX {
            return Err("SESSION_STEER_UNAVAILABLE".into());
        }
        if ledger
            .get_session_binding(&reference.session_id)
            .map_err(|e| e.to_string())?
            .as_ref()
            != Some(reference)
        {
            return Err("SESSION_BINDING_CHANGED".into());
        }
        let state = ledger
            .session_turn_state(&reference.session_id)
            .map_err(|e| e.to_string())?;
        if state["active_turn"].as_str() != Some(expected_turn)
            || state["outcome_detail"] == "unknown"
        {
            return Err("SESSION_TURN_CHANGED".into());
        }
        super::provider::command(
            reference,
            "message.steer",
            &json!({"content":content,
            "request_id":intent["provider_request_id"],"expected_turn_id":state["active_turn"]}),
        )
    })();
    match outcome {
        Ok(acknowledgement) => {
            if acknowledgement["result"]["value"]["turn_id"].as_str() != Some(expected_turn) {
                ledger
                    .update_session_request(&id, "prepared", "indeterminate", &intent)
                    .map_err(|e| e.to_string())?;
                return Err(format!("SESSION_STEER_OUTCOME_UNCERTAIN:{id}"));
            }
            let mut response = response;
            response["turn_id"] = json!(expected_turn);
            response["operation"] = json!("steer");
            response["acknowledgement"] = acknowledgement;
            ledger
                .update_session_request(&id, "prepared", "accepted", &response)
                .map_err(|e| e.to_string())?;
            Ok(response)
        }
        Err(error) => {
            let rejected = matches!(
                error.as_str(),
                "SESSION_RUNTIME_RETIRED"
                    | "SESSION_STEER_UNAVAILABLE"
                    | "SESSION_STEER_REJECTED"
                    | "SESSION_TURN_CHANGED"
                    | "SESSION_TURN_REQUIRED"
                    | "SESSION_BINDING_CHANGED"
                    | "SESSION_WORKSPACE_REQUIRED"
                    | "SESSION_WORKSPACE_MISMATCH"
                    | "SESSION_RUNTIME_PROVIDER_UNSUPPORTED"
                    | "SESSION_MESSAGE_INVALID"
                    | "SESSION_RUNTIME_NOT_RUNNING_FOR_WORKSPACE"
                    | "CODEX_AUTH_REQUIRED"
            );
            ledger
                .update_session_request(
                    &id,
                    "prepared",
                    if rejected {
                        "rejected"
                    } else {
                        "indeterminate"
                    },
                    &intent,
                )
                .map_err(|e| e.to_string())?;
            if rejected {
                Err(error)
            } else {
                Err(format!("SESSION_STEER_OUTCOME_UNCERTAIN:{id}:{error}"))
            }
        }
    }
}

fn finish_create(ledger: &LocalRunLedger, id: &str, payload: &Value) -> Result<Value, String> {
    let workspace = payload
        .get("workspace_ref")
        .and_then(Value::as_str)
        .ok_or("SESSION_REQUEST_INVALID")?;
    let native = payload
        .get("provider_session_id")
        .and_then(Value::as_str)
        .ok_or("SESSION_REQUEST_INVALID")?;
    let project = payload
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    if !std::path::Path::new(workspace).is_dir() {
        return Err("SESSION_WORKSPACE_INVALID".into());
    }
    let registry = crate::workspace_registry::Registry::load().map_err(|e| e.to_string())?;
    let normalized = crate::workspace_registry::normalize_path(workspace)?;
    let owner = crate::workspace_registry::resolve_path(&registry, &normalized)?;
    if owner.as_ref().map(|hit| hit.project.id.as_str()) != project.as_deref() {
        return Err("SESSION_PROJECT_WORKSPACE_MISMATCH".into());
    }
    let provider = payload
        .get("runtime_provider")
        .and_then(Value::as_str)
        .unwrap_or(crate::runtime::PROVIDER_BUILTIN);
    let executor: Option<crate::store::local_runs::session_executor::SessionExecutorBinding> =
        payload
            .get("executor_binding")
            .map(|value| {
                serde_json::from_value(value.clone())
                    .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")
            })
            .transpose()?;
    if let Some(instance) = payload.get("runtime_instance_id").and_then(Value::as_str) {
        super::provider::validate_instance(provider, Some(instance))?;
        if executor
            .as_ref()
            .map(|binding| binding.instance.instance_id.as_str())
            != Some(instance)
        {
            return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
        }
    }
    let reference = super::register_managed_session_with_executor(
        ledger,
        provider,
        workspace,
        project,
        native,
        payload.get("execution_access").and_then(Value::as_str),
        executor.as_ref(),
    )?;
    let response = json!({"session":reference,"request_id":id});
    ledger
        .update_session_request(id, "external_created", "accepted", &response)
        .map_err(|e| e.to_string())?;
    Ok(response)
}

pub(super) fn create(
    ledger: &LocalRunLedger,
    workspace: &str,
    project: Option<String>,
    supplied: Option<&str>,
    provider: &str,
    execution_access: Option<&str>,
) -> Result<Value, String> {
    create_for_instance(
        ledger,
        workspace,
        project,
        supplied,
        provider,
        execution_access,
        None,
    )
}

pub(super) fn create_for_instance(
    ledger: &LocalRunLedger,
    workspace: &str,
    project: Option<String>,
    supplied: Option<&str>,
    provider: &str,
    execution_access: Option<&str>,
    instance: Option<&str>,
) -> Result<Value, String> {
    super::provider::validate_instance(provider, instance)?;
    let id = request_id(supplied)?;
    let mut intent = json!({"workspace_ref":workspace,"project_id":project});
    if provider != crate::runtime::PROVIDER_BUILTIN {
        intent["runtime_provider"] = json!(provider);
    }
    // Omission deliberately leaves the pre-upgrade fingerprint unchanged.
    if let Some(instance) = instance {
        intent["runtime_instance_id"] = json!(instance);
    }
    // Validate before reserving an intent or invoking a native create.
    if let Some(access) = super::provider::creation_access(provider, execution_access)? {
        intent["execution_access"] = json!(access);
    }
    let hash = fingerprint(&json!({"operation":"create","intent":intent}))?;
    let (new, record) = ledger
        .reserve_session_request(&id, "create", &hash, &intent)
        .map_err(|e| e.to_string())?;
    if !new {
        if record.state == "external_created" {
            return finish_create(ledger, &id, &record.payload);
        }
        return prior(&record);
    }
    let prepared = match super::provider::prepare_instance(provider, workspace, instance) {
        Ok(value) => value,
        Err(error) => {
            ledger
                .update_session_request(&id, "prepared", "rejected", &intent)
                .map_err(|e| e.to_string())?;
            return Err(error);
        }
    };
    match super::provider::create(prepared, execution_access) {
        Ok(created) => {
            let mut payload = intent;
            payload["provider_session_id"] = json!(created.native_id);
            if let Some(executor) = created.executor {
                payload["executor_binding"] = json!(executor);
            }
            ledger
                .update_session_request(&id, "prepared", "external_created", &payload)
                .map_err(|e| e.to_string())?;
            finish_create(ledger, &id, &payload)
        }
        Err(error) => {
            let rejected = error == "CODEX_RPC_REJECTED";
            ledger
                .update_session_request(
                    &id,
                    "prepared",
                    if rejected {
                        "rejected"
                    } else {
                        "indeterminate"
                    },
                    &intent,
                )
                .map_err(|e| e.to_string())?;
            if rejected {
                Err(error)
            } else {
                Err(format!("SESSION_CREATE_OUTCOME_UNCERTAIN:{id}:{error}"))
            }
        }
    }
}

pub(super) fn reconcile(ledger: &LocalRunLedger, id: &str) -> Result<Value, String> {
    let record = ledger
        .session_request(id)
        .map_err(|e| e.to_string())?
        .ok_or("SESSION_REQUEST_NOT_FOUND")?;
    if record.operation
        == crate::store::local_runs::channel_session_profiles::PERSONAL_CHAT_CREATE_OPERATION
    {
        return Err("SESSION_REQUEST_NOT_FOUND".into());
    }
    if record.state == "accepted" {
        return Ok(record.payload);
    }
    if record.operation == "create" && record.state == "external_created" {
        return finish_create(ledger, id, &record.payload);
    }
    if !matches!(record.operation.as_str(), "send" | "steer")
        || !matches!(record.state.as_str(), "prepared" | "indeterminate")
    {
        return Ok(json!({"request":record}));
    }
    let session_id = record
        .payload
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or("SESSION_REQUEST_INVALID")?;
    let provider_id = record
        .payload
        .get("provider_request_id")
        .and_then(Value::as_str)
        .ok_or("SESSION_REQUEST_INVALID")?;
    let reference = ledger
        .get_session_binding(session_id)
        .map_err(|e| e.to_string())?
        .ok_or("SESSION_NOT_FOUND")?;
    let expected_turn = if record.operation == "steer" {
        Some(
            record.payload["expected_turn_id"]
                .as_str()
                .ok_or("SESSION_REQUEST_INVALID")?,
        )
    } else {
        None
    };
    if reference.runtime_provider == crate::runtime::PROVIDER_BUILTIN {
        return Err("SESSION_RUNTIME_RETIRED".into());
    }
    if expected_turn.is_some() && reference.runtime_provider != crate::runtime::PROVIDER_CODEX {
        return Err("SESSION_STEER_UNAVAILABLE".into());
    }
    let mut response = receipt(&reference, id);
    if response["provider_request_id"].as_str() != Some(provider_id) {
        return Err("SESSION_REQUEST_INVALID".into());
    }
    let mut observation = find_observation(ledger, session_id, provider_id, expected_turn)?;
    if observation.is_none() {
        super::provider::reconcile(ledger, &reference)?;
        observation = find_observation(ledger, session_id, provider_id, expected_turn)?;
    }
    if let Some(observation) = observation {
        if record.operation == "steer" {
            response["operation"] = json!("steer");
        }
        if let Some(turn) = observation.event.turn_id {
            response["turn_id"] = json!(turn);
            response["acknowledgement"]["result"]["value"]["turn_id"] = response["turn_id"].clone();
        }
        ledger
            .update_session_request(id, &record.state, "accepted", &response)
            .map_err(|e| e.to_string())?;
        Ok(response)
    } else {
        Ok(json!({"request":record,"delivery":"indeterminate"}))
    }
}

fn find_observation(
    ledger: &LocalRunLedger,
    session_id: &str,
    provider_id: &str,
    expected_turn: Option<&str>,
) -> Result<Option<super::runtime::events::SessionEventRecord>, String> {
    let mut after = 0;
    let mut local_dispatch: Option<super::runtime::events::SessionEventRecord> = None;
    for _ in 0..50 {
        let (events, more) = ledger
            .list_session_events(session_id, after, 200)
            .map_err(|e| e.to_string())?;
        after = events.last().map(|e| e.sequence).unwrap_or(after);
        for row in events {
            let event = &row.event;
            if event.payload["request_id"].as_str() != Some(provider_id)
                || expected_turn.is_some_and(|turn| event.turn_id.as_deref() != Some(turn))
            {
                continue;
            }
            if event.event_type == "message.user" {
                if event.payload["delivery_evidence"] == "local_dispatch" {
                    match event.runtime_provider.as_str() {
                        super::runtime::deepseek_harness::PROVIDER if event.turn_id.is_some() => {
                            local_dispatch = Some(row);
                            continue;
                        }
                        crate::runtime::PROVIDER_CODEX if event.turn_id.is_some() => {
                            return Ok(Some(row));
                        }
                        _ => continue,
                    }
                }
                return Ok(Some(row));
            }
            if let Some(local) = local_dispatch.as_ref() {
                // The pre-send user event is only intent. Accept recovery when
                // this exact native turn later proves a successful prompt reply.
                if event.event_type == "turn.completed"
                    && event.payload["origin"] == "native_prompt_response"
                    && event.payload["outcome"] == "succeeded"
                    && event.runtime_provider == local.event.runtime_provider
                    && event.provider_session_id == local.event.provider_session_id
                    && event.turn_id == local.event.turn_id
                {
                    return Ok(local_dispatch);
                }
            }
        }
        if !more {
            break;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::session_service::runtime::events::SessionRuntimeEvent;

    fn observation(
        reference: &SessionRuntimeReference,
        id: usize,
        kind: &str,
        turn: &str,
        payload: Value,
    ) -> SessionRuntimeEvent {
        SessionRuntimeEvent {
            runtime_provider: reference.runtime_provider.clone(),
            provider_session_id: reference.provider_session_id.clone(),
            provider_event_id: format!("recovery-{id}"),
            provider_sequence: Some(id as i64),
            turn_id: Some(turn.into()),
            event_type: kind.into(),
            occurred_at_ms: Some(id as i64),
            payload,
        }
    }

    fn test_steer_ledger(label: &str) -> LocalRunLedger {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "himind-steer-{label}-{}-{stamp}",
            std::process::id()
        ));
        LocalRunLedger::new(root.join("local-runs.sqlite3"))
    }

    #[test]
    fn deepseek_recovery_requires_exact_native_success_after_local_dispatch() {
        let ledger = test_steer_ledger("deepseek-local-intent");
        let reference = SessionRuntimeReference::new_managed(
            super::super::runtime::deepseek_harness::PROVIDER,
            "deepseek-fixture",
            None,
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let request = "himind-frozen-provider-request";
        for (seq, kind, turn, payload) in [
            (
                1,
                "message.user",
                "turn-a",
                json!({
                    "request_id":request,"delivery_evidence":"local_dispatch","content":"hello"
                }),
            ),
            (
                2,
                "turn.failed",
                "turn-a",
                json!({
                    "request_id":request,"origin":"host_observation","outcome":"unknown"
                }),
            ),
            (
                3,
                "turn.completed",
                "turn-b",
                json!({
                    "request_id":request,"origin":"native_prompt_response","outcome":"succeeded"
                }),
            ),
        ] {
            ledger
                .append_session_event(&observation(&reference, seq, kind, turn, payload))
                .unwrap();
        }
        assert!(
            find_observation(&ledger, &reference.session_id, request, None)
                .unwrap()
                .is_none()
        );
        ledger
            .append_session_event(&observation(
                &reference, 4, "turn.completed", "turn-a",
                json!({"request_id":request,"origin":"native_prompt_response","outcome":"succeeded"}),
            ))
            .unwrap();
        let record = find_observation(&ledger, &reference.session_id, request, None)
            .unwrap()
            .unwrap();
        assert_eq!(record.event.turn_id.as_deref(), Some("turn-a"));
    }

    #[test]
    fn opencode_policy_admission_errors_record_known_rejection() {
        let ledger = test_steer_ledger("opencode-policy-admission");
        let reference = SessionRuntimeReference::new_managed(
            "acp.opencode",
            "opencode-native-session",
            None,
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        for (id, error) in [
            (
                "request-opencode-binding",
                "OPENCODE_SESSION_BINDING_UNCONFIRMED",
            ),
            (
                "request-opencode-policy",
                "OPENCODE_SESSION_POLICY_UNAVAILABLE",
            ),
            (
                "request-opencode-timeout",
                "OPENCODE_SESSION_POLICY_TIMED_OUT",
            ),
        ] {
            assert_eq!(
                reserve_and_send(&ledger, &reference, "hello", Some(id), None, None, |_| {
                    Err(error.into())
                })
                .unwrap_err(),
                error
            );
            assert_eq!(get(&ledger, id).unwrap()["request"]["state"], "rejected");
            assert_eq!(
                reserve_and_send(&ledger, &reference, "hello", Some(id), None, None, |_| {
                    panic!("rejected request was offered again")
                })
                .unwrap_err(),
                "SESSION_REQUEST_REJECTED"
            );
        }
    }

    #[test]
    fn steer_records_stale_turn_rejection_and_protects_request_identity() {
        let ledger = test_steer_ledger("stale");
        let reference =
            SessionRuntimeReference::new_managed("personal.codex", "steer-native", None, None)
                .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        ledger
            .append_session_event(&observation(
                &reference,
                0,
                "turn.started",
                "current",
                json!({}),
            ))
            .unwrap();
        let id = "request-steer-stale-01";
        assert_eq!(
            steer(&ledger, &reference, "additional notes", id, "older").unwrap_err(),
            "SESSION_TURN_CHANGED"
        );
        assert_eq!(
            steer(&ledger, &reference, "additional notes", id, "older").unwrap_err(),
            "SESSION_REQUEST_REJECTED"
        );
        assert_eq!(
            steer(&ledger, &reference, "additional notes", id, "current").unwrap_err(),
            "SESSION_REQUEST_ID_CONFLICT"
        );
        assert_eq!(
            send(
                &ledger,
                &reference,
                "additional notes",
                Some(id),
                None,
                None
            )
            .unwrap_err(),
            "SESSION_REQUEST_ID_CONFLICT"
        );
        let result = get(&ledger, id).unwrap();
        assert_eq!(result["request"]["operation"], "steer");
        assert_eq!(result["request"]["state"], "rejected");
        assert!(result["request"]["payload"].get("content").is_none());
    }

    #[test]
    fn steer_uncertainty_reopens_without_resend_and_requires_same_turn_observation() {
        let ledger = test_steer_ledger("uncertain");
        let file = ledger.path().to_path_buf();
        let reference =
            SessionRuntimeReference::new_managed("personal.codex", "steer-recovery", None, None)
                .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let id = "request-steer-uncertain";
        let content = "additional notes";
        let turn = "original-turn";
        let response = receipt(&reference, id);
        let provider_id = response["provider_request_id"].as_str().unwrap();
        let intent = json!({"session_id":reference.session_id,"provider_request_id":provider_id,
            "expected_turn_id":turn});
        let hash = fingerprint(&json!({"operation":"steer","session":reference,
            "content":content,"expected_turn_id":turn}))
        .unwrap();
        ledger
            .reserve_session_request(id, "steer", &hash, &intent)
            .unwrap();
        ledger
            .update_session_request(id, "prepared", "indeterminate", &intent)
            .unwrap();
        let ledger = LocalRunLedger::new(file);
        assert_eq!(
            steer(&ledger, &reference, content, id, turn).unwrap_err(),
            format!("SESSION_REQUEST_INDETERMINATE:{id}")
        );
        ledger
            .append_session_event(&observation(
                &reference,
                0,
                "message.user",
                "other-turn",
                json!({"content":content,"request_id":provider_id}),
            ))
            .unwrap();
        assert!(
            find_observation(&ledger, &reference.session_id, provider_id, Some(turn))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            get(&ledger, id).unwrap()["request"]["state"],
            "indeterminate"
        );
        ledger
            .append_session_event(&observation(
                &reference,
                1,
                "message.user",
                turn,
                json!({"content":content,"request_id":provider_id}),
            ))
            .unwrap();
        let reconciled = reconcile(&ledger, id).unwrap();
        assert_eq!(reconciled["operation"], "steer");
        assert_eq!(reconciled["turn_id"], turn);
        assert_eq!(reconciled["provider_request_id"], provider_id);
        assert_eq!(
            steer(&ledger, &reference, content, id, turn).unwrap(),
            reconciled
        );
    }

    fn fixture() -> (
        LocalRunLedger,
        SessionRuntimeReference,
        SessionRequestRecord,
    ) {
        let root = std::env::temp_dir().join(format!(
            "himind-message-recovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        let reference =
            SessionRuntimeReference::new_managed("personal.codex", "recovery-native", None, None)
                .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let id = "request-recovery-01";
        let mut response = receipt(&reference, id);
        response["turn_id"] = json!("failed-turn");
        ledger
            .reserve_session_request(
                id,
                "send",
                &"0".repeat(64),
                &json!({"session_id":reference.session_id}),
            )
            .unwrap();
        ledger
            .update_session_request(id, "prepared", "accepted", &response)
            .unwrap();
        for (index, kind, payload) in [
            (0, "turn.started", json!({})),
            (
                1,
                "message.user",
                json!({"content":"修复真实需求", "request_id":response["provider_request_id"]}),
            ),
        ] {
            ledger
                .append_session_event(&observation(
                    &reference,
                    index,
                    kind,
                    "failed-turn",
                    payload,
                ))
                .unwrap()
                .unwrap();
        }
        for index in 2..262 {
            ledger
                .append_session_event(&observation(
                    &reference,
                    index,
                    "tool.completed",
                    "failed-turn",
                    json!({"outcome":"succeeded"}),
                ))
                .unwrap()
                .unwrap();
        }
        ledger
            .append_session_event(&observation(
                &reference,
                262,
                "turn.failed",
                "failed-turn",
                json!({"outcome":"failed"}),
            ))
            .unwrap()
            .unwrap();
        let record = ledger.session_request(id).unwrap().unwrap();
        (ledger, reference, record)
    }

    #[test]
    fn long_failed_request_recovers_existing_message_after_reopen_without_mutation() {
        let (ledger, reference, record) = fixture();
        let before = ledger
            .session_event_window(&reference.session_id, 0, "latest", 200)
            .unwrap();
        assert_eq!(before["events"].as_array().unwrap().len(), 200);
        assert!(!before["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["event"]["event_type"] == "message.user"));
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        let result = get(&reopened, &record.request_id).unwrap();
        assert_eq!(
            result["recovery_message"]["session_id"],
            reference.session_id
        );
        assert_eq!(result["recovery_message"]["sequence"], 2);
        assert_eq!(
            result["recovery_message"]["event"]["payload"]["content"],
            "修复真实需求"
        );
        assert_eq!(result["request"], serde_json::to_value(&record).unwrap());
        assert!(result["request"]["payload"].get("content").is_none());
        assert_eq!(
            reopened
                .session_event_window(&reference.session_id, 0, "latest", 200)
                .unwrap(),
            before
        );
        assert_eq!(
            reopened.session_request(&record.request_id).unwrap(),
            Some(record)
        );
    }

    #[test]
    fn recovery_rejects_unaccepted_operations_and_every_receipt_binding_mismatch() {
        let (ledger, _, record) = fixture();
        assert!(recovery_message(&ledger, &record).unwrap().is_some());
        for (field, value) in [
            ("operation", "create"),
            ("state", "indeterminate"),
            ("state", "prepared"),
            ("state", "rejected"),
        ] {
            let mut changed = record.clone();
            if field == "operation" {
                changed.operation = value.into();
            } else {
                changed.state = value.into();
            }
            assert!(
                recovery_message(&ledger, &changed).unwrap().is_none(),
                "{field}={value}"
            );
        }
        for (field, value) in [
            ("request_id", "request-other-01"),
            ("provider_request_id", "provider-other"),
            ("turn_id", "other-turn"),
        ] {
            let mut changed = record.clone();
            changed.payload[field] = json!(value);
            assert!(
                recovery_message(&ledger, &changed).unwrap().is_none(),
                "{field}"
            );
        }
        for (field, value) in [
            ("session_id", "managed:other"),
            ("runtime_provider", "personal.claude"),
            ("provider_session_id", "other-native"),
        ] {
            let mut changed = record.clone();
            changed.payload["session"][field] = json!(value);
            assert!(
                recovery_message(&ledger, &changed).unwrap().is_none(),
                "session.{field}"
            );
        }
    }

    #[test]
    fn recovery_rejects_unknown_outcome_new_turn_and_ambiguous_user_events() {
        let (ledger, reference, record) = fixture();
        ledger
            .append_session_event(&observation(
                &reference,
                263,
                "turn.failed",
                "failed-turn",
                json!({"outcome":"unknown"}),
            ))
            .unwrap();
        assert!(get(&ledger, &record.request_id).unwrap()["recovery_message"].is_null());
        ledger
            .append_session_event(&observation(
                &reference,
                264,
                "turn.failed",
                "failed-turn",
                json!({"outcome":"authentication_required"}),
            ))
            .unwrap();
        assert!(recovery_message(&ledger, &record).unwrap().is_some());
        ledger
            .append_session_event(&observation(
                &reference,
                265,
                "turn.started",
                "new-turn",
                json!({}),
            ))
            .unwrap();
        assert!(recovery_message(&ledger, &record).unwrap().is_none());
        ledger
            .append_session_event(&observation(
                &reference,
                266,
                "turn.failed",
                "failed-turn",
                json!({"outcome":"failed"}),
            ))
            .unwrap();
        assert!(recovery_message(&ledger, &record).unwrap().is_none());
        let (ledger, reference, record) = fixture();
        ledger
            .append_session_event(&observation(
                &reference,
                267,
                "message.user",
                "failed-turn",
                json!({"content":"ambiguous", "request_id":record.payload["provider_request_id"]}),
            ))
            .unwrap();
        ledger
            .append_session_event(&observation(
                &reference,
                268,
                "turn.failed",
                "failed-turn",
                json!({"outcome":"failed"}),
            ))
            .unwrap();
        assert!(recovery_message(&ledger, &record).unwrap().is_none());
    }
}

#[cfg(test)]
mod native_access_tests {
    use super::*;

    #[test]
    fn recovered_host_executor_binding_is_immutable_and_external_input_cannot_supply_it() {
        let _lock = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("executor-create-receipt-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let registry = root.join("registry.json");
        std::fs::write(
            &registry,
            serde_json::to_vec(&crate::workspace_registry::Registry::default()).unwrap(),
        )
        .unwrap();
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(value) = &self.0 {
                    std::env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", value);
                } else {
                    std::env::remove_var("HIMIND_WORKSPACE_REGISTRY_FILE");
                }
            }
        }
        let _restore = Restore(std::env::var_os("HIMIND_WORKSPACE_REGISTRY_FILE"));
        std::env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", &registry);
        let workspace = crate::workspace_registry::normalize_path(&root.to_string_lossy()).unwrap();
        let executor = json!({"schema_version":"session_executor.v1","instance":{"provider_id":"acp.opencode","instance_id":"acp.opencode","execution_type":"acp","configuration_source":"synthetic-host-observation","configuration_sha256":"a".repeat(64),"executable":root.join("absent-after-create.exe"),"executable_sha256":"b".repeat(64),"executable_hash_scope":"launcher_file_only"},"version":{"configured":"user-configured","reported_name":"OpenCode","reported_version":"observed-v1","source":"acp_initialize"},"observed_at":"2026-11-25T12:00:00Z"});
        let rejected = crate::session_service::invoke("managed_create",&json!({"workspace_root":workspace,"runtime_provider":"acp.opencode","execution_access":"read_only","request_id":"external-cannot-bind","executor_binding":executor})).unwrap_err().to_string();
        assert!(rejected.contains("unknown field") && rejected.contains("executor_binding"));
        let ledger = LocalRunLedger::new(root.join("ledger.sqlite3"));
        assert!(ledger
            .session_request("external-cannot-bind")
            .unwrap()
            .is_none());
        let id = "host-created-receipt";
        let intent = json!({"workspace_ref":workspace,"project_id":null,"runtime_provider":"acp.opencode","execution_access":"read_only"});
        let hash = fingerprint(&json!({"operation":"create","intent":intent})).unwrap();
        ledger
            .reserve_session_request(id, "create", &hash, &intent)
            .unwrap();
        let mut payload = intent;
        payload["provider_session_id"] = json!("native-observed");
        payload["executor_binding"] = executor.clone();
        ledger
            .update_session_request(id, "prepared", "external_created", &payload)
            .unwrap();
        let recovered = reconcile(&LocalRunLedger::new(ledger.path()), id).unwrap();
        let managed = recovered["session"]["session_id"].as_str().unwrap();
        let stored = ledger.session_executor_binding(managed).unwrap().unwrap();
        assert_eq!(serde_json::to_value(&stored).unwrap(), executor);
        assert_eq!(
            create(
                &ledger,
                &workspace,
                None,
                Some(id),
                "acp.opencode",
                Some("read_only")
            )
            .unwrap(),
            recovered
        );
        assert_eq!(ledger.list_session_bindings(10, 0).unwrap().1, 1);
        assert_eq!(
            ledger.session_execution_access(managed).unwrap().as_deref(),
            Some("read_only")
        );
        let bad = "bad-host-created-receipt";
        let mut corrupted = payload;
        corrupted["provider_session_id"] = json!("native-corrupted");
        corrupted["executor_binding"]["unexpected"] = json!(true);
        ledger
            .reserve_session_request(bad, "create", &fingerprint(&json!({})).unwrap(), &json!({}))
            .unwrap();
        ledger
            .update_session_request(bad, "prepared", "external_created", &corrupted)
            .unwrap();
        assert_eq!(
            reconcile(&ledger, bad).unwrap_err(),
            "SESSION_EXECUTOR_BINDING_INVALID"
        );
        assert_eq!(
            ledger.session_request(bad).unwrap().unwrap().state,
            "external_created"
        );
        assert_eq!(ledger.list_session_bindings(10, 0).unwrap().1, 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovered_native_create_keeps_original_permission_and_request_identity() {
        let _lock = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("native-session-receipt-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let registry = root.join("registry.json");
        std::fs::write(
            &registry,
            serde_json::to_vec(&crate::workspace_registry::Registry::default()).unwrap(),
        )
        .unwrap();
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(value) = &self.0 {
                    std::env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", value);
                } else {
                    std::env::remove_var("HIMIND_WORKSPACE_REGISTRY_FILE");
                }
            }
        }
        let _restore = Restore(std::env::var_os("HIMIND_WORKSPACE_REGISTRY_FILE"));
        std::env::set_var("HIMIND_WORKSPACE_REGISTRY_FILE", &registry);
        let workspace = crate::workspace_registry::normalize_path(&root.to_string_lossy()).unwrap();
        let ledger = LocalRunLedger::new(root.join("local-runs.sqlite3"));
        for provider in [
            crate::runtime::PROVIDER_CODEX,
            super::super::runtime::deepseek_harness::PROVIDER,
            crate::runtime::acp::managed::OPENCODE_PROVIDER,
        ] {
            let modes = if provider == super::super::runtime::deepseek_harness::PROVIDER {
                vec![
                    None,
                    Some("read_only"),
                    Some("workspace_write"),
                    Some("full_access"),
                ]
            } else if provider == crate::runtime::acp::managed::OPENCODE_PROVIDER {
                vec![None, Some("read_only"), Some("full_access")]
            } else {
                vec![
                    Some("read_only"),
                    Some("workspace_write"),
                    Some("full_access"),
                ]
            };
            for access in modes {
                let name = access.unwrap_or("legacy-default");
                let id = format!("{provider}-create-native-{name}");
                let mut intent = json!({"workspace_ref":workspace,"project_id":null,
                "runtime_provider":provider});
                if let Some(access) = access {
                    intent["execution_access"] = json!(access);
                }
                let hash = fingerprint(&json!({"operation":"create","intent":intent})).unwrap();
                assert!(
                    ledger
                        .reserve_session_request(&id, "create", &hash, &intent)
                        .unwrap()
                        .0
                );
                let mut external = intent;
                external["provider_session_id"] = json!(format!("{provider}-native-{name}"));
                ledger
                    .update_session_request(&id, "prepared", "external_created", &external)
                    .unwrap();
                let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
                let recovered = reconcile(&reopened, &id).unwrap();
                let managed = recovered["session"]["session_id"].as_str().unwrap();
                assert_eq!(
                    reopened
                        .session_execution_access(managed)
                        .unwrap()
                        .as_deref(),
                    access
                );
                assert_eq!(
                    create(
                        &reopened,
                        &workspace,
                        None,
                        Some(&id),
                        provider,
                        super::super::provider::creation_access(provider, access)
                            .unwrap()
                            .as_deref()
                    )
                    .unwrap(),
                    recovered
                );
                let changed = if access == Some("full_access") {
                    "read_only"
                } else {
                    "full_access"
                };
                assert!(create(
                    &reopened,
                    &workspace,
                    None,
                    Some(&id),
                    provider,
                    Some(changed)
                )
                .is_err());
                assert_eq!(
                    reopened
                        .session_execution_access(managed)
                        .unwrap()
                        .as_deref(),
                    access
                );
            }
        }
        assert_eq!(ledger.list_session_bindings(10, 0).unwrap().1, 10);
    }
}
