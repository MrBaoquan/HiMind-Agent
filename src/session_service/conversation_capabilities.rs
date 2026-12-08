use crate::capability::{
    service::CapabilityGateway,
    types::{CapabilityDescriptor, InvocationContext},
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const OPERATION: &str = "conversation.capability";
const SCOPE_CHANGED: &str = "SESSION_CAPABILITY_SCOPE_CHANGED";
const NOT_ALLOWED: &str = "SESSION_CAPABILITY_NOT_ALLOWED";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    workspace_root: String,
    session_id: Option<String>,
    capability_id: Option<String>,
    revision: Option<String>,
    request_id: Option<String>,
    arguments: Option<Value>,
}

pub(crate) fn desktop_operation(
    gateway: &CapabilityGateway,
    operation: &str,
    workspace: &str,
    input: Value,
) -> Result<Value, String> {
    run(gateway, operation, workspace, input).map_err(|error| error.to_string())
}

fn run(
    gateway: &CapabilityGateway,
    operation: &str,
    workspace: &str,
    input: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let request: Request = serde_json::from_value(input)?;
    if !crate::workspace_registry::paths_equal(&request.workspace_root, workspace) {
        return Err(SCOPE_CHANGED.into());
    }
    let ledger = super::managed_ledger()?;
    let mut context = InvocationContext::tauri();
    context.trusted_workspace_ref = workspace.to_owned();
    context.workspace_ref = workspace.to_owned();
    let mut access = None;
    let mut active = None;
    if let Some(root) = request.session_id.as_deref() {
        let selected = super::active_desktop_session(root)?;
        let session = ledger
            .get_public_session_binding(&selected)?
            .ok_or(SCOPE_CHANGED)?;
        if ledger.session_is_deleted(root)?
            || ledger.is_plugin_proposal_session(root)?
            || !session
                .workspace_ref
                .as_deref()
                .is_some_and(|path| crate::workspace_registry::paths_equal(path, workspace))
        {
            return Err(SCOPE_CHANGED.into());
        }
        if ledger.session_switch(root)?.is_none() {
            access = ledger.session_execution_access(&selected)?;
        }
        context.managed_session_id.clone_from(&selected);
        context.managed_workspace_ref = Some(workspace.into());
        active = Some(selected);
    }
    let allow_write = matches!(
        access.as_deref(),
        Some("workspace_write" | "full_access" | "approval_required")
    );
    let can_invoke = |item: &CapabilityDescriptor| {
        allow_write
            || crate::approval::policy::effective_risk_level(&item.id, &item.risk_level) == "R1"
    };
    let mut capabilities = gateway
        .list_capabilities(&context)?
        .into_iter()
        .filter(|item| item.discovery_group() == "plugin");
    if operation == "capabilities.list" {
        let mut items = Vec::new();
        for item in capabilities {
            items.push(json!({
                "id":item.id,"name":item.name,"description":item.description,
                "version":item.version,"source":item.source,"schema":item.input_schema,
                "revision":revision(&item)?, "risk":item.risk_level,
                "approval_required":item.approval_required,
                "allowed":can_invoke(&item)
            }));
        }
        return Ok(json!(items));
    }
    let capability_id = request.capability_id.as_deref().ok_or(NOT_ALLOWED)?;
    let item = capabilities
        .find(|item| item.id == capability_id)
        .ok_or(NOT_ALLOWED)?;
    let expected = revision(&item)?;
    if request.revision.as_deref() != Some(&expected) {
        return Err("SESSION_CAPABILITY_CHANGED".into());
    }
    if !can_invoke(&item) {
        return Err(NOT_ALLOWED.into());
    }
    let arguments = request
        .arguments
        .filter(Value::is_object)
        .ok_or("SESSION_CAPABILITY_ARGUMENTS_INVALID")?;
    crate::capability::service::validate_capability_input_schema(&item.input_schema, &arguments)?;
    let id = request
        .request_id
        .as_deref()
        .ok_or("SESSION_REQUEST_INVALID")?;
    super::requests::validate_request_id(id)?;
    let durable_id = format!(
        "conversation-capability:{:x}",
        Sha256::digest(serde_json::to_vec(&json!([
            workspace,
            request.session_id,
            id
        ]))?)
    );
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&json!([
            active, item.id, expected, arguments
        ]))?)
    );
    let intent = json!({"capability_id":item.id,"version":item.version,"source":item.source,"request_id":id});
    let (created, saved) =
        ledger.reserve_session_request(&durable_id, OPERATION, &fingerprint, &intent)?;
    if !created {
        return match saved.state.as_str() {
            "accepted" => Ok(saved.payload),
            "rejected" => Err("SESSION_CAPABILITY_REQUEST_FAILED".into()),
            _ => Err("SESSION_CAPABILITY_RESULT_UNCONFIRMED".into()),
        };
    }
    context.request_id = durable_id.clone();
    context.expected_capability_revision = Some(expected);
    match gateway.invoke(&context, capability_id, arguments) {
        Ok(result) => {
            let mut receipt = intent;
            receipt["state"] = json!("executed");
            receipt["result"] = result;
            let mut durable_receipt = receipt.clone();
            if serde_json::to_vec(&durable_receipt)?.len() > 65_536 {
                durable_receipt
                    .as_object_mut()
                    .ok_or("SESSION_CAPABILITY_RESULT_INVALID")?
                    .remove("result");
                durable_receipt["result_truncated"] = json!(true);
            }
            ledger.update_session_request(&durable_id, "prepared", "accepted", &durable_receipt)?;
            Ok(receipt)
        }
        Err(error) => {
            // A transport failure may follow a committed plugin write. Keep
            // this request fenced and let the user inspect the actual result.
            let message = error.to_string();
            let state = if message == "SESSION_CAPABILITY_CHANGED"
                || message == "capability approval canceled"
            {
                "rejected"
            } else {
                "indeterminate"
            };
            ledger.update_session_request(&durable_id, "prepared", state, &intent)?;
            Err(error)
        }
    }
}

pub(crate) fn revision(item: &CapabilityDescriptor) -> Result<String, serde_json::Error> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(item)?)))
}
