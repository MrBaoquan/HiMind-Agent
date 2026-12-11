use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CapabilityDescriptor {
    pub id: String,
    pub version: String,
    pub name: String,
    pub description: String,
    pub risk_level: String,
    /// Runtime implementation owner. This remains stable when a remote
    /// provider overlays a newer public contract onto a compiled handler.
    pub source: String,
    /// Machine-readable source of the public schema, scope and execution
    /// contract exposed through MCP and the local capability API.
    pub contract_source: String,
    /// Provider generation that supplied the current public contract. Local
    /// and fallback contracts do not carry a provider generation.
    pub contract_generation: Option<String>,
    pub availability: CapabilityAvailability,
    /// Execution contract consumed by MCP clients and the local UI.  This is
    /// intentionally descriptive: the Gateway remains the only executor.
    pub execution_mode: String,
    pub supports_progress: bool,
    pub supports_cancel: bool,
    pub idempotency: String,
    pub retry_policy: String,
    pub concurrency: String,
    pub approval_required: bool,
    pub dashboard_provider: bool,
    pub required_scope: Option<String>,
    pub dashboard_route: Option<String>,
    pub input_schema: Value,
}

impl CapabilityDescriptor {
    /// 契约归属的稳定身份：优先读 `contract_source`（它描述契约由谁发布），
    /// 退化为剥掉 `source` 的已知前缀。返回 `None` 表示内建实现。
    pub(crate) fn owner_id(&self) -> Option<&str> {
        if let Some(rest) = self.contract_source.strip_prefix("plugin:") {
            if let Some(id) = rest.strip_suffix(":manifest") {
                let id = id.trim();
                if !id.is_empty() {
                    return Some(id);
                }
            }
        }
        crate::capability::owner::owner_id_of(&self.source)
    }

    /// 依赖匹配的唯一入口：比较拥有者身份，不比较表面前缀。
    pub(crate) fn owned_by(&self, expected: &str) -> bool {
        if crate::capability::owner::owner_matches(&self.source, expected) {
            return true;
        }
        let Some(expected) = crate::capability::owner::normalize_owner(expected) else {
            return false;
        };
        self.owner_id() == Some(expected)
    }

    /// Domain-neutral capability ownership kind.
    ///
    /// `source` remains the concrete owner identity for compatibility, while
    /// this method answers only "who owns the contract" so the Agent does not
    /// need to understand any application's domain.
    pub(crate) fn source_kind(&self) -> &'static str {
        match crate::capability::owner::owner_kind_of(&self.source) {
            crate::capability::owner::OwnerKind::Plugin => "extension",
            crate::capability::owner::OwnerKind::Application => "app",
            crate::capability::owner::OwnerKind::Mcp => "mcp",
            _ => "core",
        }
    }

    pub(crate) fn discovery_group(&self) -> &'static str {
        if self.source.starts_with("mcp:") {
            return "integration";
        }
        if self.source.starts_with("app:") && !self.dashboard_provider {
            return "app";
        }
        if self.source.starts_with("plugin:") && !self.dashboard_provider {
            return "plugin";
        }
        let id = self.id.as_str();
        if id.starts_with("capability.") || id.starts_with("context.") {
            "core"
        } else if id.starts_with("business.")
            || id.starts_with("project.")
            || id.starts_with("exhibit.")
            || id.starts_with("crew.")
            || id.starts_with("operation.")
        {
            "business"
        } else if id.starts_with("ai.") || id.starts_with("mcp.") {
            "platform"
        } else if id.starts_with("knowledge.") {
            "knowledge"
        } else if id.starts_with("media.") || id.starts_with("workbench.media.") {
            "media"
        } else if id.starts_with("extension.") {
            "authoring"
        } else {
            "other"
        }
    }

    pub(crate) fn discovery_surface(&self) -> &'static str {
        if self.source.starts_with("mcp:") {
            return "integration";
        }
        if self.source.starts_with("app:") && !self.dashboard_provider {
            return "application";
        }
        if self.source.starts_with("plugin:") && !self.dashboard_provider {
            return if self.execution_mode != "sync"
                || self.supports_progress
                || self.supports_cancel
            {
                "workflow"
            } else {
                "plugin"
            };
        }
        if matches!(
            self.id.as_str(),
            "workbench.context.resolve"
                | "workbench.business.project.list"
                | "workbench.business.exhibit.list"
                | "workbench.business.people.search"
                | "workbench.knowledge.search"
        ) {
            "primary"
        } else if self.execution_mode != "sync" || self.supports_progress || self.supports_cancel {
            "workflow"
        } else if self.approval_required
            || self.availability == CapabilityAvailability::ControlPlane
        {
            "admin"
        } else {
            "secondary"
        }
    }
}

/// Describes which runtime boundary a capability needs. A capability can be
/// network-backed without being owned by the organization control plane; only
/// `ControlPlane` is hidden when the Agent is running as an individual tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CapabilityAvailability {
    Local,
    NetworkService,
    ControlPlane,
}

impl CapabilityAvailability {
    pub(crate) fn available_without_control_plane(self) -> bool {
        !matches!(self, Self::ControlPlane)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::NetworkService => "network_service",
            Self::ControlPlane => "control_plane",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InvocationSource {
    LocalHttp,
    Tauri,
    DashboardWorker,
    Cli,
    Mcp,
    Acp,
    Workflow,
    /// A plugin backend calling another registered capability through the
    /// per-invocation capability broker.
    Plugin,
    /// Workflow 定时策略到点后由 Agent 自己发起的 Run。
    Scheduler,
    /// Trusted host admission from an IM connector; never caller-controlled input.
    Channel,
    /// Trusted host dispatch of one externally reviewed channel action.
    ChannelAction,
}

/// The protocol/client that reached the Gateway is independent from the
/// transport used to carry it.  Keeping this dimension explicit prevents a
/// future HTTP MCP endpoint from being reported as a stdio companion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InvocationTransport {
    LocalHttp,
    Stdio,
    Tauri,
    Cli,
    Internal,
}

impl InvocationTransport {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::LocalHttp => "local_http",
            Self::Stdio => "stdio",
            Self::Tauri => "tauri",
            Self::Cli => "cli",
            Self::Internal => "internal",
        }
    }
}

impl InvocationSource {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::LocalHttp => "local_http",
            Self::Tauri => "tauri",
            Self::DashboardWorker => "dashboard_worker",
            Self::Cli => "cli",
            Self::Mcp => "mcp",
            Self::Acp => "acp",
            Self::Workflow => "workflow",
            Self::Plugin => "plugin",
            Self::Scheduler => "scheduler",
            Self::Channel => "channel",
            Self::ChannelAction => "channel_action",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct InvocationContext {
    pub source: InvocationSource,
    pub transport: InvocationTransport,
    pub principal: String,
    pub delegated_user_id: String,
    pub ai_client_id: String,
    pub device_id: String,
    pub workspace_ref: String,
    /// Set only by a session/runtime/native user adapter, never from model input.
    pub trusted_workspace_ref: String,
    pub business_context: Value,
    pub session_id_hash: String,
    pub request_id: String,
    /// Set by a trusted review surface to bind the reviewed capability contract.
    pub expected_capability_revision: Option<String>,
    pub plugin_conversation: bool,
    pub record_agent_core_run: bool,
    /// Registered capabilities already traversed in this invocation chain.
    /// The plugin capability broker uses it to reject cycles and excessive nesting.
    pub capability_chain: Vec<String>,
    /// One exact child write reviewed by the host for the parent request.
    pub approved_broker_write: Option<crate::capability::capability_broker::ApprovedWrite>,
    /// Host-owned cancellation/deadline inherited by nested plugin calls.
    pub plugin_control: Option<crate::capability::plugin::scheduler::Control>,
    /// Typed audit provenance from a host-owned durable admission. Never an
    /// authorization proof and never accepted directly from a caller payload.
    pub channel_origin: Option<crate::agent_core_contracts::ChannelOriginReference>,
    /// Exact Workflow write chosen by the host, consumed at plugin dispatch.
    pub channel_workflow_write: Option<crate::channels::workflow_trigger::host::WriteFence>,
    /// Exact external channel action authorized by a durable host contract.
    pub channel_action_grant: Option<crate::channels::stream::supervisor::ChannelActionGrant>,
    /// Frozen target/runtime authority used only by the host channel dispatcher.
    pub managed_session_id: String,
    pub managed_workspace_ref: Option<String>,
}

impl InvocationContext {
    pub(crate) fn new(source: InvocationSource, principal: impl Into<String>) -> Self {
        let transport = match source {
            InvocationSource::LocalHttp => InvocationTransport::LocalHttp,
            InvocationSource::Tauri => InvocationTransport::Tauri,
            InvocationSource::DashboardWorker => InvocationTransport::Internal,
            InvocationSource::Cli => InvocationTransport::Cli,
            InvocationSource::Mcp => InvocationTransport::Stdio,
            InvocationSource::Acp => InvocationTransport::Stdio,
            InvocationSource::Workflow => InvocationTransport::Internal,
            InvocationSource::Plugin => InvocationTransport::Internal,
            InvocationSource::Scheduler => InvocationTransport::Internal,
            InvocationSource::Channel | InvocationSource::ChannelAction => {
                InvocationTransport::Internal
            }
        };
        Self::with_transport(source, transport, principal)
    }

    pub(crate) fn with_transport(
        source: InvocationSource,
        transport: InvocationTransport,
        principal: impl Into<String>,
    ) -> Self {
        let principal = principal.into();
        let delegated_user_id = principal
            .strip_prefix("dashboard-user:")
            .unwrap_or_default()
            .to_string();
        let ai_client_id = principal
            .strip_prefix("ai-client:")
            .unwrap_or_default()
            .to_string();
        Self {
            source,
            transport,
            principal,
            delegated_user_id,
            ai_client_id,
            device_id: String::new(),
            workspace_ref: String::new(),
            trusted_workspace_ref: String::new(),
            business_context: Value::Object(serde_json::Map::new()),
            session_id_hash: String::new(),
            request_id: next_request_id(),
            expected_capability_revision: None,
            plugin_conversation: false,
            record_agent_core_run: true,
            capability_chain: Vec::new(),
            approved_broker_write: None,
            plugin_control: None,
            channel_origin: None,
            channel_workflow_write: None,
            channel_action_grant: None,
            managed_session_id: String::new(),
            managed_workspace_ref: None,
        }
    }

    pub(crate) fn from_channel_admission(
        request: &crate::channels::contracts::AdmittedRequest,
    ) -> Result<Self, String> {
        let origin = crate::agent_core_contracts::ChannelOriginReference::from(request);
        origin.validate()?;
        let mut context = Self::new(
            InvocationSource::Channel,
            request.local_principal_id.clone(),
        );
        context.transport = InvocationTransport::Internal;
        context.delegated_user_id = request.delegated_user_id.clone().unwrap_or_default();
        context.workspace_ref = request.workspace_ref.clone().unwrap_or_default();
        context.request_id = request.request_id.clone();
        context.channel_origin = Some(origin);
        context.managed_session_id = request.managed_session_id.clone();
        context.managed_workspace_ref = request.workspace_ref.clone();
        Ok(context)
    }

    pub(crate) fn with_ai_client_id(mut self, value: impl Into<String>) -> Self {
        self.ai_client_id = value.into();
        self
    }

    pub(crate) fn with_device_id(mut self, value: impl Into<String>) -> Self {
        self.device_id = value.into();
        self
    }

    pub(crate) fn with_workspace_ref(mut self, value: impl Into<String>) -> Self {
        self.workspace_ref = value.into();
        self
    }

    pub(crate) fn with_trusted_workspace(mut self, value: impl Into<String>) -> Self {
        let value = value.into();
        self.workspace_ref = value.clone();
        self.trusted_workspace_ref = value;
        self
    }

    pub(crate) fn with_business_context(mut self, value: Value) -> Self {
        self.business_context = value;
        self
    }

    pub(crate) fn without_agent_core_run(mut self) -> Self {
        self.record_agent_core_run = false;
        self
    }

    pub(crate) fn dashboard_user(user_id: &str, session_id_hash: &str) -> Self {
        let mut context = Self::with_transport(
            InvocationSource::LocalHttp,
            InvocationTransport::LocalHttp,
            format!("dashboard-user:{}", user_id.trim()),
        );
        context.session_id_hash = session_id_hash.trim().to_string();
        context
    }

    pub(crate) fn local_http() -> Self {
        Self::new(InvocationSource::LocalHttp, "local-agent")
    }

    pub(crate) fn tauri() -> Self {
        Self::new(InvocationSource::Tauri, "local-user")
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct CapabilityInvokeRequest {
    pub capability_id: String,
    #[serde(default)]
    pub ticket: String,
    #[serde(default)]
    pub input: Value,
}

pub(crate) fn next_request_id() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("inv_{millis}_{sequence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_context_has_stable_source_and_unique_request_id() {
        let first = InvocationContext::local_http();
        let second = InvocationContext::local_http();

        assert_eq!(first.source.as_str(), "local_http");
        assert_eq!(first.principal, "local-agent");
        assert_ne!(first.request_id, second.request_id);
    }

    #[test]
    fn dashboard_user_context_carries_verified_principal() {
        let context = InvocationContext::dashboard_user("usr_123", "session_hash");

        assert_eq!(context.source, InvocationSource::LocalHttp);
        assert_eq!(context.transport, InvocationTransport::LocalHttp);
        assert_eq!(context.principal, "dashboard-user:usr_123");
        assert_eq!(context.delegated_user_id, "usr_123");
        assert_eq!(context.session_id_hash, "session_hash");
    }

    #[test]
    fn mcp_context_defaults_to_stdio_transport() {
        let context = InvocationContext::new(InvocationSource::Mcp, "ai-client:test-client");

        assert_eq!(context.source, InvocationSource::Mcp);
        assert_eq!(context.transport, InvocationTransport::Stdio);
        assert_eq!(context.ai_client_id, "test-client");
    }

    #[test]
    fn mcp_source_can_be_reused_over_another_transport() {
        let context = InvocationContext::with_transport(
            InvocationSource::Mcp,
            InvocationTransport::LocalHttp,
            "test-client",
        );

        assert_eq!(context.source, InvocationSource::Mcp);
        assert_eq!(context.transport, InvocationTransport::LocalHttp);
    }

    #[test]
    fn exposes_all_planned_invocation_sources() {
        assert_eq!(
            InvocationSource::DashboardWorker.as_str(),
            "dashboard_worker"
        );
        assert_eq!(InvocationSource::Cli.as_str(), "cli");
        assert_eq!(InvocationSource::Mcp.as_str(), "mcp");
    }
}
