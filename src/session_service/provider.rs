//! Provider routing shared by workspace, MCP and extension session consumers.
use super::runtime;
use crate::runtime::acp::managed::{
    Backend, ANTIGRAVITY_PROVIDER, OPENCODE_PROVIDER, WORKBUDDY_PROVIDER,
};
use crate::store::local_runs::session_executor::SessionExecutorBinding;
use serde_json::{json, Value};

pub(super) fn supported(provider: &str) -> bool {
    matches!(
        provider,
        crate::runtime::PROVIDER_BUILTIN
            | crate::runtime::PROVIDER_CODEX
            | runtime::claude::PROVIDER
            | runtime::deepseek_harness::PROVIDER
            | OPENCODE_PROVIDER
            | WORKBUDDY_PROVIDER
            | ANTIGRAVITY_PROVIDER
    )
}

pub(super) fn supports_queue(provider: &str) -> bool {
    supported(provider) && provider != crate::runtime::PROVIDER_BUILTIN
}

pub(super) fn owner_available(reference: &runtime::control::SessionRuntimeReference) -> bool {
    let Some(workspace) = reference.workspace_ref.as_deref() else {
        return false;
    };
    if let Some(backend) = Backend::for_provider(&reference.runtime_provider) {
        return runtime::deepseek_harness::owner_available(
            backend,
            workspace,
            &reference.session_id,
        );
    }
    runtime::controller::is_available(&reference.runtime_provider, workspace)
}

pub(super) enum Prepared {
    Codex(String),
    Claude(String),
    Acp(Backend, String, String),
}

pub(super) struct Created {
    pub native_id: String,
    pub executor: Option<crate::store::local_runs::session_executor::SessionExecutorBinding>,
}

fn codex_request(
    operation: &str,
    session_id: Option<String>,
    payload: &Value,
) -> runtime::codex::Request {
    runtime::codex::Request {
        operation: operation.into(),
        session_id,
        content: payload
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string),
        request_id: payload
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        expected_turn_id: payload
            .get("expected_turn_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        image_data: payload
            .get("image_data")
            .and_then(Value::as_str)
            .map(str::to_string),
        model_id: payload
            .get("model_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        reasoning_effort: payload["reasoning_effort"].as_str().map(str::to_owned),
        execution_access: payload
            .get("execution_access")
            .and_then(Value::as_str)
            .map(str::to_owned),
        skill_references: payload.get("skill_references").cloned(),
        service_route: None,
        expected_executor: None,
    }
}

fn claude_request(
    operation: &str,
    session_id: Option<String>,
    payload: &Value,
) -> runtime::claude::Request {
    let string = |key: &str| payload[key].as_str().map(str::to_owned);
    runtime::claude::Request {
        operation: operation.into(),
        session_id,
        content: string("content"),
        request_id: string("request_id"),
        expected_turn_id: string("expected_turn_id"),
        file_grant_id: string("file_grant_id"),
        skill_references: payload.get("skill_references").cloned(),
    }
}

fn deepseek_request(
    operation: &str,
    session_id: Option<String>,
    payload: &Value,
) -> runtime::deepseek_harness::Request {
    let string = |key: &str| payload[key].as_str().map(str::to_owned);
    runtime::deepseek_harness::Request {
        operation: operation.into(),
        session_id,
        content: string("content"),
        request_id: string("request_id"),
        expected_turn_id: string("expected_turn_id"),
        model_id: string("model_id"),
        execution_access: string("execution_access"),
        catalog_revision: string("catalog_revision"),
        expected_executor: None,
        service_route: None,
    }
}

pub(super) fn set_model(
    reference: &runtime::control::SessionRuntimeReference,
    model_id: &str,
) -> Result<Value, String> {
    let backend = Backend::for_provider(&reference.runtime_provider)
        .ok_or("SESSION_RUNTIME_PROVIDER_UNSUPPORTED")?;
    runtime::deepseek_harness::call_for(
        backend,
        reference
            .workspace_ref
            .as_deref()
            .ok_or("SESSION_WORKSPACE_REQUIRED")?,
        deepseek_request(
            "set_model",
            Some(reference.session_id.clone()),
            &json!({"model_id":model_id}),
        ),
    )
}

pub(super) fn skill_catalog(
    provider: &str,
    workspace: &str,
    force_reload: bool,
    select_id: Option<&str>,
    binding: Option<&SessionExecutorBinding>,
) -> Result<Value, String> {
    if provider != crate::runtime::PROVIDER_CODEX {
        return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
    }
    let mut request = codex_request(
        if select_id.is_some() {
            "skills.select"
        } else if force_reload {
            "skills.refresh"
        } else {
            "skills.list"
        },
        None,
        &json!({"content":select_id}),
    );
    request.expected_executor = binding.cloned();
    runtime::codex::call(workspace, request)
}

pub(super) fn prepare(provider: &str, workspace: &str) -> Result<Prepared, String> {
    prepare_instance(provider, workspace, None)
}

pub(super) fn validate_instance(provider: &str, instance: Option<&str>) -> Result<(), String> {
    let Some(instance) = instance else {
        return Ok(());
    };
    if let Some(backend) = Backend::for_provider(provider) {
        crate::runtime::acp::managed::selected_instance(backend, Some(instance))?;
        Ok(())
    } else if supported(provider) && instance == provider {
        Ok(())
    } else {
        Err("SESSION_EXECUTOR_INSTANCE_UNSUPPORTED".into())
    }
}

pub(super) fn prepare_instance(
    provider: &str,
    workspace: &str,
    instance: Option<&str>,
) -> Result<Prepared, String> {
    validate_instance(provider, instance)?;
    match provider {
        crate::runtime::PROVIDER_BUILTIN => Err("SESSION_RUNTIME_RETIRED".into()),
        crate::runtime::PROVIDER_CODEX => {
            runtime::codex::call(workspace, codex_request("probe", None, &json!({})))?;
            Ok(Prepared::Codex(workspace.into()))
        }
        runtime::claude::PROVIDER => {
            runtime::claude::call(workspace, claude_request("probe", None, &Value::Null))?;
            Ok(Prepared::Claude(workspace.into()))
        }
        runtime::deepseek_harness::PROVIDER
        | OPENCODE_PROVIDER
        | WORKBUDDY_PROVIDER
        | ANTIGRAVITY_PROVIDER => {
            let backend =
                Backend::for_provider(provider).ok_or("SESSION_RUNTIME_PROVIDER_UNSUPPORTED")?;
            let instance = crate::runtime::acp::managed::selected_instance(backend, instance)?;
            runtime::deepseek_harness::call_for_instance(
                backend,
                workspace,
                deepseek_request("probe", None, &Value::Null),
                Some(&instance),
            )?;
            Ok(Prepared::Acp(backend, workspace.into(), instance))
        }
        _ => Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into()),
    }
}

pub(super) fn creation_access(
    provider: &str,
    value: Option<&str>,
) -> Result<Option<String>, String> {
    match provider {
        crate::runtime::PROVIDER_CODEX => runtime::codex::creation_access(value),
        runtime::claude::PROVIDER => runtime::claude::creation_access(value),
        runtime::deepseek_harness::PROVIDER => runtime::deepseek_harness::creation_access(value),
        OPENCODE_PROVIDER => {
            runtime::deepseek_harness::creation_access_for(Backend::OpenCode, value)
        }
        WORKBUDDY_PROVIDER => {
            runtime::deepseek_harness::creation_access_for(Backend::WorkBuddy, value)
        }
        ANTIGRAVITY_PROVIDER => {
            runtime::deepseek_harness::creation_access_for(Backend::Antigravity, value)
        }
        _ if value.is_none() => Ok(None),
        _ => Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into()),
    }
}

pub(super) fn switch_target(
    provider: &str,
    workspace: &str,
    access: &str,
) -> Result<SessionExecutorBinding, String> {
    let value = match provider {
        crate::runtime::PROVIDER_CODEX => {
            runtime::codex::call(workspace, codex_request("probe", None, &Value::Null))?
        }
        runtime::claude::PROVIDER => runtime::claude::switch_binding(workspace, access)?,
        OPENCODE_PROVIDER | WORKBUDDY_PROVIDER | runtime::deepseek_harness::PROVIDER => {
            runtime::deepseek_harness::call_for(
                Backend::for_provider(provider).ok_or("SESSION_SWITCH_UNAVAILABLE")?,
                workspace,
                deepseek_request("probe", None, &json!({"execution_access":access})),
            )?
        }
        _ => return Err("SESSION_SWITCH_UNAVAILABLE".into()),
    };
    let binding: SessionExecutorBinding = serde_json::from_value(value["executor_binding"].clone())
        .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?;
    binding.validate(provider)?;
    Ok(binding)
}

pub(super) fn create(
    prepared: Prepared,
    execution_access: Option<&str>,
    plugin_proposal: bool,
    route: Option<&super::service_routes::ServiceRoute>,
) -> Result<Created, String> {
    create_bound(
        prepared,
        execution_access,
        plugin_proposal,
        route,
        None,
        None,
    )
}

pub(super) fn create_bound(
    prepared: Prepared,
    execution_access: Option<&str>,
    plugin_proposal: bool,
    route: Option<&super::service_routes::ServiceRoute>,
    expected: Option<&SessionExecutorBinding>,
    switch_create_request: Option<&str>,
) -> Result<Created, String> {
    if route.is_some()
        && (plugin_proposal
            || !matches!(
                &prepared,
                Prepared::Codex(_) | Prepared::Acp(Backend::WorkBuddy, ..)
            ))
    {
        return Err("SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED".into());
    }
    match prepared {
        Prepared::Codex(workspace) => {
            let mut request = codex_request(
                if plugin_proposal {
                    "create-plugin-proposal"
                } else {
                    "create"
                },
                None,
                &json!({"execution_access":execution_access,"request_id":switch_create_request}),
            );
            request.service_route = route.cloned();
            request.expected_executor = expected.cloned();
            let value = runtime::codex::call(&workspace, request)?;
            let native_id = value["provider_session_id"]
                .as_str()
                .ok_or("CODEX_THREAD_INVALID")?
                .to_owned();
            let executor: crate::store::local_runs::session_executor::SessionExecutorBinding =
                serde_json::from_value(value["executor_binding"].clone())
                    .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?;
            executor.validate(crate::runtime::PROVIDER_CODEX)?;
            Ok(Created {
                native_id,
                executor: Some(executor),
            })
        }
        // Claude's first native input uses the reserved UUID. Creation itself
        // sends no model request and does not import an existing transcript.
        Prepared::Claude(workspace) => {
            let value = if let Some(expected) = expected {
                runtime::claude::create_with_binding(&workspace, execution_access, Some(expected))?
            } else {
                runtime::claude::create(&workspace, execution_access)?
            };
            let native_id = value["provider_session_id"]
                .as_str()
                .ok_or("CLAUDE_REQUEST_INVALID")?
                .to_owned();
            let executor: crate::store::local_runs::session_executor::SessionExecutorBinding =
                serde_json::from_value(value["executor_binding"].clone())
                    .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?;
            executor.validate(runtime::claude::PROVIDER)?;
            Ok(Created {
                native_id,
                executor: Some(executor),
            })
        }
        Prepared::Acp(backend, workspace, instance) => {
            let mut request = deepseek_request(
                "create",
                None,
                &json!({"execution_access":execution_access,"request_id":switch_create_request}),
            );
            request.expected_executor = expected.cloned();
            request.service_route = route.cloned();
            let value = runtime::deepseek_harness::call_for_instance(
                backend,
                &workspace,
                request,
                Some(&instance),
            )?;
            let native_id = value
                .get("provider_session_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| backend.error("DEEPSEEK_HARNESS_SESSION_INVALID".into()))?;
            let executor: crate::store::local_runs::session_executor::SessionExecutorBinding =
                serde_json::from_value(value["executor_binding"].clone())
                    .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?;
            executor.validate(backend.provider())?;
            Ok(Created {
                native_id,
                executor: Some(executor),
            })
        }
    }
}

struct CodexAdapter;
impl runtime::control::SessionRuntimeAdapter for CodexAdapter {
    fn provider(&self) -> &str {
        crate::runtime::PROVIDER_CODEX
    }
    fn execute(
        &self,
        command: &runtime::control::SessionRuntimeCommand<'_>,
    ) -> runtime::control::SessionControlOutcome {
        use runtime::control::SessionControlOutcome as Outcome;
        let operation = match command.command_type {
            "message.inject" => "send",
            "tools.inspect" => "tools.inspect",
            "message.steer" => "steer",
            "session.snapshot" => "snapshot",
            "session.interrupt" => "interrupt",
            "context.compact" => "compact",
            "session.side_chat" => "side_chat",
            "session.fork" => "native_fork",
            "session.revert" => "native_revert",
            "session.revert.check" => "native_revert_check",
            _ => return Outcome::Unsupported("SESSION_COMMAND_UNSUPPORTED".into()),
        };
        let Some(workspace) = command.session.workspace_ref.as_deref() else {
            return Outcome::Failed("SESSION_WORKSPACE_REQUIRED".into());
        };
        let mut request = codex_request(
            operation,
            Some(command.session.session_id.clone()),
            command.payload,
        );
        if let Some(route) = command
            .payload
            .get("service_route")
            .filter(|route| !route.is_null())
        {
            match serde_json::from_value(route.clone()) {
                Ok(route) if operation == "send" => request.service_route = Some(route),
                _ => return Outcome::Failed("SESSION_AI_SERVICE_INVALID".into()),
            }
        }
        match runtime::codex::call(workspace, request) {
            Ok(value) => Outcome::Succeeded(if operation == "snapshot" {
                json!({"result":{"ok":true,"value":value}})
            } else {
                value
            }),
            Err(error) => Outcome::Failed(error),
        }
    }
}

pub(super) fn command(
    reference: &runtime::control::SessionRuntimeReference,
    command_type: &str,
    payload: &Value,
) -> Result<Value, String> {
    let workspace = reference
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    match reference.runtime_provider.as_str() {
        crate::runtime::PROVIDER_BUILTIN => Err("SESSION_RUNTIME_RETIRED".into()),
        crate::runtime::PROVIDER_CODEX => {
            match runtime::control::dispatch(
                &CodexAdapter,
                &runtime::control::SessionRuntimeCommand {
                    session: reference,
                    command_type,
                    payload,
                },
            ) {
                runtime::control::SessionControlOutcome::Succeeded(value) => Ok(value),
                runtime::control::SessionControlOutcome::Failed(error)
                | runtime::control::SessionControlOutcome::Unsupported(error)
                | runtime::control::SessionControlOutcome::Deferred(error) => Err(error),
            }
        }
        runtime::claude::PROVIDER => {
            let operation = match command_type {
                "message.inject" => "send",
                "session.interrupt" => "interrupt",
                _ => return Err("SESSION_COMMAND_UNSUPPORTED".into()),
            };
            runtime::claude::call(
                workspace,
                claude_request(operation, Some(reference.session_id.clone()), payload),
            )
        }
        runtime::deepseek_harness::PROVIDER
        | OPENCODE_PROVIDER
        | WORKBUDDY_PROVIDER
        | ANTIGRAVITY_PROVIDER => {
            let operation = match command_type {
                "message.inject" => "send",
                "session.interrupt" => "interrupt",
                "native.commands" => "commands",
                "native.command" => "command",
                _ => return Err("SESSION_COMMAND_UNSUPPORTED".into()),
            };
            runtime::deepseek_harness::call_for(
                Backend::for_provider(&reference.runtime_provider)
                    .ok_or("SESSION_RUNTIME_PROVIDER_UNSUPPORTED")?,
                workspace,
                deepseek_request(operation, Some(reference.session_id.clone()), payload),
            )
        }
        _ => Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into()),
    }
}

pub(super) fn reconnect(
    ledger: &crate::store::local_runs::LocalRunLedger,
    reference: &runtime::control::SessionRuntimeReference,
) -> Result<Value, String> {
    if reference.runtime_provider != runtime::deepseek_harness::PROVIDER {
        return reconcile(ledger, reference);
    }
    let workspace = reference
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    runtime::deepseek_harness::call(
        workspace,
        deepseek_request(
            "reconnect",
            Some(reference.session_id.clone()),
            &Value::Null,
        ),
    )
}

pub(super) fn change_opencode_access(
    reference: &runtime::control::SessionRuntimeReference,
    execution_access: &str,
) -> Result<Value, String> {
    let workspace = reference
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    runtime::deepseek_harness::call_for(
        Backend::OpenCode,
        workspace,
        deepseek_request(
            "change_access",
            Some(reference.session_id.clone()),
            &json!({"execution_access":execution_access}),
        ),
    )
}

pub(super) fn repair_executor(
    reference: &runtime::control::SessionRuntimeReference,
) -> Result<Value, String> {
    if reference.runtime_provider != OPENCODE_PROVIDER {
        return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
    }
    let workspace = reference
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    runtime::deepseek_harness::call_for(
        Backend::OpenCode,
        workspace,
        deepseek_request(
            "repair_executor",
            Some(reference.session_id.clone()),
            &Value::Null,
        ),
    )
}

pub(super) fn runtime_repair_required(
    ledger: &crate::store::local_runs::LocalRunLedger,
    reference: &runtime::control::SessionRuntimeReference,
) -> bool {
    reference.runtime_provider == OPENCODE_PROVIDER
        && ledger
            .session_executor_binding(&reference.session_id)
            .ok()
            .flatten()
            .is_some_and(|binding| {
                let previous = &binding.instance.executable;
                if previous.is_file() {
                    return false;
                }
                crate::runtime::acp::managed::Installation::discover_instance(
                    Backend::OpenCode,
                    Some(&binding.instance.instance_id),
                )
                .ok()
                .is_some_and(|installation| {
                    installation
                        .resolved_opencode_executable()
                        .is_some_and(|candidate| {
                            installation.allows_desktop_migration(previous, candidate)
                        })
                })
            })
}

pub(super) fn reconcile(
    _ledger: &crate::store::local_runs::LocalRunLedger,
    reference: &runtime::control::SessionRuntimeReference,
) -> Result<Value, String> {
    let workspace = reference
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    match reference.runtime_provider.as_str() {
        crate::runtime::PROVIDER_BUILTIN => Err("SESSION_RUNTIME_RETIRED".into()),
        crate::runtime::PROVIDER_CODEX => runtime::codex::call(
            workspace,
            codex_request("reconcile", Some(reference.session_id.clone()), &json!({})),
        ),
        runtime::claude::PROVIDER => runtime::claude::call(
            workspace,
            claude_request(
                "reconcile",
                Some(reference.session_id.clone()),
                &Value::Null,
            ),
        ),
        runtime::deepseek_harness::PROVIDER
        | OPENCODE_PROVIDER
        | WORKBUDDY_PROVIDER
        | ANTIGRAVITY_PROVIDER => runtime::deepseek_harness::call_for(
            Backend::for_provider(&reference.runtime_provider)
                .ok_or("SESSION_RUNTIME_PROVIDER_UNSUPPORTED")?,
            workspace,
            deepseek_request(
                "reconcile",
                Some(reference.session_id.clone()),
                &Value::Null,
            ),
        ),
        _ => Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into()),
    }
}

/// Presentation is shared by desktop and the controlled plugin bridge. It is
/// ephemeral and never establishes delivery or a durable terminal outcome.
pub(super) fn preview(reference: &runtime::control::SessionRuntimeReference) -> Value {
    let Some(workspace) = reference.workspace_ref.as_deref() else {
        return Value::Null;
    };
    let id = &reference.session_id;
    let current = match reference.runtime_provider.as_str() {
        crate::runtime::PROVIDER_CODEX => runtime::codex::read_preview(workspace, id),
        runtime::claude::PROVIDER => runtime::claude::read_preview(workspace, id),
        runtime::deepseek_harness::PROVIDER => {
            runtime::deepseek_harness::read_preview(workspace, id)
        }
        OPENCODE_PROVIDER => {
            runtime::deepseek_harness::read_preview_for(Backend::OpenCode, workspace, id)
        }
        WORKBUDDY_PROVIDER => {
            runtime::deepseek_harness::read_preview_for(Backend::WorkBuddy, workspace, id)
        }
        ANTIGRAVITY_PROVIDER => {
            runtime::deepseek_harness::read_preview_for(Backend::Antigravity, workspace, id)
        }
        _ => None,
    };
    json!(current)
}

#[cfg(test)]
mod retirement_tests {
    use super::*;

    #[test]
    fn historical_provider_is_readable_but_cannot_prepare_a_new_session() {
        assert!(supported(crate::runtime::PROVIDER_BUILTIN));
        assert!(
            matches!(prepare(crate::runtime::PROVIDER_BUILTIN, "unused"), Err(error) if error == "SESSION_RUNTIME_RETIRED")
        );
    }
}
