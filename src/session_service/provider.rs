//! Provider routing shared by workspace, MCP and extension session consumers.
use super::runtime;
use serde_json::{json, Value};

pub(super) fn supported(provider: &str) -> bool {
    matches!(
        provider,
        crate::runtime::PROVIDER_BUILTIN
            | crate::runtime::PROVIDER_CODEX
            | runtime::claude::PROVIDER
            | runtime::deepseek_harness::PROVIDER
    )
}

pub(super) enum Prepared {
    Codex(String),
    Claude,
    DeepSeekHarness(String),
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
        execution_access: payload
            .get("execution_access")
            .and_then(Value::as_str)
            .map(str::to_owned),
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
    }
}

pub(super) fn set_model(
    reference: &runtime::control::SessionRuntimeReference,
    model_id: &str,
) -> Result<Value, String> {
    if reference.runtime_provider != runtime::deepseek_harness::PROVIDER {
        return Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into());
    }
    runtime::deepseek_harness::call(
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

pub(super) fn prepare(provider: &str, workspace: &str) -> Result<Prepared, String> {
    match provider {
        crate::runtime::PROVIDER_BUILTIN => Err("SESSION_RUNTIME_RETIRED".into()),
        crate::runtime::PROVIDER_CODEX => {
            runtime::codex::call(workspace, codex_request("probe", None, &json!({})))?;
            Ok(Prepared::Codex(workspace.into()))
        }
        runtime::claude::PROVIDER => {
            runtime::claude::call(workspace, claude_request("probe", None, &Value::Null))?;
            Ok(Prepared::Claude)
        }
        runtime::deepseek_harness::PROVIDER => {
            runtime::deepseek_harness::call(
                workspace,
                deepseek_request("probe", None, &Value::Null),
            )?;
            Ok(Prepared::DeepSeekHarness(workspace.into()))
        }
        _ => Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into()),
    }
}

pub(super) fn create(prepared: Prepared, execution_access: Option<&str>) -> Result<String, String> {
    match prepared {
        Prepared::Codex(workspace) => runtime::codex::call(
            &workspace,
            codex_request(
                "create",
                None,
                &json!({"execution_access":execution_access}),
            ),
        )?
        .get("provider_session_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "CODEX_THREAD_INVALID".into()),
        // Claude's first native input uses the reserved UUID. Creation itself
        // sends no model request and does not import an existing transcript.
        Prepared::Claude => runtime::claude::new_native_id(),
        Prepared::DeepSeekHarness(workspace) => runtime::deepseek_harness::call(
            &workspace,
            deepseek_request("create", None, &Value::Null),
        )?
        .get("provider_session_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "DEEPSEEK_HARNESS_SESSION_INVALID".into()),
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
            "message.steer" => "steer",
            "session.snapshot" => "snapshot",
            "session.interrupt" => "interrupt",
            _ => return Outcome::Unsupported("SESSION_COMMAND_UNSUPPORTED".into()),
        };
        let Some(workspace) = command.session.workspace_ref.as_deref() else {
            return Outcome::Failed("SESSION_WORKSPACE_REQUIRED".into());
        };
        match runtime::codex::call(
            workspace,
            codex_request(
                operation,
                Some(command.session.session_id.clone()),
                command.payload,
            ),
        ) {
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
        runtime::deepseek_harness::PROVIDER => {
            let operation = match command_type {
                "message.inject" => "send",
                "session.interrupt" => "interrupt",
                _ => return Err("SESSION_COMMAND_UNSUPPORTED".into()),
            };
            runtime::deepseek_harness::call(
                workspace,
                deepseek_request(operation, Some(reference.session_id.clone()), payload),
            )
        }
        _ => Err("SESSION_RUNTIME_PROVIDER_UNSUPPORTED".into()),
    }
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
        runtime::deepseek_harness::PROVIDER => runtime::deepseek_harness::call(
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
