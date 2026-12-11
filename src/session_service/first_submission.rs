//! One desktop submission owns the existing create and inbox request records.
//! A recovered response observes those records. It never dispatches a prompt.
use super::{managed_ledger, requests, switch_executor};
use crate::store::local_runs::{LocalRunLedger, SessionRequestRecord};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const OPERATION: &str = "first-send";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    workspace_root: String,
    project_id: String,
    runtime_provider: String,
    runtime_instance_id: Option<String>,
    execution_access: Option<String>,
    request_id: String,
    content: String,
    model_id: Option<String>,
    reasoning_effort: Option<String>,
    service_route: Option<super::service_routes::ServiceRoute>,
    #[serde(default)]
    file_references: Vec<super::local_results::WorkspaceFileReference>,
    #[serde(default)]
    skill_references: Vec<super::conversation_skills::SkillReference>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadInput {
    request_id: String,
}

fn key(id: &str) -> Result<String, String> {
    let id = requests::request_id(Some(id))?;
    if id.starts_with(crate::app::plugin_conversation::REQUEST_PREFIX)
        || id.starts_with(crate::channels::contracts::CHANNEL_REQUEST_ID_PREFIX)
        || id.starts_with("service-segment-")
        || id.starts_with("first-send:")
    {
        return Err("SESSION_REQUEST_NAMESPACE_RESERVED".into());
    }
    Ok(format!("first-send:{:x}", Sha256::digest(id)))
}

impl Input {
    fn arguments(&self) -> Result<(Value, Value), String> {
        if self.project_id.trim().is_empty()
            || self.project_id != self.project_id.trim()
            || self.workspace_root.is_empty()
            || (self.content.trim().is_empty() && self.skill_references.is_empty())
            || self.content.chars().count() > 32_000
            || self.content.len() > 128 * 1024
        {
            return Err("SESSION_MESSAGE_INVALID".into());
        }
        super::provider::creation_access(&self.runtime_provider, self.execution_access.as_deref())?;
        super::provider::validate_instance(
            &self.runtime_provider,
            self.runtime_instance_id.as_deref(),
        )?;
        super::conversation_skills::validate_references(
            &self.skill_references,
            &self.runtime_provider,
        )?;
        let mut create = json!({
            "workspace_root":self.workspace_root, "project_id":self.project_id,
            "runtime_provider":self.runtime_provider, "request_id":self.request_id
        });
        if let Some(instance) = &self.runtime_instance_id {
            create["runtime_instance_id"] = json!(instance);
        }
        if let Some(access) = &self.execution_access {
            create["execution_access"] = json!(access);
        }
        let mut send = json!({"content":self.content});
        if let Some(route) = &self.service_route {
            if self.runtime_provider != crate::runtime::acp::managed::WORKBUDDY_PROVIDER
                || self.model_id.is_some()
                || self.reasoning_effort.is_some()
            {
                return Err("SESSION_AI_SERVICE_INVALID".into());
            }
            create["service_route"] = json!(route);
            send["expected_service_route"] = json!(route.alias());
        }
        if let Some(model) = &self.model_id {
            send["model_id"] = json!(model);
        }
        if let Some(effort) = &self.reasoning_effort {
            send["reasoning_effort"] = json!(effort);
        }
        if !self.file_references.is_empty() {
            send["file_references"] = json!(self.file_references);
        }
        if !self.skill_references.is_empty() {
            send["skill_references"] = json!(self.skill_references);
        }
        Ok((create, send))
    }
}

fn creation_matches(receipt: &Value, scope: &Value) -> bool {
    let session = &receipt["session"];
    receipt["request_id"] == scope["request_id"]
        && session["project_id"] == scope["project_id"]
        && session["runtime_provider"] == scope["runtime_provider"]
        && matches!(
            (session["workspace_ref"].as_str(), scope["workspace_root"].as_str()),
            (Some(actual), Some(expected)) if crate::workspace_registry::paths_equal(actual, expected)
        )
        && session["session_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("managed:"))
}

fn view(
    id: &str,
    state: &str,
    creation: Option<&Value>,
    submission: Option<&Value>,
    reason: &Value,
) -> Value {
    json!({"request_id":id, "state":state, "creation":creation, "submission":submission, "reason":reason})
}

fn accepted_view(
    ledger: &LocalRunLedger,
    parent: &SessionRequestRecord,
    id: &str,
    creation: &Value,
    admission: &Value,
) -> Result<Value, String> {
    if parent.state == "prepared" {
        let mut payload = parent.payload.clone();
        // The inbox owns the original content. Keep only receipt identity here.
        payload["submission"] = json!({
            "session":admission["session"],
            "request_id":admission["request_id"],
            "provider_request_id":admission["provider_request_id"],
            "delivery_state":"queued",
            "inbox_item":{"request_id":admission["request_id"]}
        });
        ledger
            .update_session_request(&parent.request_id, "prepared", "accepted", &payload)
            .map_err(|error| error.to_string())?;
    }
    Ok(view(
        id,
        "accepted",
        Some(creation),
        Some(admission),
        &Value::Null,
    ))
}

fn reject(
    ledger: &LocalRunLedger,
    parent: &SessionRequestRecord,
    id: &str,
    creation: Option<&Value>,
    reason: &str,
) -> Result<Value, String> {
    let mut payload = parent.payload.clone();
    payload["reason"] = json!(reason);
    ledger
        .update_session_request(&parent.request_id, "prepared", "rejected", &payload)
        .map_err(|error| error.to_string())?;
    Ok(view(id, "rejected", creation, None, &payload["reason"]))
}

fn lookup(ledger: &LocalRunLedger, id: &str) -> Result<Option<SessionRequestRecord>, String> {
    ledger
        .session_request(id)
        .map_err(|error| error.to_string())
}

fn readback(
    ledger: &LocalRunLedger,
    parent: &SessionRequestRecord,
    id: &str,
    checked: bool,
    invoke: &impl Fn(&str, Value) -> Result<Value, String>,
) -> Result<Value, String> {
    if parent.operation != OPERATION || parent.payload["request_id"] != id {
        return Err("SESSION_REQUEST_ID_CONFLICT".into());
    }
    let create = lookup(ledger, id)?;
    let creation = match create.as_ref() {
        Some(record) if record.operation == "create" && record.state == "accepted" => {
            Some(record.payload.clone())
        }
        Some(record)
            if record.operation == "create" && record.state == "external_created" && checked =>
        {
            // Finalize an already confirmed native identity using the existing create recovery.
            invoke("request.reconcile", json!({"request_id":id})).ok()
        }
        _ => None,
    };
    let creation = creation
        .as_ref()
        .filter(|receipt| creation_matches(receipt, &parent.payload));
    if parent.state == "rejected" {
        return Ok(view(
            id,
            "rejected",
            creation,
            None,
            &parent.payload["reason"],
        ));
    }
    let message_id = parent.payload["message_request_id"]
        .as_str()
        .ok_or("SESSION_REQUEST_INVALID")?;
    if let Some(creation) = creation {
        if let Some(record) = lookup(ledger, message_id)? {
            if record.operation != "send" {
                return Err("SESSION_REQUEST_ID_CONFLICT".into());
            }
            let session = creation["session"]["session_id"]
                .as_str()
                .ok_or("SESSION_REQUEST_INVALID")?;
            if let Some(item) = ledger
                .managed_session_inbox_request(session, message_id)
                .map_err(|error| error.to_string())?
            {
                let reference = serde_json::from_value(creation["session"].clone())
                    .map_err(|_| "SESSION_REQUEST_INVALID")?;
                let admission = requests::admission_receipt(&reference, message_id, &item, false);
                return if checked {
                    accepted_view(ledger, parent, id, creation, &admission)
                } else {
                    Ok(view(
                        id,
                        "accepted",
                        Some(creation),
                        Some(&admission),
                        &Value::Null,
                    ))
                };
            }
            if parent.state != "accepted" {
                return Ok(view(id, "unknown", Some(creation), None, &Value::Null));
            }
        }
        if parent.state == "accepted" {
            // Keep completed receipt identity even if the user later removes the inbox item.
            let admission = &parent.payload["submission"];
            if admission["request_id"] == message_id
                && admission["session"]["session_id"] == creation["session"]["session_id"]
            {
                return Ok(view(
                    id,
                    "accepted",
                    Some(creation),
                    Some(admission),
                    &Value::Null,
                ));
            }
            return Ok(view(id, "unknown", Some(creation), None, &Value::Null));
        }
        if checked {
            return reject(
                ledger,
                parent,
                id,
                Some(creation),
                "SESSION_FIRST_SEND_INTERRUPTED",
            );
        }
    } else if let Some(record) = create {
        if record.operation != "create" {
            return Err("SESSION_REQUEST_ID_CONFLICT".into());
        }
        if checked && record.state == "rejected" {
            return reject(ledger, parent, id, None, "SESSION_FIRST_CREATE_FAILED");
        }
        if checked || record.state == "indeterminate" || record.state == "accepted" {
            return Ok(view(id, "unknown", None, None, &Value::Null));
        }
    } else if checked {
        return reject(ledger, parent, id, None, "SESSION_FIRST_SEND_INTERRUPTED");
    }
    Ok(view(id, "waiting", creation, None, &Value::Null))
}

fn submit(
    ledger: &LocalRunLedger,
    key: &str,
    input: Input,
    invoke: &impl Fn(&str, Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let (create, mut send) = input.arguments()?;
    // Freeze the body by digest. The queue already owns message storage after admission.
    let identity = serde_json::to_vec(&(&create, &send)).map_err(|_| "SESSION_REQUEST_INVALID")?;
    let hash = format!("{:x}", Sha256::digest(identity));
    let mut scope = create.clone();
    scope["message_request_id"] = json!(requests::request_id(None)?);
    let id = input.request_id.as_str();
    let (new, parent) = ledger
        .reserve_session_request(key, OPERATION, &hash, &scope)
        .map_err(|error| error.to_string())?;
    if !new {
        return readback(ledger, &parent, id, true, invoke);
    }
    if lookup(ledger, id)?.is_some() {
        // An already reserved create may belong to an earlier desktop flow.
        // Its accepted binding can be displayed for recovery, never reused to send a new prompt here.
        return readback(ledger, &parent, id, true, invoke);
    }
    let creation = match invoke("create", create) {
        Ok(receipt) if creation_matches(&receipt, &scope) => receipt,
        Ok(_) => return Ok(view(id, "unknown", None, None, &Value::Null)),
        Err(error) => {
            if lookup(ledger, id)?
                .is_none_or(|record| record.operation == "create" && record.state == "rejected")
            {
                return reject(ledger, &parent, id, None, &error);
            }
            return readback(ledger, &parent, id, true, invoke);
        }
    };
    let session = &creation["session"]["session_id"];
    if matches!(
        input.runtime_provider.as_str(),
        "acp.deepseek-harness"
            | "acp.opencode"
            | crate::runtime::acp::managed::WORKBUDDY_PROVIDER
            | crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER
    ) {
        if let Some(model) = &input.model_id {
            let settings = invoke("model.set", json!({"session_id":session,"model_id":model}));
            if !settings.is_ok_and(|settings| {
                settings["session_id"] == *session
                    && settings["runtime_provider"] == input.runtime_provider
                    && settings["state"] != "unavailable"
                    && settings["current_model_id"] == *model
            }) {
                return reject(
                    ledger,
                    &parent,
                    id,
                    Some(&creation),
                    "SESSION_FIRST_MODEL_UNCONFIRMED",
                );
            }
        }
    }
    send["session_id"] = session.clone();
    let message_id = scope["message_request_id"]
        .as_str()
        .ok_or("SESSION_REQUEST_INVALID")?;
    send["request_id"] = json!(message_id);
    if matches!(
        input.runtime_provider.as_str(),
        "personal.codex"
            | "acp.opencode"
            | "acp.deepseek-harness"
            | "personal.claude"
            | crate::runtime::acp::managed::WORKBUDDY_PROVIDER
            | crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER
    ) {
        send["expected_provider"] = json!(input.runtime_provider);
        send["expected_execution_access"] = json!(input.execution_access.as_deref().unwrap_or(
            match input.runtime_provider.as_str() {
                "personal.codex" => "text_suggestions",
                "personal.claude" => super::runtime::claude::EXECUTION_ACCESS,
                _ => "read_only",
            }
        ));
    }
    match invoke("send", send) {
        Ok(admission)
            if admission["session"]["session_id"] == *session
                && admission["request_id"] == scope["message_request_id"]
                && admission["inbox_item"]["request_id"] == scope["message_request_id"]
                && admission["delivery_state"] == "queued" =>
        {
            accepted_view(ledger, &parent, id, &creation, &admission)
        }
        Err(error) if lookup(ledger, message_id)?.is_none() => {
            reject(ledger, &parent, id, Some(&creation), &error)
        }
        // A lost response after the inbox write is recovered by its durable identity.
        _ => readback(ledger, &parent, id, true, invoke),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::control::SessionRuntimeReference;
    use std::cell::RefCell;

    fn fixture() -> (LocalRunLedger, Input, SessionRuntimeReference) {
        let root = std::env::temp_dir().join(requests::request_id(None).unwrap());
        std::fs::create_dir_all(&root).unwrap();
        let ledger = LocalRunLedger::new(root.join("runs.sqlite3"));
        let workspace = root.to_string_lossy().into_owned();
        let input: Input = serde_json::from_value(json!({
            "request_id":"first-submit-test", "runtime_provider":"personal.codex",
            "execution_access":"read_only", "workspace_root":workspace,
            "project_id":"fixture-project", "content":"确认原请求"
        }))
        .unwrap();
        let session = SessionRuntimeReference::new_managed(
            &input.runtime_provider,
            "fixture-first",
            Some(workspace),
            Some(input.project_id.clone()),
        )
        .unwrap();
        ledger.register_session_binding(&session).unwrap();
        (ledger, input, session)
    }

    fn record_creation(ledger: &LocalRunLedger, id: &str, receipt: &Value, state: &str) {
        ledger
            .reserve_session_request(id, "create", &"a".repeat(64), &json!({}))
            .unwrap();
        ledger
            .update_session_request(id, "prepared", state, receipt)
            .unwrap();
    }

    #[test]
    fn antigravity_first_send_requires_confirmed_native_model_before_admission() {
        for confirmed in [false, true] {
            let (ledger, mut input, _) = fixture();
            input.runtime_provider = crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER.into();
            input.execution_access = Some("full_access".into());
            input.model_id = Some("gemini-fixture-b".into());
            let session = SessionRuntimeReference::new_managed(
                &input.runtime_provider,
                "agy-native",
                Some(input.workspace_root.clone()),
                Some(input.project_id.clone()),
            )
            .unwrap();
            ledger
                .register_session_binding_with_access(&session, Some("full_access"))
                .unwrap();
            let id = input.request_id.clone();
            let calls = RefCell::new(Vec::new());
            let gateway = |operation: &str, args: Value| {
                calls.borrow_mut().push(operation.to_owned());
                match operation {
                    "create" => {
                        let receipt = json!({"request_id":id,"session":session});
                        record_creation(&ledger, &id, &receipt, "accepted");
                        Ok(receipt)
                    }
                    "model.set" => {
                        assert_eq!(args["model_id"], "gemini-fixture-b");
                        Ok(
                            json!({"session_id":session.session_id,"runtime_provider":session.runtime_provider,
                            "current_model_id":if confirmed { "gemini-fixture-b" } else { "gemini-fixture-a" },"state":"ready"}),
                        )
                    }
                    "send" => {
                        assert!(confirmed);
                        assert_eq!(args["expected_provider"], "acp.antigravity");
                        assert_eq!(args["expected_execution_access"], "full_access");
                        let receipt = requests::enqueue(
                            &ledger,
                            &session,
                            "确认原请求",
                            args["request_id"].as_str(),
                            Some("gemini-fixture-b"),
                            &json!({}),
                        )?;
                        Ok(receipt)
                    }
                    _ => panic!("unexpected {operation}"),
                }
            };
            let result = submit(&ledger, &key(&id).unwrap(), input, &gateway).unwrap();
            if confirmed {
                assert_eq!(result["state"], "accepted");
                assert_eq!(*calls.borrow(), ["create", "model.set", "send"]);
            } else {
                assert_eq!(result["state"], "rejected");
                assert_eq!(*calls.borrow(), ["create", "model.set"]);
            }
        }
    }

    #[test]
    fn recovers_inbox_admission_without_repeating_either_native_step() {
        let (ledger, input, session) = fixture();
        let id = input.request_id.clone();
        let key = key(&id).unwrap();
        let create_receipt = json!({"request_id":id,"session":session});
        let calls = RefCell::new(Vec::new());
        let gateway = |operation: &str, args: Value| {
            calls.borrow_mut().push(operation.to_owned());
            match operation {
                "create" => {
                    record_creation(&ledger, &id, &create_receipt, "accepted");
                    Ok(create_receipt.clone())
                }
                "send" => {
                    assert_eq!(args["expected_provider"], "personal.codex");
                    assert_eq!(args["expected_execution_access"], "read_only");
                    assert_eq!(args["content"], "确认原请求");
                    let request = args["request_id"].as_str().unwrap();
                    let _ = requests::enqueue(
                        &ledger,
                        &session,
                        "确认原请求",
                        Some(request),
                        None,
                        &json!({}),
                    )?;
                    Err("lost IPC response".into())
                }
                _ => panic!("unexpected {operation}"),
            }
        };
        let (create, send) = input.arguments().unwrap();
        let result = submit(&ledger, &key, input, &gateway).unwrap();
        assert_eq!(result["state"], "accepted");
        assert_ne!(result["submission"]["request_id"], id);
        let mut retry = create.as_object().unwrap().clone();
        retry.extend(send.as_object().unwrap().clone());
        let input: Input = serde_json::from_value(Value::Object(retry)).unwrap();
        let repeating = submit(&ledger, &key, input, &gateway).unwrap();
        assert_eq!(
            repeating["submission"]["request_id"],
            result["submission"]["request_id"]
        );
        assert_eq!(calls.into_inner(), ["create", "send"]);
        let parent = ledger.session_request(&key).unwrap().unwrap();
        assert_eq!(parent.state, "accepted");
        assert!(parent.payload["submission"]["inbox_item"]
            .get("content")
            .is_none());
    }

    #[test]
    fn indeterminate_creation_stays_unknown_and_changed_body_conflicts() {
        let (ledger, input, _) = fixture();
        let id = input.request_id.clone();
        let key = key(&id).unwrap();
        let (create, send) = input.arguments().unwrap();
        let gateway = |operation: &str, _: Value| {
            assert_eq!(operation, "create");
            record_creation(&ledger, &id, &json!({}), "indeterminate");
            Err("lost native response".into())
        };
        let result = submit(&ledger, &key, input, &gateway).unwrap();
        assert_eq!(result["state"], "unknown");
        let parent = ledger.session_request(&key).unwrap().unwrap();
        let no_dispatch = |_: &str, _: Value| panic!("readback must never dispatch");
        assert_eq!(
            readback(&ledger, &parent, &id, true, &no_dispatch).unwrap()["state"],
            "unknown"
        );
        let mut changed = create.as_object().unwrap().clone();
        changed.extend(send.as_object().unwrap().clone());
        changed.insert("content".into(), json!("不同正文"));
        let input = serde_json::from_value(Value::Object(changed)).unwrap();
        assert!(submit(&ledger, &key, input, &no_dispatch)
            .unwrap_err()
            .contains("SESSION_REQUEST_ID_CONFLICT"));
    }

    #[test]
    fn interrupted_after_create_preserves_the_session_and_never_admits() {
        let (ledger, input, session) = fixture();
        let id = input.request_id.clone();
        let key = key(&id).unwrap();
        let (mut intent, _) = input.arguments().unwrap();
        intent["message_request_id"] = json!("deterministic-unsent-child");
        let (_, parent) = ledger
            .reserve_session_request(&key, OPERATION, &"b".repeat(64), &intent)
            .unwrap();
        record_creation(
            &ledger,
            &id,
            &json!({"request_id":id,"session":session}),
            "external_created",
        );
        let recover = |operation: &str, args: Value| {
            assert_eq!(operation, "request.reconcile");
            assert_eq!(args["request_id"], id);
            let creation = json!({"request_id":id,"session":session});
            ledger
                .update_session_request(&id, "external_created", "accepted", &creation)
                .unwrap();
            Ok(creation)
        };
        let readonly = readback(&ledger, &parent, &id, false, &recover).unwrap();
        assert_eq!(readonly["state"], "waiting");
        let result = readback(&ledger, &parent, &id, true, &recover).unwrap();
        assert_eq!(result["state"], "rejected");
        assert_eq!(
            result["creation"]["session"]["session_id"],
            session.session_id
        );
        assert_eq!(result["reason"], "SESSION_FIRST_SEND_INTERRUPTED");
        assert!(ledger
            .session_request("deterministic-unsent-child")
            .unwrap()
            .is_none());
    }
}

pub(crate) fn invoke(
    operation: &str,
    value: Value,
    gateway: impl Fn(&str, Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let ledger = managed_ledger()?;
    if operation == OPERATION {
        let input: Input = serde_json::from_value(value).map_err(|_| "SESSION_REQUEST_INVALID")?;
        let key = key(&input.request_id)?;
        let _lock = switch_executor::lock(&key).map_err(|error| error.to_string())?;
        return submit(&ledger, &key, input, &gateway);
    }
    let query: ReadInput = serde_json::from_value(value).map_err(|_| "SESSION_REQUEST_INVALID")?;
    let key = key(&query.request_id)?;
    let checked = operation == "first-send.check";
    let _lock = checked
        .then(|| switch_executor::lock(&key))
        .transpose()
        .map_err(|error| error.to_string())?;
    if let Some(parent) = lookup(&ledger, &key)? {
        return readback(&ledger, &parent, &query.request_id, checked, &gateway);
    }
    Err("SESSION_REQUEST_NOT_FOUND".into())
}
