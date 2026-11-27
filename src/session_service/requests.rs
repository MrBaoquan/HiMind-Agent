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

fn request_id(supplied: Option<&str>) -> Result<String, String> {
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

pub(super) fn send(
    ledger: &LocalRunLedger,
    reference: &SessionRuntimeReference,
    content: &str,
    supplied: Option<&str>,
    file_grant_id: Option<&str>,
    image_grant_id: Option<&str>,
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
    let outcome = if file_grant_id.is_some()
        && reference.runtime_provider != super::runtime::claude::PROVIDER
    {
        Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into())
    } else if image_grant_id.is_some()
        && (file_grant_id.is_some() || reference.runtime_provider != crate::runtime::PROVIDER_CODEX)
    {
        Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into())
    } else if let Some(grant) = image_grant_id {
        match super::runtime::codex_images::take(&reference.session_id, grant) {
            Ok(image) => {
                let payload =
                    json!({"content":content,"request_id":provider_id,"image_data":image});
                super::provider::command(reference, "message.inject", &payload)
            }
            Err(error) => Err(error.into()),
        }
    } else {
        let mut payload = json!({"content":content,"request_id":provider_id});
        if let Some(grant) = file_grant_id {
            payload["file_grant_id"] = json!(grant);
        }
        super::provider::command(reference, "message.inject", &payload)
    };
    match outcome {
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
                    | "CODEX_AUTH_REQUIRED"
                    | "CODEX_THREAD_UNAVAILABLE"
                    | "CODEX_RUNTIME_UNAVAILABLE"
                    | "CODEX_EXECUTION_ACCESS_INVALID"
                    | "CODEX_EXECUTION_ACCESS_UNAVAILABLE"
                    | "CODEX_WORKSPACE_WRITE_BUSY"
                    | "CODEX_CONTROL_CLOSED"
                    | "OPENCODE_RUNTIME_UNAVAILABLE"
                    | "OPENCODE_PROFILE_UNAVAILABLE"
                    | "CLAUDE_RUNTIME_UNAVAILABLE"
                    | "CLAUDE_EXECUTION_ACCESS_INVALID"
                    | "CLAUDE_EXECUTION_ACCESS_UNAVAILABLE"
                    | "CLAUDE_FILE_GRANT_MODE_MISMATCH"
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
                    | "DEEPSEEK_HARNESS_EXECUTION_ACCESS_INVALID"
                    | "DEEPSEEK_HARNESS_EXECUTION_ACCESS_UNAVAILABLE"
                    | "DEEPSEEK_HARNESS_WORKSPACE_WRITE_BUSY"
                    | "DEEPSEEK_HARNESS_OWNER_BUSY"
                    | "DEEPSEEK_HARNESS_TURN_RECOVERY_REQUIRED"
                    | "SESSION_EXECUTION_ACCESS_IMMUTABLE"
                    | "SESSION_EXECUTOR_UNBOUND"
                    | "SESSION_EXECUTOR_BINDING_INVALID"
                    | "SESSION_EXECUTOR_BINDING_CONFLICT"
                    | "SESSION_EXECUTOR_EXECUTABLE_UNAVAILABLE"
                    | "SESSION_EXECUTOR_EXECUTABLE_CHANGED"
                    | "CODEX_IMAGE_INVALID"
                    | "CODEX_IMAGE_SELECTION_EXPIRED"
                    | "CODEX_IMAGE_MESSAGE_TOO_LONG"
                    | "SESSION_WORKSPACE_MISMATCH"
                    | "SESSION_RUNTIME_PROVIDER_UNSUPPORTED"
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
    if record.state == "accepted" {
        return Ok(record.payload);
    }
    if record.operation == "create" && record.state == "external_created" {
        return finish_create(ledger, id, &record.payload);
    }
    if record.operation != "send" || !matches!(record.state.as_str(), "prepared" | "indeterminate")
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
    let mut observed = false;
    let mut observed_turn = None;
    if reference.runtime_provider == crate::runtime::PROVIDER_BUILTIN {
        return Err("SESSION_RUNTIME_RETIRED".into());
    }
    if !observed {
        super::provider::reconcile(ledger, &reference)?;
        let mut after = 0;
        for _ in 0..50 {
            let (events, more) = ledger
                .list_session_events(session_id, after, 200)
                .map_err(|e| e.to_string())?;
            let found = events.iter().find(|event| {
                event.event.event_type == "message.user"
                    && event
                        .event
                        .payload
                        .get("request_id")
                        .and_then(Value::as_str)
                        == Some(provider_id)
            });
            observed = found.is_some();
            observed_turn = found.and_then(|e| e.event.turn_id.clone());
            if observed || !more {
                break;
            }
            after = events.last().map(|e| e.sequence).unwrap_or(after);
        }
    }
    if observed {
        let mut response = receipt(&reference, id);
        if let Some(turn) = observed_turn {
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
