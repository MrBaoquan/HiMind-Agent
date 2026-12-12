//! On-demand, read-only native model metadata. Never return configuration or cached hints.
use super::runtime::control::SessionRuntimeReference;
use serde_json::{json, Value};

fn identifier(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 256
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.:/+".contains(&c))
    })
}

fn model(value: &Value, provider_key: &str, effort_key: &str) -> Option<Value> {
    let name = identifier(&value["model"])?;
    Some(json!({
        "model":name,
        "provider":identifier(&value[provider_key]),
        "reasoning_effort":identifier(&value[effort_key])
    }))
}

fn projection(
    current: Option<Value>,
    last: Option<Value>,
    default: Option<Value>,
    source: &str,
) -> Value {
    let state = match (current.is_some(), default.is_some()) {
        (true, true) => "ready",
        (false, false) => "unavailable",
        _ => "partial",
    };
    json!({
        "state":state,"current_model":current,"current_source":source,
        "last_used_model":last,"new_conversation_default":default,"can_change_model":false
    })
}

fn dsh_model(value: &Value) -> Option<Value> {
    identifier(&value["provider"])?;
    model(value, "provider", "reasoningEffort")
}

pub(super) fn codex(config: Option<&Value>, thread: Option<&Value>) -> Value {
    let default =
        config.and_then(|v| model(&v["config"], "model_provider", "model_reasoning_effort"));
    let current = thread.and_then(|v| model(v, "modelProvider", "reasoningEffort"));
    let source = if current.is_some() {
        "native_configuration"
    } else {
        "unknown"
    };
    // Thread.model is loaded/persisted configuration, not per-turn model telemetry.
    projection(current, None, default, source)
}

fn dsh(catalog: Option<&Value>, session: Option<&Value>) -> Value {
    let default = catalog.and_then(|v| dsh_model(&v["default"]));
    let selection = session
        .filter(|v| v["kind"] == "sequenced" && v["asOfSeq"].as_i64().is_some_and(|seq| seq >= -1))
        .and_then(|v| v["values"]["modelSelection"].as_object());
    let last = selection
        .and_then(|v| v.get("lastUsed"))
        .and_then(dsh_model);
    let next = selection.and_then(|v| v.get("next"));
    let current = next.and_then(dsh_model);
    let (current, source) = if current.is_some() {
        (current, "session_selection")
    } else if next.is_some_and(Value::is_null) && default.is_some() {
        (default.clone(), "executor_default")
    } else {
        (None, "unknown")
    };
    projection(current, last, default, source)
}

/// Persisted host observations only. Reading never discovers, launches or
/// rebinds an executable, and does not claim present availability or login.
pub(super) fn executor_record(
    ledger: &crate::store::local_runs::LocalRunLedger,
    session_id: &str,
) -> Value {
    match ledger.session_executor_binding(session_id) {
        Ok(Some(binding)) => json!({"state":"bound","binding":binding}),
        Ok(None) => json!({"state":"unbound"}),
        Err(_) => json!({"state":"unavailable"}),
    }
}

pub(super) fn read(reference: &SessionRuntimeReference) -> Value {
    read_with_model_refresh(reference, false)
}

pub(super) fn read_with_model_refresh(reference: &SessionRuntimeReference, refresh: bool) -> Value {
    let workspace = reference.workspace_ref.as_deref().unwrap_or_default();
    let mut catalog_error = None;
    let mut result = match reference.runtime_provider.as_str() {
        crate::runtime::PROVIDER_BUILTIN => Some(projection(None, None, None, "retired")),
        crate::runtime::PROVIDER_CODEX => {
            super::runtime::codex::read_settings(workspace, &reference.session_id).ok()
        }
        super::runtime::deepseek_harness::PROVIDER => {
            super::runtime::deepseek_harness::read_settings(workspace, &reference.session_id).ok()
        }
        crate::runtime::acp::managed::WORKBUDDY_PROVIDER
        | crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER => {
            let backend = if reference.runtime_provider
                == crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER
            {
                crate::runtime::acp::managed::Backend::Antigravity
            } else {
                crate::runtime::acp::managed::Backend::WorkBuddy
            };
            match super::runtime::deepseek_harness::read_settings_for(
                backend,
                workspace,
                &reference.session_id,
            ) {
                Ok(settings) => Some(settings),
                Err(error) => {
                    catalog_error = Some(error);
                    None
                }
            }
        }
        crate::runtime::acp::managed::OPENCODE_PROVIDER => {
            let observed = if refresh {
                super::runtime::deepseek_harness::read_opencode_model_settings(
                    workspace,
                    &reference.session_id,
                )
            } else {
                super::runtime::deepseek_harness::read_settings_for(
                    crate::runtime::acp::managed::Backend::OpenCode,
                    workspace,
                    &reference.session_id,
                )
            };
            match observed {
                Ok(settings) => Some(settings),
                Err(error) => {
                    catalog_error = Some(error);
                    None
                }
            }
        }
        _ => None,
    }
    .unwrap_or_else(|| projection(None, None, None, "unknown"));
    result["session_id"] = json!(reference.session_id);
    if let Some(error) = catalog_error {
        let ledger = crate::store::local_runs::LocalRunLedger::open_default().ok();
        result["catalog_error"] = json!(if ledger
            .as_ref()
            .is_some_and(|ledger| { super::provider::runtime_repair_required(ledger, reference) })
        {
            "OPENCODE_EXECUTOR_REPAIR_REQUIRED".to_owned()
        } else {
            error
        });
    }
    result["runtime_provider"] = json!(reference.runtime_provider);
    result["executor"] = crate::store::local_runs::LocalRunLedger::open_default()
        .map(|ledger| executor_record(&ledger, &reference.session_id))
        .unwrap_or_else(|_| json!({"state":"unavailable"}));
    result["observed_at"] = json!(crate::app::builtin_ai_proxy::unix_millis().to_string());
    result["execution_access"] = json!(match reference.runtime_provider.as_str() {
        crate::runtime::PROVIDER_CODEX => crate::store::local_runs::LocalRunLedger::open_default()
            .and_then(|ledger| ledger.session_execution_access(&reference.session_id))
            .map(|access| access.unwrap_or_else(|| "text_suggestions".into()))
            .unwrap_or_else(|_| "unavailable".into()),
        super::runtime::claude::PROVIDER =>
            crate::store::local_runs::LocalRunLedger::open_default()
                .and_then(|ledger| ledger.session_execution_access(&reference.session_id))
                .map(|access| access
                    .unwrap_or_else(|| super::runtime::claude::EXECUTION_ACCESS.into()))
                .unwrap_or_else(|_| "unavailable".into()),
        super::runtime::deepseek_harness::PROVIDER
        | crate::runtime::acp::managed::OPENCODE_PROVIDER
        | crate::runtime::acp::managed::WORKBUDDY_PROVIDER
        | crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER =>
            crate::store::local_runs::LocalRunLedger::open_default()
                .and_then(|ledger| ledger.session_execution_access(&reference.session_id))
                .map(|access| access
                    .unwrap_or_else(|| super::runtime::deepseek_harness::EXECUTION_ACCESS.into()))
                .unwrap_or_else(|_| "unavailable".into()),
        crate::runtime::PROVIDER_BUILTIN => "read_only_history".into(),
        _ => "native_runtime".into(),
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_model_configuration_and_creation_default_are_independent_and_whitelisted() {
        let result = codex(
            Some(
                &json!({"config":{"model":"new-model","model_provider":"new-route","api_key":"secret","model_reasoning_effort":"high"},"layers":[{"secret":"hidden"}]}),
            ),
            Some(
                &json!({"model":"existing-model","modelProvider":"old-route","reasoningEffort":"low","turns":[{"secret":"hidden"}]}),
            ),
        );
        assert_eq!(result["state"], "ready");
        assert_eq!(result["current_model"]["model"], "existing-model");
        assert_eq!(result["current_source"], "native_configuration");
        assert_eq!(result["new_conversation_default"]["model"], "new-model");
        assert!(result["last_used_model"].is_null());
        assert!(!result.to_string().contains("secret"));
        assert!(!result.to_string().contains("hidden"));
    }

    #[test]
    fn unknown_native_model_never_falls_back_to_personal_configuration() {
        let result = codex(
            Some(&json!({"config":{"model":"new-model"}})),
            Some(&json!({"model":null,"modelProvider":"old-route"})),
        );
        assert_eq!(result["state"], "partial");
        assert!(result["current_model"].is_null());
        assert_eq!(result["current_source"], "unknown");
        assert_eq!(codex(None, None)["state"], "unavailable");
    }

    #[test]
    fn dsh_distinguishes_next_model_last_request_and_new_default() {
        let catalog = json!({"default":{"provider":"route","model":"new-default"}});
        let session = json!({"kind":"sequenced","asOfSeq":7,"values":{"modelSelection":{"next":{"provider":"old-route","model":"current"},"lastUsed":{"provider":"old-route","model":"previous"}}}});
        let result = dsh(Some(&catalog), Some(&session));
        assert_eq!(result["current_model"]["model"], "current");
        assert_eq!(result["last_used_model"]["model"], "previous");
        assert_eq!(result["new_conversation_default"]["model"], "new-default");
        assert_eq!(result["current_source"], "session_selection");
    }

    #[test]
    fn dsh_null_selection_inherits_only_with_an_exact_projection() {
        let catalog = json!({"default":{"provider":"route","model":"new-default"}});
        let session = json!({"kind":"sequenced","asOfSeq":-1,"values":{"modelSelection":{"next":null,"lastUsed":null}}});
        assert_eq!(
            dsh(Some(&catalog), Some(&session))["current_source"],
            "executor_default"
        );
        for kind in ["cached", "migration-required"] {
            let mut cached = session.clone();
            cached["kind"] = json!(kind);
            assert!(dsh(Some(&catalog), Some(&cached))["current_model"].is_null());
        }
        assert!(dsh(Some(&catalog), None)["current_model"].is_null());
        assert!(dsh(None, Some(&session))["current_model"].is_null());
        assert!(dsh(
            Some(&catalog),
            Some(&json!({"kind":"sequenced","values":{}}))
        )["current_model"]
            .is_null());
    }

    #[test]
    fn identifiers_are_bounded_and_malformed_values_are_not_displayed() {
        for value in [
            json!(""),
            json!("unsafe\nidentifier"),
            json!("<model>"),
            json!("x".repeat(257)),
            json!(17),
        ] {
            assert!(model(&json!({"model":value}), "provider", "effort").is_none());
        }
        assert!(dsh(None, Some(&json!({"kind":"sequenced","asOfSeq":0,"values":{"modelSelection":{"next":{},"lastUsed":null}}})))["current_model"].is_null());
    }
}
