//! Conversation routes use the registered service and the existing inference gateway.
use crate::app::inference_gateway::{GatewayBinding, InferenceGateway};
use crate::store::ai_services::{
    self, AIServiceEndpoint, AIServiceProtocolFamily, CustomAIService,
};
use base64::Engine as _;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

pub(super) const CODEX_PROVIDER: &str = "himind_conversation";
pub(crate) const CLIENT_ID: &str = "himind-conversation-codex";
pub(crate) const UPSTREAM_NOT_FOUND: &str =
    "HiMind AI service endpoint or model not found (upstream HTTP 404).";
pub(crate) const IMAGE_NOT_SUPPORTED: &str =
    "The selected AI service model does not support image input.";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServiceRoute {
    pub service_id: String,
    pub model_id: String,
    pub protocol: String,
    pub revision: String,
}

const WORKBUDDY: &str = crate::runtime::acp::managed::WORKBUDDY_PROVIDER;

pub(super) fn supported(provider: &str) -> bool {
    matches!(provider, crate::runtime::PROVIDER_CODEX | WORKBUDDY)
}

fn endpoint(service: &CustomAIService) -> Result<&AIServiceEndpoint, String> {
    service
        .endpoint_for(AIServiceProtocolFamily::OpenAi)
        .ok_or_else(|| "SESSION_AI_SERVICE_PROTOCOL_UNSUPPORTED".into())
}

impl ServiceRoute {
    pub(super) fn validate_for(&self, provider: &str) -> Result<(), String> {
        if !supported(provider) {
            return Err("SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED".into());
        }
        if provider == WORKBUDDY && self.protocol != "openai-chat" {
            return Err("SESSION_AI_SERVICE_PROTOCOL_UNSUPPORTED".into());
        }
        if &Self::select(&self.service_id, &self.model_id)? != self {
            return Err("SESSION_AI_SERVICE_CHANGED".into());
        }
        Ok(())
    }

    fn from_service(service: &CustomAIService, model: &str) -> Result<Self, String> {
        let endpoint = endpoint(service)?;
        if !ai_services::capability_models(service, ai_services::CAP_CHAT)
            .iter()
            .any(|id| id == model)
        {
            return Err("SESSION_AI_SERVICE_MODEL_UNAVAILABLE".into());
        }
        Ok(Self {
            service_id: service.id.clone(),
            model_id: model.into(),
            protocol: endpoint.protocol.as_str().into(),
            revision: service.routing_revision(endpoint),
        })
    }

    pub(super) fn select(service_id: &str, model: &str) -> Result<Self, String> {
        let services =
            ai_services::list().map_err(|_| "SESSION_AI_SERVICE_DIRECTORY_UNAVAILABLE")?;
        let service = services
            .iter()
            .find(|service| service.id == service_id)
            .ok_or("SESSION_AI_SERVICE_UNAVAILABLE")?;
        Self::from_service(service, model)
    }

    fn binding(&self, token: &str) -> Result<GatewayBinding, String> {
        let (service, api_key) = ai_services::load_secret(&self.service_id)
            .map_err(|_| "SESSION_AI_SERVICE_UNAVAILABLE")?;
        if &Self::from_service(&service, &self.model_id)? != self {
            return Err("SESSION_AI_SERVICE_CHANGED".into());
        }
        let exposed_model = self.alias();
        Ok(GatewayBinding {
            id: format!("{CLIENT_ID}:{}", self.service_id),
            client: CLIENT_ID.into(),
            service: format!("custom:{}", self.service_id),
            profile_id: CLIENT_ID.into(),
            entry_protocol: "openai-responses".into(),
            models: vec![exposed_model.clone()],
            default_model: exposed_model.clone(),
            exposed_model,
            upstream_model: self.model_id.clone(),
            is_default: false,
            protocol: self.protocol.clone(),
            base_url: endpoint(&service)?.base_url.clone(),
            api_key,
            token: token.into(),
            allow_legacy_tokenless: false,
            platform_metered: false,
        })
    }

    pub(super) fn alias(&self) -> String {
        let mut hash = Sha256::new();
        for component in [&self.service_id, &self.model_id, &self.revision] {
            hash.update((component.len() as u64).to_le_bytes());
            hash.update(component.as_bytes());
        }
        format!("himind-{:x}", hash.finalize())
    }
}

struct Router {
    gateway: InferenceGateway,
    routes: Arc<Mutex<HashMap<String, GatewayBinding>>>,
    token: String,
}

static ROUTER: OnceLock<Mutex<Option<Router>>> = OnceLock::new();

impl Router {
    fn start() -> Result<Self, String> {
        let routes = Arc::new(Mutex::new(HashMap::<String, GatewayBinding>::new()));
        let resolve = Arc::clone(&routes);
        let gateway = InferenceGateway::start(
            Some(0),
            Box::new(move || {
                resolve
                    .lock()
                    .map(|routes| routes.values().cloned().collect())
                    .map_err(|_| "SESSION_AI_SERVICE_GATEWAY_UNAVAILABLE".into())
            }),
            false,
        )
        .map_err(|_| "SESSION_AI_SERVICE_GATEWAY_UNAVAILABLE")?;
        let mut bytes = [0_u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        Ok(Self {
            gateway,
            routes,
            token,
        })
    }
}

fn with_registered_route<T>(
    route: &ServiceRoute,
    apply: impl FnOnce(&Router, String) -> T,
) -> Result<T, String> {
    let mut slot = ROUTER
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| "SESSION_AI_SERVICE_GATEWAY_UNAVAILABLE")?;
    if slot.is_none() {
        *slot = Some(Router::start()?);
    }
    let router = slot
        .as_ref()
        .ok_or("SESSION_AI_SERVICE_GATEWAY_UNAVAILABLE")?;
    let binding = route.binding(&router.token)?;
    let alias = binding.exposed_model.clone();
    let mut routes = router
        .routes
        .lock()
        .map_err(|_| "SESSION_AI_SERVICE_GATEWAY_UNAVAILABLE")?;
    if !routes.contains_key(&alias) && routes.len() >= 1024 {
        return Err("SESSION_AI_SERVICE_GATEWAY_CAPACITY".into());
    }
    routes.entry(alias.clone()).or_insert(binding);
    Ok(apply(router, alias))
}

/// One child process can authenticate only to its selected model and service.
pub(super) struct WorkBuddyRoute {
    id: String,
    routes: Arc<Mutex<HashMap<String, GatewayBinding>>>,
    pub(super) model: String,
}

impl Drop for WorkBuddyRoute {
    fn drop(&mut self) {
        if let Ok(mut routes) = self.routes.lock() {
            routes.remove(&self.id);
        }
    }
}

pub(super) fn configure_workbuddy(
    command: &mut Command,
    route: &ServiceRoute,
) -> Result<WorkBuddyRoute, String> {
    route.validate_for(WORKBUDDY)?;
    let mut slot = ROUTER
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| "SESSION_AI_SERVICE_GATEWAY_UNAVAILABLE")?;
    if slot.is_none() {
        *slot = Some(Router::start()?);
    }
    let router = slot
        .as_ref()
        .ok_or("SESSION_AI_SERVICE_GATEWAY_UNAVAILABLE")?;
    let mut bytes = [0_u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let mut binding = route.binding(&token)?;
    binding.client = "himind-conversation-workbuddy".into();
    binding.profile_id.clone_from(&binding.client);
    binding.entry_protocol = "openai-chat".into();
    let id = format!("workbuddy:{:032x}", rand::random::<u128>());
    binding.id = format!("{}:{id}", binding.client);
    let model = binding.exposed_model.clone();
    let config = crate::store::paths::agent_home()
        .join("executors/workbuddy/service-config")
        .join(&model);
    std::fs::create_dir_all(&config).map_err(|_| "WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE")?;
    let mut routes = router
        .routes
        .lock()
        .map_err(|_| "SESSION_AI_SERVICE_GATEWAY_UNAVAILABLE")?;
    if routes.len() >= 1024 {
        return Err("SESSION_AI_SERVICE_GATEWAY_CAPACITY".into());
    }
    routes.insert(id.clone(), binding);
    command
        .env("CODEBUDDY_CONFIG_DIR", config)
        .env("CODEBUDDY_BASE_URL", format!("{}/v1", router.gateway.url()))
        .env("CODEBUDDY_API_KEY", token)
        .env("CODEBUDDY_MODEL", &model);
    Ok(WorkBuddyRoute {
        id,
        routes: Arc::clone(&router.routes),
        model,
    })
}

pub(super) fn register_route(route: &ServiceRoute) -> Result<(), String> {
    with_registered_route(route, |_, _| ())
}

pub(super) fn check_image_input(route: &ServiceRoute) -> Result<(), String> {
    use crate::store::{ai_capability_observations as observations, atomic_file};
    let _limit = atomic_file::LockWaitScope::enter(
        std::time::Instant::now() + std::time::Duration::from_millis(100),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    let path = crate::store::paths::agent_home().join(observations::STORE_FILE);
    if observations::load_at(&path)
        .ok()
        .and_then(|snapshot| snapshot.user_image_support(&route.alias(), &route.protocol))
        == Some(false)
    {
        return Err(super::runtime::codex_images::UNSUPPORTED.into());
    }
    Ok(())
}

/// Thread-scoped configuration. Upstream credentials stay inside the gateway.
pub(super) fn configure_codex(params: &mut Value, route: &ServiceRoute) -> Result<(), String> {
    with_registered_route(route, |router, alias| {
        params["model"] = json!(alias);
        params["modelProvider"] = json!(CODEX_PROVIDER);
        params["config"]["model_providers"][CODEX_PROVIDER] = json!({
            "name": "HiMind Conversation",
            "base_url": format!("{}/v1", router.gateway.url()),
            "wire_api": "responses",
            "experimental_bearer_token": router.token,
            "requires_openai_auth": false
        });
    })
}

pub(super) fn known_rejection(error: &str) -> bool {
    matches!(
        error,
        "SESSION_AI_SERVICE_DIRECTORY_UNAVAILABLE"
            | "SESSION_AI_SERVICE_UNAVAILABLE"
            | "SESSION_AI_SERVICE_PROTOCOL_UNSUPPORTED"
            | "SESSION_AI_SERVICE_MODEL_UNAVAILABLE"
            | "SESSION_AI_SERVICE_CHANGED"
            | "SESSION_AI_SERVICE_GATEWAY_UNAVAILABLE"
            | "SESSION_AI_SERVICE_GATEWAY_CAPACITY"
            | "SESSION_AI_SERVICE_BINDING_CHANGED"
            | "SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED"
            | "SESSION_AI_SERVICE_HANDOFF_TOO_LONG"
            | "SESSION_AI_SERVICE_HANDOFF_FAILED"
            | "SESSION_AI_SERVICE_INVALID"
    )
}

pub(super) fn queued_route(context: &Value) -> Result<Option<ServiceRoute>, String> {
    serde_json::from_value(context["service_route"].clone())
        .map_err(|_| "SESSION_AI_SERVICE_INVALID".into())
}

pub(super) fn ensure_segment(
    ledger: &crate::store::local_runs::LocalRunLedger,
    root: &str,
    current: &super::runtime::control::SessionRuntimeReference,
    item: &crate::store::local_runs::managed_session_inbox::ManagedSessionInboxItem,
    owner: &str,
    route: Option<&ServiceRoute>,
) -> Result<Option<(super::runtime::control::SessionRuntimeReference, String)>, String> {
    if item.context["native_command"].is_string() || !supported(&current.runtime_provider) {
        return Ok(None);
    }
    let saved = ledger
        .native_session_service_route(&current.session_id)
        .map_err(|_| "SESSION_AI_SERVICE_BINDING_CHANGED")?;
    if let Some(route) = route {
        if current.runtime_provider == WORKBUDDY {
            route.validate_for(WORKBUDDY)?;
        } else {
            register_route(route)?;
        }
    }
    if if current.runtime_provider == WORKBUDDY {
        saved.as_ref() == route
    } else {
        saved.is_some() == route.is_some()
    } {
        return Ok(None);
    }
    let workspace = current
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    let access = ledger
        .session_execution_access(&current.session_id)
        .map_err(|_| "SESSION_AI_SERVICE_BINDING_CHANGED")?;
    let handoff =
        super::switch_executor::handoff(ledger, root).map_err(|error| error.to_string())?;
    let expected_executor = ledger
        .session_executor_binding(&current.session_id)
        .map_err(|_| "SESSION_AI_SERVICE_BINDING_CHANGED")?
        .ok_or("SESSION_EXECUTOR_UNBOUND")?;
    let create_request = format!(
        "service-segment-{:x}",
        Sha256::digest(item.request_id.as_bytes())
    );
    let result = super::requests::create_with_service(
        ledger,
        workspace,
        current.project_id.clone(),
        Some(&create_request),
        &current.runtime_provider,
        access.as_deref(),
        None,
        route,
    )
    .map_err(|error| {
        // A fresh thread may have been created, but this operation has not
        // submitted the user's turn. Keep the create intent for diagnosis.
        if error.starts_with("SESSION_CREATE_OUTCOME_UNCERTAIN:")
            || error.starts_with("SESSION_REQUEST_INDETERMINATE:")
        {
            "SESSION_AI_SERVICE_HANDOFF_FAILED".into()
        } else {
            error
        }
    })?;
    let child = result["session"]["session_id"]
        .as_str()
        .ok_or("SESSION_AI_SERVICE_BINDING_CHANGED")?;
    let reference = ledger
        .get_session_binding(child)
        .map_err(|_| "SESSION_AI_SERVICE_BINDING_CHANGED")?
        .ok_or("SESSION_AI_SERVICE_BINDING_CHANGED")?;
    if ledger
        .session_execution_access(child)
        .map_err(|_| "SESSION_AI_SERVICE_BINDING_CHANGED")?
        != access
    {
        return Err("SESSION_AI_SERVICE_BINDING_CHANGED".into());
    }
    if ledger
        .session_executor_binding(child)
        .map_err(|_| "SESSION_AI_SERVICE_BINDING_CHANGED")?
        .is_none_or(|binding| binding.instance != expected_executor.instance)
    {
        return Err("SESSION_AI_SERVICE_BINDING_CHANGED".into());
    }
    let intent = crate::store::local_runs::session_segments::SwitchIntent {
        provider: current.runtime_provider.clone(),
        from: current.runtime_provider.clone(),
        access: access.unwrap_or_else(|| "text_suggestions".into()),
        handoff: String::new(),
        create_request,
        first_request: None,
        approval: None,
    };
    ledger
        .activate_service_segment(
            root,
            child,
            &intent,
            &current.session_id,
            &item.item_id,
            owner,
        )
        .map_err(|error| error.to_string())?;
    Ok(Some((reference, handoff)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceInput {
    session_id: String,
    service_id: Option<String>,
    model_id: Option<String>,
    item_id: Option<String>,
    revision: Option<u64>,
}

fn groups(provider: &str) -> Result<Vec<Value>, String> {
    let services = ai_services::list().map_err(|_| "SESSION_AI_SERVICE_DIRECTORY_UNAVAILABLE")?;
    Ok(services.iter().filter_map(|service| {
        let models = ai_services::capability_models(service, ai_services::CAP_CHAT);
        let protocol = endpoint(service).map(|endpoint| endpoint.protocol.as_str()).unwrap_or("anthropic");
        (!models.is_empty()).then(|| json!({
            "id": service.id, "name": service.display_name, "models": models, "protocol": protocol,
            "codex_compatible": endpoint(service).is_ok(),
            "compatible": endpoint(service).is_ok() && (provider != WORKBUDDY || protocol == "openai-chat"),
            "revision": endpoint(service).ok().map(|endpoint| service.routing_revision(endpoint)),
        }))
    }).collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftInput {
    service_id: Option<String>,
    model_id: Option<String>,
}

pub(crate) fn desktop_operation(operation: &str, input: Value) -> Result<Value, String> {
    if operation == "service.workbuddy-draft" {
        let input: DraftInput =
            serde_json::from_value(input).map_err(|_| "SESSION_AI_SERVICE_INVALID")?;
        let selected = match (input.service_id, input.model_id) {
            (None, None) => None,
            (Some(id), Some(model)) => {
                let route = ServiceRoute::select(&id, &model)?;
                route.validate_for(WORKBUDDY)?;
                Some(route)
            }
            _ => return Err("SESSION_AI_SERVICE_INVALID".into()),
        };
        return Ok(
            json!({"groups":groups(WORKBUDDY)?,"supported":true,"selected":selected,
            "accepted":null,"pending":false,"selection_available":true}),
        );
    }
    desktop_operation_inner(operation, input).map_err(|error| error.to_string())
}

fn desktop_operation_inner(
    operation: &str,
    input: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let input: ServiceInput = serde_json::from_value(input)?;
    let root = &input.session_id;
    let ledger = super::managed_ledger()?;
    let _guard = (operation != "service.catalog")
        .then(|| super::switch_executor::lock(root))
        .transpose()?;
    if !root.starts_with("managed:")
        || ledger.session_segment_root(root)?.is_some()
        || ledger.session_is_deleted(root)?
        || ledger.is_plugin_proposal_session(root)?
    {
        return Err("SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED".into());
    }
    let active = ledger
        .current_session_segment(root)?
        .unwrap_or_else(|| root.clone());
    let session = ledger
        .get_public_session_binding(&active)?
        .ok_or("SESSION_NOT_FOUND")?;
    let compatible = supported(&session.runtime_provider);
    let switch = ledger.session_switch(root)?;
    let pending_executor = switch.as_ref().map(|intent| intent.provider.as_str());
    let next_compatible = pending_executor.map_or(compatible, |provider| {
        provider == crate::runtime::PROVIDER_CODEX
    });
    if operation == "service.catalog" {
        let provider = pending_executor.unwrap_or(&session.runtime_provider);
        let mut result = ledger.session_service_state(root)?;
        result["groups"] = json!(groups(provider)?);
        result["supported"] = json!(next_compatible);
        result["pending_executor"] = json!(pending_executor);
        result["selection_available"] = json!(ledger
            .session_service_selection(root)?
            .as_ref()
            .is_none_or(|route| route.validate_for(provider).is_ok()));
        return Ok(result);
    }
    if operation == "service.select" {
        if let Some(intent) = switch.as_ref() {
            if ledger.session_request(&intent.create_request)?.is_some() {
                return Err("SESSION_SWITCH_DELIVERY_PENDING".into());
            }
        }
        let route = match (input.service_id.as_deref(), input.model_id.as_deref()) {
            (None, None) => None,
            (Some(id), Some(model)) if next_compatible => {
                let route = ServiceRoute::select(id, model)?;
                route.validate_for(pending_executor.unwrap_or(&session.runtime_provider))?;
                Some(route)
            }
            (Some(_), Some(_)) => return Err("SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED".into()),
            _ => return Err("SESSION_AI_SERVICE_INVALID".into()),
        };
        ledger.set_session_service_selection(root, route.as_ref())?;
    } else if operation == "service.apply" {
        if !compatible || pending_executor.is_some() {
            return Err("SESSION_AI_SERVICE_EXECUTOR_UNSUPPORTED".into());
        }
        let route = ledger.session_service_selection(root)?;
        if let Some(route) = route.as_ref() {
            route.validate_for(&session.runtime_provider)?;
        }
        if !ledger.apply_session_service_to_queue(
            &active,
            input
                .item_id
                .as_deref()
                .ok_or("SESSION_INBOX_INPUT_INVALID")?,
            input.revision.ok_or("SESSION_INBOX_INPUT_INVALID")?,
            route.as_ref(),
        )? {
            return Err("SESSION_INBOX_STATE_CHANGED".into());
        }
    } else {
        return Err("SESSION_OPERATION_UNSUPPORTED".into());
    }
    super::changes::notify(root);
    ledger.session_service_state(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::control::SessionRuntimeReference;
    use crate::store::local_runs::{session_segments::SwitchIntent, LocalRunLedger};

    struct FixtureDirectory(std::path::PathBuf);
    impl FixtureDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "himind-session-service-{:032x}",
                rand::random::<u128>()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for FixtureDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fixture_route(id: &str) -> ServiceRoute {
        ServiceRoute {
            service_id: id.into(),
            model_id: "same-model".into(),
            protocol: "openai-responses".into(),
            revision: "fixture-revision".into(),
        }
    }

    #[test]
    fn workbuddy_draft_binding_selects_once_and_rejects_rebinding_native_session() {
        let directory = FixtureDirectory::new();
        let ledger = LocalRunLedger::new(directory.path().join("ledger.sqlite3"));
        let session = SessionRuntimeReference::new_managed(
            WORKBUDDY,
            "fixture-native-id",
            Some(directory.path().to_string_lossy().into_owned()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&session).unwrap();
        let id = &session.session_id;
        let mut first = fixture_route("primary");
        first.protocol = "openai-chat".into();
        let mut second = first.clone();
        second.service_id = "backup".into();
        ledger
            .register_native_session_service_route_with_selection(id, &first, true)
            .unwrap();
        assert_eq!(
            ledger.session_service_selection(id).unwrap(),
            Some(first.clone())
        );
        ledger
            .set_session_service_selection(id, Some(&second))
            .unwrap();
        ledger
            .register_native_session_service_route_with_selection(id, &first, true)
            .unwrap();
        assert_eq!(
            ledger.session_service_selection(id).unwrap(),
            Some(second.clone())
        );
        assert!(ledger
            .register_native_session_service_route_with_selection(id, &second, true)
            .is_err());
        ledger.set_session_service_selection(id, None).unwrap();
        ledger
            .register_native_session_service_route_with_selection(id, &first, true)
            .unwrap();
        assert_eq!(ledger.session_service_selection(id).unwrap(), None);
        assert_eq!(
            ledger.native_session_service_route(id).unwrap(),
            Some(first)
        );
    }

    #[test]
    fn route_snapshot_survives_selection_edit_segment_transition_and_restart() {
        let directory = FixtureDirectory::new();
        let path = directory.path().join("ledger.sqlite3");
        let ledger = LocalRunLedger::new(path.clone());
        let provider = crate::runtime::PROVIDER_CODEX;
        let workspace = directory.path().to_string_lossy().into_owned();
        let new_session = |native| {
            SessionRuntimeReference::new_managed(provider, native, Some(workspace.clone()), None)
                .unwrap()
        };
        let primary = new_session("primary");
        let other = new_session("other");
        let child = new_session("child");
        for reference in [&primary, &other, &child] {
            ledger.register_session_binding(reference).unwrap();
        }
        let route_a = fixture_route("service-a");
        let route_b = fixture_route("service-b");
        assert_ne!(route_a.alias(), route_b.alias());
        let root = &primary.session_id;
        ledger
            .set_session_service_selection(root, Some(&route_a))
            .unwrap();
        ledger
            .set_session_service_selection(&other.session_id, Some(&route_b))
            .unwrap();
        assert_eq!(ledger.session_service_state(root).unwrap()["pending"], true);
        let first = ledger
            .enqueue_managed_session_message(
                root,
                "route-first-request",
                &"a".repeat(64),
                "first",
                None,
                &json!({"service_route":route_a}),
            )
            .unwrap()
            .1;
        let queued = ledger
            .enqueue_managed_session_message(
                root,
                "route-next-request",
                &"b".repeat(64),
                "next",
                None,
                &json!({"service_route":route_a}),
            )
            .unwrap()
            .1;
        ledger
            .set_session_service_selection(root, Some(&route_b))
            .unwrap();
        let ledger = LocalRunLedger::new(path);
        assert_eq!(
            ledger.session_service_selection(root).unwrap(),
            Some(route_b.clone())
        );
        assert_eq!(
            ledger.session_service_selection(&other.session_id).unwrap(),
            Some(route_b.clone())
        );
        assert_eq!(
            ledger
                .managed_session_inbox_request(root, &first.request_id)
                .unwrap()
                .unwrap()
                .context["service_route"],
            json!(route_a)
        );
        assert!(ledger
            .apply_session_service_to_queue(root, &queued.item_id, queued.revision, Some(&route_b))
            .unwrap());
        assert!(!ledger
            .apply_session_service_to_queue(root, &queued.item_id, queued.revision, Some(&route_a))
            .unwrap());

        let claim = ledger
            .claim_next_managed_session_inbox_item(root, "worker", 100, 120, true)
            .unwrap()
            .unwrap();
        assert_eq!(claim.item_id, first.item_id);
        assert!(!ledger
            .apply_session_service_to_queue(root, &first.item_id, first.revision, Some(&route_b))
            .unwrap());
        ledger
            .register_native_session_service_route(&child.session_id, &route_a)
            .unwrap();
        let intent = SwitchIntent {
            provider: provider.into(),
            from: provider.into(),
            access: "text_suggestions".into(),
            create_request: "fixture-create".into(),
            handoff: String::new(),
            first_request: None,
            approval: None,
        };
        ledger
            .activate_service_segment(
                root,
                &child.session_id,
                &intent,
                root,
                &claim.item_id,
                "worker",
            )
            .unwrap();
        let receipt = json!({"session":child,"request_id":claim.request_id,"turn_id":"first-turn",
            "service_route":route_a,"admission_session_id":root});
        assert!(ledger
            .settle_managed_session_inbox_claim(
                &child.session_id,
                &claim.item_id,
                "worker",
                "accepted",
                Some("first-turn"),
                Some(&receipt)
            )
            .unwrap());
        let state = ledger.session_service_state(root).unwrap();
        assert_eq!(state["accepted"], json!(route_a));
        assert_eq!(state["selected"], json!(route_b));
        assert_eq!(state["pending"], true);
        assert_eq!(
            ledger
                .managed_session_inbox_request(&child.session_id, &queued.request_id)
                .unwrap()
                .unwrap()
                .context["service_route"],
            json!(route_b)
        );
        assert_eq!(
            ledger.session_service_state(&other.session_id).unwrap()["accepted"],
            Value::Null
        );
        assert_eq!(
            ledger
                .native_session_service_route(&child.session_id)
                .unwrap(),
            Some(route_a)
        );
    }

    #[test]
    fn same_model_routes_preserve_upstream_identity_and_credentials() {
        use base64::Engine as _;
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
            time::Duration,
        };

        let _guard = crate::store::paths::test_env_lock();
        let directory = FixtureDirectory::new();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                    None => std::env::remove_var("HIMIND_AGENT_HOME"),
                }
            }
        }
        let _restore = Restore(previous);
        std::env::set_var("HIMIND_AGENT_HOME", directory.path());
        let router = Router::start().unwrap();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap();
        let image = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(include_bytes!(
                "../../docs/ui-reviews/conversation-v03/sample-build.png"
            ))
        );
        let mut routes = Vec::new();
        for (service_id, key, protocol, image_supported) in [
            ("fixture-a", "local-key-a", "openai-responses", true),
            ("fixture-b", "local-key-b", "openai-chat", false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            ai_services::upsert(serde_json::from_value(json!({
                "id":service_id,"display_name":service_id,"base_url":format!("http://{address}/v1"),
                "protocol":protocol,"model":"same-model","models":["same-model"],"api_key":key
            })).unwrap()).unwrap();
            let route = ServiceRoute::select(service_id, "same-model").unwrap();
            assert!(!serde_json::to_string(&route).unwrap().contains(key));
            let alias = route.alias();
            router
                .routes
                .lock()
                .unwrap()
                .insert(alias.clone(), route.binding(&router.token).unwrap());
            let upstream = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with(if image_supported {
                    "POST /v1/responses "
                } else {
                    "POST /v1/chat/completions "
                }));
                let mut length = 0;
                let mut authenticated = false;
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if let Some(value) = lower.strip_prefix("authorization:") {
                        authenticated = value.trim() == format!("bearer {key}");
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                assert!(authenticated);
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["model"], "same-model");
                let (status, response) = if image_supported {
                    assert!(body["input"][0]["content"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|part| part["type"] == "input_image"));
                    (
                        "200 OK",
                        json!({"id":service_id,"object":"response","status":"completed","model":"same-model","output":[]}),
                    )
                } else {
                    assert!(body["messages"][0]["content"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|part| part["type"] == "image_url"));
                    (
                        "400 Bad Request",
                        json!({"error":{"code":"unsupported_modality","message":"This model does not support image input."}}),
                    )
                };
                let response = response.to_string();
                write!(stream,"HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response}",response.len()).unwrap();
            });
            let response = client
                .post(format!("{}/v1/responses", router.gateway.url()))
                .bearer_auth(&router.token)
                .json(
                    &json!({"model":alias,"input":[{"type":"message","role":"user","content":[
                    {"type":"input_image","image_url":image}]}],"stream":false}),
                )
                .send()
                .unwrap();
            assert_eq!(response.status().is_success(), image_supported);
            let response: Value = response.json().unwrap();
            if image_supported {
                assert_eq!(response["id"], service_id);
                assert_eq!(response["model"], alias);
            } else {
                assert_eq!(response["error"]["code"], "himind_image_input_unsupported");
            }
            upstream.join().unwrap();
            routes.push((route, image_supported));
        }
        let path = directory
            .path()
            .join(crate::store::ai_capability_observations::STORE_FILE);
        for (route, expected) in routes {
            let start = std::time::Instant::now();
            loop {
                let recorded = crate::store::ai_capability_observations::load_at(&path)
                    .ok()
                    .and_then(|view| view.user_image_support(&route.alias(), &route.protocol));
                if recorded == Some(expected) {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(4),
                    "missing route observation"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(check_image_input(&route).is_ok(), expected);
            let rotated = ServiceRoute {
                revision: "rotated-fixture".into(),
                ..route
            };
            assert!(check_image_input(&rotated).is_ok());
        }
    }
}
