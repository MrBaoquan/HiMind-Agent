//! Durable intents and receipts. Uncertain delivery is reconciled, never resent.
use super::runtime::control::SessionRuntimeReference;
use crate::store::local_runs::{
    managed_session_inbox::QUEUED_EXECUTION, LocalRunLedger, SessionRequestRecord,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const INBOX_STEER_PREFIX: &str = "inbox-steer:";

fn fingerprint(value: &Value) -> Result<String, String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).map_err(|_| "SESSION_REQUEST_INVALID")?)
    ))
}

pub(super) fn validate_request_id(id: &str) -> Result<(), String> {
    request_id(Some(id)).map(|_| ())
}

pub(super) fn request_id(supplied: Option<&str>) -> Result<String, String> {
    if let Some(id) = supplied {
        if !(8..=128).contains(&id.len())
            || id.starts_with(INBOX_STEER_PREFIX)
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

fn inherit_admission_identity(response: &mut Value, payload: &Value) {
    if let Some(origin) = payload.get("admission_session_id") {
        response["admission_session_id"] = origin.clone();
        response["provider_request_id"] = payload["provider_request_id"].clone();
    }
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
    let mut result = json!({"state":match record.state.as_str() {
        "indeterminate" | "prepared" => "delivery_unknown",
        "accepted" => "checking",
        state => state,
    },"request_id":id});
    if record.state == "promoted" {
        result["steer_request_id"] = record.payload["steer_request_id"].clone();
    }
    let mut admission = Value::Null;
    let session_id = record.payload["session_id"]
        .as_str()
        .or_else(|| record.payload["session"]["session_id"].as_str());
    if let Some(session_id) = session_id {
        if let Some(reference) = ledger
            .get_public_session_binding(session_id)
            .map_err(|error| error.to_string())?
        {
            if let Some(item) = ledger
                .managed_session_inbox_request(session_id, id)
                .map_err(|error| error.to_string())?
            {
                admission = admission_receipt(&reference, id, &item, false);
                inherit_admission_identity(&mut admission, &record.payload);
            }
            let inbox = ledger
                .managed_session_inbox_snapshot(session_id)
                .map_err(|error| error.to_string())?;
            result["paused_reason"] = inbox["paused_reason"].clone();
            if record.state == "accepted" {
                let observed = ledger
                    .session_request_observation(
                        &reference,
                        record.payload["provider_request_id"]
                            .as_str()
                            .unwrap_or_default(),
                        record.payload["turn_id"].as_str(),
                    )
                    .map_err(|error| error.to_string())?;
                if let Some(turn) = record.payload["turn_id"].as_str().or_else(|| {
                    observed
                        .as_ref()
                        .and_then(|row| row.event.turn_id.as_deref())
                }) {
                    let mut projected = ledger
                        .session_turn_result(&reference, turn)
                        .map_err(|error| error.to_string())?;
                    projected["request_id"] = json!(id);
                    projected["paused_reason"] = inbox["paused_reason"].clone();
                    let preview = super::provider::preview(&reference);
                    if projected["state"] == "running" && preview["turn_id"] == turn {
                        projected["preview"] = preview;
                    }
                    result = projected;
                }
            }
        }
    }
    Ok(
        json!({"request":record,"admission":admission,"recovery_message":recovery_message,"result":result}),
    )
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

/// Durable queue-aware input. Unlike `send`, the receipt means the Host has
/// accepted the item into its inbox; provider acceptance is a later transition.
pub(super) fn enqueue(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    content: &str,
    supplied: Option<&str>,
    model_id: Option<&str>,
    context: &Value,
) -> Result<Value, String> {
    if !super::provider::supports_queue(&reference.runtime_provider) {
        return Err("SESSION_MESSAGE_QUEUE_UNSUPPORTED".into());
    }
    let id = request_id(supplied)?;
    validate_model(reference, model_id)?;
    let operation = crate::store::local_runs::managed_session_inbox::inbox_operation(context);
    let mut identity = json!({"operation":operation,"session":reference,"content":content});
    if let Some(model_id) = model_id {
        identity["model_id"] = json!(model_id);
    }
    let mut user_context = context.clone();
    if let Some(fields) = user_context.as_object_mut() {
        fields.remove("service_route");
        if !fields.is_empty() {
            identity["context"] = user_context;
        }
    }
    let hash = fingerprint(&identity)?;
    let mut context = context.clone();
    if operation == "send"
        && reference.runtime_provider == crate::runtime::PROVIDER_CODEX
        && !context["plugin_id"].is_string()
        && ledger
            .session_request(&id)
            .map_err(|error| error.to_string())?
            .is_none()
    {
        if context.get("service_route").is_some() {
            if context.get(QUEUED_EXECUTION).is_some() {
                return Err("CODEX_REASONING_ROUTE_CHANGED".into());
            }
        } else if context.get(QUEUED_EXECUTION).is_none() {
            if let Some(model) = reference.workspace_ref.as_deref().and_then(|workspace| {
                super::runtime::codex::observed_queue_model(workspace, &reference.session_id)
            }) {
                if model_id.is_none_or(|selected| selected == model.model) {
                    context[QUEUED_EXECUTION]["native_model"] = json!(model);
                }
            }
        }
    }
    let context = &context;
    let grants = crate::store::local_runs::managed_session_inbox::durable_image_grants(context)?;
    let (created, item) = if !grants.is_empty() {
        let attachment_session = ledger
            .session_segment_root(&reference.session_id)
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| reference.session_id.clone());
        let result = ledger.enqueue_managed_session_with_image(
            &reference.session_id,
            &id,
            &hash,
            content,
            model_id,
            context,
            |transaction| {
                let images = grants
                    .iter()
                    .map(|grant| -> Result<String, Box<dyn std::error::Error>> {
                        use super::runtime::codex_images;
                        use crate::store::local_runs::session_image_drafts;
                        if let Some(encrypted) =
                            session_image_drafts::lookup(transaction, &attachment_session, grant)?
                        {
                            return Ok(codex_images::read_draft(&encrypted)?.data);
                        }
                        Ok(codex_images::snapshot_for_queue(
                            &attachment_session,
                            grant,
                        )?)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                super::runtime::codex_images::turn_input(content, &images)?;
                let bundle = super::runtime::codex_images::pack(&images)?;
                Ok(Some(
                    crate::store::credentials::protect_secret_for_current_user(&bundle)
                        .map_err(|_| "CODEX_IMAGE_INVALID")?,
                ))
            },
        );
        if result.as_ref().is_ok_and(|(created, _)| *created) {
            for grant in grants {
                let _ = super::runtime::codex_images::revoke(&attachment_session, grant);
            }
        }
        result
    } else {
        ledger.enqueue_managed_session_message(
            &reference.session_id,
            &id,
            &hash,
            content,
            model_id,
            context,
        )
    }
    .map_err(|error| error.to_string())?;
    Ok(admission_receipt(reference, &id, &item, created))
}

pub(super) fn admission_receipt(
    reference: &SessionRuntimeReference,
    id: &str,
    item: &crate::store::local_runs::managed_session_inbox::ManagedSessionInboxItem,
    created: bool,
) -> Value {
    let provider_request_id = receipt(reference, id)["provider_request_id"].clone();
    json!({
        "session":reference,
        "request_id":id,
        "provider_request_id":provider_request_id,
        "delivery_state":"queued",
        "inbox_item":super::inbox_item_view(item),
        "created":created
    })
}

pub(super) fn send_without_workspace(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    content: &str,
    request_id: &str,
    skills: &[super::conversation_skills::SkillReference],
    send: impl FnOnce(&str) -> Result<Value, String>,
) -> Result<Value, String> {
    reserve_and_send(
        ledger,
        reference,
        content,
        Some(request_id),
        None,
        None,
        None,
        skills,
        send,
    )
}

pub(super) fn reconcile_workspace_free_send(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    record: &SessionRequestRecord,
) -> Result<Value, String> {
    let mut result = receipt(reference, &record.request_id);
    let provider = result["provider_request_id"]
        .as_str()
        .ok_or("SESSION_REQUEST_INVALID")?;
    if reference.workspace_ref.is_some()
        || record.payload["provider_request_id"].as_str() != Some(provider)
    {
        return Err("SESSION_REQUEST_ID_CONFLICT".into());
    }
    let observation = ledger
        .session_request_observation(reference, provider, None)
        .map_err(|error| error.to_string())?;
    let Some(turn) = observation.and_then(|row| row.event.turn_id) else {
        return Err("SESSION_REQUEST_INDETERMINATE".into());
    };
    result["turn_id"] = json!(turn);
    result["acknowledgement"]["result"]["value"]["turn_id"] = json!(turn);
    ledger
        .update_session_request(&record.request_id, &record.state, "accepted", &result)
        .map_err(|error| error.to_string())?;
    Ok(result)
}

fn validate_model(reference: &SessionRuntimeReference, model: Option<&str>) -> Result<(), String> {
    let Some(model) = model else { return Ok(()) };
    if reference.runtime_provider == crate::runtime::PROVIDER_CODEX {
        return super::runtime::codex_models::valid_identifier(model)
            .then_some(())
            .ok_or_else(|| "CODEX_MODEL_INVALID".into());
    }
    if crate::runtime::acp::managed::Backend::for_provider(&reference.runtime_provider).is_none() {
        return Err("SESSION_MODEL_UNSUPPORTED".into());
    }
    if model.trim().is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
        return Err("SESSION_MODEL_INVALID".into());
    }
    Ok(())
}

fn send_workspace_message(
    reference: &SessionRuntimeReference,
    content: &str,
    provider_id: &str,
    file_grant_id: Option<&str>,
    image_grant_id: Option<&str>,
    stored_image: Option<String>,
    model_id: Option<&str>,
    reasoning_effort: Option<&str>,
    skill_references: Option<&Value>,
    route: Option<&super::service_routes::ServiceRoute>,
) -> Result<Value, String> {
    validate_model(reference, model_id)?;
    if file_grant_id.is_some() && reference.runtime_provider != super::runtime::claude::PROVIDER {
        Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into())
    } else if (image_grant_id.is_some() || stored_image.is_some())
        && (file_grant_id.is_some() || reference.runtime_provider != crate::runtime::PROVIDER_CODEX)
    {
        Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into())
    } else {
        let mut payload = json!({"content":content,"request_id":provider_id});
        if let Some(image) = stored_image {
            payload["image_data"] = json!(image);
        } else if let Some(grant) = image_grant_id {
            payload["image_data"] = json!(super::runtime::codex_images::take(
                &reference.session_id,
                grant
            )?);
        }
        if let Some(grant) = file_grant_id {
            payload["file_grant_id"] = json!(grant);
        }
        if let Some(model_id) = model_id {
            payload["model_id"] = json!(model_id);
        }
        if let Some(effort) = reasoning_effort {
            payload["reasoning_effort"] = json!(effort);
        }
        if let Some(references) = skill_references {
            payload["skill_references"] = references.clone();
        }
        if let Some(route) = route {
            payload["service_route"] = json!(route);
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
    model_id: Option<&str>,
    skills: &[super::conversation_skills::SkillReference],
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
    if let Some(model_id) = model_id {
        identity["model_id"] = json!(model_id);
    }
    if !skills.is_empty() {
        identity["skill_references"] = json!(skills);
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
            if let Some(details) = acknowledgement.pointer("/result/value/skills") {
                response["acknowledgement"]["result"]["value"]["skills"] = details.clone();
            }
            ledger
                .update_session_request(&id, "prepared", "accepted", &response)
                .map_err(|e| e.to_string())?;
            Ok(response)
        }
        Err(error) => {
            let known_rejection = known_send_rejection(&error);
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

fn known_send_rejection(error: &str) -> bool {
    if super::runtime::deepseek_harness::prompt_dispatch_diagnostic(error) == Some(true) {
        return true;
    }
    matches!(
        error,
        "SESSION_RUNTIME_NOT_RUNNING_FOR_WORKSPACE"
            | "SESSION_RUNTIME_RETIRED"
            | "SESSION_RUNTIME_AMBIGUOUS_FOR_WORKSPACE"
            | "SESSION_BUSY"
            | "DEEPSEEK_HARNESS_REQUEST_BUSY"
            | "DEEPSEEK_HARNESS_OWNER_BUSY"
            | "DEEPSEEK_HARNESS_TURN_RECOVERY_REQUIRED"
            | "CODEX_AUTH_REQUIRED"
            | "ANTIGRAVITY_AUTH_REQUIRED"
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
            | "CODEX_IMAGE_INPUT_UNSUPPORTED"
            | "CODEX_SKILL_CATALOG_UNAVAILABLE"
            | "CODEX_SKILL_REFERENCE_INVALID"
            | "CODEX_SKILL_REFERENCE_STALE"
            | super::conversation_skills::STALE
            | super::conversation_skills::INVALID
            | super::conversation_skills::BLOCKED
            | super::conversation_skills::UNSUPPORTED
            | "SESSION_SKILL_GUIDANCE_TOO_LONG"
            | "SESSION_SKILL_REFERENCE_DESKTOP_REQUIRED"
            | "SESSION_FILE_REFERENCE_STALE"
            | "SESSION_FILE_REFERENCE_INVALID"
            | "SESSION_COMPACTION_PREFLIGHT_FAILED"
            | "SESSION_COMMAND_STALE"
            | "SESSION_COMMAND_INVALID"
            | "SESSION_COMMAND_CATALOG_UNAVAILABLE"
            | "SESSION_COMMAND_UNSUPPORTED"
            | "SESSION_MESSAGE_INVALID"
            | "SESSION_SWITCH_HANDOFF_TOO_LONG"
            | "SESSION_SWITCH_HANDOFF_HISTORY_CHANGED"
            | "CODEX_MODEL_INVALID"
            | "SESSION_WORKSPACE_MISMATCH"
            | "SESSION_RUNTIME_PROVIDER_UNSUPPORTED"
            | "SESSION_QUEUED_EXECUTION_CHANGED"
            | "SESSION_MODEL_UNSUPPORTED"
            | "SESSION_MODEL_INVALID"
            | "SESSION_MODEL_UNAVAILABLE"
            | "SESSION_TURN_MODEL_UNCONFIRMED"
            | "SESSION_WORKSPACE_REQUIRED"
            | "SESSION_WORKSPACE_INVALID"
            | "SESSION_DELETED"
            | "SESSION_CONTROLLER_INPUT_INVALID"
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
    )
}

/// Dispatch only the FIFO head when no provider turn is active. The claim is
/// persisted before the provider call, so restart never blindly replays it.
pub(super) fn dispatch_next(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    gateway: &crate::capability::service::CapabilityGateway,
    desktop_attachments: bool,
) -> Result<Option<Value>, String> {
    let turn_state = ledger
        .session_turn_state(&reference.session_id)
        .map_err(|error| error.to_string())?;
    ledger
        .finish_managed_session_turn_from_state(&reference.session_id, &turn_state)
        .map_err(|error| error.to_string())?;
    if turn_state["outcome_detail"] == "unknown" {
        return Err("SESSION_DELIVERY_RECONCILE_REQUIRED".into());
    }
    let root = ledger
        .session_segment_root(&reference.session_id)
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| reference.session_id.clone());
    let route_lock = super::switch_executor::lock(&root).map_err(|error| error.to_string())?;
    if ledger
        .current_session_segment(&root)
        .map_err(|error| error.to_string())?
        .as_deref()
        .unwrap_or(&root)
        != reference.session_id
    {
        return Ok(None);
    }
    let owner = format!("queue-worker-{:032x}", rand::random::<u128>());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or_default();
    let Some(item) = ledger
        .claim_next_managed_session_inbox_item(
            &reference.session_id,
            &owner,
            now,
            120,
            desktop_attachments,
        )
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    if item.context.get("plugin_id").is_some() {
        if let Err(error) = crate::app::plugin_conversation::validate_queued_context(
            gateway,
            reference,
            &item.context,
        ) {
            ledger
                .settle_managed_session_inbox_claim(
                    &reference.session_id,
                    &item.item_id,
                    &owner,
                    "rejected",
                    None,
                    None,
                )
                .map_err(|error| error.to_string())?;
            ledger
                .pause_managed_session_inbox(
                    &reference.session_id,
                    if error == "PLUGIN_CONVERSATION_CONTEXT_STALE" {
                        "context_stale"
                    } else {
                        "permission_revoked"
                    },
                )
                .map_err(|error| error.to_string())?;
            return Err(error);
        }
    }
    let record = ledger
        .session_request(&item.request_id)
        .map_err(|error| error.to_string())?
        .ok_or("SESSION_REQUEST_NOT_FOUND")?;
    let provider_id = record.payload["provider_request_id"]
        .as_str()
        .ok_or("SESSION_REQUEST_INVALID")?;
    let route = super::service_routes::queued_route(&item.context);
    let transition = (|| {
        let matched = ledger
            .verify_queued_execution(&reference.session_id, &item.context)
            .map_err(|_| "SESSION_QUEUED_EXECUTION_CHANGED")?;
        if !matched {
            return Err("SESSION_QUEUED_EXECUTION_CHANGED".into());
        }
        super::service_routes::ensure_segment(
            ledger,
            &root,
            reference,
            &item,
            &owner,
            route.as_ref().map_err(Clone::clone)?.as_ref(),
        )
    })();
    drop(route_lock);
    let (reference, handoff, preflight) = match transition {
        Ok(Some((target, handoff))) => (target, handoff, Ok(())),
        Ok(None) => (reference.clone(), String::new(), Ok(())),
        Err(error) => (reference.clone(), String::new(), Err(error)),
    };
    let reference = &reference;
    let mut snapshot = None;
    let delivery = (|| {
        preflight?;
        let route = route?;
        snapshot = super::turn_snapshots::begin(
            &root,
            &reference.session_id,
            reference.workspace_ref.as_deref(),
            item.context[QUEUED_EXECUTION]["access"].as_str(),
        )?;
        if item.context["native_command"] == "compact" {
            return super::provider::command(
                reference,
                "context.compact",
                &json!({"request_id":item.request_id}),
            );
        }
        if item.context["native_command"] == "acp" {
            return super::provider::command(
                reference,
                "native.command",
                &json!({"request_id":provider_id,"content":item.content,"model_id":item.model_id,
                    "catalog_revision":item.context["catalog_revision"]}),
            );
        }
        let content = if let Some(references) = item.context.get("file_references") {
            let references = serde_json::from_value::<
                Vec<super::local_results::WorkspaceFileReference>,
            >(references.clone())
            .map_err(|_| "SESSION_FILE_REFERENCE_INVALID")?;
            let workspace = reference
                .workspace_ref
                .as_deref()
                .ok_or("SESSION_WORKSPACE_REQUIRED")?;
            super::local_results::verify_file_references(workspace, &references)?;
            super::local_results::file_reference_message(&item.content, &references)?
        } else {
            item.content.clone()
        };
        let content = if let Some(saved) = item.context["switch_handoff"]["text"].as_str() {
            if item.context["switch_handoff"]["history_revision"].as_u64()
                != Some(
                    ledger
                        .history_revision(&root)
                        .map_err(|_| "SESSION_SWITCH_HANDOFF_HISTORY_CHANGED")?,
                )
            {
                return Err("SESSION_SWITCH_HANDOFF_HISTORY_CHANGED".into());
            }
            let message = super::switch_executor::with_handoff(&content, saved);
            if message.chars().count() > 32_000 {
                return Err("SESSION_SWITCH_HANDOFF_TOO_LONG".into());
            }
            message
        } else {
            content
        };
        let stored_image = if item.context["durable_image"] == true {
            let protected = ledger
                .claimed_inbox_image(&reference.session_id, &item.item_id, &owner)
                .map_err(|_| "CODEX_IMAGE_SELECTION_EXPIRED")?
                .ok_or("CODEX_IMAGE_SELECTION_EXPIRED")?;
            Some(
                crate::store::credentials::unprotect_secret_for_current_user(&protected)
                    .map_err(|_| "CODEX_IMAGE_SELECTION_EXPIRED")?,
            )
        } else {
            None
        };
        let captured = &item.context[QUEUED_EXECUTION]["native_model"];
        let captured_model = if route.is_none() {
            captured["model"].as_str()
        } else {
            None
        };
        let model = item.model_id.as_deref().or(captured_model);
        let effort = if model.is_some() && model == captured_model {
            captured["reasoning_effort"].as_str()
        } else {
            None
        };
        send_workspace_message(
            reference,
            &if handoff.is_empty() {
                content
            } else {
                let available = 32_000usize.saturating_sub(content.chars().count() + 55);
                let context = handoff.chars().take(available).collect::<String>();
                if context.is_empty() {
                    content
                } else {
                    format!(
                        "交接记录（供参考，请遵循当前消息）\n\n{context}\n\n当前消息\n\n{content}"
                    )
                }
            },
            provider_id,
            item.context["file_grant_id"].as_str(),
            item.context["image_grant_id"].as_str(),
            stored_image,
            model,
            effort,
            item.context.get("skill_references"),
            route.as_ref(),
        )
    })();
    if let Some(ticket) = snapshot {
        let turn = delivery
            .as_ref()
            .ok()
            .and_then(|ack| ack["result"]["value"]["turn_id"].as_str());
        super::turn_snapshots::bind(ticket, turn);
    }
    match delivery {
        Err(error)
            if error == "SESSION_COMMAND_CATALOG_READING"
                || error == super::turn_snapshots::BUSY =>
        {
            ledger
                .defer_unsubmitted_managed_inbox_claim(&reference.session_id, &item.item_id, &owner)
                .map_err(|error| error.to_string())?;
            Ok(None)
        }
        Ok(acknowledgement) => {
            let mut response = receipt(reference, &item.request_id);
            if reference.session_id != item.session_id {
                response["admission_session_id"] = record
                    .payload
                    .get("admission_session_id")
                    .cloned()
                    .unwrap_or_else(|| json!(item.session_id));
                response["provider_request_id"] = json!(provider_id);
            } else {
                inherit_admission_identity(&mut response, &record.payload);
            }
            response["service_route"] = item.context["service_route"].clone();
            response["queued_execution"] = item.context[QUEUED_EXECUTION].clone();
            if item.context["native_command"] == "compact" {
                response["operation"] = json!("compact");
            } else if item.context["native_command"] == "acp" {
                response["operation"] = json!("acp_command");
            }
            response["delivery_state"] = json!("accepted");
            response["acknowledgement"] = acknowledgement.clone();
            if let Some(skills) = acknowledgement
                .pointer("/result/value/skills")
                .filter(|value| value.is_array())
            {
                response["skills"] = skills.clone();
            }
            let turn = acknowledgement["result"]["value"]["turn_id"].as_str();
            if let Some(turn) = turn {
                response["turn_id"] = json!(turn);
            }
            if !ledger
                .settle_managed_session_inbox_claim(
                    &reference.session_id,
                    &item.item_id,
                    &owner,
                    "accepted",
                    turn,
                    Some(&response),
                )
                .map_err(|error| error.to_string())?
            {
                return Err("SESSION_INBOX_STATE_CHANGED".into());
            }
            super::switch_executor::settle_admitted_switch(ledger, &root, &item.request_id)
                .map_err(|error| error.to_string())?;
            Ok(Some(response))
        }
        Err(error) => {
            let known =
                known_send_rejection(&error) || super::service_routes::known_rejection(&error);
            let outcome = if known {
                "rejected"
            } else {
                "delivery_unknown"
            };
            let diagnostic = super::runtime::deepseek_harness::prompt_dispatch_diagnostic(&error);
            let failure = (known || diagnostic == Some(false)).then(|| {
                if item.context["native_command"] == "acp" {
                    json!({"command_error":error})
                } else {
                    json!({"delivery_error":error})
                }
            });
            ledger
                .settle_managed_session_inbox_claim(
                    &reference.session_id,
                    &item.item_id,
                    &owner,
                    outcome,
                    None,
                    failure.as_ref(),
                )
                .map_err(|settle_error| settle_error.to_string())?;
            if known {
                Err(error)
            } else {
                Err(format!(
                    "SESSION_SEND_OUTCOME_UNCERTAIN:{}:{error}",
                    item.request_id
                ))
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
    dispatch_steer(ledger, reference, content, &id, expected_turn, &intent)
}

pub(super) fn promote_inbox_steer(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    item_id: &str,
    revision: u64,
    expected_turn: &str,
) -> Result<Value, String> {
    let hash = fingerprint(&json!({"operation":"promote_steer","session":reference,
        "item_id":item_id,"revision":revision,"expected_turn_id":expected_turn}))?;
    let id = format!("{INBOX_STEER_PREFIX}{hash}");
    let response = receipt(reference, &id);
    let intent = json!({"session_id":reference.session_id,"provider_request_id":response["provider_request_id"],
        "expected_turn_id":expected_turn,"inbox_item_id":item_id});
    let content = ledger
        .reserve_inbox_steer(
            &reference.session_id,
            item_id,
            revision,
            &id,
            &hash,
            &intent,
        )
        .map_err(|error| error.to_string())?;
    if let Some(content) = content {
        return dispatch_steer(ledger, reference, &content, &id, expected_turn, &intent);
    }
    let record = ledger
        .session_request(&id)
        .map_err(|error| error.to_string())?
        .ok_or("SESSION_REQUEST_NOT_FOUND")?;
    prior(&record)
}

fn update_steer_request(
    ledger: &LocalRunLedger,
    id: &str,
    expected: &str,
    next: &str,
    payload: &Value,
) -> Result<(), String> {
    let result = if id.starts_with(INBOX_STEER_PREFIX) {
        ledger.settle_inbox_steer(id, expected, next, payload)
    } else {
        ledger.update_session_request(id, expected, next, payload)
    };
    result.map_err(|error| error.to_string())
}

fn dispatch_steer(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    content: &str,
    id: &str,
    expected_turn: &str,
    intent: &Value,
) -> Result<Value, String> {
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
                update_steer_request(ledger, id, "prepared", "indeterminate", intent)?;
                return Err(format!("SESSION_STEER_OUTCOME_UNCERTAIN:{id}"));
            }
            let mut response = receipt(reference, id);
            response["turn_id"] = json!(expected_turn);
            response["operation"] = json!("steer");
            response["acknowledgement"] = acknowledgement;
            update_steer_request(ledger, id, "prepared", "accepted", &response)?;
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
            update_steer_request(
                ledger,
                id,
                "prepared",
                if rejected {
                    "rejected"
                } else {
                    "indeterminate"
                },
                intent,
            )?;
            if rejected {
                Err(error)
            } else {
                Err(format!("SESSION_STEER_OUTCOME_UNCERTAIN:{id}:{error}"))
            }
        }
    }
}

pub(super) fn create_codex_child(
    ledger: &LocalRunLedger,
    source: &SessionRuntimeReference,
    supplied: &str,
    branch_turn: Option<&str>,
) -> Result<Value, String> {
    let id = request_id(Some(supplied))?;
    let (operation, command) = if branch_turn.is_some() {
        ("native_fork", "session.fork")
    } else {
        ("side_chat", "session.side_chat")
    };
    let intent = json!({"session_id":source.session_id,"branch_turn":branch_turn});
    let hash =
        fingerprint(&json!({"operation":operation,"source":source,"branch_turn":branch_turn}))?;
    let (new, record) = ledger
        .reserve_session_request(&id, operation, &hash, &intent)
        .map_err(|error| error.to_string())?;
    if !new {
        return prior(&record);
    }
    let result = super::provider::command(source, command, &json!({"request_id":id}));
    match result {
        Ok(created) => Ok(created),
        Err(error)
            if matches!(
                error.as_str(),
                "SESSION_SIDE_CHAT_PREFLIGHT"
                    | "SESSION_FORK_TURN_UNAVAILABLE"
                    | "CODEX_AUTH_REQUIRED"
            ) =>
        {
            ledger
                .update_session_request(&id, "prepared", "rejected", &intent)
                .map_err(|e| e.to_string())?;
            Err(error)
        }
        Err(error) => {
            if let Some(record) = ledger.session_request(&id).map_err(|e| e.to_string())? {
                if record.state == "accepted" {
                    return prior(&record);
                }
            }
            Err(format!("SESSION_SIDE_CHAT_UNCERTAIN:{id}:{error}"))
        }
    }
}

pub(super) fn revert_codex_conversation(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    supplied: &str,
    before_turn: Option<&str>,
) -> Result<Value, String> {
    let id = request_id(Some(supplied))?;
    let Some(before_turn) = before_turn else {
        return super::provider::command(
            reference,
            "session.revert.check",
            &json!({"request_id":id}),
        );
    };
    let before_turn =
        super::runtime::events::native_item_id(before_turn).ok_or("SESSION_TURN_REQUIRED")?;
    let intent = json!({"session_id":reference.session_id,"before_turn_id":before_turn});
    let hash = fingerprint(&intent)?;
    let (new, record) = ledger
        .reserve_session_request(&id, "native_revert", &hash, &intent)
        .map_err(|error| error.to_string())?;
    if !new {
        return prior(&record);
    }
    let result = super::provider::command(reference, "session.revert", &json!({"request_id":id}));
    if let Err(error) = &result {
        if matches!(
            error.as_str(),
            "CODEX_AUTH_REQUIRED"
                | "SESSION_REVERT_BUSY"
                | "SESSION_REVERT_BOUNDARY_CHANGED"
                | "SESSION_REVERT_PREFLIGHT_FAILED"
                | "SESSION_REVERT_HISTORY_LIMIT"
        ) {
            ledger
                .update_session_request(&id, "prepared", "rejected", &intent)
                .map_err(|e| e.to_string())?;
        }
    }
    result
}

// The native controller can outlive a timed-out desktop request. Keep only
// a validated response from the original create, scoped to its pinned inputs.
pub(super) fn record_switch_create(
    ledger: &LocalRunLedger,
    id: &str,
    workspace: &str,
    native: &str,
    binding: &crate::store::local_runs::session_executor::SessionExecutorBinding,
) -> Result<(), String> {
    if !id.starts_with("switch-") {
        return Err("SESSION_REQUEST_INVALID".into());
    }
    // The original native session may already exist. Persist its sole receipt
    // with the durable ledger's lock timeout, even when the caller uses a
    // best-effort connection for the runtime's other observations.
    let ledger = LocalRunLedger::new(ledger.path());
    let record = ledger
        .session_request(id)
        .map_err(|error| error.to_string())?
        .filter(|record| record.operation == "create")
        .ok_or("SESSION_REQUEST_NOT_FOUND")?;
    let mut payload = record.payload;
    let expected = serde_json::from_value::<
        crate::store::local_runs::session_executor::SessionExecutorBinding,
    >(payload["expected_executor"].clone())
    .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?;
    expected.ensure_matches(binding)?;
    let stored_workspace = payload["workspace_ref"]
        .as_str()
        .ok_or("SESSION_SWITCH_BINDING_CHANGED")?;
    let stored_workspace = crate::workspace_registry::normalize_path(stored_workspace)
        .map_err(|_| "SESSION_SWITCH_BINDING_CHANGED")?;
    let runtime_workspace = crate::workspace_registry::normalize_path(workspace)
        .map_err(|_| "SESSION_SWITCH_BINDING_CHANGED")?;
    if payload["runtime_provider"] != binding.instance.provider_id
        || !crate::workspace_registry::paths_equal(&stored_workspace, &runtime_workspace)
        || super::runtime::events::native_item_id(native).is_none()
    {
        return Err("SESSION_SWITCH_BINDING_CHANGED".into());
    }
    payload["provider_session_id"] = json!(native);
    payload["executor_binding"] = json!(binding);
    ledger
        .record_switch_create_receipt(id, &payload)
        .map_err(|error| error.to_string())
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
    if let Some(route) = payload.get("service_route") {
        let route =
            serde_json::from_value(route.clone()).map_err(|_| "SESSION_AI_SERVICE_INVALID")?;
        ledger
            .register_native_session_service_route_with_selection(
                &reference.session_id,
                &route,
                provider == crate::runtime::acp::managed::WORKBUDDY_PROVIDER
                    && !id.starts_with("service-segment-")
                    && !id.starts_with("switch-"),
            )
            .map_err(|error| error.to_string())?;
    }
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
    create_with_service(
        ledger,
        workspace,
        project,
        supplied,
        provider,
        execution_access,
        instance,
        None,
    )
}

pub(super) fn create_with_service(
    ledger: &LocalRunLedger,
    workspace: &str,
    project: Option<String>,
    supplied: Option<&str>,
    provider: &str,
    execution_access: Option<&str>,
    instance: Option<&str>,
    route: Option<&super::service_routes::ServiceRoute>,
) -> Result<Value, String> {
    create_with_pinned_executor(
        ledger,
        workspace,
        project,
        supplied,
        provider,
        execution_access,
        instance,
        route,
        None,
    )
}

pub(super) fn create_with_pinned_executor(
    ledger: &LocalRunLedger,
    workspace: &str,
    project: Option<String>,
    supplied: Option<&str>,
    provider: &str,
    execution_access: Option<&str>,
    instance: Option<&str>,
    route: Option<&super::service_routes::ServiceRoute>,
    expected: Option<&crate::store::local_runs::session_executor::SessionExecutorBinding>,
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
    if let Some(route) = route {
        intent["service_route"] =
            serde_json::to_value(route).map_err(|_| "SESSION_AI_SERVICE_INVALID")?;
    }
    if let Some(binding) = expected {
        binding.validate(provider)?;
        if binding.instance.instance_id != instance.unwrap_or(provider) {
            return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
        }
        intent["expected_executor"] = json!(binding);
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
    let prepared = match if (route.is_some() || expected.is_some())
        && provider == crate::runtime::PROVIDER_CODEX
    {
        Ok(super::provider::Prepared::Codex(workspace.into()))
    } else if expected.is_some() && provider == super::runtime::claude::PROVIDER {
        Ok(super::provider::Prepared::Claude(workspace.into()))
    } else if provider == crate::runtime::acp::managed::WORKBUDDY_PROVIDER && route.is_some() {
        crate::runtime::acp::managed::selected_instance(
            crate::runtime::acp::managed::Backend::WorkBuddy,
            instance,
        )
        .map(|instance| {
            super::provider::Prepared::Acp(
                crate::runtime::acp::managed::Backend::WorkBuddy,
                workspace.into(),
                instance,
            )
        })
    } else if let Some(binding) = expected {
        crate::runtime::acp::managed::Backend::for_provider(provider)
            .map(|backend| {
                super::provider::Prepared::Acp(
                    backend,
                    workspace.into(),
                    binding.instance.instance_id.clone(),
                )
            })
            .ok_or_else(|| "SESSION_SWITCH_UNAVAILABLE".into())
    } else {
        super::provider::prepare_instance(provider, workspace, instance)
    } {
        Ok(value) => value,
        Err(error) => {
            ledger
                .update_session_request(&id, "prepared", "rejected", &intent)
                .map_err(|e| e.to_string())?;
            return Err(error);
        }
    };
    let plugin_proposal = id.starts_with(crate::app::plugin_conversation::REQUEST_PREFIX);
    match super::provider::create_bound(
        prepared,
        execution_access,
        plugin_proposal,
        route,
        expected,
        expected
            .filter(|_| id.starts_with("switch-"))
            .map(|_| id.as_str()),
    ) {
        Ok(created) => {
            if let Some(saved) = ledger
                .session_request(&id)
                .map_err(|error| error.to_string())?
                .filter(|row| row.state == "external_created")
            {
                if saved.payload["provider_session_id"] != created.native_id {
                    return Err("SESSION_SWITCH_BINDING_CHANGED".into());
                }
                return finish_create(ledger, &id, &saved.payload);
            }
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
            let rejected = matches!(
                error.as_str(),
                "CODEX_RPC_REJECTED"
                    | "CODEX_CREATE_PREFLIGHT_FAILED"
                    | "CODEX_AUTH_REQUIRED"
                    | "CODEX_AUTH_STATE_INVALID"
                    | "WORKBUDDY_AUTH_REQUIRED"
                    | "SESSION_EXECUTOR_BINDING_CONFLICT"
            ) || super::service_routes::known_rejection(&error);
            if let Err(write) = ledger.update_session_request(
                &id,
                "prepared",
                if rejected {
                    "rejected"
                } else {
                    "indeterminate"
                },
                &intent,
            ) {
                if let Some(receipt) = ledger.session_request(&id).map_err(|e| e.to_string())? {
                    if receipt.state == "external_created" {
                        return finish_create(ledger, &id, &receipt.payload);
                    }
                    if receipt.state == "accepted" {
                        return Ok(receipt.payload);
                    }
                }
                return Err(write.to_string());
            }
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
    if record.operation == "compact" {
        return reconcile_compaction(ledger, &record, true);
    }
    let inbox_prompt = matches!(record.operation.as_str(), "send" | "acp_command");
    if record.operation
        == crate::store::local_runs::channel_session_profiles::PERSONAL_CHAT_CREATE_OPERATION
    {
        return Err("SESSION_REQUEST_NOT_FOUND".into());
    }
    if record.state == "accepted" && (!inbox_prompt || record.payload["turn_id"].is_string()) {
        if inbox_prompt {
            let session_id = record.payload["session"]["session_id"]
                .as_str()
                .ok_or("SESSION_REQUEST_INVALID")?;
            let turn = record.payload["turn_id"]
                .as_str()
                .ok_or("SESSION_TURN_REQUIRED")?;
            ledger
                .reconcile_managed_session_inbox_receipt(session_id, id, &record.payload)
                .map_err(|error| error.to_string())?;
            let reference = ledger
                .get_public_session_binding(session_id)
                .map_err(|error| error.to_string())?
                .ok_or("SESSION_NOT_FOUND")?;
            let observed = ledger
                .session_turn_result(&reference, turn)
                .map_err(|error| error.to_string())?;
            if observed["state"] == "outcome_unknown" {
                super::provider::reconcile(ledger, &reference)?;
                super::settle_observed_inbox_turn(ledger, &reference, turn)?;
            }
        }
        return Ok(record.payload);
    }
    if record.operation == "create" && record.state == "external_created" {
        return finish_create(ledger, id, &record.payload);
    }
    if inbox_prompt
        && matches!(
            record.state.as_str(),
            "queued" | "dispatching" | "canceled" | "rejected" | "promoted"
        )
    {
        return get(ledger, id);
    }
    if (!inbox_prompt && record.operation != "steer")
        || !matches!(
            record.state.as_str(),
            "prepared" | "dispatching" | "accepted" | "indeterminate"
        )
    {
        return Ok(json!({"request":record}));
    }
    let session_id = record
        .payload
        .get("session_id")
        .and_then(Value::as_str)
        .or_else(|| record.payload["session"]["session_id"].as_str())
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
    inherit_admission_identity(&mut response, &record.payload);
    if inbox_prompt {
        if let Some(item) = ledger
            .managed_session_inbox_request(session_id, id)
            .map_err(|error| error.to_string())?
        {
            response["service_route"] = item.context["service_route"].clone();
        }
    }
    let origin = record.payload["admission_session_id"]
        .as_str()
        .unwrap_or(session_id);
    let expected_provider_id = format!(
        "himind-{:x}",
        Sha256::digest(format!("{origin}:{id}").as_bytes())
    );
    if expected_provider_id != provider_id {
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
        } else if record.operation == "acp_command" {
            response["operation"] = json!("acp_command");
        }
        if let Some(turn) = observation.event.turn_id {
            response["turn_id"] = json!(turn);
            response["acknowledgement"]["result"]["value"]["turn_id"] = response["turn_id"].clone();
        }
        if inbox_prompt {
            ledger
                .reconcile_managed_session_inbox_receipt(session_id, id, &response)
                .map_err(|e| e.to_string())?;
            if let Some(turn) = response["turn_id"].as_str() {
                super::settle_observed_inbox_turn(ledger, &reference, turn)?;
            }
        } else {
            update_steer_request(ledger, id, &record.state, "accepted", &response)?;
        }
        Ok(response)
    } else {
        Ok(json!({"request":record,"delivery":"indeterminate"}))
    }
}

pub(super) fn reconcile_compaction(
    ledger: &LocalRunLedger,
    record: &SessionRequestRecord,
    refresh: bool,
) -> Result<Value, String> {
    if !matches!(record.state.as_str(), "accepted" | "indeterminate") {
        return get(ledger, &record.request_id);
    }
    let session_id = record.payload["session_id"]
        .as_str()
        .or_else(|| record.payload["session"]["session_id"].as_str())
        .ok_or("SESSION_REQUEST_INVALID")?;
    let reference = ledger
        .get_public_session_binding(session_id)
        .map_err(|error| error.to_string())?
        .ok_or("SESSION_NOT_FOUND")?;
    let item = ledger
        .managed_session_inbox_request(session_id, &record.request_id)
        .map_err(|error| error.to_string())?
        .ok_or("SESSION_REQUEST_NOT_FOUND")?;
    if !matches!(item.state.as_str(), "accepted" | "delivery_unknown") {
        return get(ledger, &record.request_id);
    }
    let turn = if let Some(turn) = item.turn_id {
        Some(turn)
    } else {
        let Some(boundary) = item.context["after_sequence"].as_u64() else {
            return get(ledger, &record.request_id);
        };
        let observe = || {
            ledger
                .managed_compaction_turn(&reference, boundary)
                .map_err(|error| error.to_string())
        };
        let mut turn = observe()?;
        if turn.is_none() && refresh {
            super::provider::reconcile(ledger, &reference)?;
            turn = observe()?;
        }
        if let Some(turn) = turn.as_deref() {
            let mut response = receipt(&reference, &record.request_id);
            response["operation"] = json!("compact");
            response["turn_id"] = json!(turn);
            response["delivery_state"] = json!("accepted");
            ledger
                .reconcile_managed_session_inbox_receipt(session_id, &record.request_id, &response)
                .map_err(|error| error.to_string())?;
        }
        turn
    };
    if let Some(turn) = turn.as_deref() {
        super::settle_observed_inbox_turn(ledger, &reference, turn)?;
    }
    get(ledger, &record.request_id)
}

fn find_observation(
    ledger: &LocalRunLedger,
    session_id: &str,
    provider_id: &str,
    expected_turn: Option<&str>,
) -> Result<Option<super::runtime::events::SessionEventRecord>, String> {
    let reference = ledger
        .get_session_binding(session_id)
        .map_err(|e| e.to_string())?
        .ok_or("SESSION_NOT_FOUND")?;
    ledger
        .session_request_observation(&reference, provider_id, expected_turn)
        .map_err(|e| e.to_string())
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
    fn exact_request_result_survives_later_hundreds_of_events_and_reopen() {
        let ledger = test_steer_ledger("result-cursor");
        let reference = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_CODEX,
            "result-native",
            None,
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let id = "request-exact-result";
        let response = receipt(&reference, id);
        let provider_id = response["provider_request_id"].as_str().unwrap();
        ledger
            .reserve_session_request(
                id,
                "send",
                &fingerprint(&json!({"test":true})).unwrap(),
                &json!({"session_id":reference.session_id,"provider_request_id":provider_id}),
            )
            .unwrap();
        for (seq, kind, payload) in [
            (1, "turn.started", json!({})),
            (
                2,
                "message.user",
                json!({"request_id":provider_id,"content":"original"}),
            ),
            (3, "message.assistant", json!({"content":"stable answer"})),
            (4, "turn.completed", json!({"outcome":"succeeded"})),
        ] {
            ledger
                .append_session_event(&observation(
                    &reference,
                    seq,
                    kind,
                    "original-turn",
                    payload,
                ))
                .unwrap();
        }
        for seq in 5..210 {
            ledger
                .append_session_event(&observation(
                    &reference,
                    seq,
                    "message.assistant",
                    "later-turn",
                    json!({"content":"unrelated"}),
                ))
                .unwrap();
        }
        let reopened = LocalRunLedger::new(ledger.path());
        let reconciled = reconcile(&reopened, id).unwrap();
        assert_eq!(reconciled["turn_id"], "original-turn");
        let recovered = get(&reopened, id).unwrap();
        assert_eq!(recovered["result"]["state"], "completed");
        assert_eq!(recovered["result"]["text"], "stable answer");
        assert!(recovered["result"]["cursor"]
            .as_str()
            .unwrap()
            .starts_with(&reference.session_id));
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
    fn workbuddy_recovery_requires_the_matching_native_receipt_after_reopen() {
        let ledger = test_steer_ledger("workbuddy-delivery");
        let reference =
            SessionRuntimeReference::new_managed("acp.workbuddy", "workbuddy-native", None, None)
                .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let request = "himind-workbuddy-request";
        let native = "0194aabbccdd71118888ffeeddccbbaa";
        let wrong_native = "0194aabbccdd71118888ffeeddccbbbb";
        let turn = "workbuddy-turn";
        ledger.append_session_event(&observation(&reference, 1, "message.user", turn,
            json!({"request_id":request, "native_request_id":native, "delivery_evidence":"local_dispatch", "content":"hello"}))).unwrap();
        ledger.append_session_event(&observation(&reference, 2, "turn.completed", turn,
            json!({"request_id":request, "native_request_id":wrong_native, "origin":"native_prompt_response", "outcome":"succeeded"}))).unwrap();
        let reopened = LocalRunLedger::new(ledger.path());
        assert!(
            find_observation(&reopened, &reference.session_id, request, None)
                .unwrap()
                .is_none()
        );
        reopened.append_session_event(&observation(&reference, 3, "turn.completed", turn,
            json!({"request_id":request, "native_request_id":native, "origin":"native_prompt_response", "outcome":"succeeded"}))).unwrap();
        let receipt = find_observation(&reopened, &reference.session_id, request, None)
            .unwrap()
            .unwrap();
        assert_eq!(receipt.event.turn_id.as_deref(), Some(turn));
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
                reserve_and_send(
                    &ledger,
                    &reference,
                    "hello",
                    Some(id),
                    None,
                    None,
                    None,
                    &[],
                    |_| { Err(error.into()) }
                )
                .unwrap_err(),
                error
            );
            assert_eq!(get(&ledger, id).unwrap()["request"]["state"], "rejected");
            assert_eq!(
                reserve_and_send(
                    &ledger,
                    &reference,
                    "hello",
                    Some(id),
                    None,
                    None,
                    None,
                    &[],
                    |_| { panic!("rejected request was offered again") }
                )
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
            enqueue(
                &ledger,
                &reference,
                "additional notes",
                Some(id),
                None,
                &json!({})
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

    #[test]
    fn inbox_steer_preserves_fifo_after_rejection_and_reconciles_exactly_once() {
        let ledger = test_steer_ledger("promotion");
        let reference = SessionRuntimeReference::new_managed(
            crate::runtime::PROVIDER_CODEX,
            "promotion-native",
            Some("C:/fixture".into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        let session = &reference.session_id;
        enqueue(
            &ledger,
            &reference,
            "promote me",
            Some("queue-original"),
            None,
            &json!({}),
        )
        .unwrap();
        enqueue(
            &ledger,
            &reference,
            "next",
            Some("queue-followup"),
            None,
            &json!({}),
        )
        .unwrap();
        let item = ledger
            .managed_session_inbox_request(session, "queue-original")
            .unwrap()
            .unwrap();
        let turn = "current-turn";
        ledger
            .append_session_event(&observation(&reference, 1, "turn.started", turn, json!({})))
            .unwrap();
        let reserve = |ledger: &LocalRunLedger, revision, expected: &str| {
            let hash = fingerprint(&json!({"operation":"promote_steer","session":reference,
                "item_id":item.item_id,"revision":revision,"expected_turn_id":expected}))
            .unwrap();
            let id = format!("{INBOX_STEER_PREFIX}{hash}");
            let intent = json!({"session_id":session,"provider_request_id":receipt(&reference, &id)["provider_request_id"],
                "expected_turn_id":expected,"inbox_item_id":item.item_id});
            let result =
                ledger.reserve_inbox_steer(session, &item.item_id, revision, &id, &hash, &intent);
            (id, intent, result)
        };
        assert_eq!(
            reserve(&ledger, item.revision, "old-turn")
                .2
                .unwrap_err()
                .to_string(),
            "SESSION_TURN_CHANGED"
        );
        let (rejected, intent, result) = reserve(&ledger, item.revision, turn);
        assert_eq!(result.unwrap().as_deref(), Some("promote me"));
        assert!(reserve(&ledger, item.revision, turn).2.unwrap().is_none());
        assert!(!ledger
            .cancel_managed_session_inbox_item(session, &item.item_id, item.revision + 1)
            .unwrap());
        assert!(ledger
            .edit_managed_session_inbox_item(
                session,
                &item.item_id,
                item.revision + 1,
                "changed",
                None
            )
            .unwrap()
            .is_none());
        update_steer_request(&ledger, &rejected, "prepared", "rejected", &intent).unwrap();
        let restored = ledger.managed_session_inbox_snapshot(session).unwrap();
        assert_eq!(restored["items"][0]["item_id"], item.item_id);
        assert_eq!(restored["items"][0]["state"], "queued");
        let (request, intent, result) = reserve(&ledger, item.revision + 1, turn);
        assert_eq!(result.unwrap().as_deref(), Some("promote me"));
        update_steer_request(&ledger, &request, "prepared", "indeterminate", &intent).unwrap();
        ledger
            .append_session_event(&observation(
                &reference,
                2,
                "turn.completed",
                turn,
                json!({}),
            ))
            .unwrap();
        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            reopened.managed_session_inbox_snapshot(session).unwrap()["items"][0]
                ["steer_request_id"],
            request
        );
        assert!(reopened
            .claim_next_managed_session_inbox_item(session, "worker", 100, 30, true)
            .unwrap()
            .is_none());
        assert_eq!(
            promote_inbox_steer(
                &reopened,
                &reference,
                &item.item_id,
                item.revision + 1,
                turn
            )
            .unwrap_err(),
            format!("SESSION_REQUEST_INDETERMINATE:{request}")
        );
        let provider_id = intent["provider_request_id"].as_str().unwrap();
        let evidence = json!({"content":"promote me","request_id":provider_id});
        reopened
            .append_session_event(&observation(
                &reference,
                3,
                "message.user",
                "wrong-turn",
                evidence.clone(),
            ))
            .unwrap();
        assert!(
            find_observation(&reopened, session, provider_id, Some(turn))
                .unwrap()
                .is_none()
        );
        reopened
            .append_session_event(&observation(&reference, 4, "message.user", turn, evidence))
            .unwrap();
        let accepted = reconcile(&reopened, &request).unwrap();
        assert_eq!(accepted["turn_id"], turn);
        assert_eq!(
            promote_inbox_steer(
                &reopened,
                &reference,
                &item.item_id,
                item.revision + 1,
                turn
            )
            .unwrap(),
            accepted
        );
        let original = get(&reopened, "queue-original").unwrap();
        assert_eq!(original["result"]["state"], "promoted");
        assert_eq!(original["result"]["steer_request_id"], request);
        let snapshot = reopened.managed_session_inbox_snapshot(session).unwrap();
        assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["items"][0]["request_id"], "queue-followup");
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
    fn explicit_reasoning_effort_survives_route_change_and_rejects_request_reuse() {
        let (ledger, reference, _) = fixture();
        let input = |effort: &str| json!({QUEUED_EXECUTION:{"native_model":{"model":"fixture-model","reasoning_effort":effort}}});
        let send = |id: &str, context: &Value| {
            enqueue(
                &ledger,
                &reference,
                "Continue.",
                Some(id),
                Some("fixture-model"),
                context,
            )
        };
        let id = "request-explicit-reasoning";
        let admitted = send(id, &input("low")).unwrap();
        assert_eq!(
            admitted["inbox_item"]["execution"]["native_model"]["reasoning_effort"],
            "low"
        );
        assert!(send(id, &input("high")).unwrap_err().contains("CONFLICT"));
        let mut changed_route = input("low");
        changed_route["service_route"] = json!({"service_id":"new-route"});
        let repeated = send(id, &changed_route).unwrap();
        assert_eq!(repeated["created"], false);
        assert_eq!(repeated["inbox_item"], admitted["inbox_item"]);
        let new_id = "request-changed-reasoning-route";
        assert_eq!(
            send(new_id, &changed_route).unwrap_err(),
            "CODEX_REASONING_ROUTE_CHANGED"
        );
        assert!(ledger.session_request(new_id).unwrap().is_none());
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
    fn switch_native_create_receipt_accepts_both_windows_path_spellings() {
        let directory = std::env::temp_dir().join(format!(
            "himind-switch-create-{:016x}",
            rand::random::<u64>()
        ));
        let ledger = LocalRunLedger::new(directory.join("ledger.sqlite3"));
        let id = "switch-late-opencode-create";
        let binding = json!({"schema_version":"session_executor.v1","instance":{"provider_id":"acp.opencode","instance_id":"acp.opencode","execution_type":"acp","configuration_source":"synthetic-host-observation","configuration_sha256":"a".repeat(64),"executable":directory.join("opencode.exe"),"executable_sha256":"b".repeat(64),"executable_hash_scope":"launcher_file_only"},"version":{"configured":"2.4.4","reported_name":"OpenCode","reported_version":"2.4.4","source":"acp_initialize"},"observed_at":"2026-12-06T00:00:00Z"});
        let observed = serde_json::from_value(binding.clone()).unwrap();
        let payload = json!({"workspace_ref":r"F:\workspaces\任务","runtime_provider":"acp.opencode",
            "execution_access":"read_only","expected_executor":binding});
        ledger
            .reserve_session_request(id, "create", &"c".repeat(64), &payload)
            .unwrap();
        ledger
            .update_session_request(id, "prepared", "indeterminate", &payload)
            .unwrap();
        assert!(
            record_switch_create(&ledger, id, "F:/workspaces/其他", "native-wrong", &observed)
                .is_err()
        );
        assert_eq!(
            ledger.session_request(id).unwrap().unwrap().state,
            "indeterminate"
        );

        let blocker = rusqlite::Connection::open(ledger.path()).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(4));
            blocker.execute_batch("COMMIT").unwrap();
        });
        let reopened = LocalRunLedger::new_best_effort(ledger.path());
        let published = record_switch_create(
            &reopened,
            id,
            "F:/workspaces/任务",
            "native-correct",
            &observed,
        );
        release.join().unwrap();
        published.unwrap();
        let result = reopened.session_request(id).unwrap().unwrap();
        assert_eq!(result.state, "external_created");
        assert_eq!(result.payload["workspace_ref"], payload["workspace_ref"]);
        assert_eq!(result.payload["provider_session_id"], "native-correct");
        assert_eq!(result.payload["execution_access"], "read_only");
        assert!(record_switch_create(
            &reopened,
            id,
            "F:/workspaces/任务",
            "native-other",
            &observed
        )
        .is_err());
        std::fs::remove_dir_all(directory).unwrap();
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
            crate::runtime::acp::managed::WORKBUDDY_PROVIDER,
        ] {
            let modes = if provider == super::super::runtime::deepseek_harness::PROVIDER {
                vec![
                    None,
                    Some("read_only"),
                    Some("workspace_write"),
                    Some("full_access"),
                ]
            } else if matches!(
                provider,
                crate::runtime::acp::managed::OPENCODE_PROVIDER
                    | crate::runtime::acp::managed::WORKBUDDY_PROVIDER
            ) {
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
                if provider == crate::runtime::acp::managed::WORKBUDDY_PROVIDER {
                    assert!(recovered["session"]["history_session_id"].is_null());
                }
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
        assert_eq!(ledger.list_session_bindings(20, 0).unwrap().1, 13);
    }
}
