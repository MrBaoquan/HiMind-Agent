use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app::control_plane_provider;
use crate::app::status::local_worker_snapshot;
use crate::app::system::{
    cancel_workspace_build, inspect_project_workspace, launch_project_workspace,
    launch_remote_connection, launch_workspace_build, local_agent_executable_metadata, open_folder,
    signed_agent_updates_required, trusted_agent_update_key_ids, workspace_build_status,
};
use crate::app::types::{ProjectWorkspaceRequest, RemoteConnectRequest, WorkspaceBuildRequest};
use crate::app::{mcp_downstream::DownstreamMcpManager, mcp_registry, mcp_targets};
use crate::approval::manager::ApprovalManager;
use crate::approval::policy;
use crate::approval::remote::ApprovalProof;
#[cfg(test)]
use crate::business_integration::BusinessCatalogSnapshot;
use crate::business_integration::{
    BusinessCapabilityContract, BusinessIntegrationProvider, DASHBOARD_BUSINESS_PROVIDER_ID,
};
use crate::capability::dashboard_catalog::DashboardCatalogProvider;
use crate::capability::execution::CapabilityExecutionContext;
use crate::capability::plugin::{
    find_plugin, performance::Trace, registry_json_for_control_plane,
    registry_snapshot::Snapshot as PluginSnapshot, PluginRegistryItem,
};
use crate::capability::software_distribution::{
    attach_inspection_receipt, consume_inspection_receipt, verify_inspection_receipt,
};
use crate::capability::types::{
    CapabilityAvailability, CapabilityDescriptor, InvocationContext, InvocationTransport,
};
use crate::extension_contracts::DistributionTarget;
use crate::store::credentials::{local_login_status_json, local_login_status_value};
use crate::store::types::LocalWorkerStatus;
use crate::svn::service::{
    checkout_workspace, create_exhibit_repository_path, create_repository_with_post_commit_hook,
    ensure_project_exhibits_access, initialize_exhibit_repository_with_cancel, list_connections,
    open_workspace, scan_migration_source, test_connection, update_workspace, workspace_status,
};
use crate::svn::types::{
    CreateExhibitRepositoryPathRequest, CreateRepositoryRequest,
    EnsureProjectExhibitsAccessRequest, InitializeExhibitRepositoryRequest,
    MigrationSourceScanRequest, SvnCheckoutRequest, SvnWorkspaceRequest,
};
use crate::{Options, VERSION};

const REGISTRY_CACHE_TTL: Duration = Duration::from_secs(5);

#[cfg(test)]
#[path = "native_abandon_approval_tests.rs"]
mod native_abandon_approval_tests;

/// Bumped whenever the discoverable capability set changes.
///
/// The registry cache lives on the Gateway instance, while the mutating call
/// sites (plugin install/uninstall/rollback, MCP server add/remove, extension
/// source install) are free functions without access to it.  A process-wide
/// epoch lets those paths announce the change so the next capability listing
/// rebuilds instead of waiting out `REGISTRY_CACHE_TTL`.
static CAPABILITY_DISCOVERY_EPOCH: AtomicU64 = AtomicU64::new(1);

pub(crate) fn invalidate_capability_discovery() {
    CAPABILITY_DISCOVERY_EPOCH.fetch_add(1, Ordering::AcqRel);
}
pub(crate) fn capability_discovery_epoch() -> u64 {
    CAPABILITY_DISCOVERY_EPOCH.load(Ordering::Acquire)
}

#[derive(Clone)]
pub(crate) struct CapabilityGateway {
    options: Options,
    worker_status: Arc<Mutex<LocalWorkerStatus>>,
    approval_manager: Arc<ApprovalManager>,
    downstream_mcp: DownstreamMcpManager,
    business_provider: Arc<dyn BusinessIntegrationProvider>,
    registry_cache: Arc<Mutex<RegistryCache>>,
}

#[derive(Default)]
struct RegistryCache {
    revision: u64,
    epoch: u64,
    refreshed_at: Option<Instant>,
    catalog: Option<Arc<CapabilityCatalog>>,
}

struct CapabilityCatalog {
    registrations: BTreeMap<String, CapabilityRegistration>,
    plugins: Arc<PluginSnapshot>,
}

fn broker_plugin_contract<'a>(
    catalog: &'a CapabilityCatalog,
    id: &str,
) -> Option<(
    &'a PluginRegistryItem,
    &'a crate::capability::plugin::PluginCapabilityManifest,
)> {
    let registration = catalog.registrations.get(id)?;
    if !matches!(&registration.handler, CapabilityHandler::PluginCapability(capability) if capability == id)
    {
        return None;
    }
    let owner = registration
        .descriptor
        .source
        .strip_prefix("plugin:")
        .or_else(|| registration.descriptor.source.strip_prefix("app:"))?;
    let plugin = catalog
        .plugins
        .plugin(owner)
        .filter(|plugin| plugin.enabled && plugin.runtime == "process-jsonrpc-stdio")?;
    let contract = plugin
        .capabilities
        .iter()
        .find(|capability| capability.id == id)?;
    Some((plugin, contract))
}

fn broker_exports_write(
    provider: &PluginRegistryItem,
    contract: &crate::capability::plugin::PluginCapabilityManifest,
) -> bool {
    contract.broker_export
        && contract.risk_level == "network_write"
        && provider.permissions.iter().any(|permission| {
            permission == crate::capability::plugin::BROKER_EXTERNAL_WRITE_PERMISSION
        })
}

fn prepare_broker_write(
    context: &InvocationContext,
    catalog: &CapabilityCatalog,
    parent: &CapabilityRegistration,
    input: &Value,
) -> Result<Option<crate::capability::capability_broker::ApprovedWrite>, Box<dyn Error>> {
    let Some((caller, contract)) = broker_plugin_contract(catalog, &parent.descriptor.id) else {
        return Ok(None);
    };
    let Some(scope) = &contract.broker_write_scope else {
        return Ok(None);
    };
    use crate::capability::types::InvocationSource;
    let channel_action = context.source == InvocationSource::ChannelAction;
    if !matches!(
        context.source,
        InvocationSource::Tauri
            | InvocationSource::Cli
            | InvocationSource::Mcp
            | InvocationSource::LocalHttp
            | InvocationSource::ChannelAction
    ) || (!channel_action && !context.capability_chain.is_empty())
        || !caller.permissions.iter().any(|permission| {
            permission == crate::capability::plugin::BROKER_EXTERNAL_WRITE_PERMISSION
        })
        || policy::effective_risk_level(&contract.id, &contract.risk_level) != "R2"
        || !caller.capability_dependencies.contains(&scope.capability)
    {
        return Err("外部写入需要由宿主发起逐次审批".into());
    }
    let (provider, child) = broker_plugin_contract(catalog, &scope.capability)
        .filter(|(provider, child)| {
            provider.id != caller.id
                && broker_exports_write(provider, child)
                && policy::effective_risk_level(&child.id, &child.risk_level) == "R2"
        })
        .ok_or("提供方未启用或未声明可委派的外部写入")?;
    let child_input = input
        .get(&scope.input_field)
        .filter(|value| value.is_object())
        .ok_or("缺少待审批的外部写入范围")?;
    if serde_json::to_vec(child_input)?.len() > 8192 {
        return Err("外部写入范围超过审批展示上限".into());
    }
    validate_capability_input_schema(&child.input_schema, child_input)?;
    if channel_action {
        let grant = context
            .channel_action_grant
            .as_ref()
            .ok_or("CHANNEL_ACTION_GRANT_REQUIRED")?;
        if scope.capability != grant.authorization.contract.reply_capability
            || parent.descriptor.id != grant.authorization.contract.parent_capability
        {
            return Err("CHANNEL_ACTION_BROKER_SCOPE_MISMATCH".into());
        }
        crate::channels::stream::supervisor::verify_channel_action_grant(
            grant,
            &parent.descriptor.id,
            input,
        )?;
    }
    Ok(Some(crate::capability::capability_broker::ApprovedWrite {
        capability: child.id.clone(),
        provider: provider.id.clone(),
        version: provider.version.clone(),
        provider_path: provider.path.clone(),
        contract: serde_json::to_value(child)?,
        input: child_input.clone(),
    }))
}

/// Returns true only for the exact external write approved in the parent call.
fn authorize_broker_invocation(
    context: &InvocationContext,
    catalog: &CapabilityCatalog,
    requested: &str,
    resolved: &str,
    input: &Value,
) -> Result<bool, Box<dyn Error>> {
    let provider = broker_plugin_contract(catalog, resolved);
    let Some(parent_id) = context.capability_chain.last() else {
        if provider.is_some_and(|(plugin, contract)| broker_exports_write(plugin, contract)) {
            return Err("外部写入仅接受宿主批准的 Broker 调用".into());
        }
        return Ok(false);
    };
    let (caller, parent) =
        broker_plugin_contract(catalog, parent_id).ok_or("调用方已禁用或父能力不存在")?;
    if context.source != crate::capability::types::InvocationSource::Plugin
        || context.principal != format!("plugin:{}", caller.id)
        || requested != resolved
        || !caller.capability_dependencies.iter().any(|pattern| {
            crate::capability::plugin::external_capability_matches(pattern, resolved)
        })
    {
        return Err("调用方未声明该 Broker 依赖".into());
    }
    if let Some(grant) = context.channel_action_grant.as_ref() {
        let Some((provider, child)) = provider else {
            return Err("CHANNEL_ACTION_REPLY_PROVIDER_UNAVAILABLE".into());
        };
        if parent_id.as_str() != grant.authorization.contract.parent_capability.as_str()
            || requested != grant.authorization.contract.reply_capability
            || resolved != grant.authorization.contract.reply_capability
            || provider.id != grant.authorization.contract.reply_plugin_id
            || !context
                .approved_broker_write
                .as_ref()
                .is_some_and(|proof| proof.matches(resolved, provider, child, input))
        {
            return Err("CHANNEL_ACTION_BROKER_SCOPE_MISMATCH".into());
        }
        crate::channels::stream::supervisor::verify_channel_action_grant(
            grant,
            parent_id,
            &json!({"reply":input}),
        )?;
        crate::channels::stream::supervisor::verify_channel_action_audience(grant)?;
        return Ok(true);
    }
    let Some((provider, child)) = provider else {
        let is_plugin = catalog
            .registrations
            .get(resolved)
            .is_some_and(|registration| {
                matches!(registration.handler, CapabilityHandler::PluginCapability(_))
            });
        let host_read_or_local = catalog
            .registrations
            .get(resolved)
            .is_some_and(|registration| {
                registration.descriptor.risk_level != "network_write"
                    && policy::risk_rank(policy::effective_risk_level(
                        resolved,
                        &registration.descriptor.risk_level,
                    )) <= policy::risk_rank("R2")
            });
        if !is_plugin
            && host_read_or_local
            && crate::capability::plugin::broker_host_capability_allowed(resolved)
        {
            return Ok(false);
        }
        return Err("Broker 无权调用该宿主能力，或插件提供方未启用".into());
    };
    if provider.id == caller.id
        || !caller
            .capability_dependencies
            .iter()
            .any(|id| id == resolved)
        || !child.broker_export
    {
        return Err("插件提供方未公开该能力，或调用方缺少精确依赖声明".into());
    }
    match (
        child.risk_level.as_str(),
        policy::effective_risk_level(resolved, &child.risk_level),
    ) {
        ("read_only", "R1") => Ok(false),
        ("local_write", "R2")
            if matches!(parent.risk_level.as_str(), "local_write" | "local_action") =>
        {
            Ok(false)
        }
        ("network_write", "R2")
            if broker_exports_write(provider, child)
                && context
                    .approved_broker_write
                    .as_ref()
                    .is_some_and(|proof| proof.matches(resolved, provider, child, input)) =>
        {
            Ok(true)
        }
        _ => Err("子能力超出已批准的外部写入范围".into()),
    }
}

#[derive(Clone)]
enum CapabilityHandler {
    LocalApprovalScopeRequest,
    LocalApprovalScopeStatus,
    LocalApprovalScopeRevoke,
    SystemHealth,
    RuntimeWorkspaceCheck,
    MissionPermissionSet,
    RuntimeWorkspaceResolve,
    EngineeringProjectResolve,
    EngineeringCheckpointCreate,
    EngineeringWorkspaceLeaseAcquire,
    EngineeringWorkspaceLeaseRelease,
    EngineeringWorkspaceLeaseList,
    EngineeringHandoffCreate,
    MissionHandoffCreate,
    MissionIntentCreate,
    MissionGet,
    MissionResultResolve,
    MissionEventsList,
    MissionExecutorEvents,
    MissionWorkspacePrepare,
    MissionAssignmentOptions,
    MissionAssignmentApply,
    MissionPlanGenerate,
    MissionPlanPropose,
    MissionPlanConfirm,
    MissionFollowUpAdd,
    MissionPendingRepairCancel,
    MissionAttemptTakeover,
    MissionAttemptAbandon,
    MissionAttemptHistory,
    MissionBudgetExtend,
    MissionFeedbackSubmit,
    MissionMessageSubmit,
    MissionMessageWithdraw,
    MissionPlanChangeApply,
    MissionVerificationRetry,
    MissionControl,
    MissionWorkflowExport,
    MissionWorkflowSave,
    WorkflowCatalogList,
    WorkflowCatalogDescribe,
    WorkflowRunStart,
    WorkflowRunGet,
    WorkflowRunList,
    UiAuditLedgerRecord,
    UiAuditLedgerMarkFixed,
    UiAuditLedgerSummary,
    ScheduleList,
    ScheduleSet,
    ScheduleDelete,
    ScheduleOccurrences,
    ScheduleTrigger,
    ScheduleAuthorizationRequest,
    ScheduleAuthorizationGet,
    ScheduleAuthorizationEnable,
    ScheduleAuthorizationRevoke,
    ScheduleContinuationRequest,
    ScheduleContinuationEnable,
    WorkflowPresetList,
    WorkflowPresetSet,
    WorkflowPresetDelete,
    SkillRunStart,
    SkillRunList,
    SkillRunGet,
    WorkflowRunFeedback,
    WorkflowRunCancel,
    WorkflowCandidateFreeze,
    CapabilityCatalogSearch,
    CapabilityCatalogDescribe,
    HelpSearch,
    HelpGet,
    HelpRender,
    AIClientList,
    AIClientStatus,
    AIClientImport,
    AIClientRemove,
    AIClientImportPlan,
    AIClientRemovePlan,
    AIClientSyncPlan,
    AIClientSync,
    AIClientSyncAll,
    AIClientSourcePlan,
    AIClientSourceApply,
    AIServiceList,
    AIServiceCustomUpsert,
    AIServiceCustomRemove,
    AIServiceCustomListModels,
    AIServiceImageSet,
    AuthoringIdentity,
    AuthoringPreflight,
    ExtensionToolchain,
    ExtensionWorkspaceCurrent,
    ExtensionWorkspaceBind,
    ExtensionWorkspaceClear,

    ExtensionRevisionCreate,
    ExtensionLock,
    ExtensionExpertList,
    ExtensionExpertInstall,
    ExtensionExpertRetire,
    ExtensionWorkflowRetire,
    ExtensionDistributionTargetGet,
    ExtensionDistributionTargetSet,
    ExtensionDistributionPreview,
    ExtensionDistributionPublish,
    GithubReleasePublish,
    DistributionProjectInspect,
    DistributionArtifactInspect,
    DistributionChannelResolve,
    DistributionReleaseResolve,
    ExtensionDistributionStateGet,
    ReleaseInstallPlan,
    ReleaseInstallApply,
    GithubAccountGet,
    GithubAccountSet,
    GithubAccountRemove,
    GithubAppAuthorizeStart,
    GithubAppAuthorizePoll,
    GithubAppInstallations,
    GithubAppInstallationSelect,
    InnerAdminLoginStatus,
    SystemOpenFolder,
    FilesystemDelete,
    WorkspaceBuild,
    WorkspaceBuildStatus,
    WorkspaceBuildCancel,
    WorkspaceStatus,
    WorkspaceOpen,
    RemoteConnect,
    ScanProjects,
    InnerAdminSyncExhibits,
    UploadCode,
    UploadPlaceholder,
    SmbUpload,
    SvnConnectionList,
    SvnConnectionTest,
    SvnWorkspaceCheckout,
    SvnWorkspaceStatus,
    MigrationSourceScan,
    SvnWorkspaceUpdate,
    SvnWorkspaceOpen,
    SvnRepositoryCreate,
    SvnExhibitRepositoryPathCreate,
    SvnExhibitRepositoryInitialize,
    SvnExhibitRepositoryClone,
    SvnExhibitRepositoryImportLocal,
    SvnProjectExhibitsAccessEnsure,
    SvnProjectAclPreview,
    SvnProjectAclApply,
    SvnProjectAclReconcile,
    PluginList,
    PluginManifest,
    PluginInvoke,
    SkillCandidateSave,
    SkillCandidateTest,
    ExtensionTest,
    SkillClientRegister,
    SkillClientUnregister,
    SkillClientsUnregister,
    SkillSubmissionSubmit,
    SkillSubmissionStatus,
    SkillCandidateConfirm,
    SkillCandidateActivate,
    PluginCandidateSave,
    PluginCandidateTest,
    PluginCandidateConfirm,
    PluginCandidateActivate,
    WorkflowCandidateActivate,
    ExtensionActivationList,
    ExtensionActivationRollback,
    WorkflowCandidateSave,
    WorkflowCandidateTest,
    WorkflowCandidateConfirm,
    WorkflowSubmissionSubmit,
    WorkflowSubmissionStatus,
    PluginSubmissionSubmit,
    PluginSubmissionStatus,
    ExtensionReviewQueue,
    ExtensionReviewGet,
    ExtensionReviewDecide,
    SoftwareDistributionPublish,
    DashboardContextResolve,
    DashboardProjectContext,
    DashboardExhibitContext,
    DashboardMyWorkSummary,
    DashboardKnowledgeSearch,
    DashboardProjectList,
    DashboardProjectCreate,
    DashboardProjectUpdate,
    DashboardProjectDelete,
    DashboardExhibitList,
    DashboardExhibitCreate,
    DashboardExhibitUpdate,
    DashboardExhibitDelete,
    DashboardProjectManagersReplace,
    DashboardProjectOwnersReplace,
    DashboardExhibitCrewReplace,
    DashboardExhibitCrewAppend,
    DashboardExhibitCrewRemove,
    DashboardProjectExhibitAttach,
    DashboardProjectExhibitDetach,
    DashboardExhibitWorkspaceGet,
    DashboardExhibitWorkspaceBind,
    DashboardExhibitWorkspaceCheckout,
    DashboardExhibitScriptImport,
    DashboardExhibitArtifactUpload,
    OperationGet,
    OperationCancel,
    DashboardPeopleSearch,
    DashboardRequirementList,
    DashboardRequirementGet,
    DashboardRequirementCreate,
    DashboardRequirementUpdate,
    DashboardRequirementAssignmentUpdate,
    DashboardRequirementCancel,
    DashboardRequirementReopen,
    DashboardRequirementReview,
    DashboardRequirementComment,
    MediaSubmit(String, String),
    MediaJobGet,
    MediaJobCancel,
    MediaImageGenerateLocal,
    MediaImageEditLocal,
    MediaVideoGenerateLocal,
    MediaProviderCatalogLocal,
    MediaRoutePlanLocal,
    MediaAudioVoiceListLocal,
    MediaAudioSpeechLocal,
    MediaAudioTranscribeLocal,
    MediaAIDescribe,
    MediaTextGenerateLocal,
    MediaImageRead,
    MediaAITagBatchStart,
    MediaAITagBatchStatus,
    MediaAITagBatchCancel,
    MediaAITagBatchResume,
    MediaAITagBatchList,
    MediaJobGetLocal,
    MediaJobWaitLocal,
    MediaJobCancelLocal,
    PluginCapability(String),
    DownstreamMcp(String),
    McpServerList,
    McpTargetList,
    McpServerInspect,
    McpServerUpsert,
    McpServerRemove,
    McpRegistrationPlan,
    McpRegistrationApply,
    McpRegistrationApplyAll,
    McpRegistrationRemove,
    McpRegistrationRemoveAll,
    McpConnectionTest,
    BusinessIntegrationDynamic(BusinessCapabilityContract),
    MarketSearch,
    MarketInstalled,
    MarketInstallPlan,
    MarketInstall,
    EnvironmentStatus,
    EnvironmentInstall,
    EnvironmentVerify,
    EnvironmentRemove,
    EnvironmentSetLocation,
    EnvironmentMigrateLocation,
    /// 工作区级批量构建：界面「全量构建」与 MCP 共用同一条路径。
    ExtensionWorkspaceBuild,
    /// 工作区项目树能力，全部由 `crate::workspace_registry` 实现。
    WorkspaceSession(&'static str),
    WorkspaceRegistryResolve,
    WorkspaceRegistryContextGet,
    WorkspaceRegistryProjectList,
    WorkspaceRegistryProjectUpsert,
    WorkspaceRegistryProjectDelete,
    WorkspaceRegistryPathBind,
    WorkspaceRegistryCandidateList,
    WorkspaceRegistryCandidateAccept,
    WorkspaceRegistryCandidateDismiss,
    WorkspaceRegistryValidate,
    AssetPack(&'static str),
}

fn mission_plan_generation_request_id(input: &Value) -> Result<Option<&str>, &'static str> {
    let Some(value) = input.get("request_id") else {
        return Ok(None);
    };
    let value = value
        .as_str()
        .filter(|value| (8..=160).contains(&value.len()))
        .ok_or("request_id must be a string of 8..=160 characters")?;
    if !crate::app::mission_commands::valid_mission_plan_request_id(value) {
        return Err("request_id contains unsupported characters");
    }
    Ok(Some(value))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareMissionWorkspaceRequest {
    mission_id: String,
    expected_plan_revision: u64,
    request_id: String,
}

fn mission_workspace_prepare_request(
    input: &Value,
) -> Result<PrepareMissionWorkspaceRequest, Box<dyn Error>> {
    let request: PrepareMissionWorkspaceRequest = serde_json::from_value(input.clone())?;
    crate::mission::require_id("mission_id", &request.mission_id)?;
    if request.expected_plan_revision != 0 {
        return Err("mission.workspace.prepare only accepts plan revision zero".into());
    }
    mission_plan_generation_request_id(input)
        .map_err(std::io::Error::other)?
        .ok_or("mission.workspace.prepare requires request_id")?;
    Ok(request)
}

fn mission_workspace_prepare_input_schema() -> Value {
    json!({"type":"object","properties":{
        "mission_id":{"type":"string","minLength":1,"maxLength":160},
        "expected_plan_revision":{"type":"integer","enum":[0]},
        "request_id":{"type":"string","minLength":8,"maxLength":160}
    },"required":["mission_id","expected_plan_revision","request_id"],"additionalProperties":false})
}

// The public envelope adds replay/CAS/audit metadata only. The nested proposal
// is the existing deny_unknown_fields domain type; the Store remains the sole
// authority for graph, checks, paths, fixed assignments and budget validation.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManualMissionPlanRequest {
    mission_id: String,
    expected_plan_revision: u64,
    request_id: String,
    proposal: crate::mission::MissionPlanProposal,
    reason: String,
    #[serde(default)]
    source_reference: Option<String>,
}

fn mission_manual_plan_request(input: &Value) -> Result<ManualMissionPlanRequest, Box<dyn Error>> {
    let request: ManualMissionPlanRequest = serde_json::from_value(input.clone())?;
    crate::mission::require_id("mission_id", &request.mission_id)?;
    mission_plan_generation_request_id(input)
        .map_err(std::io::Error::other)?
        .ok_or("mission.plan.propose requires request_id")?;
    for (name, value, maximum) in [
        ("reason", Some(request.reason.as_str()), 2_000),
        (
            "source_reference",
            request.source_reference.as_deref(),
            1_024,
        ),
    ] {
        if let Some(value) = value {
            if value.trim().is_empty()
                || value.chars().count() > maximum
                || value.chars().any(char::is_control)
            {
                return Err(
                    format!("{name} must contain 1..={maximum} non-control characters").into(),
                );
            }
        }
    }
    Ok(request)
}

fn mission_manual_plan_input_schema() -> Value {
    let text_items = json!({"type":"array","items":{"type":"string"}});
    let skill = json!({"type":"object","properties":{
        "skill_id":{"type":"string"},"skill_version":{"type":"string"},
        "skill_digest":{"type":"string"}
    },"required":["skill_id","skill_version","skill_digest"],"additionalProperties":false});
    let expert = json!({"type":["object","null"],"properties":{
        "expert_id":{"type":"string"},"expert_version":{"type":"string"},
        "expert_digest":{"type":"string"},
        "skill_pins":{"type":"array","items":skill}
    },"required":["expert_id","expert_version","expert_digest"],"additionalProperties":false});
    let execution = json!({"type":"object","properties":{
        "executor":{"type":"string"},"model":{"type":"string"},
        "runtime_instance_id":{"type":["string","null"]},
        "role_id":{"type":"string"},"service_id":{"type":"string"},"expert":expert
    },"required":["executor"],"additionalProperties":false});
    let task = json!({"type":"object","properties":{
        "id":{"type":"string"},"title":{"type":"string"},"objective":{"type":"string"},
        "depends_on":text_items,"read_paths":text_items,"write_paths":text_items,
        "acceptance_criteria":text_items,"required_checks":text_items,
        "execution":execution,"repair_of":{"type":"string"}
    },"required":["id","title","execution"],"additionalProperties":false});
    let budget = json!({"type":"object","properties":{
        "max_rounds":{"type":"integer"},"max_minutes":{"type":"integer"},
        "max_repair_attempts":{"type":"integer"},
        "max_total_tokens":{"type":["integer","null"]},
        "max_cost":{"type":["number","null"]},"currency":{"type":["string","null"]}
    },"required":["max_rounds","max_minutes","max_repair_attempts"],"additionalProperties":false});
    let scheduling = json!({"type":["object","null"],"properties":{
        "max_active_tasks":{"type":"integer"},
        "task_resources":{"type":"object","additionalProperties":text_items},
        "executor_limits":{"type":"object","additionalProperties":{"type":"integer"}}
    },"required":["max_active_tasks"],"additionalProperties":false});
    json!({"type":"object","properties":{
        "mission_id":{"type":"string","minLength":1,"maxLength":160},
        "expected_plan_revision":{"type":"integer","minimum":0},
        "request_id":{"type":"string","minLength":8,"maxLength":160},
        "reason":{"type":"string","minLength":1,"maxLength":2000},
        "source_reference":{"type":"string","minLength":1,"maxLength":1024,
            "description":"Optional untrusted client_provided reference; not host-verified execution evidence and never read automatically."},
        "proposal":{"type":"object","properties":{
            "summary":{"type":"string"},"tasks":{"type":"array","items":task},
            "required_acceptance":text_items,"budget":budget,"scheduling":scheduling
        },"required":["summary","tasks","required_acceptance","budget"],"additionalProperties":false,
            "description":"Existing MissionPlanProposal; Store validates graph, required checks, paths, pinned assignment and budget. It is not confirmation or authorization."}
    },"required":["mission_id","expected_plan_revision","request_id","proposal","reason"],"additionalProperties":false})
}

#[derive(Clone)]
struct CapabilityRegistration {
    descriptor: CapabilityDescriptor,
    handler: CapabilityHandler,
}

fn run_plugin_cancellable(
    context: &InvocationContext,
    execution: &mut CapabilityExecutionContext<'_>,
    operation: impl FnOnce() -> Result<Value, Box<dyn Error>> + Send,
) -> Result<Value, Box<dyn Error>> {
    execution.check_cancelled()?;
    let control = crate::capability::plugin::scheduler::current_control()
        .ok_or("plugin invocation control unavailable")?;
    std::thread::scope(|scope| {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let worker_control = control.clone();
        scope.spawn(move || {
            let _scope = crate::capability::plugin::scheduler::InvocationScope::enter(
                &context.request_id,
                crate::capability::plugin::scheduler::Priority::Background,
                Some(worker_control),
            );
            let _ = send.send(operation().map_err(|error| error.to_string()));
        });
        let mut cancelled = None;
        loop {
            match receive.recv_timeout(std::time::Duration::from_millis(20)) {
                Ok(result) => {
                    return match cancelled {
                        Some(error) => Err(error),
                        None => result.map_err(Into::into),
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("plugin execution worker disconnected".into())
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            if cancelled.is_none() {
                if let Err(error) = execution.check_cancelled() {
                    control.cancel();
                    cancelled = Some(error);
                }
            }
        }
    })
}

impl CapabilityGateway {
    pub(crate) fn new(options: Options, worker_status: Arc<Mutex<LocalWorkerStatus>>) -> Self {
        Self::new_with_approval_manager(options, worker_status, ApprovalManager::global())
    }

    pub(crate) fn new_with_approval_manager(
        options: Options,
        worker_status: Arc<Mutex<LocalWorkerStatus>>,
        approval_manager: Arc<ApprovalManager>,
    ) -> Self {
        Self {
            downstream_mcp: DownstreamMcpManager::new(&options.state_path),
            business_provider: Arc::new(DashboardCatalogProvider::new(&options)),
            registry_cache: Arc::new(Mutex::new(RegistryCache::default())),
            options,
            worker_status,
            approval_manager,
        }
    }

    pub(crate) fn options(&self) -> &Options {
        &self.options
    }

    /// Short-lived CLI processes must prime the remote business catalog before
    /// building a Workflow preflight, otherwise dynamic Dashboard capabilities
    /// are absent from the first (and only) registry snapshot.
    pub(crate) fn refresh_business_catalog(&self) -> Result<(), Box<dyn Error>> {
        self.business_provider.refresh_catalog()
    }

    #[cfg(test)]
    pub(crate) fn replace_business_catalog_for_test(&self, snapshot: BusinessCatalogSnapshot) {
        let provider = self
            .business_provider
            .as_any()
            .downcast_ref::<DashboardCatalogProvider>()
            .expect("test Gateway must use the Dashboard business integration provider");
        provider.replace_snapshot(snapshot);
        self.invalidate_registry_cache();
    }

    fn invalidate_registry_cache(&self) {
        if let Ok(mut cache) = self.registry_cache.lock() {
            cache.revision = cache.revision.wrapping_add(1);
            cache.refreshed_at = None;
            cache.catalog = None;
        }
    }

    pub(crate) fn list_capabilities(
        &self,
        context: &InvocationContext,
    ) -> Result<Vec<CapabilityDescriptor>, Box<dyn Error>> {
        let _visibility_context = (
            context.source.as_str(),
            context.principal.as_str(),
            context.request_id.as_str(),
        );
        // The catalog snapshot and the registry are separate locks/state. A
        // background catalog refresh between reading the snapshot and building
        // the registry would otherwise let a new capability enter the registry
        // but be filtered out by the old ID set (or vice versa). Retry until the
        // catalog generation is stable around the registry read; MCP clients
        // then never observe a partially applied catalog after a change
        // notification.
        for _ in 0..8 {
            let snapshot = self.business_provider.catalog_snapshot();
            let generation = snapshot.as_ref().map(|value| value.generation.clone());
            let catalog_ids = snapshot.map(|snapshot| {
                snapshot
                    .items
                    .into_iter()
                    .map(|item| item.id)
                    .collect::<std::collections::BTreeSet<_>>()
            });
            let registry = self.registry()?;
            let control_plane_available = control_plane_provider::available(&self.options);
            let after_generation = self
                .business_provider
                .catalog_snapshot()
                .map(|value| value.generation);
            if generation != after_generation {
                continue;
            }
            return Ok(registry
                .registrations
                .values()
                .filter(|registration| {
                    if conversation_preview_owner(&registry.plugins, registration).is_some() {
                        return false;
                    }
                    let visible_for_mode = control_plane_available
                        || registration
                            .descriptor
                            .availability
                            .available_without_control_plane();
                    if !visible_for_mode {
                        return false;
                    }
                    if is_svn_admin_capability(&registration.descriptor.id) {
                        return false;
                    }
                    if is_task_scoped_capability(&registration.descriptor.id)
                        && context.source
                            != crate::capability::types::InvocationSource::DashboardWorker
                    {
                        return false;
                    }
                    // Once a fresh catalog is available, catalog-owned business
                    // capabilities absent from it have been removed by Dashboard
                    // and must no longer be projected through MCP. Other
                    // control-plane providers (media, review, distribution) use
                    // their own contracts and are intentionally unaffected.
                    if let Some(ids) = catalog_ids.as_ref() {
                        if is_business_integration_handler(&registration.handler)
                            && !ids.contains(&registration.descriptor.id)
                        {
                            return false;
                        }
                    }
                    true
                })
                .map(|registration| {
                    let mut descriptor = registration.descriptor.clone();
                    annotate_business_exhibit_id_contract(&mut descriptor);
                    descriptor
                })
                .collect());
        }
        Err("capability catalog changed repeatedly while reading the registry".into())
    }

    pub(crate) fn search_capabilities(
        &self,
        context: &InvocationContext,
        params: &Value,
    ) -> Result<Value, Box<dyn Error>> {
        let query = params
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let group = params
            .get("group")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let surface = params
            .get("surface")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let availability = params
            .get("availability")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let source = params
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 100) as usize;
        let all_capabilities = self.list_capabilities(context)?;
        let generation = capability_catalog_generation(&all_capabilities);
        let filter_generation =
            capability_catalog_filter_generation(&query, &group, &surface, &availability, &source);
        let offset = parse_capability_catalog_cursor(
            params.get("cursor").and_then(Value::as_str),
            &generation,
            &filter_generation,
        )?;
        let mut capabilities = all_capabilities;
        capabilities.retain(|capability| {
            let searchable = format!(
                "{} {} {} {}",
                capability.id, capability.name, capability.description, capability.source
            )
            .to_ascii_lowercase();
            (query.is_empty() || searchable.contains(&query))
                && (group.is_empty() || capability.discovery_group() == group)
                && (surface.is_empty() || capability.discovery_surface() == surface)
                && (availability.is_empty() || capability.availability.as_str() == availability)
                && (source.is_empty() || capability.source.to_ascii_lowercase().contains(&source))
        });
        if offset > capabilities.len() {
            return Err("invalid capability catalog cursor".into());
        }
        let end = offset.saturating_add(limit).min(capabilities.len());
        let items = capabilities[offset..end]
            .iter()
            .map(|capability| {
                let schema_bytes = serde_json::to_vec(&capability.input_schema)
                    .map(|schema| schema.len())
                    .unwrap_or_default();
                json!({
                    "id": capability.id,
                    "name": capability.name,
                    "description": capability.description,
                    "version": capability.version,
                    "source": capability.source,
                    "sourceKind": capability.source_kind(),
                    "contractSource": capability.contract_source,
                    "contractGeneration": capability.contract_generation,
                    "availability": capability.availability,
                    "riskLevel": capability.risk_level,
                    "approvalRequired": capability.approval_required,
                    "executionMode": capability.execution_mode,
                    "supportsProgress": capability.supports_progress,
                    "supportsCancel": capability.supports_cancel,
                    "requiredScope": capability.required_scope,
                    "dashboardRoute": capability.dashboard_route,
                    "discoveryGroup": capability.discovery_group(),
                    "discoverySurface": capability.discovery_surface(),
                    "schemaBytes": schema_bytes,
                    "schemaAvailable": true
                })
            })
            .collect::<Vec<_>>();
        let mut result = json!({
            "items": items,
            "total": capabilities.len(),
            "capabilityGeneration": generation
        });
        if end < capabilities.len() {
            result["nextCursor"] = json!(format_capability_catalog_cursor(
                result["capabilityGeneration"].as_str().unwrap_or_default(),
                &filter_generation,
                end
            ));
        }
        Ok(result)
    }

    pub(crate) fn describe_capability(
        &self,
        context: &InvocationContext,
        params: &Value,
    ) -> Result<Value, Box<dyn Error>> {
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or("system.capability.describe requires a non-empty id")?;
        let capability = self
            .list_capabilities(context)?
            .into_iter()
            .find(|capability| capability.id == id)
            .ok_or_else(|| format!("capability not found: {id}"))?;
        Ok(json!({
            "id": capability.id,
            "name": capability.name,
            "description": capability.description,
            "version": capability.version,
            "source": capability.source,
            "sourceKind": capability.source_kind(),
            "contractSource": capability.contract_source,
            "contractGeneration": capability.contract_generation,
            "availability": capability.availability,
            "riskLevel": capability.risk_level,
            "approvalRequired": capability.approval_required,
            "executionMode": capability.execution_mode,
            "supportsProgress": capability.supports_progress,
            "supportsCancel": capability.supports_cancel,
            "idempotency": capability.idempotency,
            "retryPolicy": capability.retry_policy,
            "concurrency": capability.concurrency,
            "requiredScope": capability.required_scope,
            "dashboardRoute": capability.dashboard_route,
            "discoveryGroup": capability.discovery_group(),
            "discoverySurface": capability.discovery_surface(),
            "inputSchema": capability.input_schema
        }))
    }

    fn registry(&self) -> Result<Arc<CapabilityCatalog>, Box<dyn Error>> {
        let mut trace = Trace::new("plugin.gateway.registry", "", "");
        loop {
            let plugin_snapshot = crate::capability::plugin::registry_snapshot()?;
            trace.mark("plugin_snapshot");
            let revision = {
                let cache = self
                    .registry_cache
                    .lock()
                    .map_err(|_| "capability registry cache lock poisoned")?;
                // The discovery epoch is process-wide, so in a test binary every
                // other test that mutates plugins or MCP servers would knock
                // this cache out from under the test currently running.  Tests
                // therefore keep the plain TTL behaviour and assert the epoch
                // contract directly instead.
                #[cfg(not(test))]
                let epoch_current =
                    cache.epoch == CAPABILITY_DISCOVERY_EPOCH.load(Ordering::Acquire);
                #[cfg(test)]
                let epoch_current = true;
                if cache
                    .refreshed_at
                    .is_some_and(|refreshed_at| refreshed_at.elapsed() < REGISTRY_CACHE_TTL)
                    && epoch_current
                {
                    if let Some(catalog) = cache
                        .catalog
                        .as_ref()
                        .filter(|catalog| Arc::ptr_eq(&catalog.plugins, &plugin_snapshot))
                    {
                        trace.mark("cache_lookup");
                        trace.outcome("hit");
                        return Ok(catalog.clone());
                    }
                }
                cache.revision
            };

            // Registry construction scans local extension state and can be
            // slow. Never hold the cache lock during that work. A revision
            // guard prevents an older concurrent build from overwriting a
            // newer invalidated catalog.
            let registrations = self.build_registry_from_snapshot(Some(&plugin_snapshot))?;
            trace.mark("catalog_build");
            if !Arc::ptr_eq(
                &plugin_snapshot,
                &crate::capability::plugin::registry_snapshot()?,
            ) {
                continue;
            }
            let mut cache = self
                .registry_cache
                .lock()
                .map_err(|_| "capability registry cache lock poisoned")?;
            if cache.revision != revision {
                continue;
            }
            cache.epoch = CAPABILITY_DISCOVERY_EPOCH.load(Ordering::Acquire);
            cache.refreshed_at = Some(Instant::now());
            let catalog = Arc::new(CapabilityCatalog {
                registrations,
                plugins: plugin_snapshot,
            });
            cache.catalog = Some(catalog.clone());
            trace.outcome("rebuilt");
            return Ok(catalog);
        }
    }

    fn cached_capability_count(&self) -> Option<usize> {
        self.registry_cache.lock().ok().and_then(|cache| {
            cache
                .catalog
                .as_ref()
                .map(|catalog| catalog.registrations.len())
        })
    }

    /// 内核内置能力 ID。
    ///
    /// 创作期冲突预检要回答「内核已经占用了哪些 ID」，但不能为此重建整张注册表：
    /// 重建会连带发现下游 MCP 与业务目录，用户侧 MCP 故障不该让插件创作测试失败。
    pub(crate) fn builtin_capability_ids(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        Ok(self
            .build_registry_from_snapshot(None)?
            .into_keys()
            .collect())
    }

    fn build_registry_from_snapshot(
        &self,
        plugin_snapshot: Option<&PluginSnapshot>,
    ) -> Result<BTreeMap<String, CapabilityRegistration>, Box<dyn Error>> {
        let mut registry = BTreeMap::new();
        let ai_client_targets = crate::app::ai_provider_import::known_adapter_ids();
        let builtins = [
            registration(
                "system.capability.search",
                "能力目录搜索",
                "按关键字、分组、surface、可用性和来源搜索当前可见能力，仅返回轻量摘要。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "maxLength": 2000 },
                        "group": { "type": "string" },
                        "surface": { "type": "string" },
                        "availability": { "type": "string", "enum": ["local", "network_service", "control_plane"] },
                        "source": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20 },
                        "cursor": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::CapabilityCatalogSearch,
            ),
            registration(
                "system.capability.describe",
                "能力详情",
                "按稳定能力 ID 返回能力契约和完整输入 Schema。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": { "id": { "type": "string", "minLength": 1 } },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::CapabilityCatalogDescribe,
            ),
            registration(
                "system.help.search",
                "搜索任务指南与手册",
                "按用户任务搜索已安装扩展和 Agent 手册，返回轻量摘要与前置状态，不执行任务。",
                "read_only",
                json!({"type":"object","properties":{
                    "query":{"type":"string","maxLength":2000},
                    "kind":{"type":"string","enum":["","task","topic"]},
                    "source":{"type":"string","maxLength":200},
                    "limit":{"type":"integer","minimum":1,"maximum":200},
                    "offset":{"type":"integer","minimum":0}
                },"additionalProperties":false}),
                CapabilityHandler::HelpSearch,
            ),
            registration(
                "system.help.get",
                "读取使用指南",
                "读取指南正文、模板参数、来源版本与依赖状态，不调用业务能力。",
                "read_only",
                json!({"type":"object","properties":{"id":{"type":"string","minLength":1,"maxLength":300}},
                    "required":["id"],"additionalProperties":false}),
                CapabilityHandler::HelpGet,
            ),
            registration(
                "system.help.render",
                "生成任务提示词",
                "校验模板参数和可选指南摘要并生成请求文字，不发送、不执行、不授予权限。",
                "read_only",
                json!({"type":"object","properties":{
                    "id":{"type":"string","minLength":1,"maxLength":300},
                    "arguments":{"type":"object"},
                    "expected_sha256":{"type":"string","pattern":"^[a-f0-9]{64}$"}
                },"required":["id","arguments"],"additionalProperties":false}),
                CapabilityHandler::HelpRender,
            ),
            registration(
                "mcp.server.list",
                "MCP 服务列表",
                "读取本机 MCP Registry 中配置的服务摘要，不返回环境变量和请求头明文。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::McpServerList,
            ),
            registration(
                "ai.client.list",
                "AI 客户端列表",
                "检测本机支持的 AI 客户端，不读取配置中的密钥或敏感值。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::AIClientList,
            ),
            registration(
                "ai.client.status",
                "AI 客户端接入状态",
                "读取本机 AI 客户端的 HiMind 接入状态和模型摘要。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::AIClientStatus,
            ),
            registration(
                "ai.client.import",
                "接入 AI 客户端",
                "为指定 AI 客户端配置指定 AI 服务；执行前应确认目标客户端、服务源和本机配置变更。目标已注册其它来源时默认拒绝，replace=true 表示先撤销旧注册再写入。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": ai_client_targets.clone() },
                        "service": {
                            "type": "string",
                            "default": "managed",
                            "pattern": "^(managed|custom:[A-Za-z0-9_-]{1,64})$"
                        },
                        "replace": {
                            "type": "boolean",
                            "default": false,
                            "description": "目标客户端已注册其它 AI 服务时，先撤销旧注册再写入当前服务"
                        },
                        "expected_revision": { "type": "string", "pattern": "^[a-f0-9]{64}$", "description": "Harness 如提供此预览修订号，来源变化后会拒绝写入。" }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIClientImport,
            ),
            registration(
                "ai.client.remove",
                "移除 AI 客户端接入",
                "移除指定 AI 客户端中的 HiMind AI 配置并保留原配置备份。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": ai_client_targets.clone() },
                        "expected_revision": { "type": "string", "pattern": "^[a-f0-9]{64}$", "description": "Harness 如提供此预览修订号，来源变化后会拒绝移除。" }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIClientRemove,
            ),
            registration(
                "ai.client.import.plan",
                "生成 AI 客户端接入计划",
                "只读预览指定 AI 客户端接入 HiMind 将写入和备份的配置，不修改任何本机文件。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": ai_client_targets.clone() },
                        "service": { "type": "string", "description": "managed 或 custom:<id>；仅用于预览切换冲突" }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIClientImportPlan,
            ),
            registration(
                "ai.client.remove.plan",
                "生成 AI 客户端移除计划",
                "只读预览从指定 AI 客户端移除 HiMind 将写入和备份的配置，不修改任何本机文件。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": ai_client_targets.clone() },
                        "service": { "type": "string", "description": "可选服务源，便于客户端统一调用契约" }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIClientRemovePlan,
            ),
            registration(
                "ai.client.source.plan",
                "预览客户端来源切换",
                "区分原生账号、历史恢复和默认模型；只修改选定客户端配置。账号认证与实际会话生效由客户端验证。apply 必须携带 plan 的 revision。",
                "read_only",
                json!({
                    "type": "object", "additionalProperties": false,
                    "properties": {
                        "target": { "type": "string", "enum": ai_client_targets.clone() },
                        "action": { "type": "string", "enum": ["native_account", "restore_previous", "set_default"] },
                        "model": { "type": "string" },
                        "expected_revision": { "type": "string" },
                        "accept_drift": { "type": "boolean", "default": false }
                    },
                    "required": ["target", "action"]
                }),
                CapabilityHandler::AIClientSourcePlan,
            ),
            registration(
                "ai.client.source.apply",
                "应用客户端来源切换",
                "区分原生账号、历史恢复和默认模型；只修改选定客户端配置。账号认证与实际会话生效由客户端验证。apply 必须携带 plan 的 revision。",
                "local_write",
                json!({
                    "type": "object", "additionalProperties": false,
                    "properties": {
                        "target": { "type": "string", "enum": ai_client_targets.clone() },
                        "action": { "type": "string", "enum": ["native_account", "restore_previous", "set_default"] },
                        "model": { "type": "string" },
                        "expected_revision": { "type": "string" },
                        "accept_drift": { "type": "boolean", "default": false }
                    },
                    "required": ["target", "action", "expected_revision"]
                }),
                CapabilityHandler::AIClientSourceApply,
            ),
            registration(
                "ai.client.sync.plan",
                "生成 AI 客户端同步计划",
                "只读比较已注册客户端的已应用投影与当前 AI 服务/聚合入口期望态，返回待更新原因、写入和备份目标。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": ai_client_targets.clone() }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIClientSyncPlan,
            ),
            registration(
                "ai.client.sync",
                "同步 AI 客户端",
                "把已注册客户端更新到当前 AI 服务或聚合入口期望态；复用本机令牌与首次注册快照，不执行首次注册。客户端配置中由 HiMind 写入的字段被外部修改时默认拒绝写入，需显式传 accept_drift。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": ai_client_targets.clone() },
                        "expected_revision": {
                            "type": "string",
                            "description": "sync.plan 返回的 desired_revision；非空时用于拒绝过期计划"
                        },
                        "accept_drift": {
                            "type": "boolean",
                            "description": "为 true 时覆盖客户端配置里被外部修改的 HiMind 托管字段；默认 false 会拒绝写入"
                        }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIClientSync,
            ),
            registration(
                "ai.client.sync-all",
                "同步全部待更新 AI 客户端",
                "批量同步当前处于待更新且无阻塞冲突的 AI 客户端；阻塞项保留并单独返回。",
                "local_write",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::AIClientSyncAll,
            ),
            registration(
                "ai.service.list",
                "AI 服务列表",
                "读取本机可用的 AI 服务：HiMind 分发服务摘要与用户自定义服务；不返回 API Key。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::AIServiceList,
            ),
            registration(
                "ai.service.custom.upsert",
                "保存自定义 AI 服务",
                "新增或更新本机自定义 AI 供应商服务；API Key 加密保存，不落明文。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" },
                        "display_name": { "type": "string" },
                        "base_url": { "type": "string" },
                        "protocol": { "type": "string", "enum": ["openai-chat", "openai-responses", "anthropic"] },
                        "model": { "type": "string" },
                        "models": { "type": "array", "items": { "type": "string" } },
                        "image_model": { "type": "string" },
                        "image_adapter": { "type": "string", "enum": ["", "openai-images", "ark-images"] },
                        "media": {
                            "type": "object",
                            "description": "媒体能力槽位：image.generate / image.edit / video.generate → { adapter, model }",
                            "additionalProperties": {
                                "type": "object",
                                "properties": {
                                    "adapter": { "type": "string" },
                                    "model": { "type": "string" }
                                },
                                "required": ["model"],
                                "additionalProperties": false
                            }
                        },
                        "api_key": { "type": "string" }
                    },
                    "required": ["id", "display_name", "base_url", "protocol", "model"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIServiceCustomUpsert,
            ),
            registration(
                "ai.service.custom.remove",
                "删除自定义 AI 服务",
                "删除本机自定义 AI 供应商服务及其加密存储的 API Key。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": { "id": { "type": "string" } },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIServiceCustomRemove,
            ),
            registration(
                "ai.service.custom.model.list",
                "拉取自定义 AI 服务模型",
                "读取指定自定义 AI 服务的可用模型；标准供应商走 /models，火山方舟 Agent Plan 使用 1 Token Messages 探测并返回目录模型；不修改任何配置。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": { "id": { "type": "string" } },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIServiceCustomListModels,
            ),
            registration(
                "ai.service.image.set",
                "设置媒体能力服务",
                "指定本机哪个 AI 服务、哪个模型用于某个媒体能力（image.generate / image.edit / video.generate）；model 留空表示跟随该服务的默认模型。id 传空字符串清除该能力的主选与备用。不影响对话使用的服务。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "maxLength": 64 },
                        "model": { "type": "string", "maxLength": 128 },
                        "capability": {
                            "type": "string",
                            "enum": ["image.generate", "image.edit", "video.generate"]
                        }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AIServiceImageSet,
            ),
            registration(
                "mcp.server.inspect",
                "查看 MCP 服务",
                "读取指定 MCP 服务的非敏感配置和来源信息。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": { "server_id": { "type": "string" } },
                    "required": ["server_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::McpServerInspect,
            ),
            registration(
                "mcp.server.upsert",
                "保存 MCP 服务",
                "新增或更新本机 MCP 服务；敏感值只写入 Agent 本地加密存储，并在返回结果中脱敏。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "server_id": { "type": "string", "maxLength": 32 },
                        "display_name": { "type": "string" },
                        "transport": { "type": "string", "enum": ["stdio", "streamable-http"] },
                        "command": { "type": "string" },
                        "args": { "type": "array", "items": { "type": "string" } },
                        "env": { "type": "object", "additionalProperties": { "type": "string" } },
                        "cwd": { "type": "string" },
                        "url": { "type": "string" },
                        "headers": { "type": "object", "additionalProperties": { "type": "string" } },
                        "tool_call_timeout_ms": { "type": "integer", "minimum": 1, "maximum": 600000 },
                        "fail_on_startup_error": { "type": "boolean" },
                        "reconnect": { "type": "boolean" },
                        "enabled": { "type": "boolean" }
                    },
                    // `transport` is required for a new row, but optional when
                    // patching an existing row; the handler keeps the stored
                    // transport in that case.
                    "required": ["server_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::McpServerUpsert,
            ),
            registration(
                "mcp.server.remove",
                "删除 MCP 服务",
                "从本机 MCP Registry 删除指定个人服务，并让下一次 HiMind AI 会话重新加载配置。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": { "server_id": { "type": "string" } },
                    "required": ["server_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::McpServerRemove,
            ),
            registration(
                "mcp.target.list",
                "AI 客户端目标列表",
                "读取 Agent MCP 可注册的本机 AI 客户端及其已发现状态。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::McpTargetList,
            ),
            registration(
                "mcp.registration.plan",
                "规划 MCP 注册",
                "计算 Agent MCP 注册到本机 AI 客户端所需的变更和风险提示。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": { "target_id": { "type": "string" } },
                    "required": ["target_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::McpRegistrationPlan,
            ),
            registration(
                "mcp.registration.apply",
                "应用 MCP 注册",
                "将 Agent MCP 注册到指定本机 AI 客户端，保留原配置并在写入前备份。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "target_id": { "type": "string" },
                        "reset_invalid": { "type": "boolean" }
                    },
                    "required": ["target_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::McpRegistrationApply,
            ),
            registration(
                "mcp.registration.apply-all",
                "批量应用 MCP 注册",
                "将 Agent MCP 注册到已检测到的本机 AI 客户端；各目标独立执行并返回成功与失败明细。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "detected_only": { "type": "boolean" },
                        "reset_invalid": { "type": "boolean" }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::McpRegistrationApplyAll,
            ),
            registration(
                "mcp.registration.remove",
                "移除 MCP 注册",
                "从指定本机 AI 客户端移除 Agent MCP 配置并保留备份。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": { "target_id": { "type": "string" } },
                    "required": ["target_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::McpRegistrationRemove,
            ),
            registration(
                "mcp.registration.remove-all",
                "移除全部 MCP 注册",
                "移除已检测 AI 工具中的 HiMind MCP 配置，保留原配置备份。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": { "detected_only": { "type": "boolean" } },
                    "additionalProperties": false
                }),
                CapabilityHandler::McpRegistrationRemoveAll,
            ),
            registration(
                "mcp.connection.test",
                "测试 MCP 连接",
                "真实执行 MCP initialize 和 tools/list，返回协议、版本、工具数和错误分类。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": { "server_id": { "type": "string" } },
                    "required": ["server_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::McpConnectionTest,
            ),
            registration(
                "approval.scope.request", "申请明确影响范围", "提出绑定可信会话工作区、具体能力和完整目标参数的范围合同。标准下仅首次确认；返回等待状态不是已授权。不能通过参数代为批准。",
                "local_write", json!({"type":"object","properties":{"workspace_root":{"type":"string"},"operations":{"type":"object","minProperties":1,"maxProperties":32,"additionalProperties":{"type":"object"}},"expires_at_unix":{"type":"integer","minimum":1}},"required":["workspace_root","operations","expires_at_unix"],"additionalProperties":false}), CapabilityHandler::LocalApprovalScopeRequest,
            ),
            registration(
                "approval.scope.status", "查询影响范围授权", "只读核对范围的合同、审核来源、有效期和撤销状态。不批准或执行。", "read_only",
                json!({"type":"object","properties":{"id":{"type":"string","minLength":1}},"required":["id"],"additionalProperties":false}), CapabilityHandler::LocalApprovalScopeStatus,
            ),
            registration(
                "approval.scope.revoke", "撤销影响范围授权", "立即撤销一项本机精确范围授权；未执行的后续操作将重新判定。", "local_action",
                json!({"type":"object","properties":{"id":{"type":"string","minLength":1}},"required":["id"],"additionalProperties":false}), CapabilityHandler::LocalApprovalScopeRevoke,
            ),
            registration(
                "extension.authoring.identity",
                "扩展创作身份",
                "返回当前 Agent 的创作者身份，用于生成插件和 Skill Manifest。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::AuthoringIdentity,
            ),
            registration(
                "extension.authoring.preflight",
                "扩展创作预检",
                "检查当前工作区、扩展创作 Skill、所选类型的 Agent 能力和运行模式。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["plugin", "skill", "workflow"] },
                        "workspace_root": { "type": "string" }
                    },
                    "required": ["kind"],
                    "additionalProperties": false
                }),
                CapabilityHandler::AuthoringPreflight,
            ),
            // 扩展开发工具链：能力由内核实现，并作为内置插件
            // com.himind.extension-development-tools 的对外能力暴露给 MCP/UI。
            registration_versioned(
                "extension.environment.preflight",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "扩展开发环境预检",
                "检查扩展工程类型需要的工具链、工作区和内置能力是否就绪。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["plugin", "skill", "workflow"] }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.plugin.scaffold",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "创建插件工程",
                "在用户指定工作区创建可独立构建的 HiMind 插件工程。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "output_dir": { "type": "string" },
                        "name": { "type": "string" },
                        "display_name": { "type": "string" },
                        "description": { "type": "string" },
                        "author": { "type": "string" },
                        "categories": { "type": "array", "items": { "type": "string" } },
                        "release_notes": { "type": "string" },
                        "template": { "type": "string", "enum": ["readonly-tool", "job-worker", "ui-tool"] },
                        "distribution_targets": { "type": "array", "minItems": 1, "uniqueItems": true, "items": { "enum": ["workbench", "github"] } }
                    },
                    "required": ["workspace_root", "output_dir", "name", "display_name", "description", "author", "categories", "release_notes"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.plugin.validate",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "校验插件工程",
                "校验 HiMind 插件工程或 .hmpkg 制品。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "path": { "type": "string" }
                    },
                    "required": ["workspace_root", "path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.plugin.build",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "构建插件",
                "在工作区内运行插件测试并构建入口文件。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "path": { "type": "string" }
                    },
                    "required": ["workspace_root", "path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.plugin.package",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "打包插件",
                "校验并打包 HiMind .hmpkg 制品。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["workspace_root", "path", "output"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.skill.scaffold",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "创建技能工程",
                "在用户指定工作区创建独立的 HiMind Skill 工程。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "output_dir": { "type": "string" },
                        "slug": { "type": "string" },
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "version": { "type": "string" },
                        "min_agent_version": { "type": "string" },
                        "description": { "type": "string" },
                        "author": { "type": "string" },
                        "categories": { "type": "array", "items": { "type": "string" } },
                        "release_notes": { "type": "string" },
                        "supported_clients": { "type": "array", "items": { "type": "string" } },
                        "distribution_targets": { "type": "array", "minItems": 1, "uniqueItems": true, "items": { "enum": ["workbench", "github"] } }
                    },
                    "required": ["workspace_root", "output_dir", "slug", "name", "description", "author", "categories", "release_notes"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.skill.validate",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "校验技能工程",
                "校验 HiMind Skill 工程或 .hmskill 制品。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "path": { "type": "string" }
                    },
                    "required": ["workspace_root", "path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.skill.package",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "打包技能",
                "校验并打包 HiMind .hmskill 制品。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["workspace_root", "path", "output"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.workflow.scaffold",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "创建工作流工程",
                "在用户指定工作区创建标准目录结构的 HiMind Workflow 工程。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "output_dir": { "type": "string" },
                        "slug": { "type": "string" },
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "version": { "type": "string" },
                        "min_agent_version": { "type": "string" },
                        "description": { "type": "string" },
                        "author": { "type": "string" },
                        "categories": { "type": "array", "items": { "type": "string" } },
                        "release_notes": { "type": "string" },
                        "template": { "type": "string", "enum": ["strict", "segmented", "flexible", "development-loop", "capability-pipeline"] },
                        "distribution_targets": { "type": "array", "minItems": 1, "uniqueItems": true, "items": { "enum": ["workbench", "github"] } }
                    },
                    "required": ["workspace_root", "output_dir", "slug", "name", "description", "author", "release_notes"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.workflow.validate",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "校验工作流工程",
                "深度校验 HiMind Workflow 工程或 .hmwf 制品。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "path": { "type": "string" }
                    },
                    "required": ["workspace_root", "path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.workflow.build",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "构建工作流",
                "执行 Workflow 工程契约检查并返回构建摘要。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "path": { "type": "string" }
                    },
                    "required": ["workspace_root", "path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration_versioned(
                "extension.workflow.package",
                crate::extension_toolchain::DEVELOPMENT_TOOLS_PLUGIN_VERSION,
                "打包工作流",
                "校验并打包确定性 HiMind .hmwf 制品。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["workspace_root", "path", "output"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionToolchain,
            ),
            registration(
                "extension.workspace.current",
                "当前扩展工作区",
                "返回当前扩展工作区、绑定来源，以及检测到的插件或 Skill 项目身份。可传入 workspace_root 查询指定会话的工作区。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": { "workspace_root": { "type": "string" } },
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionWorkspaceCurrent,
            ),
            registration(
                "extension.workspace.bind",
                "绑定扩展工作区",
                "将外部 AI 会话绑定到聚合仓库、插件或 Skill 目录；绑定按会话累加，互不覆盖。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": { "workspace_root": { "type": "string", "minLength": 1 } },
                    "required": ["workspace_root"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionWorkspaceBind,
            ),
            registration(
                "extension.workspace.clear",
                "清除扩展工作区绑定",
                "清除 Agent 保存的外部 AI 扩展工作区绑定；传入 workspace_root 只解除该目录，否则清除本机全部绑定。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": { "workspace_root": { "type": "string" } },
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionWorkspaceClear,
            ),
            registration(
                "extension.revision.create",
                "创建扩展修订",
                "基于已有插件或 Skill 候选创建下一个补丁版本，并清除旧测试、确认和提审状态。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["plugin", "skill"] },
                        "id": { "type": "string" },
                        "version": { "type": "string" }
                    },
                    "required": ["kind", "id", "version"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionRevisionCreate,
            ),
            registration(
                "extension.lock",
                "扩展锁定快照",
                "读取当前 Agent 已安装扩展的来源、版本、摘要和依赖闭包。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::ExtensionLock,
            ),
            registration(
                "extension.expert.list",
                "列出本机专家",
                "列出本机可用于新 Mission 的专家及其精确版本、摘要与激活状态；已退役专家保留旧 Mission 引用。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::ExtensionExpertList,
            ),
            registration(
                "extension.expert.install",
                "安装指定版本专家",
                "从 source_id 指定的本地来源安装 expert_id 的精确 version；三项必须明确提供，旧 Mission 保留原有版本与摘要引用。写入须经宿主审批，模型不得代为批准。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "expert_id": { "type": "string", "minLength": 1 },
                        "version": { "type": "string", "minLength": 1 },
                        "source_id": { "type": "string", "minLength": 1 }
                    },
                    "required": ["expert_id", "version", "source_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionExpertInstall,
            ),
            registration(
                "extension.expert.retire",
                "退役本机专家",
                "将专家移出新 Mission 的可选范围，保留旧 Mission 引用的精确版本与摘要。写入须经宿主审批，模型不得代为批准。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "expert_id": { "type": "string", "minLength": 1 }
                    },
                    "required": ["expert_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionExpertRetire,
            ),
            registration(
                "extension.workflow.retire",
                "退役本机工作流",
                "收集所有 Mission 引用的精确工作流版本与摘要，迁入私有存储后移除公开包，保留旧 Mission 执行所需内容。写入须经宿主审批，模型不得代为批准。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workflow_id": { "type": "string", "minLength": 1 }
                    },
                    "required": ["workflow_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionWorkflowRetire,
            ),
            registration(
                "extension.distribution.target.get",
                "读取扩展分发目标",
                "读取扩展项目的生效分发目标（工作台 / GitHub / 两者）及其来源：项目覆盖、分发单元默认或系统默认。不传 kind 和 id 时返回全部项目。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["plugin", "skill", "workflow"] },
                        "id": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionDistributionTargetGet,
            ),
            registration(
                "extension.distribution.target.set",
                "设置扩展分发目标",
                "设置扩展项目的分发目标覆盖。传 targets 为生效集合，传 inherit=true 清除覆盖并回到分发单元默认。空集合会被拒绝。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["plugin", "skill", "workflow"] },
                        "id": { "type": "string", "minLength": 1 },
                        "targets": {
                            "type": "array",
                            "minItems": 1,
                            "items": { "type": "string", "enum": ["workbench", "github"] }
                        },
                        "inherit": { "type": "boolean" }
                    },
                    "required": ["kind", "id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionDistributionTargetSet,
            ),
            registration(
                "extension.distribution.preview",
                "预览扩展发布",
                "在不产生任何远端副作用的前提下，返回这次发布的目标、仓库、tag、资产名、制品摘要与凭据状态。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["plugin", "skill", "workflow"] },
                        "id": { "type": "string" },
                        "version": { "type": "string" }
                    },
                    "required": ["kind", "id", "version"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionDistributionPreview,
            ),
            registration_versioned(
                "extension.distribution.publish",
                "1.1.0",
                "按目标发布扩展",
                "按只读预览返回的 Candidate SHA 和 preview_revision 重新核对来源、目标、仓库、分支及签名身份后再发布；Catalog 失败保留 catalog_pending，工作台目标单独提审。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["plugin", "skill", "workflow"] },
                        "id": { "type": "string" },
                        "version": { "type": "string" },
                        "candidate_sha256": { "type": "string", "pattern": "^[0-9a-fA-F]{64}$" },
                        "preview_revision": { "type": "string", "pattern": "^[0-9a-fA-F]{64}$" }
                    },
                    "required": ["kind", "id", "version", "candidate_sha256", "preview_revision"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionDistributionPublish,
            ),
            registration_versioned(
                "distribution.release.publish.github",
                "1.0.0",
                "发布制品到 GitHub Release",
                "把工作区内的制品作为 GitHub Release 资产投递到指定仓库（tag + 资产），使用本机已授权的 GitHub 令牌，且尊重账号绑定的仓库白名单。语义是仓库级发布：不含工作台的组织审核与不可变制品签名，不连接工作台也能用。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "artifact_path": { "type": "string" },
                        "repository": { "type": "string" },
                        "tag": { "type": "string" },
                        "asset_name": { "type": "string" },
                        "release_name": { "type": "string" },
                        "release_notes": { "type": "string" },
                        "channel": { "type": "string" },
                        "prerelease": { "type": "boolean" },
                        "expected_sha256": { "type": "string" },
                        "kind": { "type": "string", "enum": ["plugin", "skill", "workflow", "expert", "instruction", "artifact"] },
                        "id": { "type": "string" },
                        "version": { "type": "string" },
                        // 软件发布请求（工作台）同形状：独立模式下同一个步骤输入可以走这里。
                        "product_id": { "type": "string" },
                        "product_name": { "type": "string" },
                        "product_type": { "type": "string" },
                        "platform": { "type": "string" },
                        "architecture": { "type": "string" },
                        "package_type": { "type": "string" },
                        "mandatory": { "type": "boolean" },
                        "rollout_percent": { "type": "integer" },
                        "inspection_receipt": { "type": "string" },
                        "expected_size": { "type": "integer" },
                        "confirmed": { "type": "boolean" }
                    },
                    "required": ["workspace_root", "artifact_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::GithubReleasePublish,
            ),
            // 软件分发其余 4 条能力：随 Agent 发布的内核实现（同 ID 内置插件身份）。
            registration_versioned(
                "distribution.project.inspect",
                crate::distribution_native::SOFTWARE_DISTRIBUTION_PLUGIN_VERSION,
                "检查分发项目",
                "检查本机项目的分发接入形态（.NET/WPF/Unity），给出推荐包类型与客户端安装状态。",
                "read_only",
                json!({ "type": "object", "additionalProperties": true }),
                CapabilityHandler::DistributionProjectInspect,
            ),
            registration_versioned(
                "distribution.artifact.inspect",
                crate::distribution_native::SOFTWARE_DISTRIBUTION_PLUGIN_VERSION,
                "检查分发制品",
                "校验制品文件（类型/扩展名/结构/大小），返回摘要与发布所需的元信息。",
                "read_only",
                json!({ "type": "object", "additionalProperties": true }),
                CapabilityHandler::DistributionArtifactInspect,
            ),
            registration_versioned(
                "distribution.channel.resolve",
                crate::distribution_native::SOFTWARE_DISTRIBUTION_PLUGIN_VERSION,
                "解析渠道版本",
                "读取受信任的 GitHub 渠道文档，校验 product_id/渠道/摘要/签名与灰度，返回可更新版本。",
                "network_read",
                json!({ "type": "object", "additionalProperties": true }),
                CapabilityHandler::DistributionChannelResolve,
            ),
            registration_versioned(
                "distribution.release.resolve",
                crate::distribution_native::SOFTWARE_DISTRIBUTION_PLUGIN_VERSION,
                "解析工作台版本",
                "通过已配置的 AI 工作台解析软件更新，并校验返回清单的可信签名。",
                "network_read",
                json!({ "type": "object", "additionalProperties": true }),
                CapabilityHandler::DistributionReleaseResolve,
            ),
            registration(
                "extension.distribution.state.get",
                "读取扩展分发台账",
                "读取扩展制品的分发台账：每个版本在各目标上的状态、tag、Release 地址、制品摘要与错误信息。不传 kind 和 id 时返回全部记录。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["plugin", "skill", "workflow"] },
                        "id": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionDistributionStateGet,
            ),
            registration(
                "vcs.github.account.get",
                "读取 GitHub 账号",
                "读取本机保存的 GitHub 分发账号状态（登录名与已授权仓库）。不返回令牌内容。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::GithubAccountGet,
            ),
            registration(
                "vcs.github.account.set",
                "授权 GitHub 账号",
                "校验并保存 GitHub 分发凭据：先用令牌调用 GitHub 校验登录名，再以 DPAPI 加密存储。令牌不会写入日志或项目记录。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "token": { "type": "string", "minLength": 1 },
                        "token_kind": { "type": "string", "enum": ["fine_grained_pat", "classic_pat"] },
                        "repositories": {
                            "type": "array",
                            "items": { "type": "string" }
                        }
                    },
                    "required": ["token"],
                    "additionalProperties": false
                }),
                CapabilityHandler::GithubAccountSet,
            ),
            registration(
                "vcs.github.account.remove",
                "解除 GitHub 授权",
                "删除本机保存的 GitHub 分发凭据。",
                "local_write",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::GithubAccountRemove,
            ),
            registration(
                "vcs.github.app.authorize.start",
                "开始 GitHub App 授权",
                "申请 GitHub App 设备码，返回 user_code 与验证地址，用户在浏览器完成授权后用 vcs.github.app.authorize.poll 继续。需要组织先注册 App 并配置 HIMIND_GITHUB_APP_CLIENT_ID。",
                "local_write",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::GithubAppAuthorizeStart,
            ),
            registration(
                "vcs.github.app.authorize.poll",
                "轮询 GitHub App 授权",
                "用设备码换取 user token；返回 pending / slow_down 时按 interval 再次调用。授权成功会保存授权事实并返回可用安装列表。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": { "device_code": { "type": "string", "minLength": 1 } },
                    "required": ["device_code"],
                    "additionalProperties": false
                }),
                CapabilityHandler::GithubAppAuthorizePoll,
            ),
            registration(
                "vcs.github.app.installation.list",
                "列出 GitHub App 安装",
                "列出当前用户可用的 GitHub App 安装（组织或个人），供绑定发布目标。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::GithubAppInstallations,
            ),
            registration(
                "vcs.github.app.installation.select",
                "绑定 GitHub App 安装",
                "绑定选定的安装；之后的发布、安装与私仓读取都使用该安装签发的短期令牌。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": { "installation_id": { "type": "string", "minLength": 1 } },
                    "required": ["installation_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::GithubAppInstallationSelect,
            ),
            registration(
               "extension.distribution.install.plan",
                "解析扩展安装计划",
                "读取 GitHub Release 的发布清单，按依赖优先的拓扑序返回安装计划。会在本机验证依赖是否已安装、pin 是否与清单一致，不写入任何安装目录。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "repository": { "type": "string", "minLength": 1 },
                        "tag": { "type": "string", "minLength": 1 },
                        "id": { "type": "string", "minLength": 1 },
                        "version": { "type": "string", "minLength": 1 }
                    },
                    "required": ["repository", "tag", "id", "version"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ReleaseInstallPlan,
            ),
            registration(
                "extension.distribution.install",
                "从 Release 安装扩展",
                "按发布清单安装扩展：逐个下载并校验制品摘要，依赖优先安装，任一环节失败整体回滚。dry_run=true 只下载与校验，不写入安装目录。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "repository": { "type": "string", "minLength": 1 },
                        "tag": { "type": "string", "minLength": 1 },
                        "id": { "type": "string", "minLength": 1 },
                        "version": { "type": "string", "minLength": 1 },
                        "dry_run": { "type": "boolean" }
                    },
                    "required": ["repository", "tag", "id", "version"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ReleaseInstallApply,
            ),
            registration(
                "market.search",
                "市场能力搜索",
                "在扩展市场搜索技能、插件、工作流与素材包，返回准确发布和安装状态。只读，不改动本机。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["skill", "plugin", "workflow", "asset_pack"] },
                        "query": { "type": "string", "maxLength": 200 },
                        "category": { "type": "string", "maxLength": 120 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20 },
                        "cursor": { "type": "integer", "minimum": 0, "default": 0 },
                        "source": { "type": "string" },
                        "workspace_root": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::MarketSearch,
            ),
            registration(
                "market.installed",
                "已安装能力盘点",
                "盘点本机技能、插件、工作流与素材包：包含安装落点、版本与来源。素材包不注册执行能力。只读。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["skill", "plugin", "workflow", "asset_pack"] },
                        "workspace_root": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::MarketInstalled,
            ),
            registration(
                "market.install.plan",
                "市场安装计划",
                "在真正安装之前先给出计划：版本、来源、制品摘要、依赖、安装落点与阻塞原因。dry_run 只算是计划的一部分，本能力本身不写入任何文件。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["skill", "plugin", "workflow", "asset_pack"] },
                        "id": { "type": "string", "minLength": 1, "maxLength": 200 },
                        "version": { "type": "string" },
                        "source": { "type": "string" },
                        "artifact_id": { "type": "string" },
                        "sha256": { "type": "string" },
                        "workspace_root": { "type": "string" },
                        "target_clients": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["kind", "id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::MarketInstallPlan,
            ),
            registration(
                "market.install",
                "从市场安装能力",
                "把市场里的技能、插件或工作流装到本机。执行前会重新算一遍计划，计划未就绪时拒绝执行；技能可装到全局或指定项目目录，并可指定投放的 AI 客户端。这是写入本机的操作，须由用户确认后执行，模型不得替用户批准。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["skill", "plugin", "workflow", "asset_pack"] },
                        "id": { "type": "string", "minLength": 1, "maxLength": 200 },
                        "version": { "type": "string" },
                        "source": { "type": "string" },
                        "artifact_id": { "type": "string" },
                        "sha256": { "type": "string" },
                        "workspace_root": { "type": "string" },
                        "target_clients": { "type": "array", "items": { "type": "string" } },
                        "dry_run": { "type": "boolean" }
                    },
                    "required": ["kind", "id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::MarketInstall,
            ),
            registration(
                "extension.environment.status",
                "插件运行环境状态",
                "只读盘点插件声明的外部工具：环境根位置、已解析到的路径与版本、来源（托管或系统安装）、被哪些插件声明。盘点范围来自已装插件的声明与托管 store，Agent 不内置工具清单；不安装、不修改 PATH。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "plugin_id": { "type": "string", "maxLength": 200 }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::EnvironmentStatus,
            ),
            registration(
                "extension.environment.install",
                "安装插件运行环境",
                "按插件清单里声明的来源安装一个外部工具（下载 → 校验 sha256 → 原子落库）。落库前会重新校验计划；dry_run 只返回将要发生的事，不写盘。这是写入本机的操作，须由用户确认后执行，模型不得替用户批准。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "plugin_id": { "type": "string", "minLength": 1, "maxLength": 200 },
                        "environment_id": { "type": "string", "minLength": 1, "maxLength": 100 },
                        "path": { "type": "string", "maxLength": 1000, "description": "离线包路径：仍按清单声明的 size/sha256 校验" },
                        "dry_run": { "type": "boolean" }
                    },
                    "required": ["plugin_id", "environment_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::EnvironmentInstall,
            ),
            registration(
                "extension.environment.verify",
                "校验已安装环境",
                "按 install.json 复核托管环境的文件摘要与可执行性，报告被替换或损坏的条目。只读。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "maxLength": 100 }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::EnvironmentVerify,
            ),
            registration(
                "extension.environment.remove",
                "移除已安装环境",
                "移除某个已装版本的环境目录；仍被插件声明时拒绝，需显式 force。只删该版本，不动其它版本。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1, "maxLength": 100 },
                        "version": { "type": "string", "minLength": 1, "maxLength": 64 },
                        "force": { "type": "boolean" }
                    },
                    "required": ["id", "version"],
                    "additionalProperties": false
                }),
                CapabilityHandler::EnvironmentRemove,
            ),
            registration(
                "extension.environment.location.set",
                "设置插件环境根位置",
                "原子写入环境根指针。目标目录必须是本机绝对路径，迁移已有内容请使用 environment.migrate_location。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": { "root": { "type": "string", "minLength": 1, "maxLength": 4000 } },
                    "required": ["root"],
                    "additionalProperties": false
                }),
                CapabilityHandler::EnvironmentSetLocation,
            ),
            registration(
                "extension.environment.location.migrate",
                "迁移插件环境根",
                "复制并校验现有托管环境后切换环境根指针，迁移过程不会删除旧根。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "root": { "type": "string", "minLength": 1, "maxLength": 4000 },
                        "dry_run": { "type": "boolean" }
                    },
                    "required": ["root"],
                    "additionalProperties": false
                }),
                CapabilityHandler::EnvironmentMigrateLocation,
            ),
            registration(
                "extension.workspace.build",
                "构建扩展工作区",
                "在所选可信工作区内按依赖顺序构建并测试。插件、技能与工作流通过验证后按 SHA 自动启用为本机开发版，返回激活收据。专家和规则仅确认候选。不会发布到市场。full 构建所选全部项目，incremental 补建当前版本未就绪的项目。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string", "minLength": 1, "maxLength": 1000 },
                        "scope": { "enum": ["full", "incremental"] },
                        "project_ids": { "type": "array", "minItems": 1, "maxItems": 200, "items": { "type": "string", "minLength": 1, "maxLength": 200 } }
                    },
                    "required": ["workspace_root"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionWorkspaceBuild,
            ),
            registration(
                "system.health",
                "Agent 健康状态",
                "读取本机 Agent 版本、能力网关、控制面和登录状态。stdio companion 下 dashboard_worker_state=not_applicable 属于正常状态；判断 Worker 是否异常请看 dashboard_worker_expected 和 dashboard_worker_state。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::SystemHealth,
            ),
            registration(
                "engineering.project.resolve",
                "解析工程开发上下文",
                "读取工作区 .himind/project.json，解析项目、目标展馆、环境和默认 Workflow，不修改工程文件。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string", "minLength": 1 },
                        "target": { "type": "string" },
                        "environment": { "type": "string" }
                    },
                    "required": ["workspace_root"],
                    "additionalProperties": false
                }),
                CapabilityHandler::EngineeringProjectResolve,
            ),
            registration(
                "engineering.checkpoint.create",
                "创建开发检查点",
                "读取真实 Git HEAD、分支、工作区状态和可选测试结果，生成不可变 Development Checkpoint；不修改业务源码。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string", "minLength": 1 },
                        "project_id": { "type": "string", "minLength": 1 },
                        "target_id": { "type": "string" },
                        "environment": { "type": "string" },
                        "tests": {
                            "type": "array",
                            "items": { "type": "string", "minLength": 1 },
                            "uniqueItems": true
                        },
                        "created_by": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "client": { "type": "string" },
                                "session_id": { "type": "string" },
                                "lease_id": { "type": "string" }
                            }
                        }
                    },
                    "required": ["workspace_root", "project_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::EngineeringCheckpointCreate,
            ),
            registration(
                "engineering.workspace.lease.acquire",
                "获取工作区租约",
                "为 DSH、外部 AI 或 Workflow 获取工作区读写租约，避免同一工程被并发修改。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string", "minLength": 1 },
                        "project_id": { "type": "string" },
                        "target_id": { "type": "string" },
                        "mode": { "enum": ["read", "write"] },
                        "owner_client": { "type": "string", "minLength": 1 },
                        "owner_session": { "type": "string" },
                        "ttl_seconds": { "type": "integer", "minimum": 60, "maximum": 86400 }
                    },
                    "required": ["workspace_root", "owner_client"],
                    "additionalProperties": false
                }),
                CapabilityHandler::EngineeringWorkspaceLeaseAcquire,
            ),
            registration(
                "engineering.workspace.lease.release",
                "释放工作区租约",
                "释放指定工作区租约。未知或已经释放的租约按幂等成功处理。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "lease_id": { "type": "string", "minLength": 1 }
                    },
                    "required": ["lease_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::EngineeringWorkspaceLeaseRelease,
            ),
            registration(
                "engineering.workspace.lease.list",
                "工作区租约列表",
                "列出当前工作区租约及尚未排空的运行期占位，分别报告仍有执行权和等待释放的租约。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::EngineeringWorkspaceLeaseList,
            ),
            registration(
                "engineering.handoff.create",
                "创建 Workflow 交接",
                "把项目、DevelopmentCheckpoint、目标和 Workflow 选择固化为可审计 Handoff，供交付 Run 使用。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string", "minLength": 1 },
                        "target_id": { "type": "string" },
                        "environment": { "type": "string" },
                        "workspace_root": { "type": "string" },
                        "from_run_id": { "type": "string" },
                        "workflow_id": { "type": "string", "minLength": 1 },
                        "entrypoint": { "type": "string" },
                        "exitpoint": { "type": "string" },
                        "development_checkpoint": { "type": "object" },
                        "candidate": { "type": "object" },
                        "seed_artifacts": {
                            "type": "array",
                            "items": { "type": "string", "minLength": 1 },
                            "uniqueItems": true
                        },
                        "next_actions": {
                            "type": "array",
                            "items": { "type": "string", "minLength": 1 },
                            "uniqueItems": true
                        },
                        "notes": { "type": "string" }
                    },
                    "required": ["project_id", "workflow_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::EngineeringHandoffCreate,
            ),
            registration(
                "mission.handoff.create",
                "创建协作任务交接",
                "从已审阅的方案创建待指派 Mission。只允许固定已安装 Workflow 的精确版本与内容摘要；不会确认计划、授权文件访问或启动执行。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "idempotency_key": {"type":"string","minLength":1,"maxLength":200},
                        "source_client": {"type":"string","minLength":1},
                        "source_reference": {"type":"string","minLength":1},
                        "source_message_refs": {"type":"array","items":{"type":"string"},"maxItems":200},
                        "context_summary": {"type":"string","maxLength":2000},
                        "title": {"type":"string","minLength":1,"maxLength":240},
                        "objective": {"type":"string","maxLength":2000},
                        "workspace": {
                            "type":"object",
                            "properties": {
                                "root":{"type":"string","minLength":1},
                                "permission_mode":{"enum":["workspace_write","full_access"]},
                                "execution_mode":{"enum":["native_tools"]},
                                "adjustment_mode":{"enum":["automatic","confirm_changes"]},
                                "read_scope":{"type":"array","items":{"type":"string"}},
                                "write_scope":{"type":"array","items":{"type":"string"}}
                            },
                            "required":["root"], "additionalProperties":false
                        },
                        "acceptance_criteria":{"type":"array","items":{"type":"string"}},
                        "workflow": {
                            "type":"object",
                            "properties": {
                                "workflow_id":{"type":"string","minLength":1},
                                "workflow_version":{"type":"string","minLength":1},
                                "workflow_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                                "entrypoint":{"type":"string"}
                            },
                            "required":["workflow_id","workflow_version","workflow_sha256"],
                            "additionalProperties":false
                        },
                        "plan_mode":{"type":"string","enum":["imported","generated"]},
                        "imported_plan":{"type":"object"}
                    },
                    "required":["idempotency_key","source_client","source_reference","title","workspace","workflow","plan_mode"],
                    "additionalProperties":false
                }),
                CapabilityHandler::MissionHandoffCreate,
            ),
            registration(
                "mission.intent.create",
                "按需求创建专家团队任务",
                "提供需求、工作区和访问意图，按真实专家目录生成版本化团队工作流与待指派草案。重试同一幂等键保留原绑定；不会确认计划、批准权限或启动执行。固定工作流交接仍可使用 mission.handoff.create。",
                "local_write",
                crate::mission::entry::input_schema(),
                CapabilityHandler::MissionIntentCreate,
            ),
            registration(
                "mission.result.resolve",
                "读取已发布协作结果引用",
                "按项目、Mission 与触发记录精确读取已提交结果引用。保留当前本机 MCP/Gateway 权限；项目 ID 仅校验归属。不会恢复任务、发布结果或打开文件，产物内容尚未重新核验。",
                "read_only",
                crate::scheduler::result_refs::input_schema(),
                CapabilityHandler::MissionResultResolve,
            ),
            registration(
                "mission.get",
                "读取协作任务",
                "读取 Mission 当前状态、计划摘要、角色指派和任务视图；不返回凭据或原始私密对话。",
                "read_only",
                json!({
                    "type":"object",
                    "properties":{"mission_id":{"type":"string","minLength":1}},
                    "required":["mission_id"],"additionalProperties":false
                }),
                CapabilityHandler::MissionGet,
            ),
            registration(
                "workspace.runtime.check", "检查工作区命令环境",
                "只读检查 Windows 沙箱所需权限，返回目录、实际缺失权限、授权指纹及恢复选项；不修改权限。",
                "read_only",
                json!({"type":"object","properties":{"workspace":{"type":"string","minLength":1}},"required":["workspace"],"additionalProperties":false}),
                CapabilityHandler::RuntimeWorkspaceCheck,
            ),
            registration(
                "mission.permission.set", "设置协作任务执行权限",
                "在计划确认前选择 workspace_write 或 full_access；更新计划摘要，须经用户确认计划后才执行。完全访问由 HiMind AI 按当前系统用户权限执行，不修改 ACL、不自动提权。",
                "local_write",
                json!({"type":"object","properties":{"mission_id":{"type":"string","minLength":1},"expected_plan_sha256":{"type":"string"},"permission_mode":{"enum":["workspace_write","full_access"]}},"required":["mission_id","expected_plan_sha256","permission_mode"],"additionalProperties":false}),
                CapabilityHandler::MissionPermissionSet,
            ),
            registration(
                "workspace.runtime.resolve", "恢复工作区命令环境",
                "用户确认后选择本任务完全访问、工作区最小授权、重新检查或仅文件工具继续。full_access 使用当前系统用户权限，不修改 ACL、不要求权限指纹；始终绑定当前任务与计划。其他操作按新权限指纹校验，修复保留备份。",
                "R3",
                json!({"type":"object","properties":{
                    "workspace":{"type":"string","minLength":1},"expected_fingerprint":{"type":"string"},
                    "action":{"enum":["full_access","repair","retry","files_only"]},"mission_id":{"type":"string"},"expected_plan_sha256":{"type":"string"}
                },"required":["workspace","action"],"additionalProperties":false}),
                CapabilityHandler::RuntimeWorkspaceResolve,
            ),
            registration(
                "mission.events.list",
                "读取协作任务事件",
                "按游标读取 Mission 的用户可见事件与推进记录，用于跨客户端恢复和跟踪。",
                "read_only",
                json!({
                    "type":"object",
                    "properties":{"mission_id":{"type":"string","minLength":1},"after_sequence":{"type":"integer","minimum":0}},
                    "required":["mission_id"],"additionalProperties":false
                }),
                CapabilityHandler::MissionEventsList,
            ),
            registration(
                "mission.executor.events", "读取执行器原生事件",
                "按同一 Mission/LocalRun 的游标补读持久原生工具活动与退出码摘要；不恢复、重发或执行任务。",
                "read_only", crate::mission::executor_events::input_schema(),
                CapabilityHandler::MissionExecutorEvents,
            ),
            registration(
                "mission.feedback.submit",
                "提交协作任务审查意见",
                "追加当前已确认计划的审查观察，仅供后续输入使用，不承诺实时注入；不改变绑定、授权、任务状态或检查，不自动重开完成任务。",
                "local_write",
                json!({"type":"object","properties":{
                    "mission_id":{"type":"string","minLength":1,"maxLength":160},
                    "input":{"type":"object","properties":{
                        "request_id":{"type":"string","minLength":1,"maxLength":200},
                        "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                        "target_task_ids":{"type":"array","items":{"type":"string","minLength":1,"maxLength":160},
                            "minItems":1,"maxItems":8,"uniqueItems":true},
                        "message":{"type":"string","minLength":1,"maxLength":8000},
                        "evidence_refs":{"type":"array","maxItems":16,
                            "items":{"type":"string","minLength":1,"maxLength":1024}}
                    },"required":["request_id","expected_plan_sha256","target_task_ids","message"],"additionalProperties":false}
                },"required":["mission_id","input"],"additionalProperties":false}),
                CapabilityHandler::MissionFeedbackSubmit,
            ),
            registration(
                "mission.communication.submit",
                "与协作任务协调助手沟通",
                "读取真实任务状态并持久记录询问、用户指令或专家观察。询问只读；指令在计划变更通过宿主校验并提交前不会生效；观察不构成用户授权。",
                "local_write",
                json!({"type":"object","properties":{
                    "mission_id":{"type":"string","minLength":1,"maxLength":160},
                    "input":{"type":"object","properties":{
                        "request_id":{"type":"string","minLength":1,"maxLength":200},
                        "expected_plan_revision":{"type":"integer","minimum":0},
                        "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                        "kind":{"enum":["message","question","instruction"]},
                        "target_task_ids":{"type":"array","items":{"type":"string"},"maxItems":32,"uniqueItems":true},
                        "message":{"type":"string","minLength":1,"maxLength":8000}
                    },"required":["request_id","expected_plan_revision","expected_plan_sha256","kind","message"],"additionalProperties":false}
                },"required":["mission_id","input"],"additionalProperties":false}),
                CapabilityHandler::MissionMessageSubmit,
            ),
            registration(
                "mission.communication.withdraw", "撤回未生效的协作要求",
                "撤回分析中或待确认、待收尾的要求，释放受影响未启动任务；不回滚已发生的外部操作。",
                "local_write",
                json!({"type":"object","properties":{
                    "mission_id":{"type":"string","minLength":1,"maxLength":160},
                    "request_id":{"type":"string","minLength":1,"maxLength":200}},
                    "required":["mission_id","request_id"],"additionalProperties":false}),
                CapabilityHandler::MissionMessageWithdraw,
            ),
            registration(
                "mission.plan-change.apply",
                "确认并应用协作任务计划变更",
                "显示并确认当前计划版本的结构化变更及精确新增路径；宿主重新校验专家目录、依赖、版本和授权后才会提交。需要高风险审批。",
                "R3",
                json!({"type":"object","properties":{
                    "mission_id":{"type":"string","minLength":1,"maxLength":160},
                    "request_id":{"type":"string","minLength":1,"maxLength":200},
                    "expected_plan_revision":{"type":"integer","minimum":0},
                    "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                    "read_paths":{"type":"array","items":{"type":"string","minLength":1,"maxLength":1024},"maxItems":128,"uniqueItems":true},
                    "write_paths":{"type":"array","items":{"type":"string","minLength":1,"maxLength":1024},"maxItems":128,"uniqueItems":true}
                },"required":["mission_id","request_id","expected_plan_revision","expected_plan_sha256","read_paths","write_paths"],"additionalProperties":false}),
                CapabilityHandler::MissionPlanChangeApply,
            ),
            registration(
                "mission.workspace.prepare",
                "准备协作任务隔离工作区草稿",
                "仅为现有定时 Mission 的空计划修订 0 准备宿主管理的隔离工作区草稿；根据持久 handoff、occurrence、真实计划绑定与 frozen_target 校验源工作区，不接受客户端指定 source/candidate 路径。必须提交稳定 request_id，同 ID 同载荷可对账重放，冲突拒绝。准备结果通过 mission_workspace_prepared 事件公开，返回的 Mission 仍待规划和人工确认；不调用模型、不确认、不授权、不派发。",
                "local_write",
                mission_workspace_prepare_input_schema(),
                CapabilityHandler::MissionWorkspacePrepare,
            ),
            registration(
                "mission.assignment.options",
                "读取协作任务指派选项",
                "返回固定 Workflow 的角色、推荐执行器/服务/模型和可用性；只读，不改变 Mission。",
                "read_only",
                json!({
                    "type":"object",
                    "properties":{"mission_id":{"type":"string","minLength":1}},
                    "required":["mission_id"],"additionalProperties":false
                }),
                CapabilityHandler::MissionAssignmentOptions,
            ),
            registration(
                "mission.assignment.apply",
                "应用协作任务指派",
                "保存角色与任务映射以及执行器/服务/模型绑定；不会确认计划、授权路径或启动执行。",
                "local_write",
                json!({
                    "type":"object",
                    "properties":{
                        "mission_id":{"type":"string","minLength":1},
                        "input":{"type":"object"}
                    },
                    "required":["mission_id","input"],"additionalProperties":false
                }),
                CapabilityHandler::MissionAssignmentApply,
            ),
            registration(
                "mission.plan.generate",
                "生成协作任务计划草案",
                "按当前已指派团队生成任务依赖、范围、预算和并发策略供审查；与 Agent 界面共用应用服务，不确认计划、不授权或启动。expected_plan_revision 防止用旧草案覆盖新版本；可选 request_id 是稳定请求身份。超时、断线或回执不确定时先读 mission.get 和 mission.events.list 对账，不得换 ID 重复推理；仅宿主确认未执行且允许新尝试时使用新身份。省略时沿用版本级兼容身份。",
                "local_write",
                json!({"type":"object","properties":{
                    "mission_id":{"type":"string","minLength":1},
                    "expected_plan_revision":{"type":"integer","minimum":0},
                    "request_id":{"type":"string","minLength":8,"maxLength":160}
                },"required":["mission_id","expected_plan_revision"],"additionalProperties":false}),
                CapabilityHandler::MissionPlanGenerate,
            ),
            registration(
                "mission.plan.propose",
                "人工修订协作任务计划提案",
                "把人工修订后的既有 Mission 计划保存为待确认提案；不调用模型，不是自动原生恢复，不确认、不授权、不执行。必须提交当前 expected_plan_revision 和稳定 request_id；同 ID 同载荷可对账重放，冲突不得换 ID 掩盖。reason 记录修订原因；可选 source_reference 仅标记 client_provided 不可信来源，不构成宿主已验证证据。计划、路径、固定团队、预算和状态仍经过原 Store 校验。",
                "local_write",
                mission_manual_plan_input_schema(),
                CapabilityHandler::MissionPlanPropose,
            ),
            registration(
                "mission.plan.confirm",
                "确认协作任务计划与访问范围",
                "确认当前计划摘要、任务选集和精确读写范围；宿主随后独立调度。此操作需要高风险审批。",
                "local_write",
                json!({
                    "type":"object",
                    "properties":{
                        "mission_id":{"type":"string","minLength":1},
                        "plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                        "selected_task_ids":{"type":"array","items":{"type":"string","minLength":1,"maxLength":160},"minItems":1,"maxItems":128,"uniqueItems":true},
                        "approved_paths":{"type":"array","items":{"type":"string","minLength":1,"maxLength":1024},"maxItems":128,"uniqueItems":true},
                        "approved_absolute_read_paths":{"type":"array","items":{"type":"string","minLength":1,"maxLength":1024},"maxItems":128,"uniqueItems":true},
                        "approved_absolute_write_paths":{"type":"array","items":{"type":"string","minLength":1,"maxLength":1024},"maxItems":128,"uniqueItems":true},
                        "confirmed_by":{"type":"string","minLength":1,"maxLength":160}
                    },
                    "required":["mission_id","plan_sha256","selected_task_ids","approved_paths","approved_absolute_read_paths","approved_absolute_write_paths","confirmed_by"],
                    "additionalProperties":false
                }),
                CapabilityHandler::MissionPlanConfirm,
            ),
            registration(
                "mission.follow-up.add",
                "提交精确的协作跟进任务",
                "在当前确认计划内为失败叶任务添加跟进；下游复核失败时，可在无在途任务的边界将已完成的原始交付退回原专家（不能直接重开历史修复分支），必须同批安排有序下游重验及另一已指派角色、不同固定专家的失败下游复核重试。默认禁止扩大父任务读范围；可选顶层 read_scope_extension{paths,authorized_by,reason} 必须基于既有用户明确只读授权，paths 精确等于本批真正新增读取集合，仅 waiting 且无 running/awaiting_verification 时应用，路径存在、逐级无链接/reparse 且真实路径在工作区内。完整声明纳入 R3 审批及原子事件，保留原计划、历史、workspace 与 confirmation；写范围、执行绑定及原检查不扩展，正式独立核验另行执行。任务 ID 是幂等键，精确重放先判断，不受后续活动或路径消失影响；需要高风险审批。",
                "local_write",
                crate::mission::follow_up::input_schema(),
                CapabilityHandler::MissionFollowUpAdd,
            ),
            registration(
                "mission.task.cancel-pending",
                "撤销尚未启动的返工任务",
                "仅在派发暂停且执行和占用已排空时撤销未启动的返工叶任务；保留原交付责任与历史，不取消原始任务、不改变权限或绑定。request_id 精确重放不重复写入。",
                "local_write",
                json!({"type":"object","additionalProperties":false,
                    "required":["schema_version","mission_id","expected_plan_sha256","task_id","request_id","reason"],
                    "properties":{
                        "schema_version":{"type":"string","enum":["mission.task.cancel_pending.v1"]},
                        "mission_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "task_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "request_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                        "reason":{"type":"string","minLength":1,"maxLength":2000}
                    }}),
                CapabilityHandler::MissionPendingRepairCancel,
            ),
            registration(
                "mission.attempt.abandon",
                "人工放弃未知原生执行",
                "经正式高风险审批终止精确原生尝试的后续编排；原LocalRun及未知送达、日志、授权和工作区占用保持。不证明原生命令已停止或业务完成，不重发、不释放占用、不产生重试权限。需当前确认计划、精确run/step/attempt、已审阅的native thread与日志游标及四项风险确认。精确重放返回原收据。",
                "local_write",
                crate::mission::MissionAttemptAbandon::input_schema(),
                CapabilityHandler::MissionAttemptAbandon,
            ),
            registration(
                "mission.attempt.takeover",
                "记录原执行尝试接管",
                "对精确原尝试记录人工接管收据并暂停后续编排；v1保留旧已取消补丁尝试，v2用于结果未知的原生等待尝试，需已审阅native thread、事件游标及四项风险确认。保留原run、日志、占用和未知送达；不证明停止或业务完成，不重发、不代写、不增加重试权限。精确重放读取原收据，需要高风险审批。",
                "local_write",
                crate::mission::MissionAttemptTakeoverInput::input_schema(json!({"type":"object","additionalProperties":false,
                    "required":["schema_version","mission_id","request_id","expected_plan_revision",
                        "expected_plan_sha256","task_id","run_id","step_id","attempt",
                        "expected_proposal_binding_sha256","reason"],
                    "properties":{
                        "schema_version":{"type":"string","enum":["mission.attempt.takeover.v1"]},
                        "mission_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "request_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "expected_plan_revision":{"type":"integer","minimum":1},
                        "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                        "task_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "run_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "step_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "attempt":{"type":"integer","minimum":1,"maximum":4294967295u64},
                        "expected_proposal_binding_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                        "reason":{"type":"string","minLength":1,"maxLength":2000,"pattern":"\\S"}
                    }})),
                CapabilityHandler::MissionAttemptTakeover,
            ),
            registration(
                "mission.attempt.history",
                "只读核对原执行尝试历史",
                "对精确保留的已取消实现尝试读取原生历史摘要；宿主先校验当前计划、run/step/attempt 与 proposal binding，再使用原不可变宿主描述和会话绑定观察，并在返回前复核身份未漂移。可能启动有本机 profile 副作用的原生只读进程，需要本机审批；不调用模型、不发送输入、不恢复执行、不应用文件、不解除接管保护、不增加重试或执行权限。重复读取安全，但原生历史与配置可能变化，不保证快照稳定或原生停止。",
                "read_only",
                json!({"type":"object","additionalProperties":false,
                    "required":["schema_version","mission_id","expected_plan_revision",
                        "expected_plan_sha256","task_id","run_id","step_id","attempt",
                        "expected_proposal_binding_sha256"],
                    "properties":{
                        "schema_version":{"type":"string","enum":["mission.attempt.history.v1"]},
                        "mission_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "expected_plan_revision":{"type":"integer","minimum":1},
                        "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                        "task_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "run_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "step_id":{"type":"string","minLength":1,"maxLength":160,"pattern":"^[A-Za-z0-9_.-]+$"},
                        "attempt":{"type":"integer","minimum":1,"maximum":4294967295u64},
                        "expected_proposal_binding_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"}
                    }}),
                CapabilityHandler::MissionAttemptHistory,
            ),
            registration(
                "mission.verification.retry",
                "重新核验协作任务",
                "对核验失败的同一实现重新运行只读核验，保留原失败记录和计划权限；不会重写实现或增加返工次数。旧任务可补充有来源的执行前文件基线。",
                "local_write",
                json!({"type":"object", "properties": {
                    "mission_id":{"type":"string","minLength":1},
                    "task_id":{"type":"string","minLength":1},
                    "input":{"type":"object", "properties": {
                        "request_id":{"type":"string","minLength":1,"maxLength":200},
                        "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                        "expected_verification_run_id":{"type":"string","minLength":1},
                        "source_baseline":{"type":"object","properties": {
                            "source_reference":{"type":"string","minLength":1,"maxLength":1024},
                            "captured_at":{"type":"string","minLength":1},
                            "artifact_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                            "files":{"type":"object","minProperties":1,"maxProperties":10000,
                                "additionalProperties":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"}}
                        }, "required":["source_reference","captured_at","artifact_sha256","files"], "additionalProperties":false}
                        ,"legacy_verification_override":{"type":"object","properties":{
                            "expected_pause_event_id":{"type":"string","minLength":1,"maxLength":240},
                            "expected_runtime_failure_event_id":{"type":"string","minLength":1,"maxLength":240}
                        },"required":["expected_pause_event_id","expected_runtime_failure_event_id"],"additionalProperties":false}
                    }, "required":["request_id","expected_plan_sha256","expected_verification_run_id"],"additionalProperties":false}
                }, "required":["mission_id","task_id","input"],"additionalProperties":false}),
                CapabilityHandler::MissionVerificationRetry,
            ),
            registration(
                "mission.budget.extend",
                "增加协作任务预算并继续",
                "对已停止执行和核验、正在等待的已确认任务增加额度并继续调度，支持预算耗尽后续跑或主动增额；旧记录人工覆盖仅允许单独增加核验时限，增额后仍保持等待，需另行调用 mission.verification.retry；保留计划版本、已批准访问范围及未解除的环境阻断，需要高风险审批。",
                "local_write",
                json!({
                    "type":"object",
                    "properties":{
                        "mission_id":{"type":"string","minLength":1},
                        "input":{
                            "type":"object",
                            "properties":{
                                "request_id":{"type":"string","minLength":1,"maxLength":200},
                                "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-fA-F]{64}$"},
                                "additional_rounds":{"type":"integer","minimum":0,"maximum":4294967295u64},
                                "additional_minutes":{"type":"integer","minimum":0,"maximum":525600},
                                "additional_repair_attempts":{"type":"integer","minimum":0,"maximum":4294967295u64},
                                "additional_tokens":{"type":["integer","null"],"minimum":1,"maximum":9000000000000000u64},
                                "unlimited_tokens":{"type":"boolean"},
                                "additional_cost":{"type":["number","null"],"exclusiveMinimum":0},
                                "legacy_verification_override":{"type":"object","properties":{
                                    "expected_pause_event_id":{"type":"string","minLength":1,"maxLength":240},
                                    "expected_runtime_failure_event_id":{"type":"string","minLength":1,"maxLength":240}
                                },"required":["expected_pause_event_id","expected_runtime_failure_event_id"],"additionalProperties":false,
                                    "description":"仅在用户明确覆盖旧版暂停归属缺失时提供；只能单独增加核验时限（additional_rounds=0、additional_minutes>0、additional_repair_attempts=0、additional_tokens=null、unlimited_tokens=false、additional_cost=null）。增额后 Mission 仍保持等待，必须另行确认 mission.verification.retry；不会重做实现或增加返工次数。"}
                            },
                            "allOf":[{"if":{"required":["legacy_verification_override"]},"then":{"properties":{
                                "additional_rounds":{"const":0},
                                "additional_minutes":{"minimum":1},
                                "additional_repair_attempts":{"const":0},
                                "additional_tokens":{"type":"null"},
                                "unlimited_tokens":{"const":false},
                                "additional_cost":{"type":"null"}
                            }}}],
                            "required":["request_id","expected_plan_sha256","additional_rounds","additional_minutes","unlimited_tokens"],
                            "additionalProperties":false
                        }
                    },
                    "required":["mission_id","input"],"additionalProperties":false
                }),
                CapabilityHandler::MissionBudgetExtend,
            ),
            registration(
                "mission.workflow.export",
                "沉淀协作工作流",
                "从已完成 Mission 生成脱敏 workflow 候选并执行现有预检；不会提交审核、发布或覆盖已提交版本。",
                "local_write",
                json!({
                    "type":"object",
                    "properties":{
                        "mission_id":{"type":"string","minLength":1},
                        "workflow_id":{"type":"string","minLength":1},
                        "version":{"type":"string","minLength":1},
                        "name":{"type":"string"},
                        "entrypoint":{"type":"string"}
                    },
                    "required":["mission_id","workflow_id","version"],"additionalProperties":false
                }),
                CapabilityHandler::MissionWorkflowExport,
            ),
            registration(
                "mission.workflow.save",
                "保存协作方法到我的能力",
                "用户明确保存后，将已完成任务的脱敏方法预检并安装为本机可复用工作流。新任务重新选择工作区和授权；不发布、不提交审核、不携带旧执行记录。",
                "R3",
                json!({"type":"object","properties":{
                    "mission_id":{"type":"string","minLength":1},
                    "workflow_id":{"type":"string","minLength":1},
                    "version":{"type":"string","minLength":1},
                    "name":{"type":"string"},"entrypoint":{"type":"string"}
                },"required":["mission_id","workflow_id","version"],"additionalProperties":false}),
                CapabilityHandler::MissionWorkflowSave,
            ),
            registration(
                "mission.control",
                "暂停恢复或取消协作任务",
                "控制已存在的协作任务；不支持通过模型确认计划或授权文件访问。",
                "local_write",
                json!({
                    "type":"object",
                    "properties":{
                        "mission_id":{"type":"string","minLength":1},
                        "action":{"type":"string","enum":["pause","resume","cancel"]}
                    },
                    "required":["mission_id","action"],"additionalProperties":false
                }),
                CapabilityHandler::MissionControl,
            ),
            registration(
                "workflow.catalog.list",
                "Workflow 目录",
                "列出本机已安装 Workflow，包含生命周期、入口、出口和可用状态。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::WorkflowCatalogList,
            ),
            registration(
                "workflow.catalog.describe",
                "Workflow 详情",
                "按稳定 Workflow ID 返回版本、步骤、入口、出口、Artifact 和依赖摘要。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workflow_id": { "type": "string", "minLength": 1 }
                    },
                    "required": ["workflow_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowCatalogDescribe,
            ),
            registration(
                "workflow.run.start",
                "启动 Workflow Run",
                "校验 Preflight 后在后台启动 Workflow Run。请保存 request_id；启动回执丢失时用原 request_id 和原输入取回同一运行，再用 workflow.run.get 查询。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "workflow_id": { "type": "string", "minLength": 1 },
                        "input": { "type": "object" },
                        "request_id": {
                            "type": "string", "minLength": 8, "maxLength": 128,
                            "pattern": "^[A-Za-z0-9_.:-]+$"
                        },
                        "seed_checkpoint": { "type": "object" },
                        "handoff": { "type": "object" },
                        "execution": {
                            "type": "object",
                            "properties": {
                                "entrypoint": { "type": "string" },
                                "exitpoint": { "type": "string" },
                                "seed_artifacts": {
                                    "type": "array",
                                    "items": { "type": "string", "minLength": 1 },
                                    "uniqueItems": true
                                }
                            },
                            "additionalProperties": false
                        }
                    },
                    "required": ["workflow_id", "input"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowRunStart,
            ),
            registration(
                "schedule.list",
                "定时任务列表",
                "列出本机定时任务（5 字段 cron、本地时区），并补齐下一次触发时间。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
                CapabilityHandler::ScheduleList,
            ),
            registration(
                "schedule.set",
                "设置定时任务",
                "创建或更新定时任务。协作任务目标使用已登记工作区 ID，到点创建待指派的任务，执行前仍需计划确认。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1, "maxLength": 64 },
                        "name": { "type": "string", "maxLength": 80 },
                        "kind": { "type": "string", "minLength": 1 },
                        "target_id": { "type": "string", "minLength": 1 },
                        "preset_id": { "type": "string" },
                        "cron": { "type": "string", "minLength": 1 },
                        "input": { "type": "object" },
                        "execution": {
                            "type": "object",
                            "properties": {
                                "entrypoint": { "type": "string" },
                                "exitpoint": { "type": "string" }
                            },
                            "additionalProperties": false
                        },
                        "enabled": { "type": "boolean" }
                    },
                    "required": ["target_id", "cron"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ScheduleSet,
            ),
            registration(
                "schedule.delete",
                "删除定时任务",
                "删除一条定时任务；已经启动的运行不受影响。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1, "maxLength": 64 }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ScheduleDelete,
            ),
            registration(
                "schedule.occurrences",
                "查看协作任务触发记录",
                "按时间倒序查看一个计划的自动或手动触发记录与对应协作任务状态。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1, "maxLength": 64 },
                        "before": { "type": "integer", "minimum": 1 }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ScheduleOccurrences,
            ),
            registration(
                "schedule.trigger",
                "立即触发协作任务计划",
                "从已保存的计划创建待指派的协作任务。重试使用同一 request_id。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1, "maxLength": 64 },
                        "request_id": { "type": "string", "minLength": 1, "maxLength": 80 }
                    },
                    "required": ["id", "request_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ScheduleTrigger,
            ),
            registration(
                "schedule.mission.continuation.request",
                "审阅当前候选续跑授权",
                "冻结同一occurrence与Mission的当前计划和预算并进入正式审批；不启用未来定时计划，不恢复派发。",
                "local_write",
                json!({"type":"object","additionalProperties":false,"required":["mission_id","request_id","expected_plan_sha256","expires_at"],
                    "properties":{"mission_id":{"type":"string","minLength":1,"maxLength":160},"request_id":{"type":"string","minLength":1,"maxLength":200},
                        "expected_plan_sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"},"expires_at":{"type":"integer","minimum":1}}}),
                CapabilityHandler::ScheduleContinuationRequest,
            ),
            registration(
                "schedule.mission.continuation.enable",
                "应用已批准的候选续跑授权",
                "核对不可变合同和正式批准，仅更新同一候选的授权绑定；保持人工暂停，须另行恢复Mission。",
                "local_write",
                json!({"type":"object","additionalProperties":false,"required":["id"],"properties":{"id":{"type":"string","minLength":1,"maxLength":160}}}),
                CapabilityHandler::ScheduleContinuationEnable,
            ),
            registration(
                "schedule.mission.authorization.request",
                "审阅定时协作授权合同",
                "从此计划已确认的原生任务生成冻结合同。原生只读合同可按本机完全放行策略批准，其他合同由本人审批。启用计划需单独操作。",
                "local_write",
                json!({"type":"object","additionalProperties":false,
                    "required":["contract_version","schedule_id","template_mission_id","read_paths","write_paths","max_tasks","budget","expires_at","max_occurrences"],
                    "properties":{
                        "contract_version":{"type":"string","enum":[crate::mission::schedule_authorization::NATIVE_POLICY]},
                        "schedule_id":{"type":"string","minLength":1,"maxLength":64},
                        "template_mission_id":{"type":"string","minLength":1,"maxLength":160},
                        "read_paths":{"type":"array","minItems":1,"maxItems":128,"uniqueItems":true,"items":{"type":"string","minLength":1}},
                        "write_paths":{"type":"array","maxItems":128,"uniqueItems":true,"items":{"type":"string","minLength":1},"description":"只读任务必须传入空数组，开发任务必须指定写入范围"},
                        "max_tasks":{"type":"integer","minimum":1,"maximum":16},
                        "budget":{"type":"object","additionalProperties":false,"required":["max_rounds","max_minutes","max_repair_attempts"],
                            "properties":{"max_rounds":{"type":"integer","minimum":1,"maximum":64},
                            "max_minutes":{"type":"integer","minimum":1,"maximum":240},
                            "max_repair_attempts":{"type":"integer","enum":[0],"description":"本版尚未接入定时跨尝试自动 repair；原生工具仍可在同一轮内运行测试并修复"},
                            "max_total_tokens":{"anyOf":[{"type":"integer","minimum":1},{"type":"null"}]}}},
                        "expires_at":{"type":"integer","minimum":1},
                        "max_occurrences":{"type":"integer","minimum":1,"maximum":1000}
                    }}),
                CapabilityHandler::ScheduleAuthorizationRequest,
            ),
            registration(
                "schedule.mission.authorization.get",
                "查看定时协作授权",
                "读取冻结合同、审批状态、运行次数和停用原因。",
                "read_only",
                json!({"type":"object","additionalProperties":false,
                    "properties":{"id":{"type":"string","minLength":1,"maxLength":160},"schedule_id":{"type":"string","minLength":1,"maxLength":64}},
                    "oneOf":[{"required":["id"]},{"required":["schedule_id"]}]}),
                CapabilityHandler::ScheduleAuthorizationGet,
            ),
            registration(
                "schedule.mission.authorization.enable",
                "启用已批准的定时协作授权",
                "审批事实与冻结合同完全匹配且有效时，启用定时只读或隔离候选任务。",
                "local_write",
                json!({"type":"object","additionalProperties":false,"required":["id"],"properties":{"id":{"type":"string","minLength":1,"maxLength":160}}}),
                CapabilityHandler::ScheduleAuthorizationEnable,
            ),
            registration(
                "schedule.mission.authorization.revoke",
                "撤销定时协作授权",
                "停止此合同的自动运行，保留已有代码候选和证据；撤销不需要再次批准。",
                "local_write",
                json!({"type":"object","additionalProperties":false,"required":["id"],"properties":{"id":{"type":"string","minLength":1,"maxLength":160}}}),
                CapabilityHandler::ScheduleAuthorizationRevoke,
            ),
            registration(
                "workflow.preset.list",
                "工作流启动预设",
                "列出已保存的启动参数预设；同一个工作流针对多个工作区复用时只改工作区。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workflow_id": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowPresetList,
            ),
            registration(
                "workflow.preset.set",
                "保存工作流启动预设",
                "保存/更新一套启动参数（输入、入口出口），供后续一键启动复用。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1, "maxLength": 64 },
                        "workflow_id": { "type": "string", "minLength": 1 },
                        "label": { "type": "string" },
                        "input": { "type": "object" },
                        "entrypoint": { "type": "string" },
                        "exitpoint": { "type": "string" }
                    },
                    "required": ["workflow_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowPresetSet,
            ),
            registration(
                "workflow.preset.delete",
                "删除工作流启动预设",
                "删除一条启动参数预设；不影响已经启动的运行。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1, "maxLength": 64 }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowPresetDelete,
            ),
            registration(
                "skill.run",
                "运行技能",
                "按技能说明（SKILL.md）与任务输入跑一次一次性 AI 运行，结果写入 Agent 的 skill-runs 记录。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "skill_id": { "type": "string", "minLength": 1 },
                        "task": { "type": "string", "minLength": 1 },
                        "workspace_root": { "type": "string" },
                        "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 86400 },
                        "tools": { "enum": ["none", "default"] },
                        "input": { "type": "object" }
                    },
                    "required": ["skill_id", "task"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SkillRunStart,
            ),
            registration(
                "skill.run.list",
                "技能运行记录",
                "列出最近的技能运行及其结果文件位置。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::SkillRunList,
            ),
            registration(
                "skill.run.get",
                "读取技能运行",
                "读取一次技能运行的状态、结果预览与结果文件位置。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string", "minLength": 1 }
                    },
                    "required": ["run_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SkillRunGet,
            ),
            registration(
                "workflow.run.get",
                "读取 Workflow Run",
                "读取 Workflow Run。跟踪长操作时使用 summary_only 直接查询状态、步骤、审批和 Artifact 引用。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string", "minLength": 1 },
                        "summary_only": { "type": "boolean", "default": false }
                    },
                    "required": ["run_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowRunGet,
            ),
            registration(
                "workflow.run.list",
                "列出 Workflow Run",
                "按 Workflow、状态与时间列出本机运行记录，默认最近 7 天、未归档、最多 50 条。返回运行摘要，不含事件与证据全文——那些用 workflow.run.get 取。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workflow_id": { "type": "string" },
                        "status": {
                            "type": "string",
                            "enum": ["queued", "running", "waiting", "succeeded", "failed", "canceled"]
                        },
                        "since": { "type": "string", "description": "ISO 时间或 unix 秒；默认 7 天前" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 200 },
                        "include_children": { "type": "boolean", "description": "是否包含委派/重试产生的子运行" }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowRunList,
            ),
            registration(
                "engineering.ui-audit.record",
                "登记界面审查发现",
                "把一次审查发现的问题写入界面审查台账。同一条问题（类别+位置+标题相同）不会重复插入，只刷新最近确认时间。返回新增与复用计数。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string", "minLength": 1 },
                        "findings": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "category": { "type": "string", "enum": ["ia", "craft", "a11y", "misc"] },
                                    "title": { "type": "string", "minLength": 1 },
                                    "location": { "type": "string" },
                                    "detail": { "type": "string" }
                                },
                                "required": ["title"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["run_id", "findings"],
                    "additionalProperties": false
                }),
                CapabilityHandler::UiAuditLedgerRecord,
            ),
            registration(
                "engineering.ui-audit.mark-fixed",
                "标记界面问题已修",
                "按台账 id 把问题标为已修。只接受显式 id：不根据「本轮没再报」自动关闭，因为范围缩小也会漏报。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string", "minLength": 1 },
                        "ids": {
                            "type": "array",
                            "items": { "type": "string", "minLength": 1 }
                        }
                    },
                    "required": ["run_id", "ids"],
                    "additionalProperties": false
                }),
                CapabilityHandler::UiAuditLedgerMarkFixed,
            ),
            registration(
                "engineering.ui-audit.summary",
                "界面审查台账汇总",
                "返回台账按状态与类别计数，以及仍待处理的问题清单。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::UiAuditLedgerSummary,
            ),
            registration(
                "workflow.run.feedback",
                "提交 Workflow 反馈",
                "向等待反馈的 Development Loop 提交用户反馈，并在后台继续执行。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string", "minLength": 1 },
                        "feedback": { "type": "string", "minLength": 1 }
                    },
                    "required": ["run_id", "feedback"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowRunFeedback,
            ),
            registration(
                "workflow.run.cancel",
                "取消 Workflow Run",
                "取消仍在执行的 Workflow Run，并同步中断关联审批。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string", "minLength": 1 },
                        "reason": { "type": "string" }
                    },
                    "required": ["run_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowRunCancel,
            ),
            registration(
                "workflow.candidate.freeze",
                "冻结交付候选",
                "读取真实 Git HEAD、Tree Digest 和工作区状态，生成不可变 Candidate Artifact。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "project_root": { "type": "string" },
                        "repository_root": { "type": "string" },
                        "workspace_root": { "type": "string" },
                        "source_root": { "type": "string" },
                        "candidate_artifact_id": { "type": "string", "minLength": 1 },
                        "allow_dirty": { "type": "boolean" },
                        "development_checkpoint": { "type": "object" },
                        "workflow_context": { "type": "object" }
                    },
                    "required": ["candidate_artifact_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowCandidateFreeze,
            ),
            registration(
                "network.inner-admin.login.status",
                "内网登录状态",
                "读取本机保存的内网管理系统登录状态摘要，不返回明文凭据。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::InnerAdminLoginStatus,
            ),
            registration(
                "workspace.project.scan",
                "扫描本机项目",
                "按本机扫描根目录和可选项目目标识别 Unity、Unreal 或通用工程候选。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "source_roots": { "type": "array", "items": { "type": "string" } },
                        "release_roots": { "type": "array", "items": { "type": "string" } },
                        "scan_targets": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "project_name": { "type": "string" },
                                    "exhibit_name": { "type": "string" }
                                },
                                "additionalProperties": false
                            }
                        }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::ScanProjects,
            ),
            registration(
                "network.inner-admin.exhibit.sync",
                "同步内网展项",
                "登录内网管理系统并同步当前用户待上传展项及工程信息。",
                "network_write",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::InnerAdminSyncExhibits,
            ),
            registration(
                "workspace.code.upload",
                "上传代码包",
                "按工程目录生成代码归档并分片上传到内网管理系统。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": {
                        "pid": { "type": "string" },
                        "exhibit_name": { "type": "string" },
                        "package_type": { "type": "string", "enum": ["source", "release"] },
                        "source_path": { "type": "string" },
                        "release_path": { "type": "string" }
                    },
                    "required": ["pid"],
                    "additionalProperties": false
                }),
                CapabilityHandler::UploadCode,
            ),
            registration(
                "workspace.placeholder.upload",
                "上传占位文件",
                "生成占位说明文件并上传到内网管理系统。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": {
                        "pid": { "type": "string" },
                        "exhibit_name": { "type": "string" },
                        "file_name": { "type": "string" },
                        "content": { "type": "string", "minLength": 1 }
                    },
                    "required": ["pid", "content"],
                    "additionalProperties": false
                }),
                CapabilityHandler::UploadPlaceholder,
            ),
            registration(
                "storage.smb.upload",
                "上传到 SMB",
                "将本机文件安全复制到指定 SMB 目录，并提供可取消的文件级进度。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "target_dir": { "type": "string" },
                        "source_paths": { "type": "array", "items": { "type": "string" } },
                        "relative_paths": { "type": "array", "items": { "type": "string" } },
                        "conflict_policy": { "type": "string", "enum": ["replace", "skip"] },
                        "category": {}
                    },
                    "required": ["target_dir", "source_paths"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SmbUpload,
            ),
            registration(
                "system.folder.open",
                "打开本机文件夹",
                "用系统文件管理器打开指定本机目录。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SystemOpenFolder,
            ),
            registration(
                "system.filesystem.delete",
                "删除本机文件或目录",
                "高风险删除能力。默认只生成删除预览；必须显式 permanent=true，并通过桌面审批后才会执行。系统目录、Agent 数据目录和根目录永远拒绝。",
                "R3",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "minLength": 1, "maxLength": 2000 },
                        "recursive": { "type": "boolean" },
                        "permanent": { "type": "boolean" }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::FilesystemDelete,
            ),
            registration(
                "workspace.exhibit.build",
                "构建展项工作区",
                "使用检测到的 Unity/Unreal 原生工具链构建工程；项目脚本仅在显式选择 script 时执行。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "target_path": { "type": "string" },
                        "engine_type": { "type": ["string", "null"] },
                        "engine_version": { "type": ["string", "null"] },
                        "provider": { "type": "string", "enum": ["auto", "native", "script"] },
                        "target_platform": { "type": "string", "enum": ["windows", "linux", "macos", "webgl", "android", "ios"] },
                        "architecture": { "type": "string", "enum": ["x64", "arm64"] },
                        "configuration": { "type": "string", "enum": ["development", "shipping", "test", "release"] },
                        "output_path": { "type": ["string", "null"] },
                        "clean": { "type": "boolean" },
                        "wait": { "type": "boolean", "description": "为 true 时等待构建结束再返回，工作流步骤用；交互式调用保持默认异步。" },
                        "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 7200 }
                    },
                    "required": ["target_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceBuild,
            ),
            registration(
                "workspace.exhibit.build.status",
                "读取工程构建状态",
                "读取本机工程构建任务的状态和最近日志。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": { "job_id": { "type": "string" } },
                    "required": ["job_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceBuildStatus,
            ),
            registration(
                "workspace.exhibit.build.cancel",
                "取消工程构建",
                "停止本机工程构建任务及其子进程。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": { "job_id": { "type": "string" } },
                    "required": ["job_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceBuildCancel,
            ),
            registration(
                "workspace.exhibit.status",
                "读取本机工程状态",
                "检查本机工程目录、引擎编辑器和构建入口是否可用。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "engine_type": { "type": ["string", "null"] },
                        "engine_version": { "type": ["string", "null"] }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceStatus,
            ),
            registration(
                "workspace.open.local",
                "打开本机工程",
                "使用本机已配置的 Unity 或 Unreal 编辑器打开工程。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "engine_type": { "type": ["string", "null"] },
                        "engine_version": { "type": ["string", "null"] }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceOpen,
            ),
            registration(
                "device.remote.connect",
                "连接远程设备",
                "使用本机配置的远程客户端连接指定设备。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "vendor": { "type": "string" },
                        "code": { "type": "string" },
                        "password": { "type": ["string", "null"] },
                        "label": { "type": ["string", "null"] }
                    },
                    "required": ["vendor", "code"],
                    "additionalProperties": false
                }),
                CapabilityHandler::RemoteConnect,
            ),
            registration(
                "svn.connection.list",
                "SVN 账号状态",
                "读取本机公司 SVN 账号配置摘要，不返回密码。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::SvnConnectionList,
            ),
            registration(
                "svn.connection.test",
                "测试 SVN 账号",
                "使用本机保存的个人凭据测试指定项目展项地址，不向调用方返回密码。",
                "network_read",
                json!({
                    "type": "object",
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnConnectionTest,
            ),
            registration(
                "svn.exhibit.workspace.checkout",
                "检出展项工作区",
                "使用本机 SVN 连接将仓库路径检出到经过校验的绝对目录。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "exhibit_id": { "type": "string" },
                        "repository_url": { "type": "string" },
                        "target_path": { "type": "string" }
                    },
                    "required": ["project_id", "exhibit_id", "target_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnWorkspaceCheckout,
            ),
            registration(
                "svn.exhibit.workspace.status",
                "读取展项工作区状态",
                "读取本机 SVN 工作副本的仓库地址、revision 和本地变更数量。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "target_path": { "type": "string" },
                        "ignore_policy": {
                            "type": "object",
                            "properties": {
                                "version": { "type": "integer", "minimum": 1 },
                                "root_large_file_threshold_bytes": { "type": "integer", "minimum": 1 },
                                "root_archive_patterns": { "type": "array", "items": { "type": "string" } },
                                "excluded_relative_paths": { "type": "array", "items": { "type": "string" } },
                                "included_relative_paths": { "type": "array", "items": { "type": "string" } }
                            },
                            "additionalProperties": false
                        }
                    },
                    "required": ["target_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnWorkspaceStatus,
            ),
            registration(
                "workspace.exhibit.migration.scan",
                "扫描历史展项工程",
                "只读扫描本机历史工程，返回规模、引擎、来源仓库和指纹，不返回绝对路径。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": { "target_path": { "type": "string" } },
                    "required": ["target_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::MigrationSourceScan,
            ),
            registration(
                "svn.exhibit.workspace.update",
                "更新展项工作区",
                "使用本机 SVN 连接更新指定工作副本。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": { "target_path": { "type": "string" } },
                    "required": ["target_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnWorkspaceUpdate,
            ),
            registration(
                "workspace.exhibit.open",
                "打开展项 SVN 日志",
                "使用 TortoiseSVN 打开指定工作副本的日志窗口。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": { "target_path": { "type": "string" } },
                    "required": ["target_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnWorkspaceOpen,
            ),
            registration(
                "svn.exhibit.repository-path.create",
                "创建展项 SVN 目录",
                "由 Edge Worker 使用受管 SVN 管理账号在项目仓库的 trunk/exhibits 下创建固定展项 ID 目录。",
                "admin_action",
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "exhibit_id": { "type": "string" },
                        "exhibit_name": { "type": "string" }
                    },
                    "required": ["project_id", "exhibit_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnExhibitRepositoryPathCreate,
            ),
            registration(
                "svn.exhibit.repository.initialize-template",
                "初始化展项工程模板",
                "使用当前用户的个人 SVN 凭据，将受控 Unity 或 Unreal 模板写入已准备好的展项目录并应用忽略属性。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "exhibit_id": { "type": "string" },
                        "engine_type": { "type": "string", "enum": ["Unity3D", "Unreal Engine"] },
                        "template_id": { "type": "string", "enum": ["unity-uniart", "unreal-blank-4.27", "unreal-blank-5.3", "unreal-blank-5.4", "unreal-blank-5.5", "unreal-picoxr-5.3", "unreal-picoxr-5.5"] },
                        "svn_username": { "type": "string", "minLength": 1 },
                        "prerequisite_task_id": { "type": "string", "minLength": 1 }
                    },
                    "required": ["project_id", "exhibit_id", "engine_type", "template_id", "svn_username", "prerequisite_task_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnExhibitRepositoryInitialize,
            ),
            registration(
                "svn.exhibit.repository.clone",
                "克隆展项 SVN 仓库",
                "由 Edge Worker 在同一 SVN 服务中将源展项仓库复制到目标展项目录。",
                "admin_action",
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "exhibit_id": { "type": "string" },
                        "source_repository_url": { "type": "string", "format": "uri" }
                    },
                    "required": ["project_id", "exhibit_id", "source_repository_url"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnExhibitRepositoryClone,
            ),
            registration(
                "workspace.exhibit.repository.import",
                "导入本地展项工程",
                "使用当前用户的个人 SVN 凭据将本地工程迁移到目标展项 SVN 仓库，并保留可验证的忽略规则、属性和外部依赖。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "exhibit_id": { "type": "string" },
                        "source_path": { "type": "string" },
                        "force_migration": { "type": "boolean" },
                        "expected_source_fingerprint": { "type": "string" },
                        "ignore_policy": { "type": "object" }
                    },
                    "required": ["project_id", "exhibit_id", "source_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnExhibitRepositoryImportLocal,
            ),
            registration(
                "svn.project.repository.acl.preview",
                "预览项目 SVN 权限",
                "读取项目受管 SVN 路径的当前权限，并生成待应用的差异计划。",
                "read_only",
                project_acl_preview_schema(),
                CapabilityHandler::SvnProjectAclPreview,
            ),
            registration(
                "svn.project.repository.acl.apply",
                "应用项目 SVN 权限",
                "校验预览摘要后应用项目 SVN 权限计划。",
                "R3",
                project_acl_apply_schema(),
                CapabilityHandler::SvnProjectAclApply,
            ),
            registration(
                "svn.project.repository.acl.reconcile",
                "收敛项目 SVN 权限",
                "按期望状态收敛项目受管 SVN 路径的访问权限。",
                "R3",
                project_acl_reconcile_schema(),
                CapabilityHandler::SvnProjectAclReconcile,
            ),
            registration(
                "svn.project.repository.create",
                "创建项目 SVN 仓库",
                "由 Edge Worker 使用节点安全存储中的 SvnAdmin 管理凭据，按项目唯一 ID 创建物理仓库。",
                "admin_action",
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "project_name": { "type": "string" },
                        "hook_endpoint": { "type": "string", "format": "uri" },
                        "repository_access": { "type": "string" }
                    },
                    "required": ["project_id", "hook_endpoint"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnRepositoryCreate,
            ),
            registration(
                "svn.project.repository.exhibits-access.ensure",
                "配置项目展项目录访问权限",
                "由 Edge Worker 使用受管 SvnAdmin 凭据开放仓库祖先节点只读遍历、默认隔离展项目录，并保留具体展项用户 ACL。",
                "admin_action",
                json!({
                    "type": "object",
                    "properties": { "project_id": { "type": "string" } },
                    "required": ["project_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SvnProjectExhibitsAccessEnsure,
            ),
            registration(
                "plugin.list",
                "插件列表",
                "读取当前运行模式下可用的本机插件注册表状态。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::PluginList,
            ),
            registration(
                "plugin.manifest",
                "插件 Manifest",
                "读取指定本机插件的 Manifest、能力和权限摘要。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": { "plugin_id": { "type": "string" } },
                    "required": ["plugin_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::PluginManifest,
            ),
            registration(
                "plugin.invoke",
                "调用插件能力",
                "通过子进程 JSON-RPC / stdio 调用已声明的本机插件能力。",
                "plugin_action",
                json!({
                    "type": "object",
                    "properties": {
                        "capability_id": { "type": "string" },
                        "input": { "type": "object" }
                    },
                    "required": ["capability_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::PluginInvoke,
            ),
            registration(
                "extension.skill.candidate.save",
                "保存 Skill 候选",
                "校验并原样保存不可变 .hmskill 或 .zip 候选包，返回 Skill 身份和 SHA-256。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string", "minLength": 1 },
                        "package_path": { "type": "string" },
                        "revision_of_version": { "type": "string" },
                        "parent_submission_id": { "type": "string" }
                    },
                    "required": ["workspace_root", "package_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SkillCandidateSave,
            ),
            registration_versioned(
                "extension.skill.candidate.test",
                "1.1.0",
                "测试 Skill 候选",
                "执行 Skill 依赖预检、包校验和客户端渲染测试。",
                "local_write",
                authoring_workspace_identity_schema(),
                CapabilityHandler::SkillCandidateTest,
            ),
            registration_versioned(
                "extension.skill.candidate.confirm",
                "1.1.0",
                "确认 Skill 候选",
                "复验候选包哈希后确认当前版本，后续提交审核只能引用该不可变候选。",
                "local_write",
                authoring_workspace_identity_schema(),
                CapabilityHandler::SkillCandidateConfirm,
            ),
            registration_versioned(
                "extension.skill.candidate.activate", "1.0.0", "激活技能候选",
                "按工作区和 SHA-256 激活已测试且已确认的 Skill，投影到当前作用域支持的客户端；不构建、不发布。",
                "local_write", crate::app::extension_lifecycle::activation_schema(), CapabilityHandler::SkillCandidateActivate,
            ),
            registration_versioned(
                "extension.test",
                "1.1.0",
                "测试扩展候选",
                "按插件、Skill 或 Workflow 类型和指定 Candidate SHA 执行测试并返回结构化报告。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["plugin", "skill", "workflow"] },
                        "id": { "type": "string" },
                        "version": { "type": "string" },
                        "workspace_root": { "type": "string", "minLength": 1 },
                        "candidate_sha256": { "type": "string", "pattern": "^[0-9a-fA-F]{64}$" }
                    },
                    "required": ["kind", "id", "version", "workspace_root", "candidate_sha256"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionTest,
            ),
            registration(
                "extension.skill.client.register",
                "注册 Skill 客户端",
                "将指定 Skill 同步到一个 AI 工具；不影响其他客户端和 Agent Skill Store。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "skill_id": { "type": "string" },
                        "client_id": { "type": "string" }
                    },
                    "required": ["skill_id", "client_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SkillClientRegister,
            ),
            registration(
                "extension.skill.client.unregister",
                "取消 Skill 客户端同步",
                "仅移除指定 AI 工具中的 HiMind 托管 Skill 副本，保留 Skill 在 Agent Store 中继续供 HiMind AI 使用。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "skill_id": { "type": "string" },
                        "client_id": { "type": "string" }
                    },
                    "required": ["skill_id", "client_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SkillClientUnregister,
            ),
            registration(
                "extension.skill.clients.unregister",
                "取消 Skill 全部客户端同步",
                "独立移除指定 Skill 在全部外部 AI 工具中的 HiMind 托管副本，保留 Skill 在 Agent Store 中继续供 HiMind AI 使用。",
                "local_action",
                json!({
                    "type": "object",
                    "properties": {
                        "skill_id": { "type": "string" }
                    },
                    "required": ["skill_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SkillClientsUnregister,
            ),
            registration(
                "extension.skill.submission.submit",
                "提交 Skill 审核",
                "显示本机候选包确认后，以绑定用户身份提交 Skill 审核。",
                "network_write",
                workbench_submission_schema(),
                CapabilityHandler::SkillSubmissionSubmit,
            ),
            registration(
                "extension.skill.submission.status",
                "Skill 提审状态",
                "读取当前绑定用户的 Skill 提审状态和审核意见。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::SkillSubmissionStatus,
            ),
            registration(
                "extension.plugin.candidate.save",
                "保存插件候选",
                "校验并保存不可变 .hmpkg 候选包，返回插件身份和 SHA-256。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string", "minLength": 1 },
                        "package_path": { "type": "string" },
                        "revision_of_version": { "type": "string" },
                        "parent_submission_id": { "type": "string" }
                    },
                    "required": ["workspace_root", "package_path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::PluginCandidateSave,
            ),
            registration_versioned(
                "extension.plugin.candidate.test",
                "1.1.0",
                "测试插件候选",
                "重新解包并校验插件 Manifest、入口文件和完整性清单。",
                "local_write",
                authoring_workspace_identity_schema(),
                CapabilityHandler::PluginCandidateTest,
            ),
            registration_versioned(
                "extension.plugin.candidate.confirm",
                "1.1.0",
                "确认插件候选",
                "复验候选包哈希后确认当前版本，后续提交审核只能引用该不可变候选。",
                "local_write",
                authoring_workspace_identity_schema(),
                CapabilityHandler::PluginCandidateConfirm,
            ),
            registration_versioned(
                "extension.plugin.candidate.activate", crate::app::extension_lifecycle::CONTRACT_VERSION,
                "激活插件候选", "按工作区和 SHA-256 激活已测试且已确认的本地插件候选，切换当前 Profile 的开发版，不发布或提审。",
                "local_write", crate::app::extension_lifecycle::activation_schema(), CapabilityHandler::PluginCandidateActivate,
            ),
            registration_versioned(
                "extension.workflow.candidate.activate", crate::app::extension_lifecycle::CONTRACT_VERSION,
                "激活工作流候选", "按工作区和 SHA-256 将已测试且已确认的 Workflow 安装到当前 Profile 开发槽，保留依赖锁与回滚账本。",
                "local_write", crate::app::extension_lifecycle::activation_schema(), CapabilityHandler::WorkflowCandidateActivate,
            ),
            registration_versioned(
                "extension.activation.list", crate::app::extension_lifecycle::CONTRACT_VERSION,
                "查看扩展激活", "读取当前 Profile 的扩展开发版激活账本；运行发现范围是整个 Profile，workspace_root 记录候选来源。",
                "read_only", json!({"type":"object","additionalProperties":false}), CapabilityHandler::ExtensionActivationList,
            ),
            registration_versioned(
                "extension.activation.rollback", crate::app::extension_lifecycle::CONTRACT_VERSION,
                "回滚扩展激活", "校验当前活动候选哈希及来源工作区，回滚插件或 Workflow 到上一开发版。",
                "local_write", crate::app::extension_lifecycle::rollback_schema(), CapabilityHandler::ExtensionActivationRollback,
            ),
            registration(
                "extension.workflow.candidate.save",
                "保存 Workflow 候选",
                "校验 Workflow 源码目录，生成不可变 .hmwf Candidate，并返回 Workflow 身份和 SHA-256。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string" },
                        "source_root": { "type": "string" }
                    },
                    "required": ["workspace_root"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkflowCandidateSave,
            ),
            registration_versioned(
                "extension.workflow.candidate.test",
                "1.1.0",
                "测试 Workflow 候选",
                "重新生成候选制品并比对 SHA-256，校验 Workflow Manifest、资产和 Step DAG。",
                "local_write",
                authoring_workspace_identity_schema(),
                CapabilityHandler::WorkflowCandidateTest,
            ),
            registration_versioned(
                "extension.workflow.candidate.confirm",
                "1.1.0",
                "确认 Workflow 候选",
                "复验 Candidate 哈希后确认当前版本，后续提交审核只能引用该不可变 Candidate。",
                "local_write",
                authoring_workspace_identity_schema(),
                CapabilityHandler::WorkflowCandidateConfirm,
            ),
            registration(
                "extension.workflow.submission.submit",
                "提交 Workflow 审核",
                "将已确认的 Workflow Candidate、依赖锁和本地测试报告提交到组织审核。",
                "network_write",
                workbench_submission_schema(),
                CapabilityHandler::WorkflowSubmissionSubmit,
            ),
            registration(
                "extension.workflow.submission.status",
                "Workflow 提审状态",
                "读取当前绑定用户的 Workflow 提审状态和审核意见。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::WorkflowSubmissionStatus,
            ),
            registration(
                "extension.plugin.submission.submit",
                "提交插件审核",
                "显示本机候选包确认后，以绑定用户身份提交插件审核。",
                "network_write",
                workbench_submission_schema(),
                CapabilityHandler::PluginSubmissionSubmit,
            ),
            registration(
                "extension.plugin.submission.status",
                "插件提审状态",
                "读取当前绑定用户的插件提审状态和审核意见。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::PluginSubmissionStatus,
            ),
            registration(
                "extension.review.queue",
                "扩展审核队列",
                "读取待审核的 Skill 与插件提交，要求当前 Dashboard 用户具备管理员审核权限。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["all", "skill", "plugin"] },
                        "query": { "type": "string" },
                        "page": { "type": "integer", "minimum": 1 },
                        "page_size": { "type": "integer", "minimum": 1, "maximum": 200 }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionReviewQueue,
            ),
            registration(
                "extension.review.get",
                "查看扩展审核详情",
                "读取指定 Skill 或插件提交的制品、测试报告和自动审核结果。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["skill", "plugin"] },
                        "id": { "type": "string" }
                    },
                    "required": ["kind", "id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionReviewGet,
            ),
            registration(
                "extension.review.decide",
                "审核并上架扩展",
                "提交审核决定；approve_publish 会由 Dashboard 对不可变制品签名并发布，changes_requested/rejected 必须填写意见。",
                "admin_action",
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["skill", "plugin"] },
                        "id": { "type": "string" },
                        "artifact_id": { "type": "string" },
                        "action": { "type": "string", "enum": ["approve_publish", "changes_requested", "rejected"] },
                        "note": { "type": "string", "maxLength": 4000 }
                    },
                    "required": ["kind", "id", "artifact_id", "action"],
                    "additionalProperties": false
                }),
                CapabilityHandler::ExtensionReviewDecide,
            ),
            registration_versioned(
                "distribution.release.publish",
                "1.1.0",
                "发布软件版本",
                "使用 Agent 内部短时委托身份创建软件产品、上传制品并发布版本；AI 和插件均无法读取凭据。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": {"type":"string"}, "artifact_path": {"type":"string"},
                        "product_id": {"type":"string"}, "product_name": {"type":"string"},
                        "product_type": {"type":"string", "enum":["desktop_agent","agent_plugin","organization_skill","desktop_app","runtime_component","knowledge_edge_node","edge_node"]},
                        "version": {"type":"string"},
                        "channel": {"type":"string"}, "platform": {"type":"string"}, "architecture": {"type":"string"},
                        "package_type": {"type":"string", "enum":["directory-zip","apk","unity-addressables","content"]},
                        "release_notes": {"type":"string"}, "mandatory": {"type":"boolean"},
                        "rollout_percent": {"type":"integer", "minimum":1, "maximum":100},
                        "inspection_receipt": {"type":"string", "minLength": 32},
                        "expected_size": {"type":"integer", "minimum":1},
                        "expected_sha256": {"type":"string", "pattern":"^[0-9a-fA-F]{64}$"},
                        "confirmed": {"type":"boolean"}
                    },
                    "required": ["workspace_root","artifact_path","product_id","product_name","version","platform","architecture","package_type","inspection_receipt","expected_size","expected_sha256","confirmed"],
                    "additionalProperties": false
                }),
                CapabilityHandler::SoftwareDistributionPublish,
            ),
            dashboard_business_registration(
                "workbench.context.resolve",
                "解析项目业务上下文",
                "按项目名、展项名或 IP 解析当前用户可见的稳定业务实体。",
                "read_only",
                json!({
                    "type":"object",
                    "properties":{
                        "query":{"type":"string"},
                        "project_id":{"type":"string"},
                        "entity_types":{"type":"array","items":{"type":"string","enum":["project","exhibit"]}}
                    },
                    "required":["query"],
                    "additionalProperties":false
                }),
                CapabilityHandler::DashboardContextResolve,
            ),
            dashboard_business_registration(
                "workbench.project.context.get",
                "项目全景",
                "读取当前用户可见的项目、展项、需求和健康度聚合事实。",
                "read_only",
                json!({
                    "type":"object",
                    "properties":{"project_id":{"type":"string"}},
                    "required":["project_id"],
                    "additionalProperties":false
                }),
                CapabilityHandler::DashboardProjectContext,
            ),
            dashboard_business_registration(
                "workbench.business.project.get", "读取项目", "读取项目、展项、需求和健康度聚合事实。", "read_only",
                json!({"type":"object","properties":{"project_id":{"type":"string"}},"required":["project_id"],"additionalProperties":false}), CapabilityHandler::DashboardProjectContext,
            ),
            dashboard_business_registration(
                "workbench.exhibit.context.get",
                "展项全景",
                "读取展项 IP、设备、成员、需求和最近推进事件。",
                "read_only",
                json!({
                    "type":"object",
                    "properties":{"exhibit_id":{"type":"string"}},
                    "required":["exhibit_id"],
                    "additionalProperties":false
                }),
                CapabilityHandler::DashboardExhibitContext,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.get", "读取展项", "读取展项成员、设备、需求和推进事件。", "read_only",
                json!({"type":"object","properties":{"exhibit_id":{"type":"string"}},"required":["exhibit_id"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitContext,
            ),
            dashboard_business_registration(
                "workbench.work.summary.get",
                "我的工作摘要",
                "读取当前用户负责或关注的项目、展项和需求摘要。",
                "read_only",
                json!({"type":"object","additionalProperties":false}),
                CapabilityHandler::DashboardMyWorkSummary,
            ),
            dashboard_business_registration(
                "workbench.business.project.list", "项目列表", "读取当前用户可见的项目列表。", "read_only",
                json!({"type":"object","properties":{"q":{"type":"string"},"status":{"type":"string"},"scope":{"type":"string"},"page":{"type":"integer"},"page_size":{"type":"integer"}},"additionalProperties":false}), CapabilityHandler::DashboardProjectList,
            ),
            dashboard_business_registration(
                "workbench.business.project.create", "创建项目", "创建项目并按 Dashboard 权限初始化项目责任人和仓库任务。", "network_write",
                json!({"type":"object","properties":{"project_name":{"type":"string"},"scope_type":{"type":"string","enum":["organization","personal"]},"business_unit_id":{"type":"string"},"management_center_ids":{"type":"array","items":{"type":"string"}},"project_manager_user_ids":{"type":"array","items":{"type":"string"}},"project_owner_user_ids":{"type":"array","items":{"type":"string"}},"status":{"type":"string"},"note":{"type":"string"},"exhibit_visibility":{"type":"string"},"repository_access":{"type":"string","enum":["members","all_read","all_read_write"]},"initial_engineering_name":{"type":"string"},"initial_engine_type":{"type":"string"},"agent_id":{"type":"string"}},"required":["project_name"],"additionalProperties":false}), CapabilityHandler::DashboardProjectCreate,
            ),
            dashboard_business_registration(
                "workbench.business.project.update", "更新项目", "更新项目资料和协作中心；项目经理/负责人必须通过专用人员能力调整。", "network_write",
                json!({"type":"object","properties":{"project_id":{"type":"string"},"project_name":{"type":"string"},"business_unit_id":{"type":"string"},"management_center_ids":{"type":"array","items":{"type":"string"}},"status":{"type":"string"},"note":{"type":"string"},"exhibit_visibility":{"type":"string"},"repository_access":{"type":"string","enum":["members","all_read","all_read_write"]}},"required":["project_id","project_name"],"additionalProperties":false}), CapabilityHandler::DashboardProjectUpdate,
            ),
            dashboard_business_registration(
                "workbench.business.project.delete", "删除项目", "删除项目及其展项、工作区和项目关系。该操作为 R3 高风险能力，必须经过审批。", "R3", json!({"type":"object","properties":{"project_id":{"type":"string"}},"required":["project_id"],"additionalProperties":false}), CapabilityHandler::DashboardProjectDelete,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.list", "展项列表", "读取当前用户可见的展项列表。", "read_only", json!({"type":"object","properties":{"q":{"type":"string"},"project":{"type":"string"},"engine":{"type":"string"},"page":{"type":"integer"},"page_size":{"type":"integer"}},"additionalProperties":false}), CapabilityHandler::DashboardExhibitList,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.create", "创建展项", "在项目下创建展项。", "network_write", json!({"type":"object","properties":{"project_id":{"type":"string"},"exhibit_name":{"type":"string"},"parent_exhibit_pid":{"type":["string","null"]},"resolution":{"type":"string"},"hall_id":{"type":"string"},"hall":{"type":"string"},"workload":{"type":"number"},"engineering_id":{"type":"string"},"developer_source":{"type":"string"},"edit_url":{"type":"string"},"status":{"type":"string"},"repository_url":{"type":"string"},"source_path":{"type":"string"},"release_path":{"type":"string"},"config_params":{"type":"array","items":{"type":"string"}},"code_uploads":{"type":"array","items":{"type":"string"}},"engine_type":{"type":"string"},"developer_user_ids":{"type":"array","items":{"type":"string"}},"onsite_debugger_user_ids":{"type":"array","items":{"type":"string"}},"note":{"type":"string"}},"required":["project_id","exhibit_name"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitCreate,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.update", "更新展项", "更新展项资料和项目归属；制作人员必须通过 crew 专用能力调整。", "network_write", json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"project_id":{"type":"string"},"exhibit_name":{"type":"string"},"parent_exhibit_pid":{"type":["string","null"]},"hall_id":{"type":"string"},"hall":{"type":"string"},"engine_type":{"type":"string"},"status":{"type":"string"},"repository_url":{"type":"string"},"note":{"type":"string"}},"required":["exhibit_id","exhibit_name"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitUpdate,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.delete", "删除展项", "删除展项及其工作区、设备和关联关系。该操作为 R3 高风险能力，必须经过审批。", "R3", json!({"type":"object","properties":{"exhibit_id":{"type":"string"}},"required":["exhibit_id"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitDelete,
            ),
            dashboard_business_registration(
                "workbench.business.project.managers.replace", "替换项目经理", "全量替换项目经理；未包含的既有人员会被移除。该操作为 R3 高风险能力，需要审批。", "R3", json!({"type":"object","properties":{"project_id":{"type":"string"},"user_ids":{"type":"array","items":{"type":"string"}},"expected_user_ids":{"type":"array","items":{"type":"string"}}},"required":["project_id","user_ids"],"additionalProperties":false}), CapabilityHandler::DashboardProjectManagersReplace,
            ),
            dashboard_business_registration(
                "workbench.business.project.owners.replace", "替换项目负责人", "全量替换项目负责人；未包含的既有人员会被移除。该操作为 R3 高风险能力，需要审批。", "R3", json!({"type":"object","properties":{"project_id":{"type":"string"},"user_ids":{"type":"array","items":{"type":"string"}},"expected_user_ids":{"type":"array","items":{"type":"string"}}},"required":["project_id","user_ids"],"additionalProperties":false}), CapabilityHandler::DashboardProjectOwnersReplace,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.crew.replace", "替换展项人员", "全量替换展项制作人员和现场调试人员；未包含的既有人员会被移除。该操作为 R3 高风险能力，需要审批。", "R3", json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"developer_user_ids":{"type":"array","items":{"type":"string"}},"onsite_debugger_user_ids":{"type":"array","items":{"type":"string"}},"expected_developer_user_ids":{"type":"array","items":{"type":"string"}}},"required":["exhibit_id"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitCrewReplace,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.crew.append", "追加展项制作人员", "只向展项追加制作人员，不会删除或替换已有制作人员。重复人员会被忽略。", "network_write", json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"add_developer_user_ids":{"type":"array","items":{"type":"string"},"maxItems":100},"expected_developer_user_ids":{"type":"array","items":{"type":"string"}}},"required":["exhibit_id","add_developer_user_ids"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitCrewAppend,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.crew.remove", "移出展项制作人员", "从展项移出制作人员，不影响现场调试人员、需求历史或用户账户；重复移出幂等。", "R3", json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"remove_developer_user_ids":{"type":"array","items":{"type":"string"},"maxItems":100},"expected_developer_user_ids":{"type":"array","items":{"type":"string"}},"reason":{"type":"string","maxLength":500}},"required":["exhibit_id","remove_developer_user_ids"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitCrewRemove,
            ),
            dashboard_business_registration(
                "workbench.business.project.exhibit.attach", "关联展项", "将展项关联到指定项目。", "network_write", json!({"type":"object","properties":{"project_id":{"type":"string"},"exhibit_id":{"type":"string"}},"required":["project_id","exhibit_id"],"additionalProperties":false}), CapabilityHandler::DashboardProjectExhibitAttach,
            ),
            dashboard_business_registration(
                "workbench.business.project.exhibit.detach", "解除展项关联", "解除展项与项目的既有关联。该操作为 R3 高风险能力，需要审批。", "R3", json!({"type":"object","properties":{"project_id":{"type":"string"},"exhibit_id":{"type":"string"}},"required":["project_id","exhibit_id"],"additionalProperties":false}), CapabilityHandler::DashboardProjectExhibitDetach,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.workspace.get", "查看展项工作区", "读取展项在指定 Agent 上的本地工作区绑定。", "read_only", json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"agent_id":{"type":"string"}},"required":["exhibit_id","agent_id"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitWorkspaceGet,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.workspace.bind", "绑定展项工作区", "保存展项与 Agent 本地目录的绑定。", "network_write", json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"agent_id":{"type":"string"},"local_path":{"type":"string"},"engine_version":{"type":"string"}},"required":["exhibit_id","agent_id","local_path"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitWorkspaceBind,
            ),
            dashboard_business_registration(
                "workbench.business.exhibit.workspace.checkout", "检出展项工作区", "检出展项 SVN 工作区并自动保存到 Dashboard 的工作区绑定。", "network_write", json!({"type":"object","properties":{"project_id":{"type":"string"},"exhibit_id":{"type":"string"},"repository_url":{"type":"string"},"target_path":{"type":"string"},"agent_id":{"type":"string"},"engine_version":{"type":"string"}},"required":["project_id","exhibit_id","target_path","agent_id"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitWorkspaceCheckout,
            ),
            dashboard_business_registration(
                "workbench.exhibit.script.import", "导入展项脚本", "读取本机脚本文件并上传为不可变展项脚本版本。", "network_write", json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"local_path":{"type":"string"},"parser_version":{"type":"string"}},"required":["exhibit_id","local_path"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitScriptImport,
            ),
            dashboard_business_registration(
                "workbench.exhibit.artifact.upload", "上传开发证据", "读取本机截图、演示视频、测试报告或构建包并登记到展项开发证据。", "network_write", json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"local_path":{"type":"string"},"request_key":{"type":"string"},"artifact_kind":{"type":"string"},"checkpoint_id":{"type":"string"},"spec_revision":{"type":"integer","minimum":0},"requirement_ids":{"type":"array","items":{"type":"string"}},"metadata":{"type":"object"}},"required":["exhibit_id","local_path","request_key","artifact_kind"],"additionalProperties":false}), CapabilityHandler::DashboardExhibitArtifactUpload,
            ),
            dashboard_business_registration(
                "workbench.operation.get",
                "查看异步操作",
                "读取由 Dashboard AI 能力创建的异步操作状态、进度和结果。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": { "operation_id": { "type": "string" } },
                    "required": ["operation_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::OperationGet,
            ),
            dashboard_business_registration(
                "workbench.operation.cancel",
                "取消异步操作",
                "请求取消仍在排队或执行中的 Dashboard AI 异步操作。",
                "network_write",
                json!({
                    "type": "object",
                    "properties": { "operation_id": { "type": "string" } },
                    "required": ["operation_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::OperationCancel,
            ),
            dashboard_business_registration(
                "workbench.business.people.search", "查询人员", "按姓名、用户 ID 或部门查询可用于项目和展项配置的人员。", "read_only",
                json!({"type":"object","properties":{"q":{"type":"string","maxLength":100},"project_id":{"type":"string"},"exhibit_id":{"type":"string"},"page":{"type":"integer","minimum":1},"page_size":{"type":"integer","minimum":1,"maximum":100}},"required":["q"],"additionalProperties":false}), CapabilityHandler::DashboardPeopleSearch,
            ),
            dashboard_business_registration(
                "workbench.business.requirement.list", "需求列表", "读取展项需求及分配状态。", "read_only",
                json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"status":{"type":"string","enum":["active","done","all"]},"mine":{"type":"boolean"},"page":{"type":"integer","minimum":1},"page_size":{"type":"integer","minimum":1,"maximum":100}},"required":["exhibit_id"],"additionalProperties":false}), CapabilityHandler::DashboardRequirementList,
            ),
            dashboard_business_registration(
                "workbench.business.requirement.get", "读取需求", "读取单个需求的完整内容、分配、评论和事件。", "read_only",
                json!({"type":"object","properties":{"requirement_id":{"type":"string"}},"required":["requirement_id"],"additionalProperties":false}), CapabilityHandler::DashboardRequirementGet,
            ),
            dashboard_business_registration(
                "workbench.business.requirement.create", "创建需求", "在展项下创建需求并指派展项成员。", "network_write",
                json!({"type":"object","properties":{"exhibit_id":{"type":"string"},"title":{"type":"string","maxLength":200},"description":{"type":"string","maxLength":20000},"acceptance_criteria":{"type":"string","maxLength":10000},"category":{"type":"string","enum":["feature","bug","change","optimization","content","technical","support"]},"priority":{"type":"string","enum":["low","normal","high","urgent"]},"due_at":{"type":"string"},"assignee_ids":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":50},"draft_token":{"type":"string"},"attachment_ids":{"type":"array","items":{"type":"string"}}},"required":["exhibit_id","title","assignee_ids"],"additionalProperties":false}), CapabilityHandler::DashboardRequirementCreate,
            ),
            dashboard_business_registration(
                "workbench.business.requirement.update", "更新需求", "更新需求内容和指派成员，使用 version 防止覆盖他人修改。", "network_write",
                json!({"type":"object","properties":{"requirement_id":{"type":"string"},"title":{"type":"string","maxLength":200},"description":{"type":"string","maxLength":20000},"acceptance_criteria":{"type":"string","maxLength":10000},"category":{"type":"string","enum":["feature","bug","change","optimization","content","technical","support"]},"priority":{"type":"string","enum":["low","normal","high","urgent"]},"due_at":{"type":"string"},"version":{"type":"integer","minimum":1},"assignee_ids":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":50},"draft_token":{"type":"string"},"attachment_ids":{"type":"array","items":{"type":"string"}}},"required":["requirement_id","title","version","assignee_ids"],"additionalProperties":false}), CapabilityHandler::DashboardRequirementUpdate,
            ),
            dashboard_business_registration(
                "workbench.business.requirement.assignment.update", "更新我的需求", "更新当前用户的需求进度、阻塞原因或交付说明。", "network_write",
                json!({"type":"object","properties":{"requirement_id":{"type":"string"},"status":{"type":"string","enum":["in_progress","blocked","submitted"]},"completion_note":{"type":"string","maxLength":10000},"blocked_reason":{"type":"string","maxLength":4000},"archive_when_done":{"type":"boolean"},"draft_token":{"type":"string"},"attachment_ids":{"type":"array","items":{"type":"string"}}},"required":["requirement_id","status"],"additionalProperties":false}), CapabilityHandler::DashboardRequirementAssignmentUpdate,
            ),
            dashboard_business_registration(
                "workbench.business.requirement.cancel", "取消需求", "取消尚未完成的展项需求。", "network_write", json!({"type":"object","properties":{"requirement_id":{"type":"string"}},"required":["requirement_id"],"additionalProperties":false}), CapabilityHandler::DashboardRequirementCancel,
            ),
            dashboard_business_registration(
                "workbench.business.requirement.reopen", "重新打开需求", "重新打开已完成或已取消的成员需求分配。", "network_write", json!({"type":"object","properties":{"requirement_id":{"type":"string"},"user_id":{"type":"string"}},"required":["requirement_id","user_id"],"additionalProperties":false}), CapabilityHandler::DashboardRequirementReopen,
            ),
            dashboard_business_registration(
                "workbench.business.requirement.review", "验收需求", "验收或退回成员提交的需求交付。", "network_write", json!({"type":"object","properties":{"requirement_id":{"type":"string"},"user_id":{"type":"string"},"action":{"type":"string","enum":["accept","return"]},"note":{"type":"string","maxLength":4000}},"required":["requirement_id","user_id","action","note"],"additionalProperties":false}), CapabilityHandler::DashboardRequirementReview,
            ),
            dashboard_business_registration(
                "workbench.business.requirement.comment", "评论需求", "向需求添加评论并通知参与者。", "network_write", json!({"type":"object","properties":{"requirement_id":{"type":"string"},"content_markdown":{"type":"string","maxLength":10000},"draft_token":{"type":"string"},"attachment_ids":{"type":"array","items":{"type":"string"}}},"required":["requirement_id","content_markdown"],"additionalProperties":false}), CapabilityHandler::DashboardRequirementComment,
            ),
            dashboard_knowledge_registration(
                "workbench.knowledge.search",
                "知识检索",
                "检索当前用户允许外部 AI 工具访问的知识空间，返回原文片段、稳定引用和 Trace ID；不调用 HiMind 模型。",
                "read_only",
                json!({
                    "type":"object",
                    "properties":{
                        "query":{"type":"string","maxLength":2000},
                        "space_ids":{"type":"array","items":{"type":"string"}},
                        "project_id":{"type":"string"},
                        "exhibit_id":{"type":"string"},
                        "top_k":{"type":"integer","minimum":1,"maximum":20}
                    },
                    "required":["query"],
                    "additionalProperties":false
                }),
                CapabilityHandler::DashboardKnowledgeSearch,
            ),
            // 命名规则：`media.*` 属于 Agent 本机能力（用户自己的服务与 Key），
            // 工作台提供的媒体通道统一放在 `workbench.media.*` 下。
            local_media_registration("media.image.generate", "生成图片（本机）", "使用本机配置的 OpenAI 兼容 AI 服务直接生图：图片保存到本机并返回文件路径，可选地内联返回图片；不依赖 AI 工作台，未连接时同样可用。", "local_write", crate::store::ai_selection::extend_schema(media_image_generate_local_schema()), CapabilityHandler::MediaImageGenerateLocal),
            local_media_registration("media.image.edit", "编辑图片（本机）", "用本机配置的图片模型按参考图改图（图生图）：参考图可以是工作区内的图片路径或上一轮生成结果的 media:<id>；结果落盘并登记 media_id，便于继续多轮修改。不依赖 AI 工作台。", "local_write", crate::store::ai_selection::extend_schema(media_image_edit_local_schema()), CapabilityHandler::MediaImageEditLocal),
            local_media_registration("media.video.generate", "生成视频（本机）", "用本机配置的生视频模型提交文生视频 / 图生视频任务（可选参考图，来源同改图）；视频为异步任务，立即返回 job_id，用 media.job.get / media.job.wait 查询、media.job.cancel 取消。不依赖 AI 工作台。", "local_write", crate::store::ai_selection::extend_schema(media_video_generate_local_schema()), CapabilityHandler::MediaVideoGenerateLocal),
            local_media_registration("media.text.generate", "生成创作文字", "通过已配置的对话服务生成一次文字结果；不执行工具，不修改全局路由，截断或工具调用结果明确失败。", "local_action", crate::store::ai_selection::extend_schema(crate::workflow::text_schema()), CapabilityHandler::MediaTextGenerateLocal),
            local_media_registration("media.provider.catalog", "媒体 Provider 目录", "列出本机 AI 服务、媒体适配器、能力绑定、路由和默认服务；供领域插件按声明式能力依赖读取 Provider 元数据。", "read_only", media_provider_catalog_schema(), CapabilityHandler::MediaProviderCatalogLocal),
            local_media_registration("media.route.plan", "预检媒体服务选择", "按能力、服务与模型选择生成本地路由计划，可附带 payload 预检；不发起上游请求、不产生模型费用、不修改全局默认路由。", "read_only", media_route_plan_schema(), CapabilityHandler::MediaRoutePlanLocal),
            local_media_registration(
                "media.audio.voice.list",
                "列出语音音色（本机）",
                "读取本机语音 Provider 的声音模型目录；当前支持 Fish Audio 的模型列表、语言、标签、样本与可见性元数据。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "service": {"type": "string", "maxLength": 80, "description": "服务源：custom:<id>；留空使用 audio.speech 默认服务"},
                        "query": {"type": "string", "maxLength": 200},
                        "language": {"type": "string", "maxLength": 32},
                        "tag": {"type": "string", "maxLength": 64},
                        "self_only": {"type": "boolean", "description": "仅列当前工作区自有声音，默认 true"},
                        "page_size": {"type": "integer", "minimum": 1, "maximum": 100, "default": 50},
                        "page_number": {"type": "integer", "minimum": 1, "default": 1}
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::MediaAudioVoiceListLocal,
            ),
            local_media_registration("media.audio.speech", "生成语音（本机）", "用本机配置的 OpenAI 兼容语音服务完成一次同步语音合成，返回本地音频路径、MIME 和 SHA；逐 beat 配音、许可证、混音与 QA 仍由音频制作拓展负责。", "local_write", crate::store::ai_selection::extend_schema(media_audio_speech_local_schema()), CapabilityHandler::MediaAudioSpeechLocal),
            local_media_registration("media.audio.transcribe", "语音转写（本机）", "用本机配置的 OpenAI 兼容语音服务转写一个音频文件，返回文本与 Provider 元数据；断句、字幕对齐和业务 QA 由音频智能或 Workflow 负责。", "local_write", crate::store::ai_selection::extend_schema(media_audio_transcribe_local_schema()), CapabilityHandler::MediaAudioTranscribeLocal),
            local_media_registration("media.ai.describe", "描述图片内容", "使用已接入的多模态模型分析一张本地图片，返回标签、描述与画面质量；用于素材打标、精选评分与 OCR 兜底。", "local_action", crate::store::ai_selection::extend_schema(media_ai_describe_schema()), CapabilityHandler::MediaAIDescribe),
            local_media_registration("media.image.read", "读取本地图片", "仅读取工作区内图片，将像素作为 MCP image 内容返回当前模型；按文件内容识别格式，不改原始证据，不调用其他模型或网络服务。", "read_only", json!({
                "type":"object","properties":{"workspace_root":{"type":"string","minLength":1},
                    "path":{"type":"string","minLength":1},"max_edge":{"type":"integer","minimum":128,"maximum":2048}},
                "required":["workspace_root","path"],"additionalProperties":false
            }), CapabilityHandler::MediaImageRead),
            local_media_registration("media.ai.tag.batch.start", "后台批量打标", "提交多条素材，Agent 在后台并发调用多模态模型；返回 job_id，可轮询状态、取消或关闭视图后继续。", "local_action", crate::store::ai_selection::extend_schema(media_ai_tag_batch_start_schema()), CapabilityHandler::MediaAITagBatchStart),
            local_media_registration("media.ai.tag.batch.status", "查看批量打标进度", "按 job_id 返回批量打标进度、每条结果、tokens 与错误。", "read_only", media_ai_tag_batch_status_schema(), CapabilityHandler::MediaAITagBatchStatus),
            local_media_registration("media.ai.tag.batch.cancel", "取消批量打标", "取消正在运行的批量视觉打标作业。", "local_write", media_ai_tag_batch_status_schema(), CapabilityHandler::MediaAITagBatchCancel),
            local_media_registration("media.ai.tag.batch.resume", "继续批量打标", "Agent 重启或作业中断后，把未完成条目重新排队继续跑。", "local_action", media_ai_tag_batch_resume_schema(), CapabilityHandler::MediaAITagBatchResume),
            local_media_registration("media.ai.tag.batch.list", "列出批量打标作业", "列出本进程内的批量视觉打标作业摘要。", "read_only", json!({"type":"object","properties":{},"required":[],"additionalProperties":false}), CapabilityHandler::MediaAITagBatchList),
            local_media_registration("media.job.get", "查看本机媒体任务", "查询本机媒体任务（生视频等）的状态、进度与产物。", "read_only", media_job_local_schema(), CapabilityHandler::MediaJobGetLocal),
            local_media_registration("media.job.wait", "等待本机媒体任务", "轮询等待本机媒体任务到达终态或超时；适合在对话里等待短视频生成。", "read_only", media_job_wait_local_schema(), CapabilityHandler::MediaJobWaitLocal),
            local_media_registration("media.job.cancel", "取消本机媒体任务", "取消仍在排队或执行中的本机媒体任务。", "local_write", media_job_local_schema(), CapabilityHandler::MediaJobCancelLocal),
            media_registration("workbench.media.image.generate", "生成图片（工作台）", "由 AI 工作台媒体通道根据提示词生成图片，返回可查询的媒体任务。", "network_write", media_generate_schema(false), CapabilityHandler::MediaSubmit("image".into(), "generate".into())),
            media_registration("workbench.media.image.edit", "编辑图片（工作台）", "由 AI 工作台媒体通道根据提示词和参考图片编辑图像，返回可查询的媒体任务。", "network_write", media_generate_schema(true), CapabilityHandler::MediaSubmit("image".into(), "edit".into())),
            media_registration("workbench.media.video.generate", "生成视频（工作台）", "由 AI 工作台媒体通道根据提示词和可选参考素材生成视频，返回可查询的媒体任务。", "network_write", media_generate_schema(false), CapabilityHandler::MediaSubmit("video".into(), "generate".into())),
            media_registration("workbench.media.audio.speech", "生成语音（工作台）", "由 AI 工作台媒体通道将文案合成为语音，返回可查询的媒体任务。", "network_write", media_generate_schema(false), CapabilityHandler::MediaSubmit("speech".into(), "generate".into())),
            media_registration("workbench.media.audio.transcribe", "语音转写（工作台）", "由 AI 工作台媒体通道转写已上传的音频文件，返回可查询的媒体任务。", "network_write", media_transcribe_schema(), CapabilityHandler::MediaSubmit("transcription".into(), "transcribe".into())),
            media_registration("workbench.media.job.get", "查看工作台媒体任务", "查看工作台图片、视频或语音任务的状态和输出文件。", "read_only", media_job_schema(), CapabilityHandler::MediaJobGet),
            media_registration("workbench.media.job.cancel", "取消工作台媒体任务", "取消工作台上仍在排队或执行中的媒体任务。", "network_write", media_job_schema(), CapabilityHandler::MediaJobCancel),
            registration_versioned("workspace.session.source.get", "1.1.0", "读取会话来源配置", "读取 Agent 管理的客户端和声明式会话来源配置。", "read_only", json!({"type":"object","additionalProperties":false}), CapabilityHandler::WorkspaceSession("source.get")),
            registration_versioned("workspace.session.source.configure", "1.1.0", "配置会话来源", "配置本机只读会话适配器的路径与 JSON 字段映射，不执行脚本或写回客户端存储。", "local_write", json!({"type":"object","properties":{"sources":{"type":"array","maxItems":32,"items":{"type":"object"}},"native_roots":{"type":"object","additionalProperties":{"type":"string","maxLength":4096}}},"additionalProperties":false}), CapabilityHandler::WorkspaceSession("source.configure")),
            registration_versioned("workspace.session.sources", "1.1.0", "查看会话来源", "探测 Agent 支持的会话历史来源、可用性及完整性；不返回正文。", "read_only", crate::session_service::capability_schema("sources"), CapabilityHandler::WorkspaceSession("sources")),
            registration_versioned("workspace.session.list", "1.1.0", "查询跨客户端会话", "按项目、子项目、全部或未归属范围分页列出本机历史会话。", "read_only", crate::session_service::capability_schema("list"), CapabilityHandler::WorkspaceSession("list")),
            registration_versioned("workspace.session.messages", "1.1.0", "读取会话消息页", "读取已校验范围内的会话正文；使用与快照绑定的可恢复游标。", "read_only", crate::session_service::capability_schema("messages"), CapabilityHandler::WorkspaceSession("messages")),
            registration_versioned("workspace.session.activity", "1.1.0", "查询会话活动素材", "按带时区的时间区间读取有限批次的活动和证据引用；缺时间不伪造，游标可跨进程恢复。", "read_only", crate::session_service::capability_schema("activity"), CapabilityHandler::WorkspaceSession("activity")),
            registration_versioned("workspace.session.managed.create", "1.0.0", "创建受管会话", "在指定工作区使用 DeepSeek Harness、Codex 或 Claude Code 创建会话，并登记稳定的本机托管身份。", "local_write", crate::session_service::capability_schema("managed_create"), CapabilityHandler::WorkspaceSession("managed_create")),
            registration_versioned("workspace.session.managed.get", "1.0.0", "读取受管会话", "按稳定托管 ID 读取本机保存的运行时和工作区绑定。", "read_only", crate::session_service::capability_schema("managed_get"), CapabilityHandler::WorkspaceSession("managed_get")),
            registration_versioned("workspace.session.managed.settings", "1.0.0", "读取会话设置", "按需读取执行器报告的会话模型与新对话默认，不修改客户端配置。", "read_only", crate::session_service::capability_schema("managed_settings"), CapabilityHandler::WorkspaceSession("managed_settings")),
            registration_versioned("workspace.session.managed.model.set", "1.0.0", "设置会话模型", "仅在空闲 DeepSeek Harness 会话中选择当前官方模型列表中的明确选项；不修改客户端默认、凭据或工作区权限。", "local_write", crate::session_service::capability_schema("managed_model_update"), CapabilityHandler::WorkspaceSession("managed_model_update")),
            registration_versioned("workspace.session.managed.list", "1.0.0", "列出受管会话", "按项目、子项目或目录分页列出本机受管会话与安全消息标题。", "read_only", crate::session_service::capability_schema("managed_list"), CapabilityHandler::WorkspaceSession("managed_list")),
            registration_versioned("workspace.session.managed.update", "1.0.0", "整理受管会话", "重命名、置顶、归档或恢复本机会话；保留原生绑定和消息历史。", "local_write", crate::session_service::capability_schema("managed_update"), CapabilityHandler::WorkspaceSession("managed_update")),
            registration_versioned("workspace.session.managed.send", "2.0.0", "向受管会话发送消息", "持久接收输入并按 FIFO 派发；执行器回执和真实轮次通过原请求查询。", "network_write", crate::session_service::capability_schema("managed_send"), CapabilityHandler::WorkspaceSession("managed_send")),
            registration_versioned("workspace.session.managed.inbox.list", "1.0.0", "读取会话队列", "读取未完成队列、当前派发与暂停原因。", "read_only", crate::session_service::capability_schema("managed_inbox_list"), CapabilityHandler::WorkspaceSession("managed_inbox_list")),
            registration_versioned("workspace.session.managed.inbox.update", "1.0.0", "修改待处理消息", "仅修改尚未派发且版本匹配的普通文本；不更换冻结插件上下文。", "local_write", crate::session_service::capability_schema("managed_inbox_update"), CapabilityHandler::WorkspaceSession("managed_inbox_update")),
            registration_versioned("workspace.session.managed.inbox.cancel", "1.0.0", "取消待处理消息", "仅取消尚未派发且版本匹配的消息，不停止当前轮次。", "local_write", crate::session_service::capability_schema("managed_inbox_cancel"), CapabilityHandler::WorkspaceSession("managed_inbox_cancel")),
            registration_versioned("workspace.session.managed.inbox.resume", "1.0.0", "继续会话队列", "明确继续已暂停队列；未知送达必须先核对原请求。", "network_write", crate::session_service::capability_schema("managed_inbox_resume"), CapabilityHandler::WorkspaceSession("managed_inbox_resume")),
            registration_versioned("workspace.session.managed.steer", "1.0.0", "追加到当前轮次", "仅向明确匹配的当前 Codex 轮次追加文字；不新建轮次，不重放不确定的请求。", "network_write", crate::session_service::capability_schema("managed_steer"), CapabilityHandler::WorkspaceSession("managed_steer")),
            registration_versioned("workspace.session.managed.snapshot", "1.0.0", "读取受管会话快照", "按持久绑定读取执行器的有限可见消息快照。", "read_only", crate::session_service::capability_schema("managed_snapshot"), CapabilityHandler::WorkspaceSession("managed_snapshot")),
            registration_versioned("workspace.session.managed.interrupt", "1.0.0", "停止受管会话", "向该受管会话发送停止请求；回执不代表运行已经结束。", "network_write", crate::session_service::capability_schema("managed_interrupt"), CapabilityHandler::WorkspaceSession("managed_interrupt")),
            registration_versioned("workspace.session.managed.events", "1.0.0", "读取受管会话事件", "分页读取本机已记录的会话观察事件；游标绑定会话，支持追加后继续读取。", "read_only", crate::session_service::capability_schema("managed_events"), CapabilityHandler::WorkspaceSession("managed_events")),
            registration_versioned("workspace.session.managed.reconcile", "1.0.0", "补读受管会话事件", "被动读取执行器有限历史并补入本地安全事件记录；超出预算或历史异常时明确失败。", "local_write", crate::session_service::capability_schema("managed_reconcile"), CapabilityHandler::WorkspaceSession("managed_reconcile")),
            registration_versioned("workspace.session.managed.request.get", "1.0.0", "读取会话请求状态", "查询本机保存的创建、发送或追加请求状态和接受回执。", "read_only", crate::session_service::capability_schema("managed_request_get"), CapabilityHandler::WorkspaceSession("managed_request_get")),
            registration_versioned("workspace.session.managed.request.reconcile", "1.0.0", "核对会话请求", "核对已记录消息，或完成已确认创建的本地登记；不重新投递不确定的请求。", "local_write", crate::session_service::capability_schema("managed_request_reconcile"), CapabilityHandler::WorkspaceSession("managed_request_reconcile")),
            // 工作区登记表：10 条能力全部由内核实现，并作为内置插件
            // com.himind.workspace-registry 对外暴露。共享项目身份落在 Agent 的 data/，
            // 使多个内核能力读写同一份登记表。
            registration_versioned(
                "workspace.registry.resolve",
                crate::workspace_registry::CAPABILITY_VERSION,
                "解析工作区",
                "把路径解析成项目，并给出祖先、子项目、同级与工程上下文。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string", "minLength": 1, "description": "待解析的绝对路径；由调用方显式传入" }
                    },
                    "required": ["workspace_root"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceRegistryResolve,
            ),
            registration_versioned(
                "workspace.registry.context.get",
                crate::workspace_registry::CAPABILITY_VERSION,
                "生成工作区摘要",
                "生成项目上下文的短索引（≤500 字），供对话快速上手。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "workspace_root": { "type": "string", "minLength": 1 }
                    },
                    "required": ["workspace_root"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceRegistryContextGet,
            ),
            registration_versioned(
                "workspace.registry.project.list",
                crate::workspace_registry::CAPABILITY_VERSION,
                "列出登记项目",
                "读取项目树与全部路径绑定。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::WorkspaceRegistryProjectList,
            ),
            registration_versioned(
                "workspace.registry.project.upsert",
                crate::workspace_registry::CAPABILITY_VERSION,
                "新建或修改项目",
                "新建项目或修改名称、别名、上级与工程上下文。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "已存在项目 ID；留空按 name 匹配或新建" },
                        "name": { "type": "string", "minLength": 1 },
                        "create_only": { "type": "boolean", "description": "仅新建；同名或别名已存在时拒绝" },
                        "expected_revision": { "type": "string", "description": "预期登记版本；不一致时拒绝修改" },
                        "add_paths": { "type": "array", "items": { "type": "object", "properties": { "path": { "type": "string", "minLength": 1 }, "role": { "type": "string", "enum": ["root", "worktree", "mirror", "release", "source", "build"] }, "source": { "type": "string", "enum": ["manual", "import", "manifest", "git", "session", "scan"] }, "confidence": { "type": "string", "enum": ["exact", "inferred"] } }, "required": ["path"], "additionalProperties": false } },
                        "remove_paths": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                        "replace_paths": { "type": "boolean", "description": "以 add_paths 替换目标项目目录，保留未变目录的身份" },
                        "aliases": { "type": "array", "items": { "type": "string" } },
                        "kind": { "type": "string", "enum": ["aggregate", "product", "subproject", "delivery", "library", "docs", "sandbox", "other"] },
                        "status": { "type": "string" },
                        "parent_id": { "type": ["string", "null"], "description": "父项目 ID；显式传 null 表示提升为根" },
                        "color": { "type": "string" },
                        "description": { "type": "string" },
                        "stack": { "type": "array", "items": { "type": "string" } },
                        "commands": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "name": { "type": "string" },
                                    "command": { "type": "string" },
                                    "cwd": { "type": "string" }
                                },
                                "additionalProperties": false
                            }
                        },
                        "docs": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "label": { "type": "string" },
                                    "path": { "type": "string" }
                                },
                                "additionalProperties": false
                            }
                        },
                        "rules": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "label": { "type": "string" },
                                    "path": { "type": "string" }
                                },
                                "additionalProperties": false
                            }
                        },
                        "notes": { "type": "string" },
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceRegistryProjectUpsert,
            ),
            registration_versioned(
                "workspace.registry.project.delete",
                crate::workspace_registry::CAPABILITY_VERSION,
                "删除登记项目",
                "删除项目；仍有子项目或路径绑定时不删，除非 force。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string", "minLength": 1 },
                        "force": { "type": "boolean" }
                    },
                    "required": ["project_id"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceRegistryProjectDelete,
            ),
            registration_versioned(
                "workspace.registry.path.bind",
                crate::workspace_registry::CAPABILITY_VERSION,
                "绑定工作区路径",
                "把路径绑定到项目；解绑时传 unbind=true。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "project_ref": { "type": "string" },
                        "path": { "type": "string", "minLength": 1 },
                        "role": { "type": "string", "enum": ["root", "worktree", "mirror", "release", "source", "build"] },
                        "source": { "type": "string", "enum": ["manual", "import", "manifest", "git", "session", "scan"] },
                        "confidence": { "type": "string", "enum": ["exact", "inferred"] },
                        "unbind": { "type": "boolean" }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceRegistryPathBind,
            ),
            registration_versioned(
                "workspace.registry.candidate.list",
                crate::workspace_registry::CAPABILITY_VERSION,
                "列出路径候选",
                "列出待确认的路径候选。",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "status": { "type": "string", "enum": ["pending", "dismissed", "accepted", "all"] }
                    },
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceRegistryCandidateList,
            ),
            registration_versioned(
                "workspace.registry.candidate.accept",
                crate::workspace_registry::CAPABILITY_VERSION,
                "确认路径候选",
                "把候选落成新项目或绑定到已有项目。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "minLength": 1 },
                        "mode": { "type": "string", "enum": ["create", "bind"] },
                        "project_ref": { "type": "string" },
                        "parent_ref": { "type": "string" }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceRegistryCandidateAccept,
            ),
            registration_versioned(
                "workspace.registry.candidate.dismiss",
                crate::workspace_registry::CAPABILITY_VERSION,
                "忽略路径候选",
                "忽略一条候选；只打标，不删除记录。",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "minLength": 1 }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
                CapabilityHandler::WorkspaceRegistryCandidateDismiss,
            ),
            registration_versioned(
                "workspace.registry.validate",
                crate::workspace_registry::CAPABILITY_VERSION,
                "检查登记表",
                "检查父子环、别名冲突、重复绑定与已失效的路径。",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
                CapabilityHandler::WorkspaceRegistryValidate,
            ),
        ];

        for mut item in builtins {
            item.descriptor.availability = availability_for_handler(&item.handler);
            apply_registry_metadata(&mut item.descriptor, &item.handler);
            insert_registration(&mut registry, item)?;
        }

        for &(operation, name, risk) in crate::asset_pack::operations() {
            let id = format!("asset.pack.{operation}");
            let mut item = registration_versioned(
                &id,
                crate::asset_pack::VERSION,
                name,
                "由 Agent 统一管理版本化素材包；发现、安装和预览不执行包内资源。",
                risk,
                crate::asset_pack::schema(operation),
                CapabilityHandler::AssetPack(operation),
            );
            apply_registry_metadata(&mut item.descriptor, &item.handler);
            insert_registration(&mut registry, item)?;
        }

        let Some(plugin_snapshot) = plugin_snapshot else {
            return Ok(registry);
        };

        for plugin in plugin_snapshot
            .items
            .iter()
            .filter(|item| item.enabled && item.runtime == "process-jsonrpc-stdio")
        {
            let mut conflicts = Vec::new();
            for capability in &plugin.capabilities {
                let availability = plugin_capability_availability(plugin, capability);
                register_plugin_capability(
                    &mut registry,
                    &plugin.id,
                    &plugin.version,
                    &plugin.package_role,
                    availability,
                    capability,
                    &mut conflicts,
                );
            }
            for conflict in conflicts {
                crate::capability::plugin::record_capability_conflict(plugin, &conflict);
            }
        }
        // User-managed MCP servers are discovered lazily and projected into
        // the same gateway as built-in and plugin capabilities. A downstream
        // that fails to start only removes its own tools, unless the user
        // marked it as required, in which case the missing toolset is an error
        // instead of a silent gap.
        match self.downstream_mcp.list_capabilities() {
            Ok(downstream) => {
                // 标记为「必须可用」的下游连不上时，宁可直接失败，也不要让会话
                // 拿着一套残缺的工具继续跑。
                if let Some(failure) = downstream.blocking_failures.into_iter().next() {
                    return Err(failure.into());
                }
                for (descriptor, _) in downstream.capabilities {
                    let capability_id = descriptor.id.clone();
                    if registry.contains_key(&capability_id) {
                        continue;
                    }
                    let mut registration = CapabilityRegistration {
                        descriptor,
                        handler: CapabilityHandler::DownstreamMcp(capability_id),
                    };
                    apply_registry_metadata(&mut registration.descriptor, &registration.handler);
                    insert_registration(&mut registry, registration)?;
                }
            }
            // 读不了个人 MCP 配置不算致命：这类工具本就可选，缺了不影响其它能力。
            Err(_) => {}
        }
        // Remote business systems are optional providers. Independent mode
        // never reads their catalog; Connected mode projects ordinary
        // operations into this same Gateway. Static Agent handlers win on ID
        // collisions so special semantics remain local and stable.
        if let Some(snapshot) = self.business_provider.catalog_snapshot() {
            if snapshot.provider.id != self.business_provider.provider_id()
                || snapshot.protocol != self.business_provider.protocol_id()
                || snapshot.protocol_version != self.business_provider.protocol_version()
            {
                return Err("business integration provider protocol identity mismatch".into());
            }
            let contract_generation = snapshot.generation.clone();
            let contract_source = business_integration_contract_source(&snapshot.provider.id);
            for contract in snapshot.items {
                let id = contract.id.clone();
                if let Some(existing) = registry.get_mut(&id) {
                    // Keep the compiled handler for special semantics, while
                    // accepting Dashboard as the source of truth for its
                    // public contract and authorization metadata.
                    if existing.descriptor.dashboard_provider {
                        existing.descriptor.version = contract.version.clone();
                        existing.descriptor.name = contract.name.clone();
                        existing.descriptor.description = contract.description.clone();
                        existing.descriptor.risk_level = if policy::is_destructive_capability(&id) {
                            "R3".to_string()
                        } else {
                            contract.risk_level.clone()
                        };
                        let preserves_agent_execution = matches!(
                            existing.handler,
                            CapabilityHandler::DashboardExhibitWorkspaceCheckout
                                | CapabilityHandler::SoftwareDistributionPublish
                                | CapabilityHandler::MediaSubmit(_, _)
                                | CapabilityHandler::MediaJobGet
                                | CapabilityHandler::MediaJobCancel
                        );
                        if !preserves_agent_execution {
                            existing.descriptor.execution_mode = contract.execution_mode.clone();
                            existing.descriptor.supports_progress = contract.supports_progress;
                            existing.descriptor.supports_cancel = contract.supports_cancel;
                            existing.descriptor.idempotency = contract.idempotency.clone();
                            existing.descriptor.approval_required = contract.approval_required
                                || policy::is_destructive_capability(&id);
                        }
                        existing.descriptor.required_scope = Some(contract.scope.clone());
                        existing.descriptor.dashboard_route = Some(contract.route.clone());
                        existing.descriptor.input_schema = contract.input_schema.clone();
                        existing.descriptor.contract_source = contract_source.clone();
                        existing.descriptor.contract_generation = Some(contract_generation.clone());
                    }
                    continue;
                }
                // A generic HTTP proxy cannot provide Agent-side progress or
                // cancellation semantics. Long-running Dashboard operations
                // must first receive a dedicated static handler; only
                // ordinary synchronous routes are auto-discovered.
                if contract.execution_mode != "sync" {
                    continue;
                }
                insert_registration(
                    &mut registry,
                    CapabilityRegistration {
                        descriptor: CapabilityDescriptor {
                            id: id.clone(),
                            version: contract.version.clone(),
                            name: contract.name.clone(),
                            description: contract.description.clone(),
                            risk_level: if policy::is_destructive_capability(&id) {
                                "R3".to_string()
                            } else {
                                contract.risk_level.clone()
                            },
                            source: contract_source.clone(),
                            contract_source: contract_source.clone(),
                            contract_generation: Some(contract_generation.clone()),
                            availability: CapabilityAvailability::ControlPlane,
                            execution_mode: contract.execution_mode.clone(),
                            supports_progress: contract.supports_progress,
                            supports_cancel: contract.supports_cancel,
                            idempotency: contract.idempotency.clone(),
                            retry_policy: contract.retry_policy.clone(),
                            concurrency: contract.concurrency.clone(),
                            approval_required: contract.approval_required
                                || policy::is_destructive_capability(&id),
                            dashboard_provider: true,
                            required_scope: Some(contract.scope.clone()),
                            dashboard_route: Some(contract.route.clone()),
                            input_schema: contract.input_schema.clone(),
                        },
                        handler: CapabilityHandler::BusinessIntegrationDynamic(contract),
                    },
                )?;
            }
        }
        Ok(registry)
    }

    fn dashboard_user_id(&self, context: &InvocationContext) -> Result<String, Box<dyn Error>> {
        if let Some(user_id) = context
            .principal
            .strip_prefix("dashboard-user:")
            .filter(|value| !value.trim().is_empty())
        {
            return Ok(user_id.trim().to_string());
        }
        // Local entry points share the Agent's persisted Dashboard OAuth
        // identity. Tauri used to be excluded here, which made the desktop
        // "register AI service" action fail even though the Agent was logged
        // in; the MCP path already relied on this same snapshot.
        if matches!(
            context.source,
            crate::capability::types::InvocationSource::Mcp
                | crate::capability::types::InvocationSource::Tauri
                | crate::capability::types::InvocationSource::Cli
        ) {
            if let Some(snapshot) =
                crate::api::oauth::authorization_snapshot(&self.options.state_path)?
            {
                if !snapshot.user_id.trim().is_empty() {
                    return Ok(snapshot.user_id.trim().to_string());
                }
            }
        }
        Err("AI 客户端配置需要已绑定的 Dashboard 用户身份".into())
    }

    pub(crate) fn invoke(
        &self,
        context: &InvocationContext,
        capability_id: &str,
        input: Value,
    ) -> Result<Value, Box<dyn Error>> {
        self.invoke_internal(context, capability_id, input, None)
    }

    pub(crate) fn invoke_channel_action(
        &self,
        grant: crate::channels::stream::supervisor::ChannelActionGrant,
        request_id: &str,
        input: Value,
    ) -> Result<Value, Box<dyn Error>> {
        let parent = grant.authorization.contract.parent_capability.clone();
        crate::channels::stream::supervisor::verify_channel_action_grant(&grant, &parent, &input)?;
        let mut context = InvocationContext::new(
            crate::capability::types::InvocationSource::ChannelAction,
            format!("channel:{}", grant.authorization.contract.subscription_id),
        );
        context.request_id = request_id.to_owned();
        context.channel_action_grant = Some(grant);
        context.record_agent_core_run = false;
        self.invoke(&context, &parent, input)
    }

    pub(crate) fn invoke_with_execution_context(
        &self,
        context: &InvocationContext,
        capability_id: &str,
        input: Value,
        execution: &mut CapabilityExecutionContext<'_>,
    ) -> Result<Value, Box<dyn Error>> {
        self.invoke_internal(context, capability_id, input, Some(execution))
    }

    fn invoke_personal_channel_chat(
        &self,
        ledger: &crate::store::local_runs::LocalRunLedger,
        context: &InvocationContext,
        capability_id: &str,
        chat: &crate::channels::chat_dispatch::AuthorizedChannelChat,
    ) -> Result<Value, Box<dyn Error>> {
        use crate::agent_core_contracts::{InteractionSource, LocalRunStatus};
        let recorder = crate::agent_core_service::AgentCoreRunRecorder::with_ledger(ledger.clone());
        let run_id = format!("run_{}", context.request_id);
        let run = if let Some(run) = ledger.get_run(&run_id)? {
            let interaction = ledger
                .get_interaction(&run.interaction_id)?
                .ok_or("CHANNEL_AUDIT_CONTEXT_MISSING")?;
            if run.source != InteractionSource::Channel
                || interaction.channel_origin()?.as_ref() != context.channel_origin.as_ref()
                || interaction.principal.local_principal_id != context.principal
                || !run
                    .steps
                    .first()
                    .is_some_and(|step| step.capability_id == capability_id)
            {
                return Err("CHANNEL_AUDIT_CONTEXT_MISMATCH".into());
            }
            run
        } else {
            let agent_id = crate::api::client::load_agent_state(&self.options.state_path)
                .map(|state| state.agent_id)
                .unwrap_or_else(|_| "local-agent".into());
            recorder.begin(&agent_id, context, capability_id)?
        };
        if run.status != LocalRunStatus::Running {
            if run.status == LocalRunStatus::Succeeded {
                let receipt = ledger
                    .session_request(&context.request_id)?
                    .filter(|receipt| receipt.operation == "send" && receipt.state == "accepted")
                    .ok_or("CHANNEL_SEND_RECEIPT_UNAVAILABLE")?;
                return Ok(receipt.payload);
            }
            return Err("CHANNEL_SEND_ALREADY_TERMINAL".into());
        }
        let result = crate::session_service::personal_chat::send(
            ledger,
            &chat.profile,
            &context.request_id,
            &chat.content,
        );
        match result {
            Ok(value) => {
                recorder
                    .complete(run, &value)
                    .map_err(|_| "CHANNEL_AUDIT_COMPLETION_FAILED")?;
                Ok(value)
            }
            Err(error)
                if matches!(
                    error.as_str(),
                    "PERSONAL_CHAT_RETRY_BUSY" | "DEEPSEEK_HARNESS_REQUEST_BUSY"
                ) =>
            {
                Err("PERSONAL_CHAT_RETRY_BUSY".into())
            }
            Err(_) => {
                recorder
                    .fail(run, "CHANNEL_CHAT_SEND_FAILED")
                    .map_err(|_| "CHANNEL_AUDIT_COMPLETION_FAILED")?;
                Err("CHANNEL_CHAT_SEND_FAILED".into())
            }
        }
    }

    fn invoke_internal(
        &self,
        context: &InvocationContext,
        capability_id: &str,
        mut input: Value,
        mut execution: Option<&mut CapabilityExecutionContext<'_>>,
    ) -> Result<Value, Box<dyn Error>> {
        let mut trace = if context.source == crate::capability::types::InvocationSource::Tauri
            && context.principal.starts_with("plugin-view:")
        {
            Trace::new("plugin.gateway.dispatch", "", "")
        } else {
            Trace::disabled()
        };
        let _plugin_scope = crate::capability::plugin::scheduler::InvocationScope::enter(
            &context.request_id,
            if context.source == crate::capability::types::InvocationSource::Tauri {
                crate::capability::plugin::scheduler::Priority::Interactive
            } else {
                crate::capability::plugin::scheduler::Priority::Background
            },
            context.plugin_control.clone(),
        );
        if capability_id
            .trim()
            .starts_with("workspace.session.managed.")
            && input["request_id"]
                .as_str()
                .is_some_and(|id| id.starts_with(crate::app::plugin_conversation::REQUEST_PREFIX))
            && !context.plugin_conversation
        {
            return Err("SESSION_REQUEST_NAMESPACE_RESERVED".into());
        }
        // Channel-origin calls are host-created, single-purpose chat dispatches.
        // Do this before registry/policy lookup so they cannot reach plugin,
        // workflow, arbitrary capabilities or another managed session.
        if capability_id.trim() == crate::channels::stream::supervisor::PILOT_SEND_CAPABILITY
            && context.source != crate::capability::types::InvocationSource::ChannelAction
        {
            return Err("CHANNEL_ACTION_GRANT_REQUIRED".into());
        }
        if context.source == crate::capability::types::InvocationSource::ChannelAction {
            let grant = context
                .channel_action_grant
                .as_ref()
                .ok_or("CHANNEL_ACTION_GRANT_REQUIRED")?;
            crate::channels::stream::supervisor::verify_channel_action_grant(
                grant,
                capability_id.trim(),
                &input,
            )?;
        } else if context.source == crate::capability::types::InvocationSource::Channel {
            let origin = context
                .channel_origin
                .as_ref()
                .ok_or("CHANNEL_ORIGIN_REQUIRED")?;
            origin.validate().map_err(std::io::Error::other)?;
            if origin.request_id != context.request_id
                || context.transport != crate::capability::types::InvocationTransport::Internal
                || capability_id.trim() != "workspace.session.managed.send"
            {
                return Err("CHANNEL_CAPABILITY_NOT_ALLOWED".into());
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs()
                .try_into()?;
            let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
            let chat = crate::channels::chat_dispatch::authorize(&ledger, context, &input, now)?;
            return self.invoke_personal_channel_chat(
                &ledger,
                context,
                capability_id.trim(),
                &chat,
            );
        } else if context.channel_origin.is_some() {
            return Err("CHANNEL_ORIGIN_SOURCE_MISMATCH".into());
        }
        // 工作台媒体能力已从 `media.*` 迁移到 `workbench.media.*`；旧 ID 只在调用
        // 侧解析，不再进入能力目录，避免把废弃命名继续当成公开契约。
        let original_capability_id = capability_id.trim();
        let local_audio_capability = original_capability_id.strip_prefix("media.");
        let local_audio_configured = matches!(
            local_audio_capability,
            Some("audio.speech") | Some("audio.transcribe")
        ) && self
            .registry()?
            .registrations
            .contains_key(original_capability_id)
            && local_audio_capability.is_some_and(|capability| {
                crate::store::ai_services::media_capability_configured(capability).unwrap_or(false)
            });
        let capability_id: &str = if local_audio_configured {
            original_capability_id
        } else {
            match capability_id_aliases(original_capability_id) {
                Some(target) => target,
                None => original_capability_id,
            }
        };
        // Re-enter through the concrete contract so generic plugin.invoke cannot
        // bypass binding, risk classification, approval or execution freezing.
        if capability_id == "plugin.invoke" {
            if !context.capability_chain.is_empty() {
                return Err("Broker 需要直接调用已声明的能力".into());
            }
            let id = input
                .get("capability_id")
                .and_then(Value::as_str)
                .ok_or("capability_id required")?;
            if id == "plugin.invoke" {
                return Err("recursive plugin invocation".into());
            }
            return self.invoke_internal(
                context,
                id,
                input.get("input").cloned().unwrap_or_else(|| json!({})),
                execution,
            );
        }
        let prepared_binding =
            crate::app::extension_binding::prepare(context, capability_id, &mut input)?;
        trace.mark("binding");
        if is_svn_admin_capability(capability_id) {
            return Err("集中 SVN 管理能力仅由 Edge Worker 执行".into());
        }
        if capability_id == "svn.exhibit.repository.initialize-template"
            && !is_edge_prepared_template_invocation(context, &input)
        {
            return Err(
                "展项模板写入必须由 Dashboard 创建的 Edge 前置任务释放后执行；请通过展项仓库初始化任务发起".into(),
            );
        }
        let catalog = self.registry()?;
        let registration = catalog
            .registrations
            .get(capability_id)
            .cloned()
            .ok_or_else(|| format!("capability not found: {capability_id}"))?;
        if let Some(owner) = conversation_preview_owner(&catalog.plugins, &registration) {
            if context.source != crate::capability::types::InvocationSource::Tauri
                || context.principal.strip_prefix("conversation-preview:") != Some(owner)
            {
                return Err("CONVERSATION_PREVIEW_HOST_REQUIRED".into());
            }
        }
        if let Some(expected) = &context.expected_capability_revision {
            if crate::session_service::conversation_capabilities::revision(
                &registration.descriptor,
            )? != *expected
            {
                return Err("SESSION_CAPABILITY_CHANGED".into());
            }
        }
        let plugin_snapshot = catalog.plugins.clone();
        trace.mark("registration");
        crate::capability::plugin::scheduler::check_cancelled()?;
        if is_business_integration_handler(&registration.handler)
            && self
                .business_provider
                .catalog_snapshot()
                .is_some_and(|snapshot| !snapshot.items.iter().any(|item| item.id == capability_id))
        {
            return Err(
                format!("capability not available in Dashboard catalog: {capability_id}").into(),
            );
        }
        if matches!(
            registration.descriptor.availability,
            CapabilityAvailability::ControlPlane
        ) && !control_plane_provider::available(&self.options)
        {
            return Err(control_plane_provider::unavailable_error(&self.options).into());
        }
        validate_capability_input_schema(&registration.descriptor.input_schema, &input)?;
        if matches!(
            capability_id,
            "approval.scope.request"
                | "approval.scope.status"
                | "approval.scope.revoke"
                | "extension.workspace.build"
                | "extension.plugin.candidate.save"
                | "extension.plugin.candidate.test"
                | "extension.plugin.candidate.confirm"
                | "extension.plugin.candidate.activate"
                | "extension.workflow.candidate.save"
                | "extension.workflow.candidate.test"
                | "extension.workflow.candidate.confirm"
                | "extension.workflow.candidate.activate"
                | "extension.skill.candidate.save"
                | "extension.skill.candidate.test"
                | "extension.skill.candidate.confirm"
                | "extension.skill.candidate.activate"
                | "extension.test"
                | "extension.activation.list"
                | "extension.activation.rollback"
        ) {
            require_extension_authoring_host(context)?;
        }
        let delegated_write = authorize_broker_invocation(
            context,
            &catalog,
            original_capability_id,
            capability_id,
            &input,
        )?;
        let parent_broker_write =
            self.review_broker_write(context, &catalog, &registration, &input)?;
        drop(catalog);
        if capability_id == "mission.plan.confirm" {
            policy::mission_plan_confirmation_target(&input)?;
        }
        if capability_id == "mission.plan-change.apply" {
            policy::mission_plan_change_apply_target(&input)?;
        }
        // Keep the exact successfully validated display. Never regenerate it
        // through target_description's infallible fallback during approval.
        let follow_up_review_target = if capability_id == "mission.follow-up.add" {
            Some(policy::mission_follow_up_add_target(&input)?)
        } else if capability_id == "mission.task.cancel-pending" {
            Some(policy::mission_pending_repair_cancellation_target(&input)?)
        } else if capability_id == "mission.attempt.abandon" {
            Some(policy::mission_attempt_abandon_target(&input)?)
        } else if capability_id == "mission.attempt.takeover" {
            Some(policy::mission_attempt_takeover_target(&input)?)
        } else if capability_id == "mission.attempt.history" {
            Some(policy::mission_attempt_history_target(&input)?)
        } else {
            None
        };
        if capability_id == "mission.budget.extend" {
            policy::mission_budget_extension_target(&input)?;
        }
        // The pid/display-number rule belongs to Dashboard business
        // capabilities only. A local plugin is allowed to define its own
        // `exhibit_id` argument with unrelated semantics.
        validate_exhibit_route_id_input(&registration.descriptor, &input)?;
        // Scope coverage is exact and local. It cannot substitute for a
        // remote business system's actor/record/version authorization.
        let scope_guard = if registration.descriptor.source == "builtin"
            || registration.descriptor.source.starts_with("builtin:")
        {
            self.approval_manager.begin_operation_scope(
                &context.trusted_workspace_ref,
                capability_id,
                &input,
            )?
        } else {
            None
        };
        let was_full_access = self.approval_manager.is_full_access();
        let risk_level =
            policy::effective_risk_level(capability_id, &registration.descriptor.risk_level);
        let target = follow_up_review_target
            .clone()
            .unwrap_or_else(|| policy::target_description(capability_id, &input));
        let standard_workspace_approved = if !is_business_integration_handler(&registration.handler)
            && scope_guard.is_none()
            && registration.descriptor.availability == CapabilityAvailability::Local
        {
            self.approval_manager.approve_standard_workspace_operation(
                &context.trusted_workspace_ref,
                capability_id,
                risk_level,
                &input,
                &format!("可信工作区操作：{}", registration.descriptor.name),
                &format!(
                    "能力：{capability_id}\n工作区：{}\n目标：{target}\n策略：标准模式可信工作区",
                    context.trusted_workspace_ref
                ),
            )?
        } else {
            false
        };
        let externally_reviewed = delegated_write
            || parent_broker_write.is_some()
            || scope_guard.is_some()
            || standard_workspace_approved;
        let mut approval_proof = if externally_reviewed {
            None
        } else {
            if was_full_access
                && context.source == crate::capability::types::InvocationSource::DashboardWorker
            {
                let approved = self
                    .approval_manager
                    .request_capability_approval_for_invocation(
                        &context.request_id,
                        capability_id,
                        risk_level,
                        format!("后台任务本机策略：{}", registration.descriptor.name),
                        format!("能力：{capability_id}\n目标：{target}"),
                    )?;
                if !approved {
                    return Err("后台任务本机操作未获批准".into());
                }
                None
            } else {
                self.enforce_high_risk_approval(context, &registration.descriptor, &input)?
            }
        };
        if (registration.descriptor.approval_required
            || policy::risk_rank(policy::effective_risk_level(
                capability_id,
                &registration.descriptor.risk_level,
            )) >= policy::risk_rank("R3"))
            && policy::destructive_request_type(capability_id).is_none()
            // Native takeover already completed its exact explicit gate above.
            && !(capability_id == "mission.attempt.takeover"
                && input["schema_version"] == "mission.attempt.takeover.v2")
            && approval_proof.is_none()
            && !externally_reviewed
            && matches!(
                context.source,
                crate::capability::types::InvocationSource::Mcp
                    | crate::capability::types::InvocationSource::LocalHttp
                    | crate::capability::types::InvocationSource::Tauri
                    | crate::capability::types::InvocationSource::Cli
            )
        {
            let approved = self
                .approval_manager
                .request_capability_approval_with_cancel_for_invocation(
                    &context.request_id,
                    capability_id,
                    risk_level,
                    format!("受控操作审批：{}", registration.descriptor.name),
                    format!(
                        "能力：{}\n风险等级：{}\n目标：{}\n来源：{}\n\n拒绝、超时或 Agent 中断都会阻止实际执行。",
                        capability_id,
                        risk_level,
                        target,
                        context.source.as_str()
                    ),
                    || {
                        if let Some(execution) = execution.as_deref_mut() {
                            if execution.check_cancelled().is_err() {
                                if let Some(control) = crate::capability::plugin::scheduler::current_control() { control.cancel(); }
                                return Ok(true);
                            }
                        }
                        Ok(crate::capability::plugin::scheduler::check_cancelled().is_err())
                    },
                )
                .map_err(|error| format!("审批请求失败：{error}"))?
                .ok_or("capability approval canceled")?;
            // The Agent is the only interactive decision surface for an
            // agent_local request. Create the Dashboard fact only after the
            // local decision so Dashboard never exposes a second pending
            // approval while the Agent is waiting for the user.
            let remote_approval_id = if approved
                && should_sync_remote_approval(self.options.mode(), &registration.descriptor)
                && !policy::is_local_ai_configuration_capability(capability_id)
            {
                let agent_id =
                    crate::api::client::load_agent_state(&self.options.state_path)?.agent_id;
                let args_digest = policy::args_digest(&input)?;
                let generation = policy::approval_generation(
                    registration.descriptor.contract_generation.as_deref(),
                );
                let approval_id = crate::approval::remote::create_approval(
                    &self.options,
                    &agent_id,
                    &context.request_id,
                    capability_id,
                    &registration.descriptor.version,
                    &registration.descriptor.source,
                    risk_level,
                    &input,
                    &format!("{}：{}", registration.descriptor.name, target),
                    &args_digest,
                    generation,
                    120,
                )?;
                Some(approval_id)
            } else {
                None
            };
            if let Some(approval_id) = remote_approval_id.as_deref() {
                match crate::approval::remote::decide_approval(
                    &self.options,
                    approval_id,
                    approved,
                    &context.request_id,
                )? {
                    crate::approval::remote::DecisionSync::Synced => {}
                    crate::approval::remote::DecisionSync::Queued => {
                        self.approval_manager.add_log(
                            "warn",
                            &format!(
                                "审批结果已写入本地 outbox，等待 Dashboard 重放: {approval_id}"
                            ),
                        );
                    }
                }
            }
            if !approved {
                return Err(format!("受控能力 {capability_id} 未获批准，未执行实际副作用").into());
            }
            approval_proof = remote_approval_id.map(ApprovalProof::Approval);
        }
        // The extension publisher checks GitHub and Workbench authorities for
        // their own selected targets. A GitHub-only release has no platform login prerequisite.
        if let Some(scope) = required_platform_scope(capability_id)
            .filter(|_| capability_id != "extension.distribution.publish")
        {
            crate::api::oauth::platform_access_token(&self.options, scope)?;
        }
        let _invocation_metadata = (
            context.source.as_str(),
            context.principal.as_str(),
            context.session_id_hash.as_str(),
            context.request_id.as_str(),
        );
        trace.mark("policy");
        let audit_risk_level =
            policy::effective_risk_level(capability_id, &registration.descriptor.risk_level);
        let agent_core_recording = if context.source
            == crate::capability::types::InvocationSource::Channel
        {
            if !context.record_agent_core_run
                || !should_record_agent_core_run(capability_id, audit_risk_level, context.source)
            {
                return Err("CHANNEL_AUDIT_REQUIRED".into());
            }
            let recorder = crate::agent_core_service::AgentCoreRunRecorder::open_default()?;
            let agent_id = crate::api::client::load_agent_state(&self.options.state_path)
                .map(|state| state.agent_id)
                .unwrap_or_else(|_| "local-agent".to_string());
            let run = recorder.begin(&agent_id, context, capability_id)?;
            Some((recorder, run, None))
        } else if context.record_agent_core_run
            && should_record_agent_core_run(capability_id, audit_risk_level, context.source)
        {
            match crate::agent_core_service::AgentCoreRunRecorder::open_default() {
                Ok(recorder) => {
                    let agent_id = crate::api::client::load_agent_state(&self.options.state_path)
                        .map(|state| state.agent_id)
                        .unwrap_or_else(|_| "local-agent".to_string());
                    match recorder.begin_leased_capability(&agent_id, context, capability_id) {
                        Ok((run, lease)) => Some((recorder, run, Some(lease))),
                        Err(error) => {
                            eprintln!("local run begin failed for {capability_id}: {error}");
                            None
                        }
                    }
                }
                Err(error) => {
                    eprintln!("local run ledger unavailable for {capability_id}: {error}");
                    None
                }
            }
        } else {
            None
        };
        trace.mark("audit_begin");
        self.approval_manager
            .ensure_full_access_decision_current(&context.request_id)?;
        if was_full_access && !self.approval_manager.is_full_access() {
            return Err(
                "APPROVAL_POLICY_CHANGED: 完全放行已撤销或到期，未执行的操作需按标准重新判断"
                    .into(),
            );
        }
        // Keep handler errors and early returns inside the recorded invocation.
        let result = (|| match registration.handler {
            CapabilityHandler::LocalApprovalScopeRequest => {
                if !matches!(
                    context.source,
                    crate::capability::types::InvocationSource::Mcp
                        | crate::capability::types::InvocationSource::Cli
                        | crate::capability::types::InvocationSource::Tauri
                ) || context.plugin_conversation
                    || context.principal.starts_with("plugin:")
                {
                    return Err("APPROVAL_SCOPE_HOST_REQUIRED".into());
                }
                let contract: crate::approval::manager::ScopeContract =
                    serde_json::from_value(input)?;
                let trusted = std::path::Path::new(&context.trusted_workspace_ref)
                    .canonicalize()
                    .map_err(|_| "APPROVAL_SCOPE_TRUSTED_WORKSPACE_REQUIRED")?;
                if contract.workspace_root.canonicalize()? != trusted {
                    return Err("APPROVAL_SCOPE_WORKSPACE_MISMATCH".into());
                }
                self.approval_manager
                    .request_scope(contract)
                    .map_err(Into::into)
            }
            CapabilityHandler::LocalApprovalScopeStatus => {
                if !matches!(
                    context.source,
                    crate::capability::types::InvocationSource::Mcp
                        | crate::capability::types::InvocationSource::Cli
                        | crate::capability::types::InvocationSource::Tauri
                ) || context.plugin_conversation
                    || context.principal.starts_with("plugin:")
                {
                    return Err("APPROVAL_SCOPE_HOST_REQUIRED".into());
                }
                let id = input["id"].as_str().ok_or("id required")?;
                self.approval_manager.scope_status(id).map_err(Into::into)
            }
            CapabilityHandler::LocalApprovalScopeRevoke => {
                if !matches!(
                    context.source,
                    crate::capability::types::InvocationSource::Mcp
                        | crate::capability::types::InvocationSource::Cli
                        | crate::capability::types::InvocationSource::Tauri
                ) || context.plugin_conversation
                    || context.principal.starts_with("plugin:")
                {
                    return Err("APPROVAL_SCOPE_HOST_REQUIRED".into());
                }
                let id = input["id"].as_str().ok_or("id required")?;
                self.approval_manager.revoke_scope(id)?;
                self.approval_manager.scope_status(id).map_err(Into::into)
            }
            CapabilityHandler::SystemHealth => Ok(self.health(context)),
            CapabilityHandler::EngineeringProjectResolve => {
                let workspace = input
                    .get("workspace_root")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("engineering.project.resolve requires workspace_root")?;
                let target = input
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let environment = input
                    .get("environment")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let (project, workspace_root) = crate::engineering_project::load_from_workspace(
                    std::path::Path::new(workspace),
                )?;
                project.resolved_snapshot(&workspace_root, target, environment)
            }
            CapabilityHandler::EngineeringCheckpointCreate => {
                crate::development_checkpoint::create(&input)
            }
            CapabilityHandler::EngineeringWorkspaceLeaseAcquire => {
                crate::workspace_lease::acquire(&input)
            }
            CapabilityHandler::EngineeringWorkspaceLeaseRelease => {
                crate::workspace_lease::release(&input)
            }
            CapabilityHandler::EngineeringWorkspaceLeaseList => {
                crate::workspace_lease::list(&input)
            }
            CapabilityHandler::EngineeringHandoffCreate => crate::workflow_handoff::create(&input),
            CapabilityHandler::MissionHandoffCreate => {
                let request: crate::mission::MissionHandoffInput = serde_json::from_value(input)?;
                let mission =
                    crate::mission::MissionStore::open_default()?.create_handoff(&request)?;
                let mut value = serde_json::to_value(&mission)?;
                value["assignment_deep_link"] =
                    json!(crate::mission::assignment_deep_link(&mission.mission_id));
                Ok(value)
            }
            CapabilityHandler::MissionIntentCreate => {
                let request: crate::mission::entry::MissionIntentInput =
                    serde_json::from_value(input)?;
                let mission = crate::mission::entry::create(&request)?;
                let mut value = serde_json::to_value(&mission)?;
                value["assignment_deep_link"] =
                    json!(crate::mission::assignment_deep_link(&mission.mission_id));
                Ok(value)
            }
            CapabilityHandler::MissionResultResolve => {
                crate::scheduler::result_refs::resolve(&input)
            }
            CapabilityHandler::MissionGet => {
                let mission_id = input
                    .get("mission_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("mission.get requires mission_id")?;
                let mission = crate::mission::MissionStore::open_default()?.get(mission_id)?;
                let mut value = serde_json::to_value(&mission)?;
                value["assignment_deep_link"] =
                    json!(crate::mission::assignment_deep_link(&mission.mission_id));
                Ok(value)
            }
            CapabilityHandler::RuntimeWorkspaceCheck => crate::app::runtime_workspace::check(
                input
                    .get("workspace")
                    .and_then(Value::as_str)
                    .ok_or("workspace is required")?,
            ),
            CapabilityHandler::MissionPermissionSet => Ok(serde_json::to_value(
                crate::mission::MissionStore::open_default()?.set_permission_mode(
                    input["mission_id"]
                        .as_str()
                        .ok_or("mission_id is required")?,
                    input["expected_plan_sha256"]
                        .as_str()
                        .ok_or("expected_plan_sha256 is required")?,
                    input["permission_mode"]
                        .as_str()
                        .ok_or("permission_mode is required")?,
                )?,
            )?),
            CapabilityHandler::RuntimeWorkspaceResolve => {
                crate::app::runtime_workspace::resolve(&serde_json::from_value(input)?)
            }
            CapabilityHandler::MissionEventsList => {
                let mission_id = input
                    .get("mission_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("mission.events.list requires mission_id")?;
                let after_sequence = input
                    .get("after_sequence")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                Ok(serde_json::to_value(
                    crate::mission::MissionStore::open_default()?
                        .snapshot(mission_id, after_sequence)?,
                )?)
            }
            CapabilityHandler::MissionExecutorEvents => {
                crate::mission::executor_events::read(&input)
            }
            CapabilityHandler::MissionWorkspacePrepare => {
                let request = mission_workspace_prepare_request(&input)?;
                Ok(serde_json::to_value(
                    crate::app::mission_commands::prepare_mission_workspace_sync(
                        &request.mission_id,
                        request.expected_plan_revision,
                        &request.request_id,
                    )
                    .map_err(std::io::Error::other)?,
                )?)
            }
            CapabilityHandler::MissionAssignmentOptions => {
                let mission_id = input
                    .get("mission_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("mission.assignment.options requires mission_id")?;
                Ok(serde_json::to_value(
                    crate::app::mission_commands::mission_assignment_options_sync(mission_id)?,
                )?)
            }
            CapabilityHandler::MissionAssignmentApply => {
                let mission_id = input
                    .get("mission_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("mission.assignment.apply requires mission_id")?;
                let request: crate::mission::MissionAssignmentInput = serde_json::from_value(
                    input
                        .get("input")
                        .cloned()
                        .ok_or("mission.assignment.apply requires input")?,
                )?;
                Ok(serde_json::to_value(
                    crate::mission::MissionStore::open_default()?
                        .assign_roles(mission_id, &request)?,
                )?)
            }
            CapabilityHandler::MissionPlanGenerate => {
                let mission_id = input["mission_id"]
                    .as_str()
                    .ok_or("mission_id is required")?;
                let revision = input["expected_plan_revision"]
                    .as_u64()
                    .ok_or("expected_plan_revision is required")?;
                let request_id =
                    mission_plan_generation_request_id(&input).map_err(std::io::Error::other)?;
                Ok(serde_json::to_value(
                    crate::app::mission_commands::generate_mission_plan_sync_with_request_id(
                        &self.options,
                        mission_id,
                        Some(revision),
                        request_id,
                    )
                    .map_err(std::io::Error::other)?,
                )?)
            }
            CapabilityHandler::MissionPlanPropose => {
                let request = mission_manual_plan_request(&input)?;
                Ok(serde_json::to_value(
                    crate::app::mission_commands::propose_mission_plan_sync(
                        &request.mission_id,
                        request.expected_plan_revision,
                        &request.request_id,
                        &request.proposal,
                        &request.reason,
                        request.source_reference.as_deref(),
                    )
                    .map_err(std::io::Error::other)?,
                )?)
            }
            CapabilityHandler::MissionPlanConfirm => {
                let mission_id = input
                    .get("mission_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("mission.plan.confirm requires mission_id")?;
                let plan_sha256 = input
                    .get("plan_sha256")
                    .and_then(Value::as_str)
                    .ok_or("mission.plan.confirm requires plan_sha256")?;
                let string_array = |field: &str| -> Result<Vec<String>, std::io::Error> {
                    input
                        .get(field)
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            std::io::Error::other(format!("mission.plan.confirm requires {field}"))
                        })?
                        .iter()
                        .map(|value| {
                            value.as_str().map(str::to_string).ok_or_else(|| {
                                std::io::Error::other(format!(
                                    "mission.plan.confirm {field} must contain strings"
                                ))
                            })
                        })
                        .collect()
                };
                let selected_task_ids = string_array("selected_task_ids")?;
                let approved_paths = string_array("approved_paths")?;
                let approved_absolute_read_paths = string_array("approved_absolute_read_paths")?;
                let approved_absolute_write_paths = string_array("approved_absolute_write_paths")?;
                let confirmed_by = input
                    .get("confirmed_by")
                    .and_then(Value::as_str)
                    .ok_or("mission.plan.confirm requires confirmed_by")?;
                Ok(serde_json::to_value(
                    crate::mission::MissionStore::open_default()?.confirm_plan(
                        mission_id,
                        plan_sha256,
                        &selected_task_ids,
                        &approved_paths,
                        &approved_absolute_read_paths,
                        &approved_absolute_write_paths,
                        confirmed_by,
                    )?,
                )?)
            }
            CapabilityHandler::MissionFollowUpAdd => {
                // Recheck an external review receipt after approval; a tampered
                // file never substitutes for the in-memory approved arguments.
                policy::mission_follow_up_add_target(&input)?;
                let request: crate::mission::follow_up::MissionFollowUpAdd =
                    serde_json::from_value(input)?;
                // Approval above uses the same exact payload; the store checks
                // the confirmed hash and idempotency under its write lock.
                Ok(serde_json::to_value(
                    crate::mission::MissionStore::open_default()?
                        .add_follow_up_tasks_for_mcp(&request)?,
                )?)
            }
            CapabilityHandler::MissionPendingRepairCancel => {
                crate::mission::MissionStore::validate_pending_repair_cancellation(&input)?;
                Ok(serde_json::to_value(
                    crate::mission::MissionStore::open_default()?
                        .cancel_pending_repair_for_mcp(&input)?,
                )?)
            }
            CapabilityHandler::MissionAttemptAbandon => {
                let request: crate::mission::MissionAttemptAbandon = serde_json::from_value(input)?;
                crate::mission::MissionStore::open_default()?
                    .abandon_native_attempt(&request, context)
            }
            CapabilityHandler::MissionAttemptTakeover => {
                let request: crate::mission::MissionAttemptTakeoverInput =
                    serde_json::from_value(input)?;
                let store = crate::mission::MissionStore::new(
                    crate::store::paths::agent_home().join("mission-runs.sqlite3"),
                );
                request.record(&store, context)
            }
            CapabilityHandler::MissionAttemptHistory => {
                #[cfg(not(windows))]
                {
                    return Err(
                        "retained native attempt history is supported only on Windows".into(),
                    );
                }
                #[cfg(windows)]
                {
                    let request: crate::mission::MissionAttemptHistoryRequest =
                        serde_json::from_value(input)?;
                    request.validate()?;
                    let store = crate::mission::MissionStore::existing_for_attempt_history();
                    let retained = store.prepare_attempt_history(&request)?;
                    let observation =
                        crate::runtime::codex_candidate::observe_retained_mission_history(
                            &retained,
                            &|| Ok(false),
                        )?;
                    // Native read-only processes can outlive a changing control
                    // snapshot. Return no result if the exact admission changed.
                    store.verify_attempt_history_unchanged(&request, &retained)?;
                    Ok(json!({
                        "schema_version":"mission.attempt.history.result.v1",
                        "mission_id":request.mission_id,
                        "plan_revision":request.expected_plan_revision,
                        "plan_sha256":request.expected_plan_sha256,
                        "task_id":request.task_id,
                        "run_id":request.run_id,
                        "step_id":request.step_id,
                        "attempt":request.attempt,
                        "proposal_binding_sha256":request.expected_proposal_binding_sha256,
                        "basis_sha256":retained.basis_sha256(),
                        "observation":observation,
                        "automatic_retry_allowed":false,
                        "native_stop_proven":false
                    }))
                }
            }
            CapabilityHandler::MissionVerificationRetry => {
                let mission_id = input["mission_id"].as_str().ok_or("mission_id missing")?;
                let task_id = input["task_id"].as_str().ok_or("task_id missing")?;
                let request = serde_json::from_value(input["input"].clone())?;
                Ok(serde_json::to_value(
                    crate::app::mission_dispatch::retry_verification(
                        mission_id, task_id, &request,
                    )?,
                )?)
            }
            CapabilityHandler::MissionFeedbackSubmit => {
                crate::app::mission_commands::submit_mission_feedback_for_mcp(&input)
            }
            CapabilityHandler::MissionMessageWithdraw => {
                let mission_id = input["mission_id"].as_str().ok_or("mission_id missing")?;
                let request_id = input["request_id"].as_str().ok_or("request_id missing")?;
                Ok(
                    json!({"event_sequence":crate::app::mission_commands::withdraw_mission_instruction(mission_id,request_id)?}),
                )
            }
            CapabilityHandler::MissionMessageSubmit => {
                let mission_id = input
                    .get("mission_id")
                    .and_then(Value::as_str)
                    .ok_or("mission.communication.submit requires mission_id")?;
                crate::app::mission_commands::submit_mission_message(
                    &self.options,
                    mission_id,
                    &input["input"],
                )
            }
            CapabilityHandler::MissionPlanChangeApply => {
                let mission_id = input
                    .get("mission_id")
                    .and_then(Value::as_str)
                    .ok_or("mission.plan-change.apply requires mission_id")?;
                let request_id = input
                    .get("request_id")
                    .and_then(Value::as_str)
                    .ok_or("mission.plan-change.apply requires request_id")?;
                let revision = input
                    .get("expected_plan_revision")
                    .and_then(Value::as_u64)
                    .ok_or("mission.plan-change.apply requires expected_plan_revision")?;
                let hash = input
                    .get("expected_plan_sha256")
                    .and_then(Value::as_str)
                    .ok_or("mission.plan-change.apply requires expected_plan_sha256")?;
                let strings = |field: &str| -> Result<Vec<String>, std::io::Error> {
                    input
                        .get(field)
                        .and_then(Value::as_array)
                        .ok_or_else(|| std::io::Error::other(format!("{field} must be an array")))?
                        .iter()
                        .map(|value| {
                            value.as_str().map(str::to_string).ok_or_else(|| {
                                std::io::Error::other(format!("{field} must contain strings"))
                            })
                        })
                        .collect()
                };
                let read_paths = strings("read_paths")?;
                let write_paths = strings("write_paths")?;
                Ok(serde_json::to_value(
                    crate::app::mission_commands::apply_mission_plan_change(
                        mission_id,
                        request_id,
                        revision,
                        hash,
                        &read_paths,
                        &write_paths,
                        "mcp-user-approval",
                    )?,
                )?)
            }
            CapabilityHandler::MissionBudgetExtend => {
                let mission_id = input
                    .get("mission_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("mission.budget.extend requires mission_id")?;
                let request: crate::mission::MissionBudgetIncrease = serde_json::from_value(
                    input
                        .get("input")
                        .cloned()
                        .ok_or("mission.budget.extend requires input")?,
                )?;
                Ok(serde_json::to_value(
                    crate::mission::MissionStore::open_default()?.increase_budget(
                        mission_id,
                        &request,
                        "MCP client",
                    )?,
                )?)
            }
            CapabilityHandler::MissionControl => {
                let mission_id = input
                    .get("mission_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("mission.control requires mission_id")?;
                let action = input
                    .get("action")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("mission.control requires action")?;
                Ok(serde_json::to_value(
                    crate::app::mission_dispatch::control_mission(mission_id, action)?,
                )?)
            }
            CapabilityHandler::MissionWorkflowExport => {
                crate::app::mission_commands::export_mission_workflow_for_mcp(self, &input)
            }
            CapabilityHandler::MissionWorkflowSave => {
                crate::app::mission_commands::save_mission_workflow_for_mcp(self, &input)
            }
            CapabilityHandler::WorkflowCatalogList => {
                let store = crate::workflow::WorkflowStore::open_default_read_only()?;
                let (installed, issues) = store.list_with_issues()?;
                let items = installed
                    .into_iter()
                    .map(|item| {
                        json!({
                            "id": item.package.id,
                            "name": item.package.name,
                            "version": item.package.version,
                            "package_digest": item.package_digest,
                            "description": item.package.description,
                            "enabled": item.enabled,
                            "execution_policy": item.package.execution_policy,
                            "entrypoints": item.package.entrypoints,
                            "exits": item.package.exits,
                            "ui": item.package.ui,
                            "supported_runtimes": item.package.supported_runtimes,
                        })
                    })
                    .collect::<Vec<_>>();
                Ok(json!({ "ok": true, "workflows": items, "issues": issues }))
            }
            CapabilityHandler::WorkflowCatalogDescribe => {
                let workflow_id = input
                    .get("workflow_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("workflow.catalog.describe requires workflow_id")?;
                let item = crate::workflow::WorkflowStore::open_default()?
                    .list()?
                    .into_iter()
                    .find(|item| item.package.id == workflow_id)
                    .ok_or_else(|| format!("workflow not found: {workflow_id}"))?;
                Ok(json!({
                    "ok": true,
                    "enabled": item.enabled,
                    "previous_version": item.previous_version,
                    "package_digest": item.package_digest,
                    "package": item.package,
                }))
            }
            CapabilityHandler::WorkflowRunStart => {
                let workflow_id = input
                    .get("workflow_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("workflow.run.start requires workflow_id")?;
                let mut workflow_input = input
                    .get("input")
                    .cloned()
                    .filter(Value::is_object)
                    .ok_or("workflow.run.start requires input object")?;
                if let Some(execution) = input.get("execution") {
                    if let Some(object) = workflow_input.as_object_mut() {
                        object.insert("execution".to_string(), execution.clone());
                    }
                }
                if let Some(checkpoint) = input.get("seed_checkpoint") {
                    if let Some(object) = workflow_input.as_object_mut() {
                        object.insert("development_checkpoint".to_string(), checkpoint.clone());
                    }
                }
                if let Some(handoff) = input.get("handoff") {
                    if let Some(object) = workflow_input.as_object_mut() {
                        object.insert("handoff".to_string(), handoff.clone());
                        if let Some(checkpoint) = handoff.get("development_checkpoint") {
                            object.insert("development_checkpoint".to_string(), checkpoint.clone());
                        }
                    }
                }
                crate::app::commands::schedule_workflow_with_gateway(
                    self.clone(),
                    workflow_id,
                    workflow_input,
                    context.clone(),
                    input.get("request_id").and_then(Value::as_str),
                )
            }
            CapabilityHandler::ScheduleList => {
                crate::scheduler::list(crate::scheduler::now_epoch())
            }
            CapabilityHandler::ScheduleSet => {
                crate::scheduler::set(&input, crate::scheduler::now_epoch())
            }
            CapabilityHandler::ScheduleOccurrences => {
                let id = input["id"]
                    .as_str()
                    .ok_or("schedule.occurrences requires id")?;
                crate::scheduler::mission_occurrences(id, input["before"].as_i64())
            }
            CapabilityHandler::ScheduleTrigger => {
                let id = input["id"].as_str().ok_or("schedule.trigger requires id")?;
                let request_id = input["request_id"]
                    .as_str()
                    .ok_or("schedule.trigger requires request_id")?;
                crate::scheduler::trigger_mission(id, request_id, crate::scheduler::now_epoch())
            }
            CapabilityHandler::ScheduleAuthorizationRequest => {
                crate::scheduler::authorization::request(
                    &input,
                    crate::scheduler::now_epoch().max(0) as u64,
                )
            }
            CapabilityHandler::ScheduleContinuationRequest => {
                crate::scheduler::authorization::continuation::request(
                    &input,
                    crate::scheduler::now_epoch().max(0) as u64,
                )
            }
            CapabilityHandler::ScheduleContinuationEnable => {
                crate::scheduler::authorization::continuation::enable(
                    input["id"].as_str().ok_or("continuation requires id")?,
                    crate::scheduler::now_epoch().max(0) as u64,
                )
            }
            CapabilityHandler::ScheduleAuthorizationGet => {
                let now = crate::scheduler::now_epoch().max(0) as u64;
                if let Some(id) = input["id"].as_str() {
                    crate::scheduler::authorization::get(id, now)
                } else {
                    crate::scheduler::authorization::latest(
                        input["schedule_id"].as_str().ok_or("需要计划 ID")?,
                        now,
                    )
                }
            }
            CapabilityHandler::ScheduleAuthorizationEnable => {
                crate::scheduler::authorization::enable(
                    input["id"].as_str().ok_or("需要授权 ID")?,
                    crate::scheduler::now_epoch().max(0) as u64,
                )
            }
            CapabilityHandler::ScheduleAuthorizationRevoke => {
                crate::scheduler::authorization::revoke(input["id"].as_str().ok_or("需要授权 ID")?)
            }
            CapabilityHandler::ScheduleDelete => {
                let id = input
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("schedule.delete requires id")?;
                crate::scheduler::delete(id)
            }
            CapabilityHandler::WorkflowPresetList => {
                let workflow_id = input
                    .get("workflow_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                crate::workflow::list_run_presets(workflow_id)
            }
            CapabilityHandler::WorkflowPresetSet => {
                crate::workflow::set_run_preset(&input, crate::scheduler::now_epoch())
            }
            CapabilityHandler::WorkflowPresetDelete => {
                let id = input
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("workflow.preset.delete requires id")?;
                crate::workflow::delete_run_preset(id)
            }
            CapabilityHandler::SkillRunStart => {
                let skill_id = input
                    .get("skill_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("skill.run requires skill_id")?;
                let mut run_input = input
                    .get("input")
                    .cloned()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                if let Some(object) = run_input.as_object_mut() {
                    for key in ["task", "workspace_root", "timeout_seconds"] {
                        if let Some(value) = input.get(key) {
                            object.insert(key.to_string(), value.clone());
                        }
                    }
                }
                crate::skill_run::start(self.options(), "", skill_id, &run_input)
            }
            CapabilityHandler::SkillRunList => {
                let limit = input
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|value| value as usize)
                    .unwrap_or(20);
                crate::skill_run::list(limit)
            }
            CapabilityHandler::SkillRunGet => {
                let run_id = input
                    .get("run_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("skill.run.get requires run_id")?;
                let record = crate::skill_run::get(run_id)?
                    .ok_or_else(|| format!("技能运行不存在：{run_id}"))?;
                Ok(serde_json::to_value(record)?)
            }
            CapabilityHandler::WorkflowRunGet => {
                let run_id = input
                    .get("run_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("workflow.run.get requires run_id")?;
                if input["summary_only"] == true {
                    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
                    let run = ledger
                        .get_run(run_id)?
                        .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
                    return Ok(json!({ "run": run }));
                }
                crate::app::commands::workflow_run_snapshot(run_id)
            }
            CapabilityHandler::WorkflowRunList => {
                let workflow_id = input
                    .get("workflow_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default();
                let status_filter = input
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default();
                let limit = input
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .clamp(1, 200) as usize;
                let include_children = input
                    .get("include_children")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let since = input
                    .get("since")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        // 默认窗口 7 天：跨会话的 AI 客户端只关心近期任务，
                        // 全量历史会挤占它的上下文预算。
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|value| value.as_secs())
                            .unwrap_or_default();
                        now.saturating_sub(7 * 24 * 3600).to_string()
                    });
                crate::app::commands::list_workflow_runs(
                    workflow_id,
                    status_filter,
                    &since,
                    limit,
                    include_children,
                )
            }
            CapabilityHandler::UiAuditLedgerRecord => {
                let run_id = input
                    .get("run_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("engineering.ui-audit.record requires run_id")?;
                let findings = input
                    .get("findings")
                    .and_then(Value::as_array)
                    .ok_or("engineering.ui-audit.record requires findings array")?;
                crate::ui_audit_ledger::record_findings(run_id, findings)
            }
            CapabilityHandler::UiAuditLedgerMarkFixed => {
                let run_id = input
                    .get("run_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("engineering.ui-audit.mark-fixed requires run_id")?;
                let ids = input
                    .get("ids")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
                    .ok_or("engineering.ui-audit.mark-fixed requires ids array")?;
                crate::ui_audit_ledger::mark_fixed(run_id, &ids)
            }
            CapabilityHandler::UiAuditLedgerSummary => crate::ui_audit_ledger::summary(),
            CapabilityHandler::WorkflowRunFeedback => {
                let run_id = input
                    .get("run_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("workflow.run.feedback requires run_id")?;
                let feedback = input
                    .get("feedback")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("workflow.run.feedback requires feedback")?;
                crate::app::commands::schedule_resume_workflow_with_gateway(
                    self.clone(),
                    run_id,
                    Some(feedback),
                )
            }
            CapabilityHandler::WorkflowRunCancel => {
                let run_id = input
                    .get("run_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("workflow.run.cancel requires run_id")?;
                let reason = input
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or("workflow canceled through MCP");
                let runner = crate::workflow::WorkflowRunner::open_default()?;
                let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
                let run = ledger
                    .get_run(run_id)?
                    .ok_or_else(|| format!("workflow run not found: {run_id}"))?;
                let approval_id = if run.current_step_id.trim().is_empty() {
                    String::new()
                } else {
                    crate::workflow::workflow_approval_id(&run.run_id, &run.current_step_id)
                };
                let run = runner.cancel(run, reason)?;
                if !approval_id.is_empty() {
                    let _ = self
                        .approval_manager
                        .interrupt(&approval_id, "workflow_canceled");
                }
                Ok(serde_json::to_value(run)?)
            }
            CapabilityHandler::WorkflowCandidateFreeze => crate::workflow::freeze_candidate(&input),
            CapabilityHandler::CapabilityCatalogSearch => {
                Ok(self.search_capabilities(context, &input)?)
            }
            CapabilityHandler::CapabilityCatalogDescribe => {
                Ok(self.describe_capability(context, &input)?)
            }
            CapabilityHandler::HelpSearch => {
                crate::help::search(&self.list_capabilities(context)?, &input)
            }
            CapabilityHandler::HelpGet => {
                crate::help::get(&self.list_capabilities(context)?, &input)
            }
            CapabilityHandler::HelpRender => {
                crate::help::render(&self.list_capabilities(context)?, &input)
            }
            CapabilityHandler::MarketSearch => {
                let agent_id = self.paired_agent_id();
                Ok(crate::app::market::search(
                    &self.options,
                    &agent_id,
                    &input,
                )?)
            }
            CapabilityHandler::MarketInstalled => Ok(crate::app::market::installed(&input)?),
            CapabilityHandler::MarketInstallPlan => {
                let agent_id = self.paired_agent_id();
                Ok(crate::app::market::plan(&self.options, &agent_id, &input)?)
            }
            CapabilityHandler::MarketInstall => {
                let agent_id = self.paired_agent_id();
                Ok(crate::app::market::install(
                    &self.options,
                    &agent_id,
                    &input,
                    context.source,
                )?)
            }
            CapabilityHandler::EnvironmentStatus => crate::environment::status(&input),
            CapabilityHandler::EnvironmentInstall => crate::environment::install(&input),
            CapabilityHandler::EnvironmentVerify => crate::environment::verify(&input),
            CapabilityHandler::EnvironmentRemove => crate::environment::remove(&input),
            CapabilityHandler::EnvironmentSetLocation => crate::environment::set_location(&input),
            CapabilityHandler::EnvironmentMigrateLocation => {
                crate::environment::migrate_location(&input)
            }
            CapabilityHandler::ExtensionWorkspaceBuild => {
                require_extension_authoring_host(context)?;
                let actual_root =
                    std::path::Path::new(&context.trusted_workspace_ref).canonicalize()?;
                let requested_root = std::path::Path::new(
                    input["workspace_root"]
                        .as_str()
                        .ok_or("workspace_root required")?,
                )
                .canonicalize()?;
                if actual_root != requested_root {
                    return Err("EXTENSION_BUILD_WORKSPACE_MISMATCH".into());
                }
                crate::extension_build_workspace::build_workspace(
                    &input,
                    &|| {
                        Ok((
                            crate::skill::capability_facts_from_gateway(
                                &self.options,
                                Arc::clone(&self.worker_status),
                                context,
                            )?,
                            self.list_capabilities(context)?,
                        ))
                    },
                    &mut |capability, args| self.invoke(context, capability, args),
                )
            }
            CapabilityHandler::WorkspaceSession(operation) => {
                if operation == "managed_create"
                    && input.get("service_route").is_some()
                    && (context.source != crate::capability::types::InvocationSource::Tauri
                        || context.plugin_conversation)
                {
                    return Err("SESSION_AI_SERVICE_DESKTOP_REQUIRED".into());
                }
                if operation == "managed_send"
                    && (input.get("expected_execution_access").is_some()
                        || input.get("expected_service_route").is_some())
                    && (context.source != crate::capability::types::InvocationSource::Tauri
                        || context.plugin_conversation)
                {
                    return Err("SESSION_EXECUTION_ACCESS_UNSUPPORTED".into());
                }
                if operation == "managed_send"
                    && input.get("reasoning_effort").is_some()
                    && (context.source != crate::capability::types::InvocationSource::Tauri
                        || context.plugin_conversation)
                {
                    return Err("CODEX_MODEL_INVALID".into());
                }
                if operation == "managed_send"
                    && input.get("skill_references").is_some()
                    && (context.source != crate::capability::types::InvocationSource::Tauri
                        || context.plugin_conversation)
                {
                    return Err("SESSION_SKILL_REFERENCE_DESKTOP_REQUIRED".into());
                }
                if operation == "managed_send"
                    && input.get("file_references").is_some()
                    && context.source != crate::capability::types::InvocationSource::Tauri
                {
                    return Err("SESSION_FILE_REFERENCE_DESKTOP_REQUIRED".into());
                }
                if operation == "managed_send"
                    && input.get("context").is_some()
                    && !context.plugin_conversation
                {
                    return Err("SESSION_INBOX_CONTEXT_HOST_REQUIRED".into());
                }
                if operation == "managed_send"
                    && input.get("file_grant_id").is_some()
                    && context.source != crate::capability::types::InvocationSource::Tauri
                {
                    return Err("CLAUDE_FILE_DESKTOP_REQUIRED".into());
                }
                if operation == "managed_send"
                    && (input.get("image_grant_id").is_some()
                        || input.get("image_grant_ids").is_some())
                    && context.source != crate::capability::types::InvocationSource::Tauri
                {
                    return Err("CODEX_IMAGE_DESKTOP_REQUIRED".into());
                }
                crate::session_service::invoke(operation, &input)
            }
            // ---- 工作区登记表 ----
            //
            // `resolve` / `context.get` 会在未命中时产出候选，所以它们不只是读：
            // 候选落盘是「发现」，项目与绑定落盘才是「决定」。技能按提示词
            // 只把前者当副作用，不把后者在未确认时执行。
            CapabilityHandler::AssetPack(operation) => crate::asset_pack::invoke(operation, &input),
            CapabilityHandler::WorkspaceRegistryResolve => {
                crate::workspace_registry::capability_resolve(&input, true)
            }
            CapabilityHandler::WorkspaceRegistryContextGet => {
                crate::workspace_registry::capability_context(&input, false)
            }
            CapabilityHandler::WorkspaceRegistryProjectList => {
                let registry = crate::workspace_registry::Registry::load()?;
                Ok(crate::workspace_registry::list_view(&registry))
            }
            CapabilityHandler::WorkspaceRegistryProjectUpsert => {
                let project_input: crate::workspace_registry::ProjectInput =
                    serde_json::from_value(input)?;
                // `update` 返回的是整张表；这里要的是刚写进去的那条，
                // 所以用闭包把结果带出来，不把整个列表回给模型。
                let mut saved = None;
                crate::workspace_registry::Registry::update(|registry| {
                    let project = crate::workspace_registry::upsert_project_with_paths(
                        registry,
                        project_input,
                    )?;
                    saved = Some(project);
                    Ok(())
                })?;
                Ok(serde_json::to_value(&saved.ok_or("项目已保存但结果丢失")?)?)
            }
            CapabilityHandler::WorkspaceRegistryProjectDelete => {
                let project_id = input
                    .get("project_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("project_id 必填")?
                    .to_string();
                let force = input.get("force").and_then(Value::as_bool).unwrap_or(false);
                crate::workspace_registry::Registry::update(|registry| {
                    crate::workspace_registry::delete_project(registry, &project_id, force)
                })?;
                Ok(json!({ "deleted": project_id }))
            }
            CapabilityHandler::WorkspaceRegistryPathBind => {
                let bind_input: crate::workspace_registry::BindInput =
                    serde_json::from_value(input)?;
                let requested_path = bind_input.path.clone();
                let unbind = bind_input.unbind;
                let mut bound = None;
                crate::workspace_registry::Registry::update(|registry| {
                    bound = Some(crate::workspace_registry::bind_path(registry, bind_input)?);
                    Ok(())
                })?;
                // 解绑时没有 workspace 可返回，给出被移除的路径即可。
                Ok(if unbind {
                    json!({ "unbound": requested_path })
                } else {
                    serde_json::to_value(&bound.ok_or("绑定已写入但结果丢失")?)?
                })
            }
            CapabilityHandler::WorkspaceRegistryCandidateList => {
                let registry = crate::workspace_registry::Registry::load()?;
                let status = input
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(crate::workspace_registry::CANDIDATE_PENDING);
                let items: Vec<_> = registry
                    .candidates
                    .iter()
                    .filter(|candidate| status == "all" || candidate.status == status)
                    .cloned()
                    .collect();
                Ok(json!({ "candidates": items, "status": status }))
            }
            CapabilityHandler::WorkspaceRegistryCandidateAccept => {
                let path = input
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let mode = input
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let project_ref = input
                    .get("project_ref")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let parent_ref = input
                    .get("parent_ref")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let mut accepted = None;
                crate::workspace_registry::Registry::update(|registry| {
                    let (project, workspace) = crate::workspace_registry::accept_candidate(
                        registry,
                        &path,
                        &mode,
                        &project_ref,
                        &parent_ref,
                    )?;
                    accepted = Some((project, workspace));
                    Ok(())
                })?;
                let (project, workspace) = accepted.ok_or("候选已处理但结果丢失")?;
                Ok(json!({ "project": project, "workspace": workspace }))
            }
            CapabilityHandler::WorkspaceRegistryCandidateDismiss => {
                let path = input
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                crate::workspace_registry::Registry::update(|registry| {
                    crate::workspace_registry::dismiss_candidate(registry, &path)
                })?;
                Ok(json!({ "dismissed": path }))
            }
            CapabilityHandler::WorkspaceRegistryValidate => {
                let registry = crate::workspace_registry::Registry::load()?;
                Ok(serde_json::to_value(
                    crate::workspace_registry::validate_registry(&registry),
                )?)
            }
            CapabilityHandler::AIClientList => Ok(serde_json::to_value(
                crate::app::ai_provider_import::status(&self.options),
            )?),
            CapabilityHandler::AIClientStatus => Ok(serde_json::to_value(
                crate::app::ai_provider_import::status(&self.options),
            )?),
            CapabilityHandler::AIClientImport => {
                let revision = input["expected_revision"].as_str().map(str::to_owned);
                let request: crate::app::ai_provider_import::AIProviderImportRequest =
                    serde_json::from_value(input)?;
                // managed 服务源凭据来自 Dashboard，需绑定 Dashboard 用户；
                // custom 服务源由本机自管，独立模式无 Dashboard 也可用。
                let user_id = if request.service_source() == "managed" {
                    self.dashboard_user_id(context)?
                } else {
                    self.dashboard_user_id(context).unwrap_or_default()
                };
                if let Some(revision) = revision.as_deref() {
                    if request.target != crate::runtime::acp::deepseek_harness::TARGET {
                        return Err("此目标不支持登记预览修订号".into());
                    }
                    return Ok(serde_json::to_value(
                        crate::app::ai_provider_import::deepseek_harness::import_from_preview(
                            &self.options,
                            &user_id,
                            &request,
                            Some(revision),
                        )?,
                    )?);
                }
                let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
                let default_gateway = matrix
                    .client(request.target.as_str())
                    .is_some_and(|client| client.default_gateway);
                let result = if default_gateway {
                    crate::app::ai_provider_import::enable_gateway_binding(
                        &self.options,
                        &user_id,
                        &request.target,
                        request.service_source(),
                    )?
                } else {
                    crate::app::ai_provider_import::import(&self.options, &user_id, &request)?
                };
                Ok(serde_json::to_value(result)?)
            }
            CapabilityHandler::AIClientRemove => {
                let revision = input["expected_revision"].as_str().map(str::to_owned);
                let request: crate::app::ai_provider_import::AIProviderImportRequest =
                    serde_json::from_value(input)?;
                if let Some(revision) = revision.as_deref() {
                    if request.target != crate::runtime::acp::deepseek_harness::TARGET {
                        return Err("此目标不支持登记预览修订号".into());
                    }
                    return Ok(serde_json::to_value(
                        crate::app::ai_provider_import::deepseek_harness::cancel_registration(
                            &self.options,
                            Some(revision),
                        )?,
                    )?);
                }
                Ok(serde_json::to_value(
                    crate::app::ai_provider_import::cancel(&self.options, &request.target)?,
                )?)
            }
            CapabilityHandler::AIClientImportPlan => {
                let request: crate::app::ai_provider_import::AIProviderImportRequest =
                    serde_json::from_value(input)?;
                Ok(serde_json::to_value(
                    crate::app::ai_provider_import::plan_with_service(
                        &self.options,
                        &request.target,
                        "import",
                        request.service_source(),
                    )?,
                )?)
            }
            CapabilityHandler::AIClientRemovePlan => {
                let request: crate::app::ai_provider_import::AIProviderImportRequest =
                    serde_json::from_value(input)?;
                Ok(serde_json::to_value(crate::app::ai_provider_import::plan(
                    &self.options,
                    &request.target,
                    "remove",
                )?)?)
            }
            CapabilityHandler::AIClientSourcePlan => {
                let request = serde_json::from_value(input)?;
                Ok(serde_json::to_value(
                    crate::app::ai_provider_import::client_source::plan(&self.options, &request)?,
                )?)
            }
            CapabilityHandler::AIClientSourceApply => {
                let request = serde_json::from_value(input)?;
                crate::app::ai_provider_import::client_source::apply(&self.options, &request)
            }
            CapabilityHandler::AIClientSyncPlan => {
                let request: crate::app::ai_provider_import::AIProviderSyncRequest =
                    serde_json::from_value(input)?;
                Ok(serde_json::to_value(
                    crate::app::ai_provider_import::sync_plan(&self.options, &request.target)?,
                )?)
            }
            CapabilityHandler::AIClientSync => {
                let request: crate::app::ai_provider_import::AIProviderSyncRequest =
                    serde_json::from_value(input)?;
                let user_id = self.dashboard_user_id(context).unwrap_or_default();
                Ok(serde_json::to_value(
                    crate::app::ai_provider_import::sync_binding_with_drift_consent(
                        &self.options,
                        &user_id,
                        &request.target,
                        Some(request.expected_revision.as_str()),
                        request.accept_drift,
                    )?,
                )?)
            }
            CapabilityHandler::AIClientSyncAll => {
                let user_id = self.dashboard_user_id(context).unwrap_or_default();
                Ok(serde_json::to_value(
                    crate::app::ai_provider_import::sync_all(&self.options, &user_id),
                )?)
            }
            CapabilityHandler::AIServiceList => {
                let custom = crate::store::ai_services::public_snapshot()?;
                let clients = crate::app::ai_provider_import::status(&self.options);
                let user_id = self.dashboard_user_id(context).unwrap_or_default();
                let managed = crate::api::ai::managed_ai_service_summary(&self.options, &user_id);
                let services = custom
                    .get("services")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!([]));
                Ok(serde_json::json!({
                    "custom": { "services": services },
                    "managed": managed,
                    "clients": clients,
                }))
            }
            CapabilityHandler::AIServiceCustomUpsert => Ok(serde_json::to_value(
                crate::store::ai_services::upsert(serde_json::from_value(input)?)?.public_json(),
            )?),
            CapabilityHandler::AIServiceCustomRemove => {
                let id = input
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or("id is required")?;
                Ok(serde_json::to_value(
                    crate::app::ai_service_registry::remove(&self.options, id)?.removed,
                )?)
            }
            CapabilityHandler::AIServiceCustomListModels => {
                let id = input
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or("id is required")?;
                let models = crate::store::ai_services::list_models(id)?;
                Ok(serde_json::json!({ "service_id": id, "models": models }))
            }
            CapabilityHandler::AIServiceImageSet => {
                let id = input
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let model = input
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let capability = input
                    .get("capability")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(crate::store::ai_services::CAP_IMAGE_GENERATE);
                // 与其他写入路径共用一张路由表：`id` 为空即清空该能力的主选与备用。
                let entries = if id.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![crate::store::ai_services::CapabilityRouteEntry::new(
                        id,
                        model, // 空 `model` 跟随该服务的默认模型（ADR 0023）。
                    )]
                };
                let normalized =
                    crate::store::ai_services::set_capability_routes(capability, entries)?;
                Ok(serde_json::json!({
                    "capability": capability,
                    "service_id": normalized
                        .first()
                        .map(|entry| entry.service_id.clone())
                        .unwrap_or_default(),
                    "model": normalized
                        .first()
                        .map(|entry| entry.model.clone())
                        .unwrap_or_default(),
                }))
            }
            CapabilityHandler::AuthoringIdentity => self.current_authoring_identity(),
            CapabilityHandler::AuthoringPreflight => self.authoring_preflight(input),
            CapabilityHandler::ExtensionToolchain => {
                crate::extension_toolchain::invoke(&registration.descriptor.id, &input)
            }
            CapabilityHandler::ExtensionWorkspaceCurrent => {
                crate::extension_projects::current_workspace(input.get("workspace_root"))
            }
            CapabilityHandler::ExtensionWorkspaceBind => self.bind_extension_workspace(input),
            CapabilityHandler::ExtensionWorkspaceClear => self.clear_extension_workspace(input),
            CapabilityHandler::ExtensionRevisionCreate => self.create_extension_revision(input),
            CapabilityHandler::ExtensionLock => {
                Ok(serde_json::to_value(crate::app::extension_lock::load()?)?)
            }
            CapabilityHandler::ExtensionExpertList => {
                Ok(serde_json::to_value(crate::expert::list()?)?)
            }
            CapabilityHandler::ExtensionExpertInstall => {
                let expert_id = input
                    .get("expert_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("extension.expert.install requires expert_id")?;
                let version = input
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("extension.expert.install requires version")?;
                let source_id = input
                    .get("source_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("extension.expert.install requires source_id")?;
                Ok(serde_json::to_value(
                    crate::app::extension_source::install_expert_bound(
                        expert_id, version, source_id,
                    )?,
                )?)
            }
            CapabilityHandler::ExtensionExpertRetire => {
                let expert_id = input
                    .get("expert_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("extension.expert.retire requires expert_id")?;
                crate::expert::retire(expert_id)
            }
            CapabilityHandler::ExtensionWorkflowRetire => {
                let workflow_id = input
                    .get("workflow_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("extension.workflow.retire requires workflow_id")?;
                crate::workflow::retire_workflow(workflow_id)
            }
            CapabilityHandler::ExtensionDistributionTargetGet => {
                self.read_distribution_targets(input)
            }
            CapabilityHandler::ExtensionDistributionTargetSet => {
                self.set_distribution_targets(input)
            }
            CapabilityHandler::ExtensionDistributionPreview => {
                let (kind, id, version) = distribution_identity(&input, true)?;
                crate::app::distribution_publish::preview(kind, &id, &version)
            }
            CapabilityHandler::ExtensionDistributionPublish => {
                let (kind, id, version) = distribution_identity(&input, true)?;
                let expected = crate::app::distribution_publish::PublicationExpectation {
                    candidate_sha256: input["candidate_sha256"]
                        .as_str()
                        .ok_or("candidate_sha256 required")?
                        .into(),
                    preview_revision: input["preview_revision"]
                        .as_str()
                        .ok_or("preview_revision required")?
                        .into(),
                };
                let needs_workbench =
                    crate::extension_projects::effective_distribution_targets(kind, &id)
                        .contains(&crate::extension_contracts::DistributionTarget::Workbench);
                let agent_id = if needs_workbench {
                    crate::api::oauth::platform_access_token(
                        &self.options,
                        crate::api::oauth::RELEASE_MANAGE_SCOPE,
                    )?;
                    self.load_paired_agent()?
                } else {
                    String::new()
                };
                let report = crate::app::distribution_publish::publish(
                    &self.options,
                    &agent_id,
                    kind,
                    &id,
                    &version,
                    &expected,
                )?;
                Ok(report)
            }
            CapabilityHandler::GithubReleasePublish => {
                crate::app::github_publisher::publish_artifact_to_github(&input)
            }
            CapabilityHandler::DistributionProjectInspect => {
                crate::distribution_native::invoke("distribution.project.inspect", &input)
            }
            CapabilityHandler::DistributionArtifactInspect => {
                let output =
                    crate::distribution_native::invoke("distribution.artifact.inspect", &input)?;
                // 内核内置分发能力不经过 plugin finalize 钩子，必须在处理器里
                // 自己签发预检收据，否则发布侧会判定制品不可发布。
                attach_inspection_receipt(context, &input, output)
            }
            CapabilityHandler::DistributionChannelResolve => {
                crate::distribution_native::invoke("distribution.channel.resolve", &input)
            }
            CapabilityHandler::DistributionReleaseResolve => {
                crate::distribution_native::invoke("distribution.release.resolve", &input)
            }
            CapabilityHandler::ExtensionDistributionStateGet => {
                let view = crate::app::distribution_state::load()?;
                let kind = input
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                let id = input
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                let items = match (kind, id) {
                    (Some(kind), Some(id)) => view.for_asset(kind, id),
                    (None, None) => view.all(),
                    _ => return Err("kind 与 id 必须同时提供，或同时省略以读取全部记录".into()),
                };
                Ok(json!({ "items": items }))
            }
            CapabilityHandler::GithubAccountGet => Ok(serde_json::to_value(
                crate::store::github_credentials::status()?,
            )?),
            CapabilityHandler::GithubAccountSet => self.set_github_account(input),
            CapabilityHandler::GithubAccountRemove => {
                let removed = crate::store::github_credentials::remove()?;
                Ok(json!({
                    "state": "ready",
                    "removed": removed,
                    "account": crate::store::github_credentials::status()?,
                }))
            }
            CapabilityHandler::GithubAppAuthorizeStart => {
                let client_id = crate::app::github_app::configured_client_id();
                let authorization = crate::app::github_app::start_device_flow(&client_id)?;
                Ok(json!({
                    "state": "pending",
                    "client_id": client_id,
                    "authorization": authorization,
                    "next_steps": [
                        "在浏览器打开 verification_uri 并输入 user_code",
                        "按 interval 周期调用 vcs.github.app.authorize.poll，直到返回 authorized"
                    ]
                }))
            }
            CapabilityHandler::GithubAppAuthorizePoll => {
                let device_code = input
                    .get("device_code")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("device_code is required")?;
                let client_id = crate::app::github_app::configured_client_id();
                match crate::app::github_app::poll_device_flow(&client_id, device_code)? {
                    crate::app::github_app::DevicePollOutcome::Authorized(token) => {
                        let record = crate::store::github_credentials::GithubAppRecord {
                            login: String::new(),
                            client_id: client_id.clone(),
                            installation_id: String::new(),
                            installation_account: String::new(),
                            user_token: token.access_token.clone(),
                            refresh_token: token.refresh_token.clone(),
                            user_token_expires_at: (crate::app::github_app::now_epoch()
                                + token.expires_in)
                                .to_string(),
                        };
                        crate::store::github_credentials::save_app_state(&record)?;
                        let installations =
                            crate::app::github_app::list_installations(&record.user_token)?;
                        Ok(json!({
                            "state": "authorized",
                            "installations": installations,
                            "next_steps": [
                                "调用 vcs.github.app.installation.select 绑定发布用的安装"
                            ]
                        }))
                    }
                    crate::app::github_app::DevicePollOutcome::Pending => {
                        Ok(json!({ "state": "pending" }))
                    }
                    crate::app::github_app::DevicePollOutcome::SlowDown => {
                        Ok(json!({ "state": "slow_down" }))
                    }
                    crate::app::github_app::DevicePollOutcome::Expired => {
                        Ok(json!({ "state": "expired" }))
                    }
                    crate::app::github_app::DevicePollOutcome::Denied => {
                        Ok(json!({ "state": "denied" }))
                    }
                }
            }
            CapabilityHandler::GithubAppInstallations => {
                let state = crate::store::github_credentials::app_state()?
                    .ok_or("GitHub App 尚未授权，请先调用 vcs.github.app.authorize.start")?;
                Ok(json!({
                    "installations": crate::app::github_app::list_installations(&state.user_token)?,
                }))
            }
            CapabilityHandler::GithubAppInstallationSelect => {
                let installation_id = input
                    .get("installation_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("installation_id is required")?;
                let state = crate::store::github_credentials::app_state()?
                    .ok_or("GitHub App 尚未授权，请先调用 vcs.github.app.authorize.start")?;
                let selected = crate::app::github_app::list_installations(&state.user_token)?
                    .into_iter()
                    .find(|item| item.id == installation_id)
                    .ok_or("未找到该安装，请先调用 vcs.github.app.installation.list")?;
                crate::app::github_app::select_installation(&selected)?;
                Ok(json!({
                    "state": "ready",
                    "installation": selected,
                    "account": crate::store::github_credentials::status()?,
                }))
            }
            CapabilityHandler::ReleaseInstallPlan => {
                let (repository, tag, id, version) = release_install_identity(&input)?;
                Ok(serde_json::to_value(crate::app::release_install::plan(
                    &repository,
                    &tag,
                    &id,
                    &version,
                )?)?)
            }
            CapabilityHandler::ReleaseInstallApply => {
                let (repository, tag, id, version) = release_install_identity(&input)?;
                let dry_run = input
                    .get("dry_run")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let plan = crate::app::release_install::plan(&repository, &tag, &id, &version)?;
                let report = crate::app::release_install::install(&plan, dry_run)?;
                Ok(json!({ "plan": plan, "report": report }))
            }
            CapabilityHandler::InnerAdminLoginStatus => Ok(local_login_status_json()),
            CapabilityHandler::SystemOpenFolder => self.open_folder(input),
            CapabilityHandler::FilesystemDelete => self.filesystem_delete(input),
            CapabilityHandler::WorkspaceBuild => self.build_workspace(input),
            CapabilityHandler::WorkspaceBuildStatus => {
                let job_id = input
                    .get("job_id")
                    .and_then(Value::as_str)
                    .ok_or("job_id is required")?;
                workspace_build_status(job_id)
            }
            CapabilityHandler::WorkspaceBuildCancel => {
                let job_id = input
                    .get("job_id")
                    .and_then(Value::as_str)
                    .ok_or("job_id is required")?;
                cancel_workspace_build(job_id)
            }
            CapabilityHandler::WorkspaceStatus => self.workspace_status(input),
            CapabilityHandler::WorkspaceOpen => self.workspace_open(input),
            CapabilityHandler::RemoteConnect => self.remote_connect(input),
            CapabilityHandler::ScanProjects => crate::scan::service::execute_scan(Some(&input)),
            CapabilityHandler::InnerAdminSyncExhibits => {
                let mut fallback = CapabilityExecutionContext::detached(
                    input
                        .get("task_id")
                        .and_then(Value::as_str)
                        .unwrap_or("capability-sync"),
                    capability_id,
                    "inner_admin",
                );
                let execution = execution.as_deref_mut().unwrap_or(&mut fallback);
                crate::remote::sync::execute_sync_exhibits_with_context(&self.options, execution)
            }
            CapabilityHandler::UploadCode => {
                let mut fallback = CapabilityExecutionContext::detached(
                    input
                        .get("task_id")
                        .and_then(Value::as_str)
                        .unwrap_or("capability-upload"),
                    capability_id,
                    input
                        .get("source_path")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                let execution = execution.as_deref_mut().unwrap_or(&mut fallback);
                crate::upload::tasks::execute_upload_code_with_context(
                    &self.options,
                    execution,
                    Some(&input),
                )
            }
            CapabilityHandler::UploadPlaceholder => {
                let mut fallback = CapabilityExecutionContext::detached(
                    input
                        .get("task_id")
                        .and_then(Value::as_str)
                        .unwrap_or("capability-placeholder"),
                    capability_id,
                    input.get("pid").and_then(Value::as_str).unwrap_or_default(),
                );
                let execution = execution.as_deref_mut().unwrap_or(&mut fallback);
                crate::upload::tasks::execute_upload_placeholder_with_context(
                    &self.options,
                    execution,
                    Some(&input),
                )
            }
            CapabilityHandler::SmbUpload => {
                let mut fallback = CapabilityExecutionContext::detached(
                    input
                        .get("task_id")
                        .and_then(Value::as_str)
                        .unwrap_or("capability-smb-upload"),
                    capability_id,
                    input
                        .get("target_dir")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                let execution = execution.as_deref_mut().unwrap_or(&mut fallback);
                crate::upload::smb::execute_smb_upload_with_context(
                    &self.options,
                    execution,
                    Some(&input),
                )
            }
            CapabilityHandler::SvnConnectionList => Ok(json!({ "items": list_connections()? })),
            CapabilityHandler::SvnConnectionTest => self.test_svn_connection(input),
            CapabilityHandler::SvnWorkspaceCheckout => {
                checkout_workspace(serde_json::from_value::<SvnCheckoutRequest>(input)?)
            }
            CapabilityHandler::SvnWorkspaceStatus => {
                workspace_status(serde_json::from_value::<SvnWorkspaceRequest>(input)?)
            }
            CapabilityHandler::MigrationSourceScan => {
                scan_migration_source(serde_json::from_value::<MigrationSourceScanRequest>(input)?)
            }
            CapabilityHandler::SvnWorkspaceUpdate => {
                update_workspace(serde_json::from_value::<SvnWorkspaceRequest>(input)?)
            }
            CapabilityHandler::SvnWorkspaceOpen => {
                open_workspace(serde_json::from_value::<SvnWorkspaceRequest>(input)?)
            }
            CapabilityHandler::SvnRepositoryCreate => {
                create_repository_with_post_commit_hook(serde_json::from_value::<
                    CreateRepositoryRequest,
                >(input)?)
            }
            CapabilityHandler::SvnExhibitRepositoryPathCreate => {
                create_exhibit_repository_path(serde_json::from_value::<
                    CreateExhibitRepositoryPathRequest,
                >(input)?)
            }
            CapabilityHandler::SvnExhibitRepositoryInitialize => {
                let request = serde_json::from_value::<InitializeExhibitRepositoryRequest>(input)?;
                let mut fallback = CapabilityExecutionContext::detached(
                    execution
                        .as_deref()
                        .map(|value| value.task_id().to_string())
                        .unwrap_or_else(|| "capability-template-init".to_string()),
                    capability_id,
                    request.exhibit_id.clone(),
                );
                let execution = execution.as_deref_mut().unwrap_or(&mut fallback);
                let execution = std::cell::RefCell::new(execution);
                let mut check_cancelled = || execution.borrow_mut().check_cancelled();
                initialize_exhibit_repository_with_cancel(request, &mut check_cancelled)
            }
            CapabilityHandler::SvnExhibitRepositoryClone => {
                crate::svn::service::clone_exhibit_repository(serde_json::from_value::<
                    crate::svn::types::CloneExhibitRepositoryRequest,
                >(input)?)
            }
            CapabilityHandler::SvnExhibitRepositoryImportLocal => {
                let request =
                    serde_json::from_value::<crate::svn::types::ImportLocalExhibitRequest>(input)?;
                let mut fallback = CapabilityExecutionContext::detached(
                    execution
                        .as_deref()
                        .map(|value| value.task_id().to_string())
                        .unwrap_or_else(|| "capability-import-local".to_string()),
                    capability_id,
                    &request.source_path,
                );
                let execution = execution.as_deref_mut().unwrap_or(&mut fallback);
                let execution = std::cell::RefCell::new(execution);
                let mut check_cancelled = || execution.borrow_mut().check_cancelled();
                let mut report_progress = |progress: i32, detail: &str| {
                    execution.borrow_mut().report_progress(progress, detail)
                };
                crate::svn::service::import_local_exhibit_with_cancel_and_progress(
                    request,
                    &mut check_cancelled,
                    &mut report_progress,
                )
            }
            CapabilityHandler::SvnProjectExhibitsAccessEnsure => {
                ensure_project_exhibits_access(serde_json::from_value::<
                    EnsureProjectExhibitsAccessRequest,
                >(input)?)
            }
            CapabilityHandler::SvnProjectAclPreview => {
                crate::svn::service::preview_project_acl(serde_json::from_value::<
                    crate::svn::types::PreviewProjectAclRequest,
                >(input)?)
            }
            CapabilityHandler::SvnProjectAclApply => {
                crate::svn::service::apply_project_acl(serde_json::from_value::<
                    crate::svn::types::ApplyProjectAclRequest,
                >(input)?)
            }
            CapabilityHandler::SvnProjectAclReconcile => {
                crate::svn::service::reconcile_project_acl(serde_json::from_value::<
                    crate::svn::types::ReconcileProjectAclRequest,
                >(input)?)
            }
            CapabilityHandler::PluginList => {
                registry_json_for_control_plane(control_plane_provider::available(&self.options))
            }
            CapabilityHandler::PluginManifest => self.plugin_manifest(input),
            CapabilityHandler::PluginInvoke => self.plugin_invoke(context, input),
            CapabilityHandler::SkillCandidateSave => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                validate_mcp_capability_workspace(context, capability_id, &input)?;
                validate_mcp_candidate_package(context, capability_id, &input)?;
                self.save_skill_candidate(input)
            }
            CapabilityHandler::SkillCandidateTest => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                let (id, version) = authoring_identity(&input)?;
                let _candidate_lock = ensure_candidate_workspace("skill", &id, &version, &input)?;
                ensure_candidate_sha("skill", &id, &version, &input)?;
                self.test_skill_candidate(input)
            }
            CapabilityHandler::SkillCandidateConfirm => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                let (id, version) = authoring_identity(&input)?;
                let _candidate_lock = ensure_candidate_workspace("skill", &id, &version, &input)?;
                ensure_candidate_sha("skill", &id, &version, &input)?;
                let workspace = input["workspace_root"]
                    .as_str()
                    .ok_or("workspace_root required")?;
                let location = workspace.to_string();
                let draft = crate::app::commands::with_skill_location(Some(&location), || {
                    crate::skill::authoring::confirm(&id, &version)
                        .map_err(|error| error.to_string())
                })
                .map_err(|error| -> Box<dyn Error> { error.into() })?;
                Ok(serde_json::to_value(draft)?)
            }
            CapabilityHandler::SkillCandidateActivate => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                let facts = crate::skill::capability_facts_from_gateway(
                    &self.options,
                    Arc::clone(&self.worker_status),
                    context,
                )?;
                crate::app::extension_lifecycle::activate_skill(
                    serde_json::from_value(input)?,
                    &facts,
                )
            }
            CapabilityHandler::ExtensionTest => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                let kind = input["kind"].as_str().ok_or("kind required")?;
                let (id, version) = authoring_identity(&input)?;
                let _candidate_lock = ensure_candidate_workspace(kind, &id, &version, &input)?;
                ensure_candidate_sha(kind, &id, &version, &input)?;
                self.test_extension_candidate(input)
            }
            CapabilityHandler::SkillClientRegister => {
                let skill_id = input
                    .get("skill_id")
                    .and_then(Value::as_str)
                    .ok_or("skill_id is required")?;
                let client_id = input
                    .get("client_id")
                    .and_then(Value::as_str)
                    .ok_or("client_id is required")?;
                let capability_facts = crate::skill::capability_facts_from_gateway(
                    &self.options,
                    Arc::clone(&self.worker_status),
                    context,
                )?;
                crate::skill::sync_skill_client_json(
                    skill_id,
                    client_id,
                    VERSION,
                    &capability_facts,
                )
            }
            CapabilityHandler::SkillClientUnregister => {
                let skill_id = input
                    .get("skill_id")
                    .and_then(Value::as_str)
                    .ok_or("skill_id is required")?;
                let client_id = input
                    .get("client_id")
                    .and_then(Value::as_str)
                    .ok_or("client_id is required")?;
                crate::skill::unregister_skill_client_json(skill_id, client_id)
            }
            CapabilityHandler::SkillClientsUnregister => {
                let skill_id = input
                    .get("skill_id")
                    .and_then(Value::as_str)
                    .ok_or("skill_id is required")?;
                crate::skill::unregister_skill_clients_json(skill_id)
            }
            CapabilityHandler::SkillSubmissionSubmit => self.submit_skill_candidate(input),
            CapabilityHandler::SkillSubmissionStatus => self.skill_submission_status(),
            CapabilityHandler::PluginCandidateSave => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                validate_mcp_capability_workspace(context, capability_id, &input)?;
                validate_mcp_candidate_package(context, capability_id, &input)?;
                let workspace = Path::new(
                    input["workspace_root"]
                        .as_str()
                        .ok_or("workspace_root required")?,
                )
                .canonicalize()?;
                let draft = crate::plugin_authoring::save_in_workspace(
                    serde_json::from_value(input)?,
                    Some(&workspace),
                )?;
                Ok(serde_json::to_value(
                    crate::plugin_authoring::associate_workspace(draft, &workspace)?,
                )?)
            }
            CapabilityHandler::PluginCandidateTest => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                let (id, version) = authoring_identity(&input)?;
                let _candidate_lock = ensure_candidate_workspace("plugin", &id, &version, &input)?;
                ensure_candidate_sha("plugin", &id, &version, &input)?;
                self.test_plugin_candidate(input)
            }
            CapabilityHandler::PluginCandidateConfirm => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                let (id, version) = authoring_identity(&input)?;
                let _candidate_lock = ensure_candidate_workspace("plugin", &id, &version, &input)?;
                ensure_candidate_sha("plugin", &id, &version, &input)?;
                Ok(serde_json::to_value(crate::plugin_authoring::confirm(
                    &id, &version,
                )?)?)
            }
            CapabilityHandler::PluginCandidateActivate => {
                require_extension_authoring_host(context)?;
                let result = crate::app::extension_lifecycle::activate_plugin(
                    serde_json::from_value(input)?,
                )
                .map_err(|error| authoring_operation_error("plugin", "activate", error))?;
                self.invalidate_registry_cache();
                Ok(result)
            }
            CapabilityHandler::WorkflowCandidateActivate => {
                require_extension_authoring_host(context)?;
                crate::app::extension_lifecycle::activate_workflow(serde_json::from_value(input)?)
                    .map_err(|error| authoring_operation_error("workflow", "activate", error))
            }
            CapabilityHandler::ExtensionActivationList => {
                require_extension_authoring_host(context)?;
                crate::app::extension_lifecycle::list()
            }
            CapabilityHandler::ExtensionActivationRollback => {
                require_extension_authoring_host(context)?;
                let result =
                    crate::app::extension_lifecycle::rollback(serde_json::from_value(input)?)?;
                self.invalidate_registry_cache();
                Ok(result)
            }
            CapabilityHandler::WorkflowCandidateSave => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                validate_mcp_capability_workspace(context, capability_id, &input)?;
                let source_root = input
                    .get("source_root")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .or_else(|| {
                        input
                            .get("workspace_root")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                    })
                    .ok_or("workflow source_root or workspace_root is required")?;
                let workspace_root = input
                    .get("workspace_root")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("workflow workspace_root is required")?;
                Ok(serde_json::to_value(
                    crate::workflow::save_from_source_with_workspace(
                        Path::new(source_root),
                        Path::new(workspace_root),
                    )?,
                )?)
            }
            CapabilityHandler::WorkflowCandidateTest => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                let (id, version) = authoring_identity(&input)?;
                let _candidate_lock =
                    ensure_candidate_workspace("workflow", &id, &version, &input)?;
                ensure_candidate_sha("workflow", &id, &version, &input)?;
                let capabilities = self.list_capabilities(&InvocationContext::local_http())?;
                Ok(serde_json::to_value(
                    crate::workflow::test_authoring_candidate_with_capabilities(
                        &id,
                        &version,
                        &capabilities,
                    )?,
                )?)
            }
            CapabilityHandler::WorkflowCandidateConfirm => {
                require_extension_authoring_host(context)?;
                validate_operation_workspace(context, &input)?;
                let (id, version) = authoring_identity(&input)?;
                let _candidate_lock =
                    ensure_candidate_workspace("workflow", &id, &version, &input)?;
                ensure_candidate_sha("workflow", &id, &version, &input)?;
                let capabilities = self.list_capabilities(&InvocationContext::local_http())?;
                Ok(serde_json::to_value(
                    crate::workflow::confirm_authoring_candidate_with_capabilities(
                        &id,
                        &version,
                        &capabilities,
                    )?,
                )?)
            }
            CapabilityHandler::WorkflowSubmissionSubmit => self.submit_workflow_candidate(input),
            CapabilityHandler::WorkflowSubmissionStatus => self.workflow_submission_status(),
            CapabilityHandler::PluginSubmissionSubmit => self.submit_plugin_candidate(input),
            CapabilityHandler::PluginSubmissionStatus => self.plugin_submission_status(),
            CapabilityHandler::ExtensionReviewQueue => self.extension_review_queue(input),
            CapabilityHandler::ExtensionReviewGet => self.extension_review_get(input),
            CapabilityHandler::ExtensionReviewDecide => {
                self.extension_review_decide(input, approval_proof.as_ref())
            }
            CapabilityHandler::SoftwareDistributionPublish => {
                self.publish_software_release(context, input, approval_proof.as_ref())
            }
            CapabilityHandler::DashboardContextResolve => {
                crate::api::dashboard_business::resolve_context(&self.options, input)
            }
            CapabilityHandler::DashboardProjectContext => {
                crate::api::dashboard_business::project_context(&self.options, input)
            }
            CapabilityHandler::DashboardExhibitContext => {
                crate::api::dashboard_business::exhibit_context(&self.options, input)
            }
            CapabilityHandler::DashboardMyWorkSummary => {
                crate::api::dashboard_business::my_work_summary(&self.options)
            }
            CapabilityHandler::DashboardKnowledgeSearch => {
                crate::api::dashboard_business::search_knowledge(&self.options, input)
            }
            CapabilityHandler::DashboardProjectList => {
                crate::api::dashboard_business::project_list(&self.options, input)
            }
            CapabilityHandler::DashboardProjectCreate => {
                crate::api::dashboard_business::project_create(&self.options, input)
            }
            CapabilityHandler::DashboardProjectUpdate => {
                crate::api::dashboard_business::project_update(&self.options, input)
            }
            CapabilityHandler::DashboardProjectDelete => {
                crate::api::dashboard_business::project_delete(
                    &self.options,
                    input,
                    approval_proof.as_ref(),
                )
            }
            CapabilityHandler::DashboardExhibitList => {
                crate::api::dashboard_business::exhibit_list(&self.options, input)
            }
            CapabilityHandler::DashboardExhibitCreate => {
                crate::api::dashboard_business::exhibit_create(&self.options, input)
            }
            CapabilityHandler::DashboardExhibitUpdate => {
                crate::api::dashboard_business::exhibit_update(&self.options, input)
            }
            CapabilityHandler::DashboardExhibitDelete => {
                crate::api::dashboard_business::exhibit_delete(
                    &self.options,
                    input,
                    approval_proof.as_ref(),
                )
            }
            CapabilityHandler::DashboardProjectManagersReplace => {
                crate::api::dashboard_business::project_people_replace(
                    &self.options,
                    input,
                    "managers",
                    approval_proof.as_ref(),
                )
            }
            CapabilityHandler::DashboardProjectOwnersReplace => {
                crate::api::dashboard_business::project_people_replace(
                    &self.options,
                    input,
                    "owners",
                    approval_proof.as_ref(),
                )
            }
            CapabilityHandler::DashboardExhibitCrewReplace => {
                crate::api::dashboard_business::exhibit_crew_replace(
                    &self.options,
                    input,
                    approval_proof.as_ref(),
                )
            }
            CapabilityHandler::DashboardExhibitCrewAppend => {
                crate::api::dashboard_business::exhibit_crew_append(&self.options, input)
            }
            CapabilityHandler::DashboardExhibitCrewRemove => {
                crate::api::dashboard_business::exhibit_crew_remove(
                    &self.options,
                    input,
                    approval_proof.as_ref(),
                )
            }
            CapabilityHandler::DashboardProjectExhibitAttach => {
                crate::api::dashboard_business::project_exhibit_association(
                    &self.options,
                    input,
                    "attach",
                    approval_proof.as_ref(),
                )
            }
            CapabilityHandler::DashboardProjectExhibitDetach => {
                crate::api::dashboard_business::project_exhibit_association(
                    &self.options,
                    input,
                    "detach",
                    approval_proof.as_ref(),
                )
            }
            CapabilityHandler::DashboardExhibitWorkspaceGet => {
                crate::api::dashboard_business::exhibit_workspace_get(&self.options, input)
            }
            CapabilityHandler::DashboardExhibitWorkspaceBind => {
                crate::api::dashboard_business::exhibit_workspace_bind(&self.options, input)
            }
            CapabilityHandler::DashboardExhibitWorkspaceCheckout => {
                crate::api::dashboard_business::exhibit_workspace_checkout(&self.options, input)
            }
            CapabilityHandler::DashboardExhibitScriptImport => {
                crate::api::dashboard_business::exhibit_script_import(&self.options, input)
            }
            CapabilityHandler::DashboardExhibitArtifactUpload => {
                crate::api::dashboard_business::exhibit_artifact_upload(&self.options, input)
            }
            CapabilityHandler::OperationGet => {
                crate::api::dashboard_business::operation_get(&self.options, input)
            }
            CapabilityHandler::OperationCancel => {
                crate::api::dashboard_business::operation_cancel(&self.options, input)
            }
            CapabilityHandler::DashboardPeopleSearch => {
                crate::api::dashboard_business::people_search(&self.options, input)
            }
            CapabilityHandler::DashboardRequirementList => {
                crate::api::dashboard_business::requirement_list(&self.options, input)
            }
            CapabilityHandler::DashboardRequirementGet => {
                crate::api::dashboard_business::requirement_get(&self.options, input)
            }
            CapabilityHandler::DashboardRequirementCreate => {
                crate::api::dashboard_business::requirement_create(&self.options, input)
            }
            CapabilityHandler::DashboardRequirementUpdate => {
                crate::api::dashboard_business::requirement_update(&self.options, input)
            }
            CapabilityHandler::DashboardRequirementAssignmentUpdate => {
                crate::api::dashboard_business::requirement_assignment_update(&self.options, input)
            }
            CapabilityHandler::DashboardRequirementCancel => {
                crate::api::dashboard_business::requirement_action(&self.options, input, "cancel")
            }
            CapabilityHandler::DashboardRequirementReopen => {
                crate::api::dashboard_business::requirement_action(&self.options, input, "reopen")
            }
            CapabilityHandler::DashboardRequirementReview => {
                crate::api::dashboard_business::requirement_action(&self.options, input, "review")
            }
            CapabilityHandler::DashboardRequirementComment => {
                crate::api::dashboard_business::requirement_action(&self.options, input, "comments")
            }
            CapabilityHandler::MediaSubmit(kind, operation) => {
                crate::api::media::submit(&self.options, &kind, &operation, input)
            }
            CapabilityHandler::MediaJobGet => crate::api::media::get(&self.options, input),
            CapabilityHandler::MediaJobCancel => crate::api::media::cancel(&self.options, input),
            CapabilityHandler::MediaImageGenerateLocal => {
                crate::app::ai_capability_bus::execute_media(
                    crate::store::ai_services::CAP_IMAGE_GENERATE,
                    &input,
                )
            }
            CapabilityHandler::MediaImageEditLocal => crate::app::ai_capability_bus::execute_media(
                crate::store::ai_services::CAP_IMAGE_EDIT,
                &input,
            ),
            CapabilityHandler::MediaVideoGenerateLocal => {
                crate::app::ai_capability_bus::execute_media(
                    crate::store::ai_services::CAP_VIDEO_GENERATE,
                    &input,
                )
            }
            CapabilityHandler::MediaProviderCatalogLocal => {
                crate::store::ai_services::filtered_media_provider_catalog(&input)
            }
            CapabilityHandler::MediaRoutePlanLocal => {
                crate::app::ai_capability_bus::route_plan(&input)
            }
            CapabilityHandler::MediaAudioVoiceListLocal => {
                crate::app::local_speech::voice_list(&input)
            }
            CapabilityHandler::MediaAudioSpeechLocal => {
                crate::app::ai_capability_bus::execute_media(
                    crate::store::ai_services::CAP_AUDIO_SPEECH,
                    &input,
                )
            }
            CapabilityHandler::MediaAudioTranscribeLocal => {
                crate::app::ai_capability_bus::execute_media(
                    crate::store::ai_services::CAP_AUDIO_TRANSCRIBE,
                    &input,
                )
            }
            CapabilityHandler::MediaTextGenerateLocal => {
                crate::app::ai_capability_bus::execute_media(
                    crate::store::ai_services::CAP_CHAT,
                    &input,
                )
            }
            CapabilityHandler::MediaAIDescribe => crate::app::vision_describe::describe(&input),
            CapabilityHandler::MediaImageRead => crate::app::vision_describe::read_image(&input),
            CapabilityHandler::MediaAITagBatchStart => crate::app::vision_batch::start(&input),
            CapabilityHandler::MediaAITagBatchStatus => crate::app::vision_batch::status(&input),
            CapabilityHandler::MediaAITagBatchCancel => crate::app::vision_batch::cancel(&input),
            CapabilityHandler::MediaAITagBatchResume => crate::app::vision_batch::resume(&input),
            CapabilityHandler::MediaAITagBatchList => crate::app::vision_batch::list(),
            CapabilityHandler::MediaJobGetLocal => crate::app::local_video::job_get(&input),
            CapabilityHandler::MediaJobWaitLocal => crate::app::local_video::job_wait(&input),
            CapabilityHandler::MediaJobCancelLocal => crate::app::local_video::job_cancel(&input),
            CapabilityHandler::PluginCapability(id) => {
                validate_mcp_capability_workspace(context, &id, &input)?;
                // Policy, broker grants and dispatch come from the same validated
                // catalog. The process layer revalidates after queue admission.
                crate::capability::plugin::scheduler::check_cancelled()?;
                let plugin_id = registration
                    .descriptor
                    .source
                    .strip_prefix("plugin:")
                    .or_else(|| registration.descriptor.source.strip_prefix("app:"))
                    .ok_or("plugin capability registration has no owner")?;
                let plugin = plugin_snapshot
                    .plugin(plugin_id)
                    .filter(|item| item.enabled && item.runtime == "process-jsonrpc-stdio")
                    .ok_or_else(|| format!("plugin capability not found: {id}"))?;
                let (_capability_broker, mut capability_env) =
                    self.capability_broker_env(context, plugin, &id, parent_broker_write)?;
                trace.mark("broker");
                if prepared_binding.is_some() {
                    capability_env.push((
                        "HIMIND_VERIFIED_BINDING".into(),
                        policy::args_digest(&input)?,
                    ));
                }
                let _binding_lock = prepared_binding
                    .as_ref()
                    .map(|b| b.execution_lock())
                    .transpose()?;
                let before_dispatch = || {
                    if let Some(grant) = &context.channel_action_grant {
                        let contract = &grant.authorization.contract;
                        let reply = if id == contract.reply_capability {
                            json!({"reply": input})
                        } else {
                            input.clone()
                        };
                        crate::channels::stream::supervisor::verify_channel_action_grant(
                            grant,
                            &contract.parent_capability,
                            &reply,
                        )?;
                    }
                    if let Some(fence) = &context.channel_workflow_write {
                        fence.begin_dispatch(self, context, &id, &input)?;
                    }
                    Ok(())
                };
                let invoke = || {
                    crate::capability::plugin::invoke_plugin_capability_checked(
                        plugin,
                        &id,
                        input.clone(),
                        self.trusted_dashboard_url().as_deref(),
                        &capability_env,
                        externally_reviewed,
                        Some(&before_dispatch),
                    )
                };
                let mut output = if let Some(execution) = execution.as_deref_mut() {
                    run_plugin_cancellable(context, execution, invoke)?
                } else {
                    invoke()?
                };
                if let Some(binding) = &prepared_binding {
                    binding.complete(&input, &mut output)?;
                }
                finalize_plugin_capability(context, &id, &input, output)
            }
            CapabilityHandler::DownstreamMcp(id) => self.downstream_mcp.invoke(&id, input),
            CapabilityHandler::McpServerList => Ok(json!({
                "registry": mcp_registry::public_snapshot(&self.options.state_path)?,
                "targets": mcp_targets::list(&self.options)?,
            })),
            CapabilityHandler::McpServerInspect => {
                let server_id = input
                    .get("server_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Ok(mcp_registry::inspect(&self.options.state_path, server_id)?)
            }
            CapabilityHandler::McpServerUpsert => {
                // Treat an existing row as the baseline for partial updates.  MCP
                // callers only see redacted secret metadata, so replacing an
                // otherwise unchanged row from that snapshot must not erase
                // credentials, command arguments, or transport details.
                let existing = mcp_registry::get(
                    &self.options.state_path,
                    input
                        .get("server_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                )?
                .map(|server| server.into_config());
                let config = mcp_server_config_from_input(&input, existing.clone())?;
                let changed = existing
                    .as_ref()
                    .map(|value| value != &config)
                    .unwrap_or(true);
                let server = if changed {
                    mcp_registry::upsert_config(&self.options.state_path, config)?
                } else {
                    config
                };
                // A running DSH session snapshots the MCP overlay at startup.
                // Stop only the locally owned session; the next one will read
                // the updated Registry without requiring a Dashboard.
                if changed {
                    crate::app::ui::stop_builtin_ai_process();
                }
                Ok(json!({
                    "server": mcp_registry::inspect(&self.options.state_path, &server.server_name)?,
                    "changed": changed,
                    "restart_required": changed
                }))
            }
            CapabilityHandler::McpServerRemove => {
                let server_id = input
                    .get("server_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let removed = mcp_registry::remove_config(&self.options.state_path, server_id)?;
                if removed {
                    crate::app::ui::stop_builtin_ai_process();
                }
                Ok(json!({
                    "server_id": server_id,
                    "removed": removed,
                    "restart_required": removed
                }))
            }
            CapabilityHandler::McpTargetList => {
                Ok(serde_json::to_value(mcp_targets::list(&self.options)?)?)
            }
            CapabilityHandler::McpRegistrationPlan => {
                let target_id = input
                    .get("target_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Ok(serde_json::to_value(mcp_targets::plan(
                    &self.options,
                    target_id,
                )?)?)
            }
            CapabilityHandler::McpRegistrationApply => {
                let target_id = input
                    .get("target_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let reset_invalid = input
                    .get("reset_invalid")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Ok(serde_json::to_value(mcp_targets::apply(
                    &self.options,
                    target_id,
                    reset_invalid,
                )?)?)
            }
            CapabilityHandler::McpRegistrationApplyAll => {
                let detected_only = input
                    .get("detected_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let reset_invalid = input
                    .get("reset_invalid")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Ok(serde_json::to_value(mcp_targets::apply_all(
                    &self.options,
                    detected_only,
                    reset_invalid,
                )?)?)
            }
            CapabilityHandler::McpRegistrationRemove => {
                let target_id = input
                    .get("target_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Ok(serde_json::to_value(mcp_targets::remove(
                    &self.options,
                    target_id,
                )?)?)
            }
            CapabilityHandler::McpRegistrationRemoveAll => {
                let detected_only = input
                    .get("detected_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                Ok(serde_json::to_value(mcp_targets::remove_all(
                    &self.options,
                    detected_only,
                )?)?)
            }
            CapabilityHandler::McpConnectionTest => {
                let server_id = input
                    .get("server_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let server = mcp_registry::get(&self.options.state_path, server_id)?
                    .ok_or_else(|| format!("MCP server not found: {server_id}"))?;
                Ok(serde_json::to_value(crate::app::mcp_probe::probe_report(
                    &server,
                ))?)
            }
            CapabilityHandler::BusinessIntegrationDynamic(contract) => {
                self.business_provider.invoke(
                    &contract,
                    input,
                    &context.request_id,
                    approval_proof.as_ref(),
                )
            }
        })();
        trace.mark("handler");
        trace.outcome(if result.is_ok() { "ok" } else { "failed" });
        if let Some((recorder, run, _lease)) = agent_core_recording {
            let recording_result = match &result {
                Ok(value) => recorder.complete(run, value),
                Err(error) => recorder.fail(run, &error.to_string()),
            };
            if context.source == crate::capability::types::InvocationSource::Channel {
                recording_result.map_err(|_| "CHANNEL_AUDIT_COMPLETION_FAILED")?;
                return result;
            }
            if let Err(error) = recording_result {
                eprintln!("local run completion failed for {capability_id}: {error}");
            }
        }
        result
    }

    pub(crate) fn health(&self, context: &InvocationContext) -> Value {
        let worker = local_worker_snapshot(&self.worker_status);
        let cached_capability_count = self.cached_capability_count();
        let mcp_stdio = context.transport == InvocationTransport::Stdio;
        let worker_state = if mcp_stdio {
            "not_applicable"
        } else {
            worker["dashboard_worker_state"]
                .as_str()
                .unwrap_or("unknown")
        };
        let worker_expected = if mcp_stdio {
            false
        } else {
            worker["dashboard_worker_expected"]
                .as_bool()
                .unwrap_or(false)
        };
        let mcp_transport = if mcp_stdio {
            InvocationTransport::Stdio.as_str()
        } else {
            worker["mcp_transport"]
                .as_str()
                .unwrap_or(InvocationTransport::LocalHttp.as_str())
        };
        let provider = control_plane_provider::status(&self.options);
        let worker_error = if mcp_stdio || worker_state == "not_applicable" {
            Value::Null
        } else {
            worker["dashboard_worker_error"].clone()
        };
        let local_service_expected = !mcp_stdio;
        let worker_reason_code = if mcp_stdio {
            "stdio_companion_gateway_only"
        } else if worker_state == "not_applicable" && !provider.available {
            provider.reason.as_str()
        } else {
            worker["dashboard_worker_reason_code"]
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or(match worker_state {
                    "online" => "connected_agent_app_worker",
                    "connecting" => "connected_agent_app_starting",
                    "offline" => "connected_agent_app_worker_error",
                    _ => "worker_status_unknown",
                })
        };
        let executable = local_agent_executable_metadata();
        json!({
            "status": "online",
            "runtime_schema_version": 1,
            "dashboard_worker_online_semantics": "legacy_boolean_use_expected_state",
            "version": VERSION,
            "build": {
                "channel": crate::build_info::current().channel,
                "commit": crate::build_info::current().commit,
            },
            "mode": self.options.mode().as_str(),
            "dashboard_enabled": provider.enabled_by_user,
            "provider": provider.clone(),
            "control_plane": json!({
                "kind": self.options.mode().control_plane(),
                "enabled": provider.enabled_by_user,
                "worker_online": worker["dashboard_worker_online"],
                "worker_state": worker_state,
                "worker_expected": worker_expected,
                "worker_reason_code": worker_reason_code,
                "available": provider.available,
            }),
            "business_integration": json!({
                "provider_id": self.business_provider.provider_id(),
                "protocol": self.business_provider.protocol_id(),
                "protocol_version": self.business_provider.protocol_version(),
                "enabled": provider.available,
            }),
            "native_folder_picker": true,
            "tree_api": true,
            "open_folder": true,
            "open_project": true,
            "remote_connect": true,
            "agent_update_signature_required": signed_agent_updates_required(),
            "agent_update_trusted_key_ids": trusted_agent_update_key_ids(),
            "executable_name": executable["name"],
            "executable_path": executable["path"],
            "login_owner": "agent",
            "login_status": local_login_status_value(),
            "dashboard_worker_online": worker["dashboard_worker_online"],
            "dashboard_agent_id": worker["dashboard_agent_id"],
            "dashboard_worker_error": worker_error,
            "dashboard_worker_state": worker_state,
            "dashboard_worker_expected": worker_expected,
            "dashboard_worker_reason_code": worker_reason_code,
            "mcp_transport": mcp_transport,
            "local_service_expected": local_service_expected,
            // The desktop Agent no longer owns the shared SvnAdmin account.
            // Keep explicit internal markers for older clients while making
            // the ownership boundary unambiguous.
            "svn_admin_ready": false,
            "svn_admin_status": "edge_worker_only",
            "local_service_online": worker["local_service_online"],
            "local_service_error": worker["local_service_error"],
            "capability_gateway": true,
            // Health must remain constant-time even when Dashboard, GitHub or
            // a downstream plugin is unavailable. The full catalog has its
            // own endpoint and is populated lazily.
            "capabilities": cached_capability_count.unwrap_or_default(),
            "capabilities_cached": cached_capability_count.is_some(),
            "local_port": self.options.local_port,
            "profile": crate::store::paths::profile_name(),
        })
    }

    /// Runtime facts used by MCP `initialize`. This is deliberately
    /// structured so clients can branch on mode/control-plane availability
    /// without making a second health call or parsing prose.
    pub(crate) fn mcp_runtime_metadata(&self) -> Value {
        let provider = control_plane_provider::status(&self.options);
        json!({
            "schemaVersion": 1,
            "transport": InvocationTransport::Stdio.as_str(),
            "mode": self.options.mode().as_str(),
            "dashboardEnabled": provider.available,
            "provider": provider.clone(),
            "dashboardWorkerState": "not_applicable",
            "dashboardWorkerExpected": false,
            "dashboardWorkerReasonCode": "stdio_companion_gateway_only",
            "localServiceExpected": false,
            "controlPlane": {
                "kind": self.options.mode().control_plane(),
                "enabled": provider.enabled_by_user,
                "available": provider.available,
            }
        })
    }

    fn current_authoring_identity(&self) -> Result<Value, Box<dyn Error>> {
        let identity = crate::app::identity::authoring_identity(&self.options);
        Ok(json!({
            "user_id": identity.user_id,
            "user_name": identity.user_name,
            "online_verified": identity.online_verified,
            "source": identity.source,
            "scopes": []
        }))
    }

    fn bind_extension_workspace(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let workspace_root = input
            .get("workspace_root")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                crate::extension_authoring::blocked_error(
                    "workspace",
                    vec![crate::extension_authoring::blocker(
                        "extension_workspace_required",
                        "workspace",
                        "workspace_root 不能为空",
                        "传入聚合仓库、插件、Skill 或空白扩展目录的绝对路径",
                        false,
                    )],
                    Vec::new(),
                    vec!["修正 workspace_root 后重新调用 extension.workspace.bind".to_string()],
                )
            })?;
        let path =
            crate::extension_workspace::bind(Path::new(workspace_root)).map_err(|error| {
                crate::extension_authoring::blocked_error(
                    "workspace",
                    vec![crate::extension_authoring::blocker(
                        "extension_workspace_bind_failed",
                        "workspace",
                        error.to_string(),
                        "传入存在且可访问的扩展工程目录；不要使用 Agent 安装目录或数据目录",
                        true,
                    )],
                    Vec::new(),
                    vec![
                        "修正目录后重新调用 extension.workspace.bind".to_string(),
                        "绑定成功后重新调用 extension.workspace.current".to_string(),
                    ],
                )
            })?;
        let bound = Value::String(crate::extension_workspace::display_path(&path));
        let current = crate::extension_projects::current_workspace(Some(&bound))?;
        Ok(json!({
            "state": "ready",
            "bound": true,
            "workspace_root": crate::extension_workspace::display_path(&path),
            "workspace": current,
            "next_steps": [
                "重新调用 extension.workspace.current 确认绑定",
                "调用 extension.authoring.preflight 并传入 kind"
            ]
        }))
    }

    fn clear_extension_workspace(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        // 传入 workspace_root 时只解除该目录，避免一个会话清掉别的并发会话的工作区；
        // 不带参数时保留原有的"清除本机全部绑定"语义。
        let requested = input
            .get("workspace_root")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let removed =
            crate::extension_workspace::unbind(requested.map(Path::new)).map_err(|error| {
                crate::extension_authoring::blocked_error(
                    "workspace",
                    vec![crate::extension_authoring::blocker(
                        "extension_workspace_clear_failed",
                        "workspace",
                        error.to_string(),
                        "检查 Agent 用户目录权限后重试",
                        true,
                    )],
                    Vec::new(),
                    vec!["重新调用 extension.workspace.clear".to_string()],
                )
            })?;
        let removed: Vec<String> = removed
            .iter()
            .map(|path| crate::extension_workspace::display_path(path))
            .collect();
        // 解除后回读的必须是"这次调用所属的会话"，否则并发会话会拿到别的会话目录。
        let current =
            crate::extension_projects::current_workspace(requested.map(Value::from).as_ref())?;
        Ok(json!({
            "state": "ready",
            "bound": false,
            "removed_workspace_roots": removed,
            "previous_workspace_root": removed.last(),
            "workspace": current,
            "next_steps": ["重新调用 extension.workspace.current 确认当前会话目录"]
        }))
    }

    fn read_distribution_targets(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let kind = input
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let id = input
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        match (kind, id) {
            (Some(kind), Some(id)) => {
                let kind = crate::extension_projects::ExtensionProjectKind::parse(kind)?;
                let project = crate::extension_projects::get(&format!("{}:{}", kind.as_str(), id))?;
                Ok(distribution_target_payload(&project))
            }
            (None, None) => {
                let projects = crate::extension_projects::list()?
                    .into_iter()
                    .filter(|project| {
                        !project.distribution_targets.is_empty()
                            || !project.source_unit_key.trim().is_empty()
                    })
                    .map(|project| distribution_target_payload(&project))
                    .collect::<Vec<_>>();
                Ok(json!({
                    "projects": projects,
                    "available_targets": available_distribution_targets(),
                    "default_targets": ["workbench"]
                }))
            }
            _ => Err("kind 与 id 必须同时提供，或同时省略以读取全部项目".into()),
        }
    }

    fn set_distribution_targets(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let kind = input
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or("kind is required")?;
        let id = input
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or("id is required")?;
        let kind = crate::extension_projects::ExtensionProjectKind::parse(kind)?;
        let inherit = input
            .get("inherit")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let targets = match input.get("targets") {
            Some(Value::Array(items)) => Some(
                items
                    .iter()
                    .map(|item| {
                        parse_distribution_target(item.as_str().ok_or("targets 只能包含字符串")?)
                    })
                    .collect::<Result<Vec<_>, Box<dyn Error>>>()?,
            ),
            Some(_) => return Err("targets 必须是数组".into()),
            None => None,
        };
        if inherit && targets.is_some() {
            return Err("inherit=true 与 targets 不能同时提供".into());
        }
        if !inherit && targets.is_none() {
            return Err("需要提供 targets，或传 inherit=true 以继承分发单元默认".into());
        }
        let project = crate::extension_projects::set_distribution_targets(
            kind,
            id,
            match (&targets, inherit) {
                (Some(targets), _) => Some(targets.as_slice()),
                (None, true) => None,
                (None, false) => unreachable!("targets 或 inherit 必居其一"),
            },
        )?;
        let payload = distribution_target_payload(&project);
        Ok(json!({
            "state": "ready",
            "kind": kind.as_str(),
            "id": id,
            "targets": payload["targets"].clone(),
            "source": payload["source"].clone(),
            "unit_targets": payload["unit_targets"].clone(),
            "available_targets": payload["available_targets"].clone(),
            "project": payload["project"].clone(),
            "next_steps": [
                "调用 extension.distribution.target.get 确认生效目标",
                "发布入口按目标集合决定投递工作台或 GitHub"
            ]
        }))
    }

    /// 校验并保存 GitHub 分发凭据。登录名以 GitHub 返回为准，不采信调用方输入。
    fn set_github_account(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let token = input
            .get("token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or("token is required")?;
        let token_kind = input
            .get("token_kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let repositories = match input.get("repositories") {
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| -> Box<dyn Error> {
                            "repositories 只能包含字符串".into()
                        })
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err("repositories 必须是数组".into()),
            None => Vec::new(),
        };
        let identity = crate::app::github_publisher::verify_token(token)?;
        let account = crate::store::github_credentials::set_account(
            &identity.login,
            token,
            token_kind,
            &repositories,
        )?;
        Ok(json!({
            "state": "ready",
            "account": account,
            "identity": { "login": identity.login, "id": identity.id },
            "next_steps": [
                "调用 extension.distribution.preview 确认发布计划",
                "调用 extension.distribution.publish 按目标发布"
            ]
        }))
    }

    fn authoring_preflight(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let kind = input
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !matches!(kind.as_str(), "plugin" | "skill" | "workflow") {
            return Err(crate::extension_authoring::blocked_error(
                "unknown",
                vec![crate::extension_authoring::blocker(
                    "invalid_extension_kind",
                    "preflight",
                    "kind 必须是 plugin、skill 或 workflow",
                    "使用 kind=plugin、kind=skill 或 kind=workflow 重新调用",
                    false,
                )],
                Vec::new(),
                vec!["修正 kind 后重新调用 extension.authoring.preflight".to_string()],
            ));
        }

        let mut blockers = Vec::new();
        let requested_workspace = input
            .get("workspace_root")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        // 显式传入的 workspace_root 就是本次会话的工作区；只有调用方没传时，
        // 才回落到进程级会话环境变量、进程目录和历史绑定。
        let workspace_state = match crate::extension_workspace::resolve_root(requested_workspace) {
            Ok((path, source, bound)) if path.is_dir() => Some((path, source, bound)),
            Ok((path, _, _)) => {
                blockers.push(crate::extension_authoring::blocker(
                    "extension_workspace_invalid",
                    "workspace",
                    format!("当前 AI 工作区不是目录: {}", path.display()),
                    "在外部 AI 工具中打开一个真实的扩展工作区后重试",
                    true,
                ));
                None
            }
            Err(error) => {
                blockers.push(crate::extension_authoring::blocker(
                    "extension_workspace_invalid",
                    "workspace",
                    error.to_string(),
                    "传入存在且可访问的 workspace_root，或重新调用 extension.workspace.current",
                    true,
                ));
                None
            }
        };
        let current = workspace_state.as_ref().map(|(path, _, _)| path.clone());
        if let Some((current, source, _bound)) = workspace_state.as_ref() {
            // 显式传入的 workspace_root（source = "request"）是会话自己声明的
            // 工作区，不构成"未绑定"。
            if *source == "process_current_dir" {
                blockers.push(crate::extension_authoring::blocker(
                    "extension_workspace_unbound",
                    "workspace",
                    "当前 AI 工作区来自进程目录，尚未绑定扩展工程目录",
                    "调用 extension.workspace.bind，并传入扩展聚合仓库、插件或 Skill 目录",
                    true,
                ));
            }
            if crate::extension_workspace::is_agent_managed_path(current) {
                blockers.push(crate::extension_authoring::blocker(
                    "extension_workspace_unbound",
                    "workspace",
                    "当前 AI 工作区仍是 Agent 主目录，未绑定扩展工程目录",
                    "调用 extension.workspace.bind，并传入扩展聚合仓库或单个扩展项目目录",
                    true,
                ));
            }
        }

        let visible_capabilities = self.list_capabilities(&InvocationContext::local_http())?;
        let visible_ids = visible_capabilities
            .iter()
            .map(|item| item.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let capability_facts = visible_capabilities
            .iter()
            .map(|item| crate::skill::resolver::CapabilityFact {
                id: item.id.clone(),
                version: item.version.clone(),
                source: item.source.clone(),
            })
            .collect::<Vec<_>>();
        for &required in crate::extension_authoring::required_authoring_tools(&kind) {
            if !visible_ids.contains(required) {
                blockers.push(crate::extension_authoring::blocker(
                    "extension_tool_missing",
                    "toolchain",
                    format!("当前创作类型缺少必需能力: {required}"),
                    "重启 Agent 以加载内置扩展开发工具；若问题仍在，检查 Agent 安装包是否完整",
                    true,
                ));
            }
        }
        match crate::capability::plugin::find_plugin("com.himind.extension-development-tools") {
            Ok(Some(plugin)) if plugin.enabled && plugin.error.is_none() => {
                let minimum = "1.4.0";
                if crate::skill::resolver::compare_versions(&plugin.version, minimum)
                    == std::cmp::Ordering::Less
                {
                    let hint = authoring_upgrade_hint(
                        "plugin",
                        "com.himind.extension-development-tools",
                        minimum,
                    );
                    blockers.push(crate::extension_authoring::blocker(
                        "extension_tools_plugin_outdated",
                        "toolchain",
                        format!(
                            "扩展开发工具版本 {} 低于最低要求 {}",
                            plugin.version, minimum
                        ),
                        format!("把扩展开发工具升级到 {minimum} 或更高后重新执行预检。{hint}"),
                        true,
                    ));
                }
            }
            Ok(Some(plugin)) => blockers.push(crate::extension_authoring::blocker(
                "extension_tools_plugin_unavailable",
                "toolchain",
                format!(
                    "扩展开发工具插件不可用{}",
                    plugin
                        .error
                        .as_deref()
                        .map(|value| format!(": {value}"))
                        .unwrap_or_default()
                ),
                "内置扩展开发工具不应被停用；重启 Agent 并检查插件健康记录",
                true,
            )),
            Ok(None) => blockers.push(crate::extension_authoring::blocker(
                "extension_tools_plugin_missing",
                "toolchain",
                "当前 Agent 版本没有加载内置扩展开发工具",
                "升级到包含内置扩展开发工具的 Agent 版本后重新执行预检",
                true,
            )),
            Err(error) => blockers.push(crate::extension_authoring::blocker(
                "extension_tools_plugin_lookup_failed",
                "toolchain",
                error.to_string(),
                "修复本机插件注册表后重新执行预检",
                true,
            )),
        }

        {
            let skill_id = crate::extension_authoring::AUTHORING_SKILL_ID;
            let minimum = crate::extension_authoring::AUTHORING_SKILL_MIN_VERSION;
            match crate::skill::store::SkillStore::new().get_record(skill_id) {
                Ok(record) => match record {
                    Some(record)
                        if crate::skill::resolver::compare_versions(
                            &record.manifest.version,
                            minimum,
                        ) != std::cmp::Ordering::Less =>
                    {
                        let readiness = crate::extension_authoring::resolve_authoring_readiness(
                            &record.manifest,
                            &capability_facts,
                            VERSION,
                            &kind,
                        );
                        if readiness.state != "ready" {
                            blockers.push(crate::extension_authoring::blocker(
                                "authoring_skill_contract_mismatch",
                                "toolchain",
                                format!(
                                    "{} 的 MCP 依赖契约未满足: {}",
                                    record.manifest.name,
                                    readiness.reasons.join("、")
                                ),
                                "更新 Agent 或安装与当前 Agent 契约匹配的「扩展创作」Skill",
                                true,
                            ));
                        }
                    }
                    Some(record) => {
                        let hint = if crate::skill::development::is_development_skill(skill_id) {
                            "当前使用本机开发版。请在对应开发工作区更新源码并选择「构建并启用」，已启用的本机开发版优先于安装版。".to_string()
                        } else {
                            format!(
                                "有本地源码时优先在开发工作区选择「构建并启用」。{}",
                                authoring_upgrade_hint("skill", skill_id, minimum)
                            )
                        };
                        blockers.push(crate::extension_authoring::blocker(
                            "authoring_skill_outdated",
                            "toolchain",
                            format!(
                                "{} 版本 {} 低于最低要求 {}",
                                record.manifest.name, record.manifest.version, minimum
                            ),
                            format!("把「扩展创作」Skill 升级到 {minimum} 或更高后重试。{hint}"),
                            true,
                        ));
                    }
                    None => blockers.push(crate::extension_authoring::blocker(
                        "authoring_skill_missing",
                        "toolchain",
                        format!("未安装 {skill_id}"),
                        "请在本地开发工作区构建并启用「扩展创作」，或从扩展源安装后重试",
                        true,
                    )),
                },
                Err(error) => blockers.push(crate::extension_authoring::blocker(
                    "authoring_skill_lookup_failed",
                    "toolchain",
                    format!("读取「扩展创作」Skill 失败: {error}"),
                    "修复 Agent Skill Store 后重新执行预检",
                    true,
                )),
            }
        }

        // 扩展开发工具版本过低时，下游的「缺少必需能力」和「Skill 契约未
        // 满足」都是同一个根因的派生症状：老插件不提供新契约，Skill 再有新版本也
        // 起不来。把它们指回根因，避免用户和模型照着字面去重装 Skill、重装能力，
        // 绕一圈却始终升不到达标版本。
        if blockers
            .iter()
            .any(|item| item.code == "extension_tools_plugin_outdated")
        {
            const ROOT_CAUSE: &str = "（根因是扩展开发工具版本过低，先按上一条把它升级到达标版本）";
            for item in blockers.iter_mut() {
                if matches!(
                    item.code.as_str(),
                    "extension_tool_missing" | "authoring_skill_contract_mismatch"
                ) {
                    item.remediation.push_str(ROOT_CAUSE);
                }
            }
        }

        let mut warnings = Vec::new();
        let provider = control_plane_provider::status(&self.options);
        if !provider.available {
            warnings.push(crate::extension_authoring::warning(
                &format!(
                    "本机可以完成本地创作、候选测试和客户端注册；提交到 AI 工作台审核需要连接并授权工作台（当前：{}）。仅发布到 GitHub 不要求工作台连接，仍需明确源码目标、GitHub 仓库写权限及签名。",
                    provider.message
                ),
            ));
        } else if crate::api::client::load_agent_state(&self.options.state_path)
            .ok()
            .is_none_or(|state| state.agent_id.trim().is_empty())
        {
            warnings.push(crate::extension_authoring::warning(
                "已开启 AI 工作台对接，但 HiMind 账号尚未授权；本地创作不受影响，提审前需完成授权。",
            ));
        }
        let next_steps = if kind == "workflow" {
            vec![
                "调用 extension.workflow.scaffold 创建标准 Workflow 工程".to_string(),
                "调用 extension.workflow.validate、build、package 完成工程和制品检查".to_string(),
                "调用 extension.workflow.candidate.save 生成不可变 .hmwf Candidate".to_string(),
                "调用 extension.test 或 extension.workflow.candidate.test 完成 Candidate 验证"
                    .to_string(),
            ]
        } else {
            vec![
                "调用 extension.authoring.identity 获取作者资料".to_string(),
                format!("调用 extension.{kind}.scaffold 创建或更新工程"),
                format!("调用 extension.{kind}.validate、构建/打包能力生成候选制品"),
                "调用 extension.test 完成依赖、注册、运行时和清理闭环".to_string(),
            ]
        };
        if blockers.is_empty() {
            Ok(crate::extension_authoring::success(
                &kind,
                json!({
                    "workspace": current.map(|path| json!({
                        "root": crate::extension_workspace::display_path(&path),
                        "available": true,
                        "source": workspace_state.as_ref().map(|(_, source, _)| *source).unwrap_or("unknown"),
                        "bound": workspace_state.as_ref().map(|(_, _, bound)| *bound).unwrap_or(false),
                    })).unwrap_or_else(|| json!({"available": false, "bound": false})),
                    "mode": self.options.mode().as_str(),
                    "toolchain": "ready",
                    "submission": if provider.available { "available" } else { "provider_unavailable" },
                    "warnings": warnings,
                    "next_steps": next_steps,
                }),
            ))
        } else {
            Err(crate::extension_authoring::blocked_error(
                &kind, blockers, warnings, next_steps,
            ))
        }
    }

    fn create_extension_revision(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let kind = input
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let (id, version) = authoring_identity(&input)?;
        let result = match kind.as_str() {
            "plugin" => {
                serde_json::to_value(crate::plugin_authoring::create_revision(&id, &version)?)?
            }
            "skill" => {
                serde_json::to_value(crate::skill::authoring::create_revision(&id, &version)?)?
            }
            _ => {
                return Err(crate::extension_authoring::blocked_error(
                    "unknown",
                    vec![crate::extension_authoring::blocker(
                        "invalid_extension_kind",
                        "revision",
                        "kind 必须是 plugin 或 skill",
                        "使用 kind=plugin 或 kind=skill 重新调用",
                        false,
                    )],
                    Vec::new(),
                    Vec::new(),
                ))
            }
        };
        let next_version = result
            .get("manifest")
            .and_then(|manifest| manifest.get("version"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        Ok(crate::extension_authoring::success(
            &kind,
            json!({
                "id": id,
                "previous_version": version,
                "version": next_version,
                "draft": result,
                "next_steps": [
                    "在修订工作区完成修改",
                    "重新校验、构建/打包并调用 extension.test",
                ],
            }),
        ))
    }

    fn save_skill_candidate(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let workspace = Path::new(
            input["workspace_root"]
                .as_str()
                .ok_or("workspace_root required")?,
        )
        .canonicalize()?;
        let location = workspace.to_string_lossy().to_string();
        crate::app::commands::with_skill_location(Some(&location), || {
            let draft = crate::skill::authoring::import_package_in_workspace(
                serde_json::from_value(input).map_err(|e| e.to_string())?,
                Some(&workspace),
            )
            .map_err(|e| e.to_string())?;
            let draft = crate::skill::authoring::associate_workspace(draft, &workspace)
                .map_err(|e| e.to_string())?;
            serde_json::to_value(draft).map_err(|e| e.to_string())
        })
        .map_err(Into::into)
    }

    fn open_folder(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let folder_path = input
            .get("path")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if folder_path.is_empty() {
            return Err("path is required".into());
        }
        open_folder(&folder_path)?;
        Ok(json!({ "ok": true, "path": folder_path }))
    }

    fn enforce_high_risk_approval(
        &self,
        context: &InvocationContext,
        descriptor: &CapabilityDescriptor,
        input: &Value,
    ) -> Result<Option<ApprovalProof>, Box<dyn Error>> {
        let destructive_type = policy::destructive_request_type(&descriptor.id);
        // Preserve the exact request review. Effective full access approves it
        // through the same durable policy; ordinary profiles need a new decision.
        if descriptor.id == "mission.attempt.abandon"
            || (descriptor.id == "mission.attempt.takeover"
                && input["schema_version"] == "mission.attempt.takeover.v2")
        {
            if context.source == crate::capability::types::InvocationSource::DashboardWorker
                && !self.approval_manager.is_full_access()
            {
                return Err(json!({
                    "code": "approval_required",
                    "capability_id": descriptor.id,
                    "risk_level": "R3",
                    "message": "处置未知原生执行需要逐次审阅，后台任务不能代为批准"
                })
                .to_string()
                .into());
            }
            let target = if descriptor.id == "mission.attempt.takeover" {
                policy::mission_attempt_takeover_target(input)?
            } else {
                policy::mission_attempt_abandon_target(input)?
            };
            let approved = self.approval_manager.request_explicit_capability_approval_for_invocation(
                &context.request_id,
                &descriptor.id,
                format!("高风险操作审批：{}", descriptor.name),
                format!(
                    "能力：{}\n风险等级：R3\n目标：{}\n来源：{}\n\n有效的完全放行会自动批准本请求；其他档位须逐次确认。拒绝、超时或关闭审批窗口都会阻止实际执行。",
                    descriptor.id, target, context.source.as_str()
                ),
            )?;
            return if approved {
                Ok(None)
            } else {
                Err("未知执行处置请求未获批准，未执行实际处置".into())
            };
        }
        // AI 连接域只读写本机 AI 客户端配置与本机服务状态，由 Agent 自管，
        // 不依赖 Dashboard Grant 事实源；本机确认由 invoke 审批分支承担。
        if policy::is_local_ai_configuration_capability(&descriptor.id) {
            return Ok(None);
        }
        // Grant validation is part of the Gateway contract for every
        // capability that advertises approval_required, not just deletes.
        // Non-destructive capabilities may still fall back to an explicit
        // desktop confirmation, while background Worker execution must have a
        // server-issued Grant because no local user is present.
        if destructive_type.is_none()
            && !descriptor.approval_required
            && policy::risk_rank(policy::effective_risk_level(
                &descriptor.id,
                &descriptor.risk_level,
            )) < policy::risk_rank("R3")
        {
            return Ok(None);
        }
        // A non-permanent filesystem call is a read-only deletion preview.
        if descriptor.id == "system.filesystem.delete"
            && !input
                .get("permanent")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            return Ok(None);
        }
        if should_sync_remote_approval(self.options.mode(), descriptor) {
            let args_digest = policy::args_digest(input)?;
            let generation = policy::approval_generation(descriptor.contract_generation.as_deref());
            match crate::approval::remote::active_grant(
                &self.options,
                &descriptor.id,
                &descriptor.version,
                &descriptor.source,
                policy::effective_risk_level(&descriptor.id, &descriptor.risk_level),
                generation,
                &args_digest,
                input,
            ) {
                Ok(Some(grant_id)) => {
                    self.approval_manager.add_log(
                        "info",
                        &format!("已使用 Dashboard Grant 放行高风险能力: {}", descriptor.id),
                    );
                    return Ok(Some(ApprovalProof::Grant(grant_id)));
                }
                Ok(None) => {}
                Err(error)
                    if context.source
                        == crate::capability::types::InvocationSource::DashboardWorker =>
                {
                    return Err(format!(
                        "无法验证审批授权，已阻止执行 {}：{}",
                        descriptor.id, error
                    )
                    .into())
                }
                Err(error) => {
                    self.approval_manager.add_log(
                        "warn",
                        &format!(
                            "Dashboard Grant 暂不可用，将等待本机确认: {} ({})",
                            descriptor.id, error
                        ),
                    );
                }
            }
        }
        if destructive_type.is_none() {
            if context.source == crate::capability::types::InvocationSource::DashboardWorker {
                return Err(json!({
                    "code": "approval_required",
                    "capability_id": descriptor.id,
                    "risk_level": policy::effective_risk_level(&descriptor.id, &descriptor.risk_level),
                    "message": "后台 Agent 任务执行需要已批准的 Dashboard Grant；当前调用未执行实际副作用"
                })
                .to_string()
                .into());
            }
            return Ok(None);
        }
        let request_type = destructive_type.expect("destructive type checked above");
        // Background work has no trustworthy local user interaction channel.
        // It must be resumed with a server-issued approval/grant in a later
        // phase; silently treating the worker as the approver is forbidden.
        if context.source == crate::capability::types::InvocationSource::DashboardWorker {
            return Err(json!({
                "code": "approval_required",
                "capability_id": descriptor.id,
                "risk_level": policy::effective_risk_level(&descriptor.id, &descriptor.risk_level),
                "message": "后台 Agent 任务执行删除类能力前必须携带已批准的 Dashboard 授权；当前调用未执行任何删除"
            })
            .to_string()
            .into());
        }
        let target = policy::target_description(&descriptor.id, input);
        let title = format!("高风险操作审批：{}", descriptor.name);
        let description = format!(
            "能力：{}\n风险等级：R3\n目标：{}\n来源：{}\n\n拒绝、超时或关闭审批窗口都会阻止实际执行。",
            descriptor.id,
            target,
            context.source.as_str()
        );
        let approved = self
            .approval_manager
            .request_approval_for_invocation(
                &context.request_id,
                request_type,
                title,
                description.clone(),
            )
            .map_err(|error| format!("审批请求失败：{error}"))?;
        // Keep agent_local as the sole interactive approval surface. The
        // durable Dashboard request is created only after local approval and
        // is immediately resolved with the same decision.
        let remote_approval_id = if approved
            && should_sync_remote_approval(self.options.mode(), descriptor)
        {
            let agent_id = crate::api::client::load_agent_state(&self.options.state_path)?.agent_id;
            let args_digest = policy::args_digest(input)?;
            let generation = policy::approval_generation(descriptor.contract_generation.as_deref());
            Some(crate::approval::remote::create_approval(
                &self.options,
                &agent_id,
                &context.request_id,
                &descriptor.id,
                &descriptor.version,
                &descriptor.source,
                policy::effective_risk_level(&descriptor.id, &descriptor.risk_level),
                input,
                &description,
                &args_digest,
                generation,
                120,
            )?)
        } else {
            None
        };
        if let Some(approval_id) = remote_approval_id.as_deref() {
            match crate::approval::remote::decide_approval(
                &self.options,
                approval_id,
                approved,
                &context.request_id,
            )? {
                crate::approval::remote::DecisionSync::Synced => {}
                crate::approval::remote::DecisionSync::Queued => self.approval_manager.add_log(
                    "warn",
                    &format!(
                        "审批结果已写入本地 outbox，等待 Dashboard 重放: {}",
                        approval_id
                    ),
                ),
            }
        }
        if approved {
            Ok(remote_approval_id.map(ApprovalProof::Approval))
        } else {
            Err(format!("高风险能力 {} 未获批准，未执行任何删除", descriptor.id).into())
        }
    }

    fn filesystem_delete(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let raw_path = input
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if raw_path.is_empty() {
            return Err("path is required".into());
        }
        let target =
            fs::canonicalize(raw_path).map_err(|error| format!("无法解析删除目标：{error}"))?;
        validate_delete_target(&target)?;
        let metadata = fs::metadata(&target)?;
        let recursive = input
            .get("recursive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (items, bytes) = delete_target_stats(&target, metadata.is_dir())?;
        if metadata.is_dir() && !recursive {
            return Err("目标是目录；必须显式 recursive=true 才能删除目录".into());
        }
        if items > 10_000 {
            return Err("为避免误删，单次删除最多允许 10000 个文件系统项".into());
        }
        if !input
            .get("permanent")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Ok(json!({
                "ok": false,
                "preview": true,
                "requires_permanent_confirmation": true,
                "path": target.to_string_lossy(),
                "is_directory": metadata.is_dir(),
                "items": items,
                "bytes": bytes,
                "message": "这是删除预览；再次调用时需传 permanent=true，并重新经过审批"
            }));
        }
        if metadata.is_dir() {
            fs::remove_dir_all(&target)?;
        } else {
            fs::remove_file(&target)?;
        }
        Ok(json!({
            "ok": true,
            "deleted": true,
            "path": target.to_string_lossy(),
            "items": items,
            "bytes": bytes
        }))
    }

    fn build_workspace(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let request: WorkspaceBuildRequest = serde_json::from_value(input)?;
        if request.target_path.trim().is_empty() {
            return Err("target_path is required".into());
        }
        launch_workspace_build(&request)
    }

    fn workspace_status(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let request: ProjectWorkspaceRequest = serde_json::from_value(input)?;
        inspect_project_workspace(
            &request.path,
            request.engine_type.as_deref(),
            request.engine_version.as_deref(),
        )
    }

    fn workspace_open(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let request: ProjectWorkspaceRequest = serde_json::from_value(input)?;
        launch_project_workspace(
            &request.path,
            request.engine_type.as_deref(),
            request.engine_version.as_deref(),
        )
    }

    fn remote_connect(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let request: RemoteConnectRequest = serde_json::from_value(input)?;
        launch_remote_connection(&request, &self.options.state_path)
    }

    fn plugin_manifest(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let plugin_id = input
            .get("plugin_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .trim();
        if plugin_id.is_empty() {
            return Err("plugin_id is required".into());
        }
        match find_plugin(plugin_id)? {
            Some(item)
                if control_plane_provider::available(&self.options)
                    || item.availability != "control_plane" =>
            {
                Ok(json!({ "plugin": item }))
            }
            None => Err(format!("plugin not found: {plugin_id}").into()),
            Some(_) => Err(format!("plugin not found: {plugin_id}").into()),
        }
    }

    fn test_svn_connection(&self, _input: Value) -> Result<Value, Box<dyn Error>> {
        test_connection()
    }

    fn plugin_invoke(
        &self,
        context: &InvocationContext,
        input: Value,
    ) -> Result<Value, Box<dyn Error>> {
        self.invoke(context, "plugin.invoke", input)
    }

    fn review_broker_write(
        &self,
        context: &InvocationContext,
        catalog: &CapabilityCatalog,
        parent: &CapabilityRegistration,
        input: &Value,
    ) -> Result<Option<crate::capability::capability_broker::ApprovedWrite>, Box<dyn Error>> {
        let Some(write) = prepare_broker_write(context, catalog, parent, input)? else {
            return Ok(None);
        };
        if context.source == crate::capability::types::InvocationSource::ChannelAction {
            return Ok(Some(write));
        }
        let reviewed_input = serde_json::to_string_pretty(&write.input)?;
        let approved = self
            .approval_manager
            .request_explicit_capability_approval_for_invocation(
                &context.request_id,
                &parent.descriptor.id,
                format!("审批外部写入：{}", parent.descriptor.name),
                format!(
                    "父操作：{}\n提供方：{}@{}\n外部操作：{}\n\n{}",
                    parent.descriptor.id,
                    write.provider,
                    write.version,
                    write.capability,
                    reviewed_input
                ),
            )?;
        if !approved {
            return Err("外部写入未获批准".into());
        }
        crate::capability::plugin::scheduler::check_cancelled()?;
        Ok(Some(write))
    }

    fn capability_broker_env(
        &self,
        context: &InvocationContext,
        plugin: &PluginRegistryItem,
        capability_id: &str,
        approved_write: Option<crate::capability::capability_broker::ApprovedWrite>,
    ) -> Result<
        (
            Option<crate::capability::capability_broker::CapabilityBrokerSession>,
            Vec<(String, String)>,
        ),
        Box<dyn Error>,
    > {
        if plugin.capability_dependencies.is_empty() {
            return Ok((None, Vec::new()));
        }

        let plugin_id = plugin.id.clone();
        let parent_capability = capability_id.to_string();
        let parent_context = context.clone();
        let parent_control = crate::capability::plugin::scheduler::current_control();
        let gateway = self.clone();
        let write_available = std::sync::atomic::AtomicBool::new(true);
        let dispatch: crate::capability::capability_broker::Dispatcher =
            Arc::new(move |child_capability, child_input, broker_call_id| {
                let _parent_slot = crate::capability::plugin::scheduler::suspend(
                    &parent_context.request_id,
                    parent_control.clone(),
                );
                let mut child_context = parent_context.clone();
                child_context.plugin_control = parent_control.clone();
                child_context.source = crate::capability::types::InvocationSource::Plugin;
                child_context.transport = crate::capability::types::InvocationTransport::Internal;
                child_context.principal = format!("plugin:{plugin_id}");
                child_context.delegated_user_id.clear();
                child_context.ai_client_id.clear();
                child_context.session_id_hash.clear();
                child_context.request_id = format!(
                    "{}:{}:{}",
                    parent_context.request_id, parent_capability, broker_call_id
                );
                child_context.record_agent_core_run = false;
                child_context.expected_capability_revision = None;
                child_context.approved_broker_write = None;
                if let Some(write) = &approved_write {
                    if write.capability == child_capability && write.input == child_input {
                        if !write_available.swap(false, std::sync::atomic::Ordering::AcqRel) {
                            return Err("本次批准的外部写入已使用".into());
                        }
                        child_context.approved_broker_write = Some(write.clone());
                    }
                }
                if parent_context.source == crate::capability::types::InvocationSource::Channel {
                    return Err("CHANNEL_PLUGIN_DELEGATION_NOT_ALLOWED".to_string());
                }
                if parent_context.source
                    == crate::capability::types::InvocationSource::ChannelAction
                {
                    let grant = parent_context
                        .channel_action_grant
                        .as_ref()
                        .ok_or_else(|| "CHANNEL_ACTION_GRANT_REQUIRED".to_string())?;
                    crate::channels::stream::supervisor::verify_channel_action_grant(
                        grant,
                        &parent_capability,
                        &json!({"reply":child_input.clone()}),
                    )
                    .map_err(|error| error.to_string())?;
                }
                child_context.capability_chain = parent_context.capability_chain.clone();
                child_context
                    .capability_chain
                    .push(parent_capability.clone());
                gateway
                    .invoke(&child_context, child_capability, child_input)
                    .map_err(|error| error.to_string())
            });

        let mut chain = context.capability_chain.clone();
        chain.push(capability_id.to_string());
        let session = crate::capability::capability_broker::CapabilityBrokerSession::start(
            &plugin.id,
            capability_id,
            &context.request_id,
            &plugin.capability_dependencies,
            chain,
            Duration::from_secs(600),
            dispatch,
        )?;
        let env = session
            .as_ref()
            .map(|session| {
                vec![
                    (
                        crate::capability::capability_broker::BROKER_URL_ENV.to_string(),
                        session.url.clone(),
                    ),
                    (
                        crate::capability::capability_broker::BROKER_TOKEN_ENV.to_string(),
                        session.token.clone(),
                    ),
                ]
            })
            .unwrap_or_default();
        Ok((session, env))
    }

    fn trusted_dashboard_url(&self) -> Option<String> {
        self.options
            .mode()
            .control_plane_enabled()
            .then(|| self.options.api_base())
    }

    fn publish_software_release(
        &self,
        context: &InvocationContext,
        input: Value,
        approval_proof: Option<&ApprovalProof>,
    ) -> Result<Value, Box<dyn Error>> {
        let mut request = serde_json::from_value::<
            crate::api::distribution::SoftwareReleasePublishRequest,
        >(input)?;
        if !request.confirmed {
            return Err("发布软件版本前必须获得用户明确确认".into());
        }
        request.product_id = request.product_id.trim().to_ascii_lowercase();
        request.channel = request.channel.trim().to_ascii_lowercase();
        request.platform = request.platform.trim().to_ascii_lowercase();
        request.architecture = request.architecture.trim().to_ascii_lowercase();
        request.package_type = request.package_type.trim().to_ascii_lowercase();
        request.expected_sha256 = request.expected_sha256.trim().to_ascii_lowercase();
        validate_distribution_publish_request(&request)?;
        validate_mcp_capability_workspace(
            context,
            "distribution.release.publish",
            &serde_json::json!({ "workspace_root": request.workspace_root.clone() }),
        )?;
        let verified = verify_inspection_receipt(context, &request)?;
        consume_inspection_receipt(&verified)?;
        request.artifact_path = verified.artifact_path.to_string_lossy().to_string();
        let access = crate::api::oauth::platform_access_token(
            &self.options,
            crate::api::oauth::RELEASE_MANAGE_SCOPE,
        )?;
        let agent_id = crate::api::client::load_agent_state(&self.options.state_path)?.agent_id;
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10 * 60))
            .build()?;
        crate::api::distribution::publish_software_release_with_artifact(
            &client,
            &self.options.api_base(),
            &agent_id,
            &access.token,
            &request,
            verified.file,
            verified.size,
            verified.file_name,
            approval_proof,
        )
    }

    fn test_skill_candidate(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let (id, version) = authoring_identity(&input)?;
        let workspace = input["workspace_root"]
            .as_str()
            .ok_or("workspace_root required")?
            .to_string();
        let options = self.options.clone();
        let worker_status = Arc::clone(&self.worker_status);
        crate::app::commands::with_skill_location(Some(&workspace), || {
            let capability_facts = crate::skill::capability_facts_from_gateway(
                &options,
                worker_status,
                &InvocationContext::new(
                    crate::capability::types::InvocationSource::Mcp,
                    "authoring-test",
                ),
            )
            .map_err(|error| error.to_string())?;
            let result = crate::skill::authoring::test(&id, &version, &capability_facts)
                .map_err(|error| authoring_operation_error("skill", "test", error).to_string())?;
            let details = serde_json::to_value(result).map_err(|error| error.to_string())?;
            Ok(crate::extension_authoring::success("skill", details))
        })
        .map_err(|error| -> Box<dyn Error> { error.into() })
    }

    fn test_extension_candidate(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let kind = input
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let (id, version) = authoring_identity(&input)?;
        match kind {
            "skill" => {
                let mut skill_input = input;
                skill_input["id"] = json!(id);
                skill_input["version"] = json!(version);
                self.test_skill_candidate(skill_input)
            }
            "plugin" => {
                let result = crate::plugin_authoring::test(&id, &version)
                    .map_err(|error| authoring_operation_error("plugin", "test", error))?;
                let report = result.test_report.clone().unwrap_or_else(|| {
                    json!({
                        "manifest": "passed",
                        "dependencies": "passed",
                        "package": "passed",
                        "runtime": { "state": "skipped" },
                        "lifecycle": { "state": "passed" }
                    })
                });
                Ok(json!({
                    "kind": "plugin",
                    "id": id,
                    "version": version,
                    "state": "passed",
                    "checks": {
                        "manifest": "passed",
                        "dependencies": "passed",
                        "package": "passed",
                        "development_registration": "passed",
                        "runtime": report.get("runtime").cloned().unwrap_or(Value::Null),
                        "lifecycle": report.get("lifecycle").cloned().unwrap_or(Value::Null),
                        "cleanup": report.get("cleanup").cloned().unwrap_or(Value::Null)
                    },
                    "result": result,
                    "report": report
                }))
            }
            "workflow" => {
                let capabilities = self.list_capabilities(&InvocationContext::local_http())?;
                let result = crate::workflow::test_authoring_candidate_with_capabilities(
                    &id,
                    &version,
                    &capabilities,
                )
                .map_err(|error| authoring_operation_error("workflow", "test", error))?;
                Ok(json!({
                    "kind": "workflow",
                    "id": id,
                    "version": version,
                    "state": "passed",
                    "checks": result.test_report.get("checks").cloned().unwrap_or(Value::Null),
                    "result": result
                }))
            }
            _ => Err(crate::extension_authoring::blocked_error(
                "unknown",
                vec![crate::extension_authoring::blocker(
                    "invalid_extension_kind",
                    "test",
                    "kind must be plugin, skill or workflow",
                    "使用 kind=plugin、kind=skill 或 kind=workflow 重新调用 extension.test",
                    false,
                )],
                Vec::new(),
                Vec::new(),
            )),
        }
    }

    fn submit_skill_candidate(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let (id, version) = authoring_identity(&input)?;
        let scope: Option<crate::api::distribution::WorkbenchSubmissionScope> = input
            .get("scope")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?;
        let draft = crate::skill::authoring::read(&id, &version)?;
        if draft.tested_at.is_none() {
            return Err("Skill 候选包尚未完成测试".into());
        }
        if draft.confirmed_at.is_none() {
            crate::skill::authoring::confirm(&id, &version)?;
        }
        let agent_id = self.load_paired_agent()?;
        Ok(serde_json::to_value(
            crate::skill::authoring::submit_with_scope(
                &self.options,
                &agent_id,
                &id,
                &version,
                scope.as_ref(),
            )?,
        )?)
    }

    fn skill_submission_status(&self) -> Result<Value, Box<dyn Error>> {
        let agent_id = self.load_paired_agent()?;
        let access = crate::api::oauth::platform_access_token(
            &self.options,
            crate::api::oauth::CREATIVE_SUBMIT_SCOPE,
        )?;
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()?;
        Ok(
            json!({ "items": crate::api::distribution::skill_submissions(
            &client, &self.options.api_base(), &agent_id, &access.token
        )? }),
        )
    }

    fn test_plugin_candidate(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let (id, version) = authoring_identity(&input)?;
        match crate::plugin_authoring::test(&id, &version) {
            Ok(result) => Ok(crate::extension_authoring::success(
                "plugin",
                serde_json::to_value(result)?,
            )),
            Err(error) => Err(authoring_operation_error("plugin", "test", error)),
        }
    }

    fn submit_plugin_candidate(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let (id, version) = authoring_identity(&input)?;
        let scope: Option<crate::api::distribution::WorkbenchSubmissionScope> = input
            .get("scope")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?;
        let draft = crate::plugin_authoring::read(&id, &version)?;
        if draft.tested_at.is_none() {
            return Err("插件候选包尚未完成测试".into());
        }
        if draft.confirmed_at.is_none() {
            crate::plugin_authoring::confirm(&id, &version)?;
        }
        let agent_id = self.load_paired_agent()?;
        Ok(serde_json::to_value(
            crate::plugin_authoring::submit_with_scope(
                &self.options,
                &agent_id,
                &id,
                &version,
                scope.as_ref(),
            )?,
        )?)
    }

    fn submit_workflow_candidate(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let (id, version) = authoring_identity(&input)?;
        let scope: Option<crate::api::distribution::WorkbenchSubmissionScope> = input
            .get("scope")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?;
        let agent_id = self.load_paired_agent()?;
        Ok(serde_json::to_value(
            crate::workflow::submit_authoring_candidate_with_scope(
                &self.options,
                &agent_id,
                &id,
                &version,
                scope.as_ref(),
            )?,
        )?)
    }

    fn workflow_submission_status(&self) -> Result<Value, Box<dyn Error>> {
        let agent_id = self.load_paired_agent()?;
        let access = crate::api::oauth::platform_access_token(
            &self.options,
            crate::api::oauth::CREATIVE_SUBMIT_SCOPE,
        )?;
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()?;
        crate::api::distribution::workflow_submissions(
            &client,
            &self.options.api_base(),
            &agent_id,
            &access.token,
        )
    }

    fn plugin_submission_status(&self) -> Result<Value, Box<dyn Error>> {
        let agent_id = self.load_paired_agent()?;
        let access = crate::api::oauth::platform_access_token(
            &self.options,
            crate::api::oauth::CREATIVE_SUBMIT_SCOPE,
        )?;
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()?;
        Ok(
            json!({ "items": crate::api::distribution::plugin_submissions(
            &client, &self.options.api_base(), &agent_id, &access.token
        )? }),
        )
    }

    fn extension_review_queue(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let agent_id = self.load_paired_agent()?;
        let access = crate::api::oauth::platform_access_token(
            &self.options,
            crate::api::oauth::RELEASE_MANAGE_SCOPE,
        )?;
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()?;
        crate::api::distribution::extension_review_queue(
            &client,
            &self.options.api_base(),
            &agent_id,
            &access.token,
            &input,
        )
    }

    fn extension_review_get(&self, input: Value) -> Result<Value, Box<dyn Error>> {
        let (kind, id) = extension_review_identity(&input)?;
        let agent_id = self.load_paired_agent()?;
        let access = crate::api::oauth::platform_access_token(
            &self.options,
            crate::api::oauth::RELEASE_MANAGE_SCOPE,
        )?;
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()?;
        crate::api::distribution::extension_review_get(
            &client,
            &self.options.api_base(),
            &agent_id,
            &access.token,
            &kind,
            &id,
        )
    }

    fn extension_review_decide(
        &self,
        input: Value,
        approval_proof: Option<&ApprovalProof>,
    ) -> Result<Value, Box<dyn Error>> {
        let (kind, id) = extension_review_identity(&input)?;
        let artifact_id = input
            .get("artifact_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let action = input
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let note = input
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if artifact_id.is_empty() {
            return Err("artifact_id is required".into());
        }
        if !matches!(action, "approve_publish" | "changes_requested" | "rejected") {
            return Err("action must be approve_publish, changes_requested, or rejected".into());
        }
        if matches!(action, "changes_requested" | "rejected") && note.is_empty() {
            return Err("note is required for changes_requested or rejected".into());
        }
        if note.chars().count() > 4000 {
            return Err("note is too long".into());
        }
        let agent_id = self.load_paired_agent()?;
        let access = crate::api::oauth::platform_access_token(
            &self.options,
            crate::api::oauth::RELEASE_MANAGE_SCOPE,
        )?;
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        crate::api::distribution::extension_review_decide(
            &client,
            &self.options.api_base(),
            &agent_id,
            &access.token,
            &kind,
            &id,
            artifact_id,
            action,
            note,
            approval_proof,
        )
    }

    fn load_paired_agent(&self) -> Result<String, Box<dyn Error>> {
        let state = crate::api::client::load_agent_state(&self.options.state_path)?;
        if state.agent_id.trim().is_empty() || state.credential.trim().is_empty() {
            return Err("HiMind 账号尚未授权".into());
        }
        self.options.set_agent_credential(&state.credential);
        Ok(state.agent_id)
    }

    /// 市场能力的授权要求比工作台能力更宽松：本地与 GitHub 扩展源不依赖工作台，
    /// 所以未授权时也要能搜索和安装它们。工作台来源所需的授权由市场侧在计划里
    /// 明确记为 blocked_reasons，而不是在这里一刀切地把整个市场关掉。
    fn paired_agent_id(&self) -> String {
        match crate::api::client::load_agent_state(&self.options.state_path) {
            Ok(state) => {
                self.options.set_agent_credential(&state.credential);
                state.agent_id
            }
            Err(_) => String::new(),
        }
    }
}

fn capability_catalog_generation(capabilities: &[CapabilityDescriptor]) -> String {
    let mut hasher = Sha256::new();
    for capability in capabilities {
        for field in [
            capability.id.as_bytes(),
            capability.version.as_bytes(),
            capability.name.as_bytes(),
            capability.description.as_bytes(),
            capability.source.as_bytes(),
            capability.contract_source.as_bytes(),
            capability
                .contract_generation
                .as_deref()
                .unwrap_or_default()
                .as_bytes(),
        ] {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field);
        }
        if let Ok(schema) = serde_json::to_vec(&capability.input_schema) {
            hasher.update((schema.len() as u64).to_le_bytes());
            hasher.update(schema);
        }
    }
    format!("sha256:{:x}", hasher.finalize())
}

fn capability_catalog_filter_generation(
    query: &str,
    group: &str,
    surface: &str,
    availability: &str,
    source: &str,
) -> String {
    let mut hasher = Sha256::new();
    for field in [query, group, surface, availability, source] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    format!("sha256:{:x}", hasher.finalize())
}

fn format_capability_catalog_cursor(
    generation: &str,
    filter_generation: &str,
    offset: usize,
) -> String {
    format!("generation:{generation}|filter:{filter_generation}|offset:{offset}")
}

fn parse_capability_catalog_cursor(
    cursor: Option<&str>,
    generation: &str,
    filter_generation: &str,
) -> Result<usize, Box<dyn Error>> {
    let Some(cursor) = cursor else {
        return Ok(0);
    };
    let Some(cursor) = cursor.strip_prefix("generation:") else {
        return Err("invalid capability catalog cursor".into());
    };
    let Some((cursor_generation, cursor)) = cursor.split_once("|filter:") else {
        return Err("invalid capability catalog cursor".into());
    };
    let Some((cursor_filter, offset)) = cursor.split_once("|offset:") else {
        return Err("invalid capability catalog cursor".into());
    };
    if cursor_generation != generation || cursor_filter != filter_generation {
        return Err("capability catalog cursor is stale; request the first page again".into());
    }
    offset
        .parse::<usize>()
        .map_err(|_| "invalid capability catalog cursor".into())
}

fn is_svn_admin_capability(capability_id: &str) -> bool {
    matches!(
        capability_id,
        "svn.user.provision"
            | "svn.project.repository.create"
            | "svn.project.repository.exhibits-access.ensure"
            | "svn.exhibit.repository-path.create"
            | "svn.exhibit.repository.initialize"
            | "svn.exhibit.repository.clone"
            | "svn.project.repository.acl.preview"
            | "svn.project.repository.acl.apply"
            | "svn.project.repository.acl.reconcile"
            | "svn.project.repository.archive"
            | "svn.exhibit.repository.restore"
            | "svn.project.repository.prune"
            | "svn.project.repository.archive-drill"
    )
}

fn is_task_scoped_capability(capability_id: &str) -> bool {
    capability_id == "svn.exhibit.repository.initialize-template"
}

/// Template writes use the signed-in user's SVN account, but the target path
/// and ACL are prepared centrally. Keep this capability task-scoped so an MCP,
/// Tauri or local HTTP caller cannot guess a repository ID and bypass Edge.
fn is_edge_prepared_template_invocation(context: &InvocationContext, input: &Value) -> bool {
    if context.source != crate::capability::types::InvocationSource::DashboardWorker {
        return false;
    }
    let task_type = context
        .business_context
        .get("task_type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if task_type != "exhibit_repository_initialize_template" {
        return false;
    }
    if context
        .business_context
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some("dashboard")
    {
        return false;
    }
    let task_id = context
        .business_context
        .get("task_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let context_prerequisite_task_id = context
        .business_context
        .get("prerequisite_task_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let prerequisite_task_id = input
        .get("prerequisite_task_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let svn_username = input
        .get("svn_username")
        .and_then(Value::as_str)
        .unwrap_or_default();
    !task_id.trim().is_empty()
        && !prerequisite_task_id.trim().is_empty()
        && !svn_username.trim().is_empty()
        && prerequisite_task_id.trim() == context_prerequisite_task_id.trim()
}

fn project_acl_entry_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": { "type": "string" },
            "username": { "type": "string" },
            "access": { "type": "string" }
        },
        "required": ["path", "username", "access"],
        "additionalProperties": false
    })
}

fn project_acl_preview_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "plan_id": { "type": "string" },
            "project_id": { "type": "string" },
            "managed_paths": { "type": ["array", "null"], "items": { "type": "string" } },
            "desired_entries": { "type": ["array", "null"], "items": project_acl_entry_schema() },
            "repository_access": { "type": "string" }
        },
        "required": ["plan_id", "project_id"],
        "additionalProperties": false
    })
}

fn project_acl_apply_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "plan_id": { "type": "string" },
            "project_id": { "type": "string" },
            "managed_paths": { "type": ["array", "null"], "items": { "type": "string" } },
            "desired_entries": { "type": ["array", "null"], "items": project_acl_entry_schema() },
            "expected_current_digest": { "type": "string" },
            "repository_access": { "type": "string" }
        },
        "required": ["plan_id", "project_id", "expected_current_digest"],
        "additionalProperties": false
    })
}

fn project_acl_reconcile_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "project_id": { "type": "string" },
            "managed_paths": { "type": ["array", "null"], "items": { "type": "string" } },
            "desired_entries": { "type": ["array", "null"], "items": project_acl_entry_schema() },
            "repository_access": { "type": "string" }
        },
        "required": ["project_id"],
        "additionalProperties": false
    })
}

fn authoring_operation_error(
    kind: &str,
    stage: &str,
    error: impl std::fmt::Display,
) -> Box<dyn Error> {
    let message = error.to_string();
    let normalized = message.to_ascii_lowercase();
    let (code, remediation) = if normalized.contains("依赖")
        || normalized.contains("missing required")
        || normalized.contains("not found")
    {
        (
            "extension_dependency_missing",
            "补齐 Manifest 声明的必需 Capability/插件依赖，或调整为可选依赖后重试",
        )
    } else if normalized.contains("清理") || normalized.contains("恢复") {
        (
            "extension_cleanup_failed",
            "检查客户端注册目录、Agent Store 和插件注册表的写权限，清理残留后重试",
        )
    } else if normalized.contains("运行时") || normalized.contains("runtime") {
        (
            "extension_runtime_contract_failed",
            "修复插件 JSON-RPC/stdio 入口或测试输入后重新构建候选包",
        )
    } else if normalized.contains("候选") || normalized.contains("draft") {
        (
            "extension_candidate_invalid",
            "重新执行校验和打包，并确认候选包路径、Manifest 与 SHA-256 一致",
        )
    } else {
        (
            "extension_operation_failed",
            "根据 blockers.message 修复对应阶段后重新调用 extension.test",
        )
    };
    crate::extension_authoring::operation_error_with_code(kind, stage, code, message, remediation)
}

fn validate_delete_target(target: &Path) -> Result<(), Box<dyn Error>> {
    if target.parent().is_none() || target == target.parent().unwrap_or(target) {
        return Err("禁止删除磁盘根目录".into());
    }
    let target_key = target.to_string_lossy().to_ascii_lowercase();
    let mut protected = vec![crate::store::paths::agent_home()];
    // 数据搬走以后安装根仍然属于 Agent（程序、运行时、信任根），删除同样要拒绝。
    let install_root = crate::store::paths::shared_agent_root();
    if !protected.iter().any(|root| install_root.starts_with(root)) {
        protected.push(install_root);
    }
    for variable in [
        "SystemRoot",
        "ProgramFiles",
        "ProgramData",
        "ProgramFiles(x86)",
    ] {
        if let Ok(value) = std::env::var(variable) {
            if !value.trim().is_empty() {
                protected.push(std::path::PathBuf::from(value));
            }
        }
    }
    if let Ok(executable) = std::env::current_exe() {
        if let Some(parent) = executable.parent() {
            protected.push(parent.to_path_buf());
        }
    }
    if protected.into_iter().any(|root| {
        let root_key = root
            .canonicalize()
            .unwrap_or(root)
            .to_string_lossy()
            .to_ascii_lowercase();
        target_key == root_key
            || target_key.starts_with(&(root_key + std::path::MAIN_SEPARATOR.to_string().as_str()))
    }) {
        return Err("禁止删除系统目录、Agent 数据目录或 Agent 安装目录".into());
    }
    Ok(())
}

fn delete_target_stats(target: &Path, is_directory: bool) -> Result<(usize, u64), Box<dyn Error>> {
    if !is_directory {
        return Ok((1, fs::metadata(target)?.len()));
    }
    let mut items = 0usize;
    let mut bytes = 0u64;
    for entry in walkdir::WalkDir::new(target).follow_links(false) {
        let entry = entry?;
        items = items.saturating_add(1);
        if items > 10_000 {
            break;
        }
        if entry.file_type().is_file() {
            bytes = bytes.saturating_add(entry.metadata()?.len());
        }
    }
    Ok((items, bytes))
}

fn workbench_submission_schema() -> Value {
    let mut schema = authoring_identity_schema();
    schema["properties"]["scope"] = json!({
        "type": "object", "additionalProperties": false,
        "properties": {
            "review_department_id": {"type": "string"},
            "audience": {
                "type": "object", "additionalProperties": false,
                "properties": {
                    "mode": {"type": "string", "enum": ["organization", "restricted"]},
                    "user_ids": {"type": "array", "maxItems": 500, "items": {"type": "string"}},
                    "department_ids": {"type": "array", "maxItems": 500, "items": {"type": "string"}}
                }, "required": ["mode"]
            }
        }, "required": ["audience"]
    });
    schema
}

fn authoring_identity_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "id": { "type": "string" }, "version": { "type": "string" } },
        "required": ["id", "version"],
        "additionalProperties": false
    })
}

fn require_extension_authoring_host(context: &InvocationContext) -> Result<(), Box<dyn Error>> {
    if context.plugin_conversation
        || context.principal.starts_with("plugin:")
        || !matches!(
            context.source,
            crate::capability::types::InvocationSource::Mcp
                | crate::capability::types::InvocationSource::Tauri
                | crate::capability::types::InvocationSource::Cli
                | crate::capability::types::InvocationSource::LocalHttp
        )
    {
        return Err("EXTENSION_AUTHORING_HOST_REQUIRED".into());
    }
    Ok(())
}

fn authoring_workspace_identity_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string", "minLength": 1 },
            "version": { "type": "string", "minLength": 1 },
            "workspace_root": { "type": "string", "minLength": 1 },
            "candidate_sha256": { "type": "string", "pattern": "^[0-9a-fA-F]{64}$" }
        },
        "required": ["id", "version", "workspace_root", "candidate_sha256"],
        "additionalProperties": false
    })
}

fn validate_operation_workspace(
    context: &InvocationContext,
    input: &Value,
) -> Result<PathBuf, Box<dyn Error>> {
    validate_extension_tool_workspace(input)?;
    let requested = input
        .get("workspace_root")
        .and_then(Value::as_str)
        .ok_or("workspace_root is required")?
        .trim();
    let requested = Path::new(requested).canonicalize()?;
    let session = Path::new(&context.trusted_workspace_ref).canonicalize()?;
    if requested != session {
        return Err("EXTENSION_WORKSPACE_CONTEXT_MISMATCH".into());
    }
    Ok(requested)
}

fn ensure_candidate_workspace(
    kind: &str,
    id: &str,
    version: &str,
    input: &Value,
) -> Result<crate::app::extension_lifecycle::CandidateGuard, Box<dyn Error>> {
    let candidate_lock = crate::app::extension_lifecycle::candidate_lock(kind, id)?;
    let requested = input
        .get("workspace_root")
        .and_then(Value::as_str)
        .ok_or("workspace_root is required")?;
    let requested = Path::new(requested).canonicalize()?;
    let actual = match kind {
        "plugin" => crate::plugin_authoring::read(id, version)?
            .workspace_path
            .ok_or("plugin candidate has no workspace identity")?,
        "skill" => {
            let location = requested.to_string_lossy().to_string();
            crate::app::commands::with_skill_location(Some(&location), || {
                let draft = crate::skill::authoring::read(id, version)
                    .map_err(|error| error.to_string())?;
                draft
                    .workspace_path
                    .ok_or_else(|| "skill candidate has no workspace identity".to_string())
            })
            .map_err(|error| -> Box<dyn Error> { error.into() })?
        }
        "workflow" => crate::workflow::read_authoring_draft(id, version)?
            .authoring_workspace_root()
            .to_path_buf(),
        _ => return Err("unsupported authoring candidate kind".into()),
    };
    if actual.canonicalize()? != requested {
        return Err("candidate workspace does not match the selected workspace_root".into());
    }
    Ok(candidate_lock)
}

fn ensure_candidate_sha(
    kind: &str,
    id: &str,
    version: &str,
    input: &Value,
) -> Result<(), Box<dyn Error>> {
    let expected = input
        .get("candidate_sha256")
        .and_then(Value::as_str)
        .ok_or("candidate_sha256 is required")?
        .trim()
        .to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("candidate_sha256 must be a 64-character hexadecimal digest".into());
    }
    let actual = match kind {
        "plugin" => crate::plugin_authoring::read(id, version)?.candidate_sha256,
        "skill" => {
            let workspace = input
                .get("workspace_root")
                .and_then(Value::as_str)
                .ok_or("workspace_root is required")?
                .to_string();
            crate::app::commands::with_skill_location(Some(&workspace), || {
                crate::skill::authoring::read(id, version)
                    .map(|draft| draft.candidate_sha256)
                    .map_err(|error| error.to_string())
            })
            .map_err(|error| -> Box<dyn Error> { error.into() })?
        }
        "workflow" => crate::workflow::read_authoring_draft(id, version)?.candidate_sha256,
        _ => return Err("unsupported authoring candidate kind".into()),
    };
    if actual.eq_ignore_ascii_case(&expected) {
        Ok(())
    } else {
        Err("candidate SHA changed; save a new immutable candidate and retry".into())
    }
}

fn authoring_identity(input: &Value) -> Result<(String, String), Box<dyn Error>> {
    let id = input
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let version = input
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if id.is_empty() || version.is_empty() {
        return Err("id and version are required".into());
    }
    Ok((id, version))
}

fn extension_review_identity(input: &Value) -> Result<(String, String), Box<dyn Error>> {
    let kind = input
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !matches!(kind.as_str(), "skill" | "plugin") {
        return Err("kind must be skill or plugin".into());
    }
    let id = input
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if id.is_empty() || id.len() > 200 || id.contains('/') || id.contains('\\') {
        return Err("id is required and must be a review identifier".into());
    }
    Ok((kind, id))
}

fn should_record_agent_core_run(
    capability_id: &str,
    risk_level: &str,
    source: crate::capability::types::InvocationSource,
) -> bool {
    // The canvas polls many read-only capabilities while rendering. Recording
    // every poll creates a write-heavy audit stream that contends with the
    // actual work and eventually fills the local ledger. Keep audits for MCP,
    // CLI, workflows, schedulers, and all mutating calls; omit only local UI
    // reads.
    if policy::risk_rank(risk_level) <= policy::risk_rank("R1")
        && matches!(
            source,
            crate::capability::types::InvocationSource::LocalHttp
                | crate::capability::types::InvocationSource::Tauri
        )
    {
        return false;
    }
    !matches!(
        capability_id,
        "system.health"
            | "system.capability.search"
            | "system.capability.describe"
            | "system.capability.activate"
            | "system.capability.invoke"
    )
}

fn required_platform_scope(capability_id: &str) -> Option<&'static str> {
    match capability_id {
        "extension.skill.submission.submit"
        | "extension.skill.submission.status"
        | "extension.plugin.submission.submit"
        | "extension.plugin.submission.status"
        | "extension.workflow.submission.submit"
        | "extension.workflow.submission.status" => Some(crate::api::oauth::CREATIVE_SUBMIT_SCOPE),
        "extension.review.queue" | "extension.review.get" | "extension.review.decide" => {
            Some(crate::api::oauth::RELEASE_MANAGE_SCOPE)
        }
        "distribution.release.publish" | "extension.distribution.publish" => {
            Some(crate::api::oauth::RELEASE_MANAGE_SCOPE)
        }
        "workbench.context.resolve" | "workbench.work.summary.get" => {
            Some(crate::api::oauth::BUSINESS_CONTEXT_READ_SCOPE)
        }
        "workbench.project.context.get" | "workbench.business.project.get" => {
            Some(crate::api::oauth::BUSINESS_PROJECT_READ_SCOPE)
        }
        "workbench.exhibit.context.get" | "workbench.business.exhibit.get" => {
            Some(crate::api::oauth::BUSINESS_EXHIBIT_READ_SCOPE)
        }
        "workbench.business.project.list" => Some(crate::api::oauth::BUSINESS_PROJECT_READ_SCOPE),
        "workbench.business.project.create"
        | "workbench.business.project.update"
        | "workbench.business.project.delete" => {
            Some(crate::api::oauth::BUSINESS_PROJECT_WRITE_SCOPE)
        }
        "workbench.business.exhibit.list" => Some(crate::api::oauth::BUSINESS_EXHIBIT_READ_SCOPE),
        "workbench.business.exhibit.create"
        | "workbench.business.exhibit.update"
        | "workbench.business.exhibit.delete" => {
            Some(crate::api::oauth::BUSINESS_EXHIBIT_WRITE_SCOPE)
        }
        "workbench.business.project.managers.replace"
        | "workbench.business.project.owners.replace"
        | "workbench.business.exhibit.crew.replace"
        | "workbench.business.exhibit.crew.append"
        | "workbench.business.exhibit.crew.remove" => {
            Some(crate::api::oauth::BUSINESS_PEOPLE_WRITE_SCOPE)
        }
        "workbench.business.people.search" => Some(crate::api::oauth::BUSINESS_PEOPLE_READ_SCOPE),
        "workbench.business.requirement.list" | "workbench.business.requirement.get" => {
            Some(crate::api::oauth::BUSINESS_REQUIREMENT_READ_SCOPE)
        }
        "workbench.business.requirement.create"
        | "workbench.business.requirement.update"
        | "workbench.business.requirement.assignment.update"
        | "workbench.business.requirement.cancel"
        | "workbench.business.requirement.reopen"
        | "workbench.business.requirement.review"
        | "workbench.business.requirement.comment" => {
            Some(crate::api::oauth::BUSINESS_REQUIREMENT_WRITE_SCOPE)
        }
        "workbench.business.project.exhibit.attach"
        | "workbench.business.project.exhibit.detach" => {
            Some(crate::api::oauth::BUSINESS_PROJECT_WRITE_SCOPE)
        }
        "workbench.business.exhibit.workspace.get" => {
            Some(crate::api::oauth::BUSINESS_WORKSPACE_READ_SCOPE)
        }
        "workbench.business.exhibit.workspace.bind"
        | "workbench.business.exhibit.workspace.checkout" => {
            Some(crate::api::oauth::BUSINESS_WORKSPACE_WRITE_SCOPE)
        }
        "workbench.exhibit.script.import"
        | "workbench.exhibit.spec.publish"
        | "workbench.exhibit.artifact.upload"
        | "workbench.exhibit.intro.update" => Some(crate::api::oauth::BUSINESS_EXHIBIT_WRITE_SCOPE),
        "workbench.exhibit.script.get"
        | "workbench.exhibit.spec.get"
        | "workbench.exhibit.artifact.list" => Some(crate::api::oauth::BUSINESS_EXHIBIT_READ_SCOPE),
        "workbench.operation.get" => Some(crate::api::oauth::OPERATION_READ_SCOPE),
        "workbench.operation.cancel" => Some(crate::api::oauth::OPERATION_CANCEL_SCOPE),
        "workbench.knowledge.search" => Some(crate::api::oauth::KNOWLEDGE_SEARCH_SCOPE),
        "workbench.media.image.generate"
        | "workbench.media.image.edit"
        | "workbench.media.video.generate"
        | "workbench.media.audio.speech"
        | "workbench.media.audio.transcribe" => Some(crate::api::oauth::MEDIA_SUBMIT_SCOPE),
        "workbench.media.job.get" => Some(crate::api::oauth::MEDIA_READ_SCOPE),
        "workbench.media.job.cancel" => Some(crate::api::oauth::MEDIA_CANCEL_SCOPE),
        // 命名收敛 P5（worker-only SVN 集中管理能力，2026-10-12）：这批能力被
        // list_capabilities 的可见性过滤挡住，长期不在命名门禁的视野内。统一迁到 `svn.`
        // 边界，并把下划线改成连字符；Agent 侧保留调用侧别名，Dashboard 侧同一发布里
        // 双认新旧两名，等旧名在途任务排空后再删别名。
        "project.repository.create" => Some("svn.project.repository.create"),
        "project.repository.exhibits_access.ensure" => {
            Some("svn.project.repository.exhibits-access.ensure")
        }
        "exhibit.repository_path.create" => Some("svn.exhibit.repository-path.create"),
        "exhibit.repository.initialize" => Some("svn.exhibit.repository.initialize"),
        "exhibit.repository.initialize_template" => {
            Some("svn.exhibit.repository.initialize-template")
        }
        "exhibit.repository.clone" => Some("svn.exhibit.repository.clone"),
        "exhibit.repository.restore" => Some("svn.exhibit.repository.restore"),
        "project.repository.acl.preview" => Some("svn.project.repository.acl.preview"),
        "project.repository.acl.apply" => Some("svn.project.repository.acl.apply"),
        "project.repository.acl.reconcile" => Some("svn.project.repository.acl.reconcile"),
        "project.repository.archive" => Some("svn.project.repository.archive"),
        "project.repository.archive_drill" => Some("svn.project.repository.archive-drill"),
        "project.repository.prune" => Some("svn.project.repository.prune"),
        _ => None,
    }
}

/// Populate the contract fields that are shared by HTTP, Tauri, Dashboard
/// Worker and MCP consumers.  Keeping this derivation next to the Gateway
/// registry prevents each adapter from inventing its own notion of a long
/// task, retry safety or Dashboard route.
fn apply_registry_metadata(descriptor: &mut CapabilityDescriptor, handler: &CapabilityHandler) {
    let id = descriptor.id.as_str();
    let trusted_local_authoring = is_trusted_local_authoring_capability(descriptor, handler);
    descriptor.required_scope = required_platform_scope(id).map(str::to_string);
    descriptor.dashboard_route = dashboard_route_for(id);
    descriptor.dashboard_provider = is_dashboard_provider_handler(handler);

    let long_running = matches!(
        handler,
        CapabilityHandler::WorkspaceBuild
            | CapabilityHandler::SvnWorkspaceCheckout
            | CapabilityHandler::InnerAdminSyncExhibits
            | CapabilityHandler::UploadCode
            | CapabilityHandler::UploadPlaceholder
            | CapabilityHandler::SmbUpload
            | CapabilityHandler::SvnExhibitRepositoryImportLocal
            | CapabilityHandler::DashboardExhibitWorkspaceCheckout
            | CapabilityHandler::SoftwareDistributionPublish
            | CapabilityHandler::MediaSubmit(_, _)
            | CapabilityHandler::MediaJobCancel
            | CapabilityHandler::MediaVideoGenerateLocal
            | CapabilityHandler::MediaJobWaitLocal
    );
    descriptor.execution_mode = if long_running { "long_running" } else { "sync" }.to_string();
    descriptor.supports_progress = long_running;
    descriptor.supports_cancel = matches!(
        handler,
        CapabilityHandler::WorkspaceBuild
            | CapabilityHandler::SvnWorkspaceCheckout
            | CapabilityHandler::InnerAdminSyncExhibits
            | CapabilityHandler::UploadCode
            | CapabilityHandler::UploadPlaceholder
            | CapabilityHandler::SmbUpload
            | CapabilityHandler::SvnExhibitRepositoryImportLocal
            | CapabilityHandler::MediaSubmit(_, _)
            | CapabilityHandler::MediaJobCancel
            | CapabilityHandler::MediaJobCancelLocal
            | CapabilityHandler::MediaVideoGenerateLocal
            | CapabilityHandler::DashboardExhibitWorkspaceCheckout
    );
    descriptor.approval_required =
        policy::risk_rank(policy::effective_risk_level(id, &descriptor.risk_level))
            >= policy::risk_rank("R3")
            || policy::is_destructive_capability(id)
            || matches!(handler, CapabilityHandler::DownstreamMcp(_))
            || (matches!(handler, CapabilityHandler::PluginCapability(_))
                && !matches!(
                    descriptor.risk_level.trim().to_ascii_uppercase().as_str(),
                    "READ_ONLY" | "R1"
                )
                && !trusted_local_authoring)
            || matches!(
                handler,
                CapabilityHandler::SoftwareDistributionPublish
                    | CapabilityHandler::ExtensionReviewDecide
                    | CapabilityHandler::MissionAttemptHistory
                    // 从市场装能力会写入本机磁盘，属于"改变我这台机器"的操作，
                    // 必须有人确认，不能由模型单方面批准。
                    | CapabilityHandler::MarketInstall
                    | CapabilityHandler::AssetPack("install" | "catalog.install")
                    | CapabilityHandler::PluginCandidateActivate
                    | CapabilityHandler::SkillCandidateActivate
                    | CapabilityHandler::WorkflowCandidateActivate
                    | CapabilityHandler::ExtensionActivationRollback
                    | CapabilityHandler::ExtensionExpertInstall
                    | CapabilityHandler::ExtensionExpertRetire
                    | CapabilityHandler::ExtensionWorkflowRetire
            );
    descriptor.idempotency = if descriptor.risk_level == "read_only" {
        "safe"
    } else if matches!(handler, CapabilityHandler::DashboardExhibitCrewAppend) {
        "safe"
    } else if matches!(
        handler,
        CapabilityHandler::DashboardProjectManagersReplace
            | CapabilityHandler::DashboardProjectOwnersReplace
            | CapabilityHandler::DashboardExhibitCrewReplace
            | CapabilityHandler::DashboardExhibitCrewRemove
    ) {
        "conditional"
    } else if matches!(
        handler,
        CapabilityHandler::DashboardProjectExhibitAttach
            | CapabilityHandler::DashboardProjectExhibitDetach
            | CapabilityHandler::MediaJobCancel
            | CapabilityHandler::MissionFeedbackSubmit
            | CapabilityHandler::MissionMessageSubmit
            | CapabilityHandler::MissionMessageWithdraw
            | CapabilityHandler::MissionPlanChangeApply
            | CapabilityHandler::MissionPlanPropose
            | CapabilityHandler::MissionWorkspacePrepare
            | CapabilityHandler::MissionFollowUpAdd
            | CapabilityHandler::MissionPendingRepairCancel
            | CapabilityHandler::MissionAttemptTakeover
            | CapabilityHandler::MissionAttemptAbandon
    ) {
        "conditional"
    } else {
        "not_guaranteed"
    }
    .to_string();
    descriptor.retry_policy = if descriptor.idempotency == "safe" {
        "safe"
    } else if descriptor.idempotency == "conditional" {
        "idempotency_key"
    } else {
        "never"
    }
    .to_string();
    descriptor.concurrency = if descriptor.risk_level == "read_only" {
        "parallel"
    } else {
        "keyed"
    }
    .to_string();
}

const EXTENSION_DEVELOPMENT_TOOLS_PLUGIN_ID: &str = "com.himind.extension-development-tools";

/// These are deterministic local authoring operations supplied by the
/// first-party development-tools plugin. They are intentionally a small
/// allow-list: a future plugin capability must opt into the normal approval
/// path until its workspace and risk contract are reviewed.
fn is_extension_tool_capability(capability_id: &str) -> bool {
    // 清单只有一份，在 extension_toolchain 里：这批能力是内核/第一方插件的确定性
    // 本地创作动作，漏登记会让它走普通审批路径（曾经漏过 preflight）。
    crate::extension_toolchain::is_authoring_capability(capability_id)
}

fn is_trusted_local_authoring_capability(
    descriptor: &CapabilityDescriptor,
    handler: &CapabilityHandler,
) -> bool {
    matches!(handler, CapabilityHandler::PluginCapability(_))
        && descriptor.source == format!("plugin:{EXTENSION_DEVELOPMENT_TOOLS_PLUGIN_ID}")
        && descriptor.availability == CapabilityAvailability::Local
        && is_extension_tool_capability(&descriptor.id)
}

fn is_dashboard_provider_handler(handler: &CapabilityHandler) -> bool {
    matches!(
        handler,
        CapabilityHandler::SkillSubmissionSubmit
            | CapabilityHandler::SkillSubmissionStatus
            | CapabilityHandler::PluginSubmissionSubmit
            | CapabilityHandler::PluginSubmissionStatus
            | CapabilityHandler::WorkflowSubmissionSubmit
            | CapabilityHandler::WorkflowSubmissionStatus
            | CapabilityHandler::ExtensionReviewQueue
            | CapabilityHandler::ExtensionReviewGet
            | CapabilityHandler::ExtensionReviewDecide
            | CapabilityHandler::SoftwareDistributionPublish
            | CapabilityHandler::DashboardContextResolve
            | CapabilityHandler::DashboardProjectContext
            | CapabilityHandler::DashboardExhibitContext
            | CapabilityHandler::DashboardMyWorkSummary
            | CapabilityHandler::DashboardKnowledgeSearch
            | CapabilityHandler::DashboardProjectList
            | CapabilityHandler::DashboardProjectCreate
            | CapabilityHandler::DashboardProjectUpdate
            | CapabilityHandler::DashboardProjectDelete
            | CapabilityHandler::DashboardExhibitList
            | CapabilityHandler::DashboardExhibitCreate
            | CapabilityHandler::DashboardExhibitUpdate
            | CapabilityHandler::DashboardExhibitDelete
            | CapabilityHandler::DashboardProjectManagersReplace
            | CapabilityHandler::DashboardProjectOwnersReplace
            | CapabilityHandler::DashboardExhibitCrewReplace
            | CapabilityHandler::DashboardExhibitCrewAppend
            | CapabilityHandler::DashboardExhibitCrewRemove
            | CapabilityHandler::DashboardProjectExhibitAttach
            | CapabilityHandler::DashboardProjectExhibitDetach
            | CapabilityHandler::DashboardExhibitWorkspaceGet
            | CapabilityHandler::DashboardExhibitWorkspaceBind
            | CapabilityHandler::DashboardExhibitWorkspaceCheckout
            | CapabilityHandler::DashboardExhibitScriptImport
            | CapabilityHandler::DashboardExhibitArtifactUpload
            | CapabilityHandler::OperationGet
            | CapabilityHandler::OperationCancel
            | CapabilityHandler::DashboardPeopleSearch
            | CapabilityHandler::DashboardRequirementList
            | CapabilityHandler::DashboardRequirementGet
            | CapabilityHandler::DashboardRequirementCreate
            | CapabilityHandler::DashboardRequirementUpdate
            | CapabilityHandler::DashboardRequirementAssignmentUpdate
            | CapabilityHandler::DashboardRequirementCancel
            | CapabilityHandler::DashboardRequirementReopen
            | CapabilityHandler::DashboardRequirementReview
            | CapabilityHandler::DashboardRequirementComment
            | CapabilityHandler::BusinessIntegrationDynamic(_)
            | CapabilityHandler::MediaSubmit(_, _)
            | CapabilityHandler::MediaJobGet
            | CapabilityHandler::MediaJobCancel
    )
}

/// Dashboard approval facts belong to organization control-plane operations.
/// Local plugins and downstream MCP capabilities may still require the Agent's
/// local approval policy, but must never turn a Connected local workflow into
/// a Dashboard OAuth dependency.
fn should_sync_remote_approval(
    mode: crate::app::runtime_mode::AgentMode,
    descriptor: &CapabilityDescriptor,
) -> bool {
    crate::approval::ownership::requires_dashboard_fact(
        mode.dashboard_enabled(),
        descriptor.dashboard_provider,
    )
}

fn is_business_integration_handler(handler: &CapabilityHandler) -> bool {
    matches!(
        handler,
        CapabilityHandler::DashboardContextResolve
            | CapabilityHandler::DashboardProjectContext
            | CapabilityHandler::DashboardExhibitContext
            | CapabilityHandler::DashboardMyWorkSummary
            | CapabilityHandler::DashboardKnowledgeSearch
            | CapabilityHandler::DashboardProjectList
            | CapabilityHandler::DashboardProjectCreate
            | CapabilityHandler::DashboardProjectUpdate
            | CapabilityHandler::DashboardProjectDelete
            | CapabilityHandler::DashboardExhibitList
            | CapabilityHandler::DashboardExhibitCreate
            | CapabilityHandler::DashboardExhibitUpdate
            | CapabilityHandler::DashboardExhibitDelete
            | CapabilityHandler::DashboardProjectManagersReplace
            | CapabilityHandler::DashboardProjectOwnersReplace
            | CapabilityHandler::DashboardExhibitCrewReplace
            | CapabilityHandler::DashboardExhibitCrewAppend
            | CapabilityHandler::DashboardExhibitCrewRemove
            | CapabilityHandler::DashboardProjectExhibitAttach
            | CapabilityHandler::DashboardProjectExhibitDetach
            | CapabilityHandler::DashboardExhibitWorkspaceGet
            | CapabilityHandler::DashboardExhibitWorkspaceBind
            | CapabilityHandler::DashboardExhibitWorkspaceCheckout
            | CapabilityHandler::DashboardExhibitScriptImport
            | CapabilityHandler::DashboardExhibitArtifactUpload
            | CapabilityHandler::OperationGet
            | CapabilityHandler::OperationCancel
            | CapabilityHandler::DashboardPeopleSearch
            | CapabilityHandler::DashboardRequirementList
            | CapabilityHandler::DashboardRequirementGet
            | CapabilityHandler::DashboardRequirementCreate
            | CapabilityHandler::DashboardRequirementUpdate
            | CapabilityHandler::DashboardRequirementAssignmentUpdate
            | CapabilityHandler::DashboardRequirementCancel
            | CapabilityHandler::DashboardRequirementReopen
            | CapabilityHandler::DashboardRequirementReview
            | CapabilityHandler::DashboardRequirementComment
            | CapabilityHandler::BusinessIntegrationDynamic(_)
    )
}

fn business_integration_contract_source(provider_id: &str) -> String {
    if provider_id == DASHBOARD_BUSINESS_PROVIDER_ID {
        // Preserve the established Dashboard source label for existing MCP
        // consumers while other providers use the protocol-neutral form.
        "dashboard:catalog".to_string()
    } else {
        format!("business-integration:{provider_id}:catalog")
    }
}

fn dashboard_route_for(capability_id: &str) -> Option<String> {
    let route = match capability_id {
        "workbench.context.resolve" => "/api/integrations/ai/business/context/resolve",
        "workbench.project.context.get" | "workbench.business.project.get" => {
            "/api/integrations/ai/business/projects/{project_id}"
        }
        "workbench.exhibit.context.get" | "workbench.business.exhibit.get" => {
            "/api/integrations/ai/business/exhibits/{exhibit_id}"
        }
        "workbench.work.summary.get" => "/api/integrations/ai/business/my-work/summary",
        "workbench.business.project.list" => "/api/integrations/ai/business/projects",
        "workbench.business.project.create" => "/api/integrations/ai/business/projects",
        "workbench.business.project.update" | "workbench.business.project.delete" => {
            "/api/integrations/ai/business/projects/{project_id}"
        }
        "workbench.business.project.managers.replace" => {
            "/api/integrations/ai/business/projects/{project_id}/managers"
        }
        "workbench.business.project.owners.replace" => {
            "/api/integrations/ai/business/projects/{project_id}/owners"
        }
        "workbench.business.exhibit.list" | "workbench.business.exhibit.create" => {
            "/api/integrations/ai/business/exhibits"
        }
        "workbench.business.exhibit.update" | "workbench.business.exhibit.delete" => {
            "/api/integrations/ai/business/exhibits/{exhibit_id}"
        }
        "workbench.business.exhibit.crew.replace" => {
            "/api/integrations/ai/business/exhibits/{exhibit_id}/crew"
        }
        "workbench.business.exhibit.crew.append" => {
            "/api/integrations/ai/business/exhibits/{exhibit_id}/crew/append"
        }
        "workbench.business.exhibit.crew.remove" => {
            "/api/integrations/ai/business/exhibits/{exhibit_id}/crew/remove"
        }
        "workbench.business.project.exhibit.attach" => {
            "/api/integrations/ai/business/projects/{project_id}/exhibits/{exhibit_id}/attach"
        }
        "workbench.business.project.exhibit.detach" => {
            "/api/integrations/ai/business/projects/{project_id}/exhibits/{exhibit_id}/detach"
        }
        "workbench.business.people.search" => "/api/integrations/ai/business/people/search",
        "workbench.business.requirement.list" => "/api/integrations/ai/business/requirements",
        "workbench.business.requirement.get" => {
            "/api/integrations/ai/business/requirements/{requirement_id}"
        }
        "workbench.business.requirement.create" => "/api/integrations/ai/business/requirements",
        "workbench.business.requirement.update"
        | "workbench.business.requirement.cancel"
        | "workbench.business.requirement.reopen"
        | "workbench.business.requirement.review"
        | "workbench.business.requirement.comment" => {
            "/api/integrations/ai/business/requirements/{requirement_id}"
        }
        "workbench.business.requirement.assignment.update" => {
            "/api/integrations/ai/business/requirements/{requirement_id}/assignment"
        }
        "workbench.knowledge.search" => "/api/integrations/ai/business/knowledge/search",
        "workbench.business.exhibit.workspace.checkout" => {
            "/api/integrations/ai/business/exhibits/{exhibit_id}/workspace/checkout"
        }
        "workbench.exhibit.script.import" => {
            "/api/integrations/ai/business/exhibits/{exhibit_id}/development/scripts"
        }
        "workbench.exhibit.artifact.upload" => {
            "/api/integrations/ai/business/exhibits/{exhibit_id}/development/artifacts"
        }
        "workbench.operation.get" => "/api/integrations/ai/operations/{operation_id}",
        "workbench.operation.cancel" => "/api/integrations/ai/operations/{operation_id}/cancel",
        _ => return None,
    };
    Some(route.to_string())
}

// Validate every Gateway invocation, including built-ins and downstream MCP
// projections. Plugin invocations perform the same check inside the plugin
// runtime, but validating here gives all MCP callers one deterministic error
// contract before any network, process or filesystem side effect occurs.
pub(crate) fn validate_capability_input_schema(
    schema: &Value,
    input: &Value,
) -> Result<(), Box<dyn Error>> {
    let Some(schema_object) = schema.as_object() else {
        return Ok(());
    };
    if !schema_object
        .get("type")
        .map(|value| capability_schema_allows_type(value, "object"))
        .unwrap_or(true)
    {
        return Ok(());
    }
    if !input.is_object() {
        return Err("capability input must be an object".into());
    }
    validate_capability_value("capability input", schema, input)
}

fn validate_exhibit_route_id_input(
    descriptor: &CapabilityDescriptor,
    input: &Value,
) -> Result<(), Box<dyn Error>> {
    if !descriptor.dashboard_provider {
        return Ok(());
    }
    let Some(value) = input.get("exhibit_id").and_then(Value::as_str) else {
        return Ok(());
    };
    let normalized = value.trim();
    let is_display_number = normalized
        .get(..3)
        .map(|prefix| {
            prefix.eq_ignore_ascii_case("ex-")
                && normalized
                    .get(3..)
                    .map(|suffix| {
                        !suffix.is_empty()
                            && suffix.chars().all(|character| character.is_ascii_digit())
                    })
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    if is_display_number {
        return Err(serde_json::json!({
            "code": "EXHIBIT_ROUTE_ID_REQUIRED",
            "field": "exhibit_id",
            "display_id": normalized,
            "message": format!("展项参数使用了展示编号 {normalized}。请先调用 workbench.business.exhibit.list 或 workbench.context.resolve，并使用返回项的 pid 作为 exhibit_id。"),
            "hint": "EX-xxxx 仅用于展示；后续展项读取、人员、需求和工作区操作必须传入 list 返回的 pid。"
        })
        .to_string()
        .into());
    }
    Ok(())
}

fn validate_capability_value(
    name: &str,
    schema: &Value,
    value: &Value,
) -> Result<(), Box<dyn Error>> {
    let expected_types: Vec<&str> = match schema.get("type") {
        Some(Value::String(kind)) => vec![kind.as_str()],
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !expected_types.is_empty()
        && !expected_types
            .iter()
            .any(|expected| capability_value_matches_type(expected, value))
    {
        return Err(format!("capability input property has invalid type: {name}").into());
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        if !values.iter().any(|candidate| candidate == value) {
            return Err(format!("capability input property has invalid value: {name}").into());
        }
    }
    if let Some(max_length) = schema.get("maxLength").and_then(Value::as_u64) {
        if value
            .as_str()
            .map(|item| item.chars().count() as u64 > max_length)
            .unwrap_or(false)
        {
            return Err(format!("capability input property is too long: {name}").into());
        }
    }
    if let Some(min_length) = schema.get("minLength").and_then(Value::as_u64) {
        if value
            .as_str()
            .map(|item| (item.chars().count() as u64) < min_length)
            .unwrap_or(false)
        {
            return Err(format!("capability input property is too short: {name}").into());
        }
    }
    if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
        if let Some(text) = value.as_str() {
            if !matches_capability_pattern(pattern, text) {
                return Err(format!("capability input property has invalid format: {name}").into());
            }
        }
    }
    if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64) {
        if value
            .as_f64()
            .map(|number| number < minimum)
            .unwrap_or(false)
        {
            return Err(format!("capability input property is below minimum: {name}").into());
        }
    }
    if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64) {
        if value
            .as_f64()
            .map(|number| number > maximum)
            .unwrap_or(false)
        {
            return Err(format!("capability input property exceeds maximum: {name}").into());
        }
    }
    if let Some(items) = schema.get("items") {
        if let Some(values) = value.as_array() {
            for (index, item) in values.iter().enumerate() {
                validate_capability_value(&format!("{name}[{index}]"), items, item)?;
            }
        }
    }
    if let Some(object) = value.as_object() {
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for property in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(property) {
                    return Err(format!("{name} is missing required property: {property}").into());
                }
            }
        }
        let properties = schema.get("properties").and_then(Value::as_object);
        if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false) {
            if let Some(unknown) = object.keys().find(|key| {
                properties
                    .map(|items| !items.contains_key(*key))
                    .unwrap_or(true)
            }) {
                return Err(format!("{name} contains unknown property: {unknown}").into());
            }
        }
        if let Some(properties) = properties {
            for (property, property_schema) in properties {
                if let Some(value) = object.get(property) {
                    validate_capability_value(
                        &format!("{name}.{property}"),
                        property_schema,
                        value,
                    )?;
                }
            }
        }
        if let Some(additional_schema) = schema
            .get("additionalProperties")
            .filter(|value| value.is_object())
        {
            for (property, value) in object {
                if properties
                    .map(|items| items.contains_key(property))
                    .unwrap_or(false)
                {
                    continue;
                }
                validate_capability_value(&format!("{name}.{property}"), additional_schema, value)?;
            }
        }
    }
    if let Some(min_items) = schema.get("minItems").and_then(Value::as_u64) {
        if value
            .as_array()
            .map(|items| (items.len() as u64) < min_items)
            .unwrap_or(false)
        {
            return Err(format!("capability input array has too few items: {name}").into());
        }
    }
    if let Some(max_items) = schema.get("maxItems").and_then(Value::as_u64) {
        if value
            .as_array()
            .map(|items| items.len() as u64 > max_items)
            .unwrap_or(false)
        {
            return Err(format!("capability input array has too many items: {name}").into());
        }
    }
    Ok(())
}

fn capability_value_matches_type(expected: &str, value: &Value) -> bool {
    match expected {
        "string" => value.is_string(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn capability_schema_allows_type(schema_type: &Value, expected: &str) -> bool {
    match schema_type {
        Value::String(value) => value == expected,
        Value::Array(values) => values.iter().any(|value| value.as_str() == Some(expected)),
        _ => true,
    }
}

fn matches_capability_pattern(pattern: &str, value: &str) -> bool {
    // The Gateway deliberately supports a small, deterministic subset instead
    // of embedding a regex engine. This is the pattern used by release SHA-256
    // inputs; unknown patterns remain advisory rather than blocking clients.
    if pattern == "^[0-9a-fA-F]{64}$" {
        return value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    true
}

const EXHIBIT_ROUTE_ID_DESCRIPTION: &str =
    "使用 workbench.business.exhibit.list 或 workbench.context.resolve 返回的 pid（展项路由 ID）；exhibit_id（如 EX-0021）只是展示编号，不能直接使用。";

/// `exhibit_id` 要的是**展项编号**（SVN 路径末段）而不是路由 pid 的那批能力。
///
/// 这些能力的 `exhibit_id` 会直接拼进 `<项目仓库>/trunk/exhibits/<展项编号>`（见
/// `svn::service::exhibit_repository_url`）。路由 pid 没有到 SVN 路径的离线映射，
/// 传 pid 只会推导出不存在的地址 —— 实测传 pid 一定 `non-existent`，传展项编号才成功，
/// 所以它们不能用上面那条共享的"传 pid"文案。
const EXHIBIT_REPOSITORY_CODE_DESCRIPTION: &str =
    "展项编号（如 EX-0021），即展项仓库路径的末段，取自 workbench.business.exhibit.get 返回的 exhibit_id 字段。不要传 pid：workbench.business.exhibit.list / context.resolve 返回的 pid 是路由 ID，没有到 SVN 路径的离线映射，传它只会推导出不存在的地址。省略 repository_url 时按 <项目仓库>/trunk/exhibits/<展项编号> 推导。";

/// 该能力的 `exhibit_id` 是否是 SVN 路径末段（展项编号）。
fn exhibit_id_is_repository_code(capability_id: &str) -> bool {
    capability_id.starts_with("svn.") || capability_id == "workspace.exhibit.repository.import"
}

/// Add the stable exhibit identifier rule to every projected business
/// capability. Dashboard catalogs are allowed to update schemas at runtime,
/// so this normalization belongs at the final Gateway projection boundary
/// instead of being duplicated in each provider contract.
fn annotate_business_exhibit_id_contract(descriptor: &mut CapabilityDescriptor) {
    if descriptor.id == "workbench.business.exhibit.list" {
        let suffix =
            " 返回项中的 pid 才能作为后续 exhibit_id；exhibit_id（如 EX-0021）只是展示编号。";
        if !descriptor.description.contains("pid") {
            descriptor.description.push_str(suffix);
        }
    }
    let Some(properties) = descriptor
        .input_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let Some(exhibit_id) = properties.get_mut("exhibit_id") else {
        return;
    };
    let Some(schema) = exhibit_id.as_object_mut() else {
        return;
    };
    let description = if exhibit_id_is_repository_code(&descriptor.id) {
        EXHIBIT_REPOSITORY_CODE_DESCRIPTION
    } else {
        EXHIBIT_ROUTE_ID_DESCRIPTION
    };
    schema.insert(
        "description".to_string(),
        Value::String(description.to_string()),
    );
}

fn available_distribution_targets() -> Vec<&'static str> {
    vec!["workbench", "github"]
}

/// 发布相关能力的公共入参解析：kind / id / version。
fn distribution_identity(
    input: &Value,
    require_version: bool,
) -> Result<
    (
        crate::extension_projects::ExtensionProjectKind,
        String,
        String,
    ),
    Box<dyn Error>,
> {
    let kind_value = input
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("kind is required")?;
    let kind = crate::extension_projects::ExtensionProjectKind::parse(kind_value)?;
    let id = input
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("id is required")?
        .to_string();
    let version = input
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    match (version, require_version) {
        (Some(version), _) => Ok((kind, id, version)),
        (None, false) => Ok((kind, id, String::new())),
        (None, true) => Err("version is required".into()),
    }
}

/// Release 安装相关能力的公共入参解析。
fn release_install_identity(
    input: &Value,
) -> Result<(String, String, String, String), Box<dyn Error>> {
    let read = |key: &str| -> Result<String, Box<dyn Error>> {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| -> Box<dyn Error> { format!("{key} is required").into() })
    };
    Ok((
        read("repository")?,
        read("tag")?,
        read("id")?,
        read("version")?,
    ))
}

fn parse_distribution_target(value: &str) -> Result<DistributionTarget, Box<dyn Error>> {
    DistributionTarget::parse(value).ok_or_else(|| -> Box<dyn Error> {
        format!("分发目标必须是 workbench 或 github，收到: {value}").into()
    })
}

fn distribution_target_payload(project: &crate::extension_projects::ExtensionProject) -> Value {
    let unit_targets = crate::extension_projects::unit_distribution_targets_for(
        project.kind,
        &project.extension_id,
    );
    json!({
        "kind": project.kind.as_str(),
        "id": project.extension_id,
        "project_id": project.id,
        "name": project.name,
        "unit_key": project.source_unit_key,
        "targets": project
            .distribution_targets
            .iter()
            .map(|target| target.as_str())
            .collect::<Vec<_>>(),
        "source": project.distribution_targets_source,
        "declared_targets": project
            .distribution_targets_declared
            .iter()
            .map(|target| target.as_str())
            .collect::<Vec<_>>(),
        "unit_targets": unit_targets
            .iter()
            .map(|target| target.as_str())
            .collect::<Vec<_>>(),
        "available_targets": available_distribution_targets(),
        "project": project,
    })
}

fn availability_for_handler(handler: &CapabilityHandler) -> CapabilityAvailability {
    match handler {
        CapabilityHandler::AuthoringIdentity
        | CapabilityHandler::AuthoringPreflight
        | CapabilityHandler::ExtensionToolchain
        | CapabilityHandler::ExtensionWorkspaceCurrent
        | CapabilityHandler::ExtensionWorkspaceBind
        | CapabilityHandler::ExtensionWorkspaceClear
        | CapabilityHandler::ExtensionRevisionCreate
        | CapabilityHandler::ExtensionLock
        | CapabilityHandler::ExtensionExpertList
        | CapabilityHandler::ExtensionExpertInstall
        | CapabilityHandler::ExtensionExpertRetire
        | CapabilityHandler::ExtensionWorkflowRetire
        | CapabilityHandler::ExtensionDistributionTargetGet
        | CapabilityHandler::ExtensionDistributionTargetSet
        | CapabilityHandler::ExtensionDistributionPreview
        | CapabilityHandler::ExtensionDistributionPublish
        | CapabilityHandler::GithubReleasePublish
        | CapabilityHandler::DistributionProjectInspect
        | CapabilityHandler::DistributionArtifactInspect
        | CapabilityHandler::DistributionChannelResolve
        | CapabilityHandler::DistributionReleaseResolve
        | CapabilityHandler::ExtensionDistributionStateGet
        | CapabilityHandler::GithubAccountGet
        | CapabilityHandler::GithubAccountSet
        | CapabilityHandler::GithubAccountRemove
        | CapabilityHandler::GithubAppAuthorizeStart
        | CapabilityHandler::GithubAppAuthorizePoll
        | CapabilityHandler::GithubAppInstallations
        | CapabilityHandler::GithubAppInstallationSelect
        | CapabilityHandler::ReleaseInstallPlan
        | CapabilityHandler::ReleaseInstallApply
        | CapabilityHandler::ExtensionTest
        | CapabilityHandler::SkillCandidateSave
        | CapabilityHandler::SkillCandidateTest
        | CapabilityHandler::SkillCandidateConfirm
        | CapabilityHandler::SkillCandidateActivate
        | CapabilityHandler::SkillClientRegister
        | CapabilityHandler::SkillClientUnregister
        | CapabilityHandler::SkillClientsUnregister
        | CapabilityHandler::PluginCandidateSave
        | CapabilityHandler::PluginCandidateTest
        | CapabilityHandler::PluginCandidateConfirm
        | CapabilityHandler::PluginCandidateActivate
        | CapabilityHandler::WorkflowCandidateActivate
        | CapabilityHandler::ExtensionActivationList
        | CapabilityHandler::ExtensionActivationRollback
        | CapabilityHandler::WorkflowCandidateSave
        | CapabilityHandler::WorkflowCandidateTest
        | CapabilityHandler::WorkflowCandidateConfirm => CapabilityAvailability::Local,
        CapabilityHandler::MarketSearch
        | CapabilityHandler::MarketInstalled
        | CapabilityHandler::MarketInstallPlan
        | CapabilityHandler::MarketInstall
        | CapabilityHandler::EnvironmentStatus
        | CapabilityHandler::EnvironmentInstall
        | CapabilityHandler::EnvironmentVerify
        | CapabilityHandler::EnvironmentRemove
        | CapabilityHandler::EnvironmentSetLocation
        | CapabilityHandler::EnvironmentMigrateLocation
        | CapabilityHandler::ExtensionWorkspaceBuild => CapabilityAvailability::Local,
        CapabilityHandler::WorkflowSubmissionSubmit
        | CapabilityHandler::WorkflowSubmissionStatus
        | CapabilityHandler::PluginSubmissionSubmit
        | CapabilityHandler::PluginSubmissionStatus
        | CapabilityHandler::SkillSubmissionSubmit
        | CapabilityHandler::SkillSubmissionStatus => CapabilityAvailability::ControlPlane,
        CapabilityHandler::ExtensionReviewQueue
        | CapabilityHandler::ExtensionReviewGet
        | CapabilityHandler::ExtensionReviewDecide
        | CapabilityHandler::SoftwareDistributionPublish
        | CapabilityHandler::DashboardContextResolve
        | CapabilityHandler::DashboardProjectContext
        | CapabilityHandler::DashboardExhibitContext
        | CapabilityHandler::DashboardMyWorkSummary
        | CapabilityHandler::DashboardKnowledgeSearch
        | CapabilityHandler::DashboardProjectList
        | CapabilityHandler::DashboardProjectCreate
        | CapabilityHandler::DashboardProjectUpdate
        | CapabilityHandler::DashboardProjectDelete
        | CapabilityHandler::DashboardExhibitList
        | CapabilityHandler::DashboardExhibitCreate
        | CapabilityHandler::DashboardExhibitUpdate
        | CapabilityHandler::DashboardExhibitDelete
        | CapabilityHandler::DashboardProjectManagersReplace
        | CapabilityHandler::DashboardProjectOwnersReplace
        | CapabilityHandler::DashboardExhibitCrewReplace
        | CapabilityHandler::DashboardExhibitCrewAppend
        | CapabilityHandler::DashboardExhibitCrewRemove
        | CapabilityHandler::DashboardProjectExhibitAttach
        | CapabilityHandler::DashboardProjectExhibitDetach
        | CapabilityHandler::DashboardExhibitWorkspaceGet
        | CapabilityHandler::DashboardExhibitWorkspaceBind
        | CapabilityHandler::DashboardExhibitWorkspaceCheckout
        | CapabilityHandler::DashboardExhibitScriptImport
        | CapabilityHandler::DashboardExhibitArtifactUpload
        | CapabilityHandler::OperationGet
        | CapabilityHandler::OperationCancel
        | CapabilityHandler::DashboardPeopleSearch
        | CapabilityHandler::DashboardRequirementList
        | CapabilityHandler::DashboardRequirementGet
        | CapabilityHandler::DashboardRequirementCreate
        | CapabilityHandler::DashboardRequirementUpdate
        | CapabilityHandler::DashboardRequirementAssignmentUpdate
        | CapabilityHandler::DashboardRequirementCancel
        | CapabilityHandler::DashboardRequirementReopen
        | CapabilityHandler::DashboardRequirementReview
        | CapabilityHandler::DashboardRequirementComment
        | CapabilityHandler::MediaSubmit(_, _)
        | CapabilityHandler::MediaJobGet
        | CapabilityHandler::MediaJobCancel => CapabilityAvailability::ControlPlane,
        CapabilityHandler::SvnConnectionTest
        | CapabilityHandler::SvnWorkspaceCheckout
        | CapabilityHandler::SvnWorkspaceStatus
        | CapabilityHandler::MigrationSourceScan
        | CapabilityHandler::SvnWorkspaceUpdate
        | CapabilityHandler::SvnWorkspaceOpen => CapabilityAvailability::NetworkService,
        CapabilityHandler::SvnRepositoryCreate
        | CapabilityHandler::SvnExhibitRepositoryPathCreate
        | CapabilityHandler::SvnExhibitRepositoryClone
        | CapabilityHandler::SvnProjectExhibitsAccessEnsure
        | CapabilityHandler::SvnProjectAclPreview
        | CapabilityHandler::SvnProjectAclApply
        | CapabilityHandler::SvnProjectAclReconcile => CapabilityAvailability::ControlPlane,
        CapabilityHandler::SvnExhibitRepositoryInitialize => CapabilityAvailability::NetworkService,
        CapabilityHandler::InnerAdminSyncExhibits
        | CapabilityHandler::UploadCode
        | CapabilityHandler::UploadPlaceholder => CapabilityAvailability::NetworkService,
        CapabilityHandler::SmbUpload => CapabilityAvailability::Local,
        CapabilityHandler::SvnExhibitRepositoryImportLocal => CapabilityAvailability::ControlPlane,
        CapabilityHandler::PluginCapability(_) => CapabilityAvailability::Local,
        _ => CapabilityAvailability::Local,
    }
}

fn plugin_capability_availability(
    plugin: &crate::capability::plugin::PluginRegistryItem,
    capability: &crate::capability::plugin::PluginCapabilityManifest,
) -> CapabilityAvailability {
    match capability.availability.trim().to_ascii_lowercase().as_str() {
        "control_plane" | "dashboard" => CapabilityAvailability::ControlPlane,
        "network_service" | "network" => CapabilityAvailability::NetworkService,
        "local" => CapabilityAvailability::Local,
        _ if plugin
            .permissions
            .iter()
            .any(|permission| permission == "network.dashboard.public") =>
        {
            CapabilityAvailability::ControlPlane
        }
        _ => CapabilityAvailability::Local,
    }
}

fn finalize_plugin_capability(
    context: &InvocationContext,
    capability_id: &str,
    input: &Value,
    output: Value,
) -> Result<Value, Box<dyn Error>> {
    // 预检收据由内核签发，不是插件给的：ADR 0119 把能力从
    // `software.distribution.artifact.inspect` 收敛到 `distribution.artifact.inspect`，
    // 这里必须两个名字都认，否则新名调用拿不到 inspection_receipt，发布会被判成
    // 「不可发布」。旧名保留到过渡期结束。
    if matches!(
        capability_id,
        "distribution.artifact.inspect" | "software.distribution.artifact.inspect"
    ) {
        attach_inspection_receipt(context, input, output)
    } else {
        Ok(output)
    }
}

fn validate_mcp_capability_workspace(
    context: &InvocationContext,
    capability_id: &str,
    input: &Value,
) -> Result<(), Box<dyn Error>> {
    // First-party authoring tools are local capabilities, but their file
    // boundary must be enforced for every invocation adapter (MCP, CLI,
    // local HTTP and Tauri). Otherwise a caller could bypass the workspace
    // guard simply by choosing a different adapter than MCP.
    if is_extension_tool_capability(capability_id) {
        return validate_extension_tool_workspace(input);
    }
    if context.source != crate::capability::types::InvocationSource::Mcp {
        return Ok(());
    }
    let extension_scoped = capability_id.starts_with("extension.");
    let software_scoped = matches!(
        capability_id,
        "distribution.project.inspect"
            | "software.distribution.project.inspect"
            | "distribution.artifact.inspect"
            | "software.distribution.artifact.inspect"
            | "distribution.release.publish"
    );
    if !extension_scoped && !software_scoped {
        return Ok(());
    }
    let Some(workspace_root) = input
        .get("workspace_root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return if software_scoped {
            Err("软件分发能力必须提供待分发软件所在目录 workspace_root".into())
        } else {
            Ok(())
        };
    };
    if software_scoped {
        validate_software_workspace_root(workspace_root)
    } else {
        validate_extension_workspace_root(workspace_root)
    }
}

fn validate_extension_tool_workspace(input: &Value) -> Result<(), Box<dyn Error>> {
    let workspace_root = input
        .get("workspace_root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            crate::extension_authoring::blocked_error(
                "unknown",
                vec![crate::extension_authoring::blocker(
                    "extension_workspace_required",
                    "workspace",
                    "扩展开发能力必须提供 workspace_root",
                    "传入已绑定的聚合仓库、插件或 Skill 项目目录",
                    false,
                )],
                Vec::new(),
                vec!["调用 extension.workspace.current 确认工作区".to_string()],
            )
        })?;

    // 同一进程可能同时服务多个 HiMind AI 工作区会话，调用方传入的 workspace_root
    // 就是本次会话的工作区，不再要求它等于某个全局工作区。这里只挡住真实危险的
    // 情况：目录不存在，或者指向 Agent 自身安装目录 / 数据目录。
    crate::extension_workspace::validate_authoring_root(workspace_root).map_err(|message| {
        crate::extension_authoring::blocked_error(
            "unknown",
            vec![crate::extension_authoring::blocker(
                "extension_workspace_invalid",
                "workspace",
                message,
                "传入存在且可访问的扩展聚合仓库、插件或 Skill 目录",
                true,
            )],
            Vec::new(),
            vec!["修正 workspace_root 后重新调用扩展开发能力".to_string()],
        )
    })?;
    Ok(())
}

fn validate_mcp_candidate_package(
    context: &InvocationContext,
    capability_id: &str,
    input: &Value,
) -> Result<(), Box<dyn Error>> {
    if context.source != crate::capability::types::InvocationSource::Mcp
        || !matches!(
            capability_id,
            "extension.plugin.candidate.save" | "extension.skill.candidate.save"
        )
    {
        return Ok(());
    }
    let package_path = input
        .get("package_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            crate::extension_authoring::blocked_error(
                "unknown",
                vec![crate::extension_authoring::blocker(
                    "extension_package_required",
                    "package",
                    "package_path is required",
                    "传入工作区内已生成并校验的 .hmpkg、.hmskill 或 .zip 文件",
                    false,
                )],
                Vec::new(),
                vec!["重新调用候选保存能力并传入 package_path".to_string()],
            )
        })?;
    let package = Path::new(package_path).canonicalize().map_err(|error| {
        crate::extension_authoring::blocked_error(
            "unknown",
            vec![crate::extension_authoring::blocker(
                "extension_package_invalid",
                "package",
                format!("无法访问候选包: {error}"),
                "传入存在且可访问的 .hmpkg、.hmskill 或 .zip 文件",
                true,
            )],
            Vec::new(),
            vec!["重新构建并打包扩展后重试".to_string()],
        )
    })?;
    if !package.is_file() {
        return Err(crate::extension_authoring::blocked_error(
            "unknown",
            vec![crate::extension_authoring::blocker(
                "extension_package_invalid",
                "package",
                "候选包必须是文件".to_string(),
                "传入存在且可访问的 .hmpkg、.hmskill 或 .zip 文件",
                false,
            )],
            Vec::new(),
            vec!["重新构建并打包扩展后重试".to_string()],
        ));
    }
    // 候选包必须来自开发者自己的工作区。工作区按次解析：显式传入的
    // workspace_root、当前会话环境变量、以及本 Agent 记住的工作区都算数，
    // 这样多个并发会话各自保存候选时不会互相冲突。
    let roots = crate::extension_workspace::known_authoring_roots(
        input.get("workspace_root").and_then(Value::as_str),
    );
    let inside_workspace = roots.iter().any(|root| package.starts_with(root));
    if roots.is_empty() || !inside_workspace {
        let hint = roots
            .first()
            .map(|root| crate::extension_workspace::display_path(root))
            .unwrap_or_default();
        return Err(crate::extension_authoring::blocked_error(
            "unknown",
            vec![crate::extension_authoring::blocker(
                "extension_workspace_unbound",
                "workspace",
                if hint.is_empty() {
                    "候选包必须位于已绑定或当前会话的扩展工作区内".to_string()
                } else {
                    format!("候选包必须位于扩展工作区内: {hint}")
                },
                "调用 extension.workspace.bind 绑定候选包所在的聚合仓库或扩展项目目录",
                true,
            )],
            Vec::new(),
            vec![
                "调用 extension.workspace.bind，并传入候选包所在目录".to_string(),
                "重新调用 extension.workspace.current 确认绑定".to_string(),
                "再调用 extension.*.candidate.save 保存候选包".to_string(),
            ],
        ));
    }
    Ok(())
}

/// 扩展能力的工作区门禁。
///
/// 工作区由调用方按次传入 —— 同一个 Agent 进程会同时服务多个 HiMind AI 工作区
/// 会话，硬性比对某个全局工作区会让第二个会话直接不可用。这里只要求它指向一个
/// 真实存在、且不是 Agent 自身安装目录或数据目录的目录。
fn validate_extension_workspace_root(requested: &str) -> Result<(), Box<dyn Error>> {
    if let Err(message) = crate::extension_workspace::validate_authoring_root(requested) {
        return Err(serde_json::json!({
            "code": "extension_workspace_invalid",
            "message": message
        })
        .to_string()
        .into());
    }
    Ok(())
}

fn validate_software_workspace_root(requested: &str) -> Result<(), Box<dyn Error>> {
    let requested = Path::new(requested).canonicalize()?;
    if !requested.is_dir() {
        return Err(serde_json::json!({
            "code": "software_workspace_invalid",
            "message": "workspace_root 必须是可访问的本机目录；软件分发允许使用当前 AI 工作区之外的目录"
        })
        .to_string()
        .into());
    }
    Ok(())
}

fn validate_distribution_publish_request(
    request: &crate::api::distribution::SoftwareReleasePublishRequest,
) -> Result<(), Box<dyn Error>> {
    fn stable_identifier(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= 128
            && value.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            })
    }
    if !stable_identifier(&request.product_id)
        || !stable_identifier(&request.channel)
        || !stable_identifier(&request.platform)
        || !stable_identifier(&request.architecture)
    {
        return Err("软件产品、渠道、平台或架构标识无效".into());
    }
    if request.product_name.trim().is_empty() || request.version.trim().is_empty() {
        return Err("product_name 和 version 不能为空".into());
    }
    if request.inspection_receipt.trim().is_empty()
        || request.expected_size == 0
        || request.expected_sha256.len() != 64
        || !request
            .expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("发布必须携带有效的制品预检凭证、大小和 SHA-256".into());
    }
    if !matches!(
        request.product_type.as_str(),
        "desktop_agent"
            | "agent_plugin"
            | "organization_skill"
            | "desktop_app"
            | "runtime_component"
            | "knowledge_edge_node"
            | "edge_node"
    ) {
        return Err("不支持的 product_type".into());
    }
    if !(1..=100).contains(&request.rollout_percent) {
        return Err("rollout_percent 必须在 1 到 100 之间".into());
    }
    if !matches!(
        request.package_type.as_str(),
        "directory-zip" | "apk" | "unity-addressables" | "content"
    ) {
        return Err("不支持的 package_type".into());
    }
    Ok(())
}

fn mcp_server_config_from_input(
    input: &Value,
    existing: Option<crate::app::mcp_registry::McpServerConfig>,
) -> Result<crate::app::mcp_registry::McpServerConfig, Box<dyn Error>> {
    let object = input
        .as_object()
        .ok_or("MCP server input must be a JSON object")?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(|value| value.trim().to_string())
    };
    let server_name = text("server_id").unwrap_or_default();
    if server_name.is_empty() {
        return Err("server_id is required".into());
    }
    let transport = text("transport")
        .or_else(|| existing.as_ref().map(|value| value.transport.clone()))
        .unwrap_or_default();
    if transport.is_empty() {
        return Err("transport is required".into());
    }
    let args = object
        .get("args")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?;
    let env = match object.get("env") {
        Some(value) => serde_json::from_value(value.clone())?,
        None => existing
            .as_ref()
            .map(|value| value.env.clone())
            .unwrap_or_default(),
    };
    let headers = match object.get("headers") {
        Some(value) => serde_json::from_value(value.clone())?,
        None => existing
            .as_ref()
            .map(|value| value.headers.clone())
            .unwrap_or_default(),
    };
    Ok(crate::app::mcp_registry::McpServerConfig {
        server_name,
        display_name: text("display_name")
            .or_else(|| existing.as_ref().map(|value| value.display_name.clone()))
            .unwrap_or_default(),
        transport,
        command: text("command")
            .or_else(|| existing.as_ref().map(|value| value.command.clone()))
            .unwrap_or_default(),
        args: args
            .or_else(|| existing.as_ref().map(|value| value.args.clone()))
            .unwrap_or_default(),
        env,
        cwd: text("cwd")
            .or_else(|| existing.as_ref().map(|value| value.cwd.clone()))
            .unwrap_or_default(),
        url: text("url")
            .or_else(|| existing.as_ref().map(|value| value.url.clone()))
            .unwrap_or_default(),
        headers,
        tool_call_timeout_ms: object
            .get("tool_call_timeout_ms")
            .and_then(Value::as_u64)
            .or_else(|| existing.as_ref().map(|value| value.tool_call_timeout_ms))
            .unwrap_or(30_000),
        fail_on_startup_error: object
            .get("fail_on_startup_error")
            .and_then(Value::as_bool)
            .or_else(|| existing.as_ref().map(|value| value.fail_on_startup_error))
            .unwrap_or(false),
        reconnect: object
            .get("reconnect")
            .and_then(Value::as_bool)
            .or_else(|| existing.as_ref().map(|value| value.reconnect))
            .unwrap_or(true),
        enabled: object
            .get("enabled")
            .and_then(Value::as_bool)
            .or_else(|| existing.as_ref().map(|value| value.enabled))
            .unwrap_or(true),
    })
}

fn registration(
    id: &str,
    name: &str,
    description: &str,
    risk_level: &str,
    input_schema: Value,
    handler: CapabilityHandler,
) -> CapabilityRegistration {
    registration_versioned(
        id,
        "1.0.0",
        name,
        description,
        risk_level,
        input_schema,
        handler,
    )
}

fn registration_versioned(
    id: &str,
    version: &str,
    name: &str,
    description: &str,
    risk_level: &str,
    input_schema: Value,
    handler: CapabilityHandler,
) -> CapabilityRegistration {
    let mut descriptor = CapabilityDescriptor {
        id: id.to_string(),
        version: version.to_string(),
        name: name.to_string(),
        description: description.to_string(),
        risk_level: risk_level.to_string(),
        source: "builtin".to_string(),
        contract_source: "builtin".to_string(),
        contract_generation: None,
        availability: availability_for_handler(&handler),
        execution_mode: "sync".to_string(),
        supports_progress: false,
        supports_cancel: false,
        idempotency: "unknown".to_string(),
        retry_policy: "unknown".to_string(),
        concurrency: "unknown".to_string(),
        approval_required: false,
        dashboard_provider: false,
        required_scope: None,
        dashboard_route: None,
        input_schema,
    };
    apply_registry_metadata(&mut descriptor, &handler);
    CapabilityRegistration {
        descriptor,
        handler,
    }
}

fn dashboard_business_registration(
    id: &str,
    name: &str,
    description: &str,
    risk_level: &str,
    input_schema: Value,
    handler: CapabilityHandler,
) -> CapabilityRegistration {
    let mut item = registration(id, name, description, risk_level, input_schema, handler);
    item.descriptor.source = "plugin:com.himind.dashboard-business".to_string();
    item.descriptor.contract_source = "agent:dashboard-fallback".to_string();
    item.descriptor.availability = CapabilityAvailability::ControlPlane;
    item
}

fn dashboard_knowledge_registration(
    id: &str,
    name: &str,
    description: &str,
    risk_level: &str,
    input_schema: Value,
    handler: CapabilityHandler,
) -> CapabilityRegistration {
    let mut item = registration(id, name, description, risk_level, input_schema, handler);
    item.descriptor.source = "plugin:com.himind.knowledge".to_string();
    item.descriptor.contract_source = "agent:dashboard-fallback".to_string();
    item.descriptor.availability = CapabilityAvailability::ControlPlane;
    item
}

fn media_registration(
    id: &str,
    name: &str,
    description: &str,
    risk_level: &str,
    input_schema: Value,
    handler: CapabilityHandler,
) -> CapabilityRegistration {
    let mut item = registration(id, name, description, risk_level, input_schema, handler);
    item.descriptor.source = "builtin:himind-media".to_string();
    item.descriptor.availability = CapabilityAvailability::ControlPlane;
    item
}

/// 已退役的能力 ID → 新 ID（ADR 0119 生命周期）。
///
/// 别名只做**调用侧解析**：不参与发现、不进入 `tools/list`、不写进能力目录，
/// 因此旧 Skill / 旧客户端在过渡期仍能调用，而命名契约只暴露新 ID。
/// 保留窗口：至少 2 个发布周期；退役 ID 永久禁止复用。
fn capability_id_aliases(capability_id: &str) -> Option<&'static str> {
    match capability_id.trim() {
        "environment.status" => Some("extension.environment.status"),
        "environment.install" => Some("extension.environment.install"),
        "environment.verify" => Some("extension.environment.verify"),
        "environment.remove" => Some("extension.environment.remove"),
        "environment.set_location" => Some("extension.environment.location.set"),
        "environment.migrate_location" => Some("extension.environment.location.migrate"),
        "mission.follow_up.add" => Some("mission.follow-up.add"),
        "mission.task.cancel_pending" => Some("mission.task.cancel-pending"),
        "runtime.workspace.check" => Some("workspace.runtime.check"),
        "runtime.workspace.resolve" => Some("workspace.runtime.resolve"),
        // 媒体：`media.*` 由工作台交还 Agent 本机，工作台通道迁到 `workbench.media.*`。
        // 本机媒体能力（media.image.*、media.video.generate、media.job.*）已经占用
        // 了这些 ID —— `media.*` = 本机执行，不能被别名劫持到工作台契约上；
        // 只有本机没有对应能力的语音两条保留旧 ID 过渡别名。
        "media.audio.speech" => Some("workbench.media.audio.speech"),
        "media.audio.transcribe" => Some("workbench.media.audio.transcribe"),
        // 命名收敛 P1（硬违规批次，2026-10-12）。
        "ai.service.custom.list_models" => Some("ai.service.custom.model.list"),
        "exhibit.migration_source.scan" => Some("workspace.exhibit.migration.scan"),
        "exhibit.repository.import_local" => Some("workspace.exhibit.repository.import"),
        "inner_admin.login_status" => Some("network.inner-admin.login.status"),
        "inner_admin.sync_exhibits" => Some("network.inner-admin.exhibit.sync"),
        "mcp.registration.apply_all" => Some("mcp.registration.apply-all"),
        "mcp.registration.remove_all" => Some("mcp.registration.remove-all"),
        "system.open_folder" => Some("system.folder.open"),
        // 命名收敛 P2（域收敛批次，2026-10-12）。
        "exhibit.workspace.build" => Some("workspace.exhibit.build"),
        "exhibit.workspace.build.cancel" => Some("workspace.exhibit.build.cancel"),
        "exhibit.workspace.build.status" => Some("workspace.exhibit.build.status"),
        "exhibit.workspace.open" => Some("workspace.exhibit.open"),
        "exhibit.workspace.status.local" => Some("workspace.exhibit.status"),
        "exhibit.workspace.checkout" => Some("svn.exhibit.workspace.checkout"),
        "exhibit.workspace.status" => Some("svn.exhibit.workspace.status"),
        "exhibit.workspace.update" => Some("svn.exhibit.workspace.update"),
        "filesystem.delete" => Some("system.filesystem.delete"),
        "remote.connect" => Some("device.remote.connect"),
        "github.account.get" => Some("vcs.github.account.get"),
        "github.account.remove" => Some("vcs.github.account.remove"),
        "github.account.set" => Some("vcs.github.account.set"),
        "github.app.authorize.poll" => Some("vcs.github.app.authorize.poll"),
        "github.app.authorize.start" => Some("vcs.github.app.authorize.start"),
        "github.app.installation.select" => Some("vcs.github.app.installation.select"),
        "github.app.installations" => Some("vcs.github.app.installation.list"),
        "scan.projects" => Some("workspace.project.scan"),
        "upload.code" => Some("workspace.code.upload"),
        "upload.placeholder" => Some("workspace.placeholder.upload"),
        "software.distribution.release.publish" => Some("distribution.release.publish"),
        _ => None,
    }
}

/// 能力 ID 命名规范（ADR 0119）的硬规则实现。
///
/// 只做机械可判定的部分：分隔符/字符集、段数与长度、版本后缀、重复段。
/// 领域与动作词表属于评审规则，不在这里硬编码，避免把历史命名空间一次判死。
pub(crate) fn capability_id_naming_violations(id: &str) -> Vec<&'static str> {
    capability_id_naming_violations_allow(id, &[])
}

/// 与 [`capability_id_naming_violations`] 相同，但允许额外的首段域（ADR 0119 插件规则：
/// 插件能力可以用自己的命名空间作为首段，例如 `work-log.project.path.map`）。
pub(crate) fn capability_id_naming_violations_allow(
    id: &str,
    extra_domains: &[&str],
) -> Vec<&'static str> {
    let mut violations = capability_id_structure_violations(id);
    if let Some(first) = id.split('.').next() {
        let domains = capability_naming_domains();
        if !domains.is_empty()
            && !domains.iter().any(|domain| *domain == first)
            && !extra_domains.iter().any(|domain| *domain == first)
        {
            violations.push("首段必须是 ADR 0119 领域注册表（或插件命名空间）中的边界");
        }
    }
    violations.sort();
    violations.dedup();
    violations
}

/// 规则文件里的领域注册表（插件校验复用同一份）。
pub(crate) fn capability_naming_domains() -> Vec<&'static str> {
    capability_naming_rules()["domains"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// 只做结构校验（字符集/段数/长度/版本/重复段），不含领域白名单。
pub(crate) fn capability_id_structure_violations(id: &str) -> Vec<&'static str> {
    let rules = capability_naming_rules();
    let max_len = rules["id"]["maxLength"].as_u64().unwrap_or(48) as usize;
    let min_segments = rules["id"]["minSegments"].as_u64().unwrap_or(2) as usize;
    let max_segments = rules["id"]["maxSegments"].as_u64().unwrap_or(5) as usize;
    let mut violations = Vec::new();
    if id.is_empty() || id.len() > max_len {
        violations.push("长度超出规则文件上限（contracts/capability-naming-rules.json）");
    }
    if id.contains('_') {
        violations.push("不得使用下划线：层级用 `.`，词内复合用 `-`");
    }
    let segments: Vec<&str> = id.split('.').collect();
    if !(min_segments..=max_segments).contains(&segments.len()) {
        violations.push("段数超出规则文件区间");
    }
    for segment in &segments {
        let valid = !segment.is_empty()
            && segment
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_lowercase())
            && !segment.ends_with('-')
            && segment
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-');
        if !valid {
            violations.push("每段必须小写，以字母开头，只含字母/数字/连字符");
            break;
        }
    }
    if let Some(last) = segments.last() {
        let version = last
            .strip_prefix('v')
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()));
        if version {
            violations.push("版本不得进入能力 ID，请使用 version 字段");
        }
    }
    for window in segments.windows(2) {
        if window[0] == window[1] {
            violations.push("不得出现重复段");
            continue;
        }
        // 按 `-` 分词比较，避免用子串判等（`tar-get` 会误伤 `get`）。
        let parent: Vec<&str> = window[0].split('-').collect();
        let child: Vec<&str> = window[1].split('-').collect();
        if child.iter().any(|token| parent.contains(token)) {
            violations.push("子段与父段语义重复");
        }
    }
    violations.sort();
    violations.dedup();
    violations
}

/// 能力 ID 命名规则的机器可读事实源（ADR 0119）。
///
/// 内核、插件校验器与 Dashboard 目录校验共读同一份文件，避免三处各写一套。
const CAPABILITY_NAMING_RULES_JSON: &str =
    include_str!("../../contracts/capability-naming-rules.json");

fn capability_naming_rules() -> &'static Value {
    static RULES: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    RULES.get_or_init(|| {
        serde_json::from_str(CAPABILITY_NAMING_RULES_JSON)
            .expect("contracts/capability-naming-rules.json 必须是合法 JSON")
    })
}

/// 命名边界与可见性必须一致：`media.*` ⇒ local、`workbench.*` ⇒ control_plane。
fn capability_boundary_availability_violation(id: &str, availability: &str) -> Option<String> {
    let rules = capability_naming_rules();
    for rule in rules["boundaryRules"].as_array()? {
        let prefix = rule["prefix"].as_str()?;
        if id.starts_with(prefix) {
            let expected = rule["availability"].as_str()?;
            if availability != expected {
                return Some(format!(
                    "边界 `{prefix}` 的可见性必须是 `{expected}`，实际 `{availability}`"
                ));
            }
        }
    }
    None
}

/// 待整改的历史内置能力 ID → 目标 ID（**只允许减少**）。
///
/// 改好一个就从这里删一个；新增能力不得加入此清单，否则门禁失败。
const LEGACY_CAPABILITY_ID_MIGRATIONS: &[(&str, &str)] = &[];
/// 本机生图能力：与 `media_registration` 共用媒体命名空间，但服务源是本机自定义
/// AI 服务，不经过 AI 工作台，因此在独立模式下也必须保持可见可用。
fn local_media_registration(
    id: &str,
    name: &str,
    description: &str,
    risk_level: &str,
    input_schema: Value,
    handler: CapabilityHandler,
) -> CapabilityRegistration {
    let mut item = registration(id, name, description, risk_level, input_schema, handler);
    item.descriptor.source = "builtin:himind-media".to_string();
    item.descriptor.availability = CapabilityAvailability::Local;
    item
}

fn media_generate_schema(reference_required: bool) -> Value {
    let mut required = vec!["prompt"];
    if reference_required {
        required.push("reference_file_ids");
    }
    json!({
        "type": "object",
        "properties": {
            "prompt": {"type":"string", "maxLength":12000},
            "model": {"type":"string"},
            "reference_file_ids": {"type":"array", "maxItems":16, "items":{"type":"string"}},
            "parameters": {
                "type":"object",
                "properties": {
                    "aspect_ratio":{"type":"string"},
                    "resolution":{"type":"string"},
                    "duration_seconds":{"type":"number", "minimum":1},
                    "voice":{"type":"string"},
                    "format":{"type":"string"},
                    "output_count":{"type":"integer", "minimum":1, "maximum":8}
                },
                "additionalProperties":true
            },
            "project_id":{"type":"string"},
            "work_item_id":{"type":"string"},
            "agent_run_id":{"type":"string"}
        },
        "required": required,
        "additionalProperties": false
    })
}

fn media_ai_tag_batch_start_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array", "minItems": 1, "maxItems": 500,
                "items": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string", "minLength": 1, "maxLength": 100},
                        "path": {"type": "string", "maxLength": 2000},
                        "image": {"type": "string", "maxLength": 12000000}
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }
            },
            "profile": {"enum": ["fast", "full", "ocr"], "description": "批量建议 fast；ocr 用于画面文字"},
            "service": {"type": "string", "maxLength": 120},
            "model": {"type": "string", "maxLength": 200},
            "max_edge": {"type": "integer", "minimum": 128, "maximum": 1536},
            "max_output_tokens": {"type": "integer", "minimum": 64, "maximum": 2000},
            "concurrency": {"type": "integer", "minimum": 1, "maximum": 4},
            "attempts": {"type": "integer", "minimum": 1, "maximum": 3, "description": "单条失败重试次数，默认 2"},
            "reasoning_effort": {"enum": ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"]},
            "budget_tokens": {"type": "integer", "minimum": 0, "description": "作业 token 上限，0 表示不限"},
            "prompt": {"type": "string", "maxLength": 4000}
        },
        "required": ["items"],
        "additionalProperties": false
    })
}

fn media_ai_tag_batch_resume_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "job_id": {"type": "string", "minLength": 1, "maxLength": 120},
            "max_edge": {"type": "integer", "minimum": 128, "maximum": 1536},
            "max_output_tokens": {"type": "integer", "minimum": 64, "maximum": 2000},
            "attempts": {"type": "integer", "minimum": 1, "maximum": 3},
            "concurrency": {"type": "integer", "minimum": 1, "maximum": 4}
        },
        "required": ["job_id"],
        "additionalProperties": false
    })
}

fn media_ai_tag_batch_status_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "job_id": {"type": "string", "minLength": 1, "maxLength": 120}
        },
        "required": ["job_id"],
        "additionalProperties": false
    })
}

fn media_ai_describe_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type":"string", "minLength":1, "maxLength":2000, "description":"本地图片绝对路径"},
            "image": {"type":"string", "maxLength":12000000, "description":"data URL 形式的图片；与 path 二选一"},
            "prompt": {"type":"string", "maxLength":4000},
            "profile": {"enum":["fast","full","ocr"], "description":"fast 只出标签，full 出标签+描述+质量，ocr 只出文字"},
            "max_edge": {"type":"integer", "minimum":128, "maximum":1536, "description":"图片最长边；批量建议 320–512"},
            "max_output_tokens": {"type":"integer", "minimum":64, "maximum":2000},
            "reasoning_effort": {"enum":["none","minimal","low","medium","high","xhigh","max","ultra"], "description":"按模型能力选择；不支持会返回错误"},
            "service": {"type":"string", "maxLength":120, "description":"custom:<id>；留空使用激活服务"},
            "model": {"type":"string", "maxLength":200}
        },
        "required": [],
        "additionalProperties": false
    })
}

fn media_provider_catalog_schema() -> Value {
    json!({"type":"object","properties":{
        "capability":{"type":"string","description":"能力 ID，如 image.generate 或 media.audio.speech"},
        "execution_mode":{"type":"string","enum":["sync","stream","async"]},
        "required_features":{"type":"array","items":{"type":"string"},"maxItems":32},
        "ready_only":{"type":"boolean","description":"仅返回本机配置可执行的绑定；不表示上游已测健康"}
    },"additionalProperties":false})
}

fn media_route_plan_schema() -> Value {
    crate::store::ai_selection::extend_schema(json!({"type":"object","properties":{
        "capability":{"type":"string","description":"能力 ID，如 media.image.generate 或 audio.speech"},
        "service":{"type":"string","maxLength":80},
        "model":{"type":"string","maxLength":160},
        "payload":{"type":"object","additionalProperties":true,"description":"可选：按解析出的模型执行本地输入预检"}
    },"required":["capability"],"additionalProperties":false}))
}

fn media_image_generate_local_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "prompt": {
                "type": "string",
                "minLength": 1,
                "maxLength": 8000,
                "description": "图片描述（提示词）"
            },
            "service": {
                "type": "string",
                "maxLength": 80,
                "description": "服务源：custom:<id>；留空表示跟随该能力的 Agent 默认路由；指定服务时跟随其能力默认模型"
            },
            "model": {
                "type": "string",
                "maxLength": 160,
                "description": "生图模型；指定后固定该模型，不会被路由默认模型覆盖"
            },
            "size": {
                "type": "string",
                "maxLength": 32,
                "description": "图片尺寸，如 1024x1024"
            },
            "quality": {
                "type": "string",
                "maxLength": 32,
                "description": "质量档位，如 high / medium / low"
            },
            "n": {
                "type": "integer",
                "minimum": 1,
                "maximum": 4,
                "description": "生成张数，默认 1"
            },
            "output_dir": {
                "type": "string",
                "maxLength": 2000,
                "description": "保存目录（绝对路径）；留空保存到工作区 .himind/media"
            },
            "filename": {
                "type": "string",
                "maxLength": 120,
                "description": "文件名前缀（可选）"
            },
            "inline": {
                "type": "boolean",
                "description": "是否把图片内联返回给 AI 对话，默认 true"
            },
            "parameters": {
                "type": "object",
                "description": "provider 专属参数（如火山方舟的 watermark、sequential_image_generation）",
                "additionalProperties": true
            }
        },
        "required": ["prompt"],
        "additionalProperties": false
    })
}

fn media_image_edit_local_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "prompt": {
                "type": "string",
                "minLength": 1,
                "maxLength": 8000,
                "description": "改图要求（提示词）"
            },
            "input_images": {
                "type": "array",
                "minItems": 1,
                "maxItems": 4,
                "items": { "type": "string", "maxLength": 2000 },
                "description": "参考图：工作区内的绝对路径，或上一轮结果的 media:<id>"
            },
            "mask": {
                "type": "string",
                "maxLength": 2000,
                "description": "可选蒙版（仅 openai-images-edit 适配器使用）"
            },
            "service": {
                "type": "string",
                "maxLength": 80,
                "description": "服务源：custom:<id>；留空表示按「改图默认服务 → 激活服务 → 唯一支持改图的服务」解析"
            },
            "model": {
                "type": "string",
                "maxLength": 160,
                "description": "改图模型；留空表示使用服务上配置的 image.edit 槽位"
            },
            "size": { "type": "string", "maxLength": 32 },
            "quality": { "type": "string", "maxLength": 32 },
            "n": { "type": "integer", "minimum": 1, "maximum": 4 },
            "output_dir": { "type": "string", "maxLength": 2000 },
            "filename": { "type": "string", "maxLength": 120 },
            "inline": { "type": "boolean", "description": "是否把结果内联返回给 AI 对话，默认 true" },
            "parameters": {
                "type": "object",
                "description": "provider 专属参数（透传给改图请求体）",
                "additionalProperties": true
            }
        },
        "required": ["prompt", "input_images"],
        "additionalProperties": false
    })
}

fn media_video_generate_local_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "prompt": { "type": "string", "minLength": 1, "maxLength": 8000, "description": "视频内容描述" },
            "input_images": {
                "type": "array",
                "maxItems": 2,
                "items": { "type": "string", "maxLength": 2000 },
                "description": "可选参考图（首帧/尾帧）：工作区内绝对路径或 media:<id>"
            },
            "duration_seconds": { "type": "number", "minimum": 1, "maximum": 60, "description": "视频时长（秒）" },
            "ratio": { "type": "string", "maxLength": 16, "description": "画面比例，如 16:9 / 9:16" },
            "resolution": { "type": "string", "maxLength": 16, "description": "分辨率档位，如 720p / 1080p" },
            "service": { "type": "string", "maxLength": 80, "description": "服务源：custom:<id>；留空表示自动选择" },
            "model": { "type": "string", "maxLength": 160, "description": "生视频模型；留空使用服务上的 video.generate 槽位" },
            "output_dir": { "type": "string", "maxLength": 2000 },
            "filename": { "type": "string", "maxLength": 120 },
            "parameters": { "type": "object", "additionalProperties": true, "description": "provider 专属参数" }
        },
        "required": ["prompt"],
        "additionalProperties": false
    })
}

fn media_audio_speech_local_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "text": {
                "type": "string",
                "minLength": 1,
                "maxLength": 4096,
                "description": "要合成的文本"
            },
            "service": {
                "type": "string",
                "maxLength": 80,
                "description": "服务源：custom:<id>；留空按语音默认服务、激活服务或唯一支持语音的服务解析"
            },
            "model": {
                "type": "string",
                "maxLength": 160,
                "description": "语音模型；留空使用服务上的 audio.speech 槽位"
            },
            "voice": {
                "type": "string",
                "maxLength": 120,
                "description": "Provider 音色 ID；默认 alloy"
            },
            "format": {
                "type": "string",
                "enum": ["mp3", "opus", "aac", "flac", "wav", "pcm"],
                "description": "输出音频格式，默认 mp3"
            },
            "speed": {
                "type": "number",
                "minimum": 0.25,
                "maximum": 4.0
            },
            "output_dir": {
                "type": "string",
                "maxLength": 2000,
                "description": "保存目录（绝对路径）；留空保存到会话/Agent 媒体目录"
            },
            "filename": {
                "type": "string",
                "maxLength": 120
            },
            "provider_options": {
                "type": "object",
                "additionalProperties": true,
                "description": "Provider 专属参数；不能覆盖 model/input/voice/response_format/speed"
            }
        },
        "required": ["text"],
        "additionalProperties": false
    })
}

fn media_audio_transcribe_local_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "file": {
                "type": "string",
                "maxLength": 2000,
                "description": "待转写音频的绝对路径"
            },
            "service": {
                "type": "string",
                "maxLength": 80,
                "description": "服务源：custom:<id>；留空自动解析"
            },
            "model": {
                "type": "string",
                "maxLength": 160,
                "description": "转写模型；留空使用服务上的 audio.transcribe 槽位"
            },
            "language": {
                "type": "string",
                "maxLength": 32,
                "description": "可选语言提示，如 zh / en"
            },
            "prompt": {
                "type": "string",
                "maxLength": 2000,
                "description": "可选转写提示"
            },
            "format": {
                "type": "string",
                "enum": ["json", "text", "verbose_json", "srt", "vtt"],
                "description": "返回格式，默认 json"
            },
            "provider_options": {
                "type": "object",
                "additionalProperties": true,
                "description": "Provider 专属字段；不能覆盖 file/model/response_format/language/prompt"
            }
        },
        "required": ["file"],
        "additionalProperties": false
    })
}

fn media_job_local_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "job_id": { "type": "string", "minLength": 1, "maxLength": 160 } },
        "required": ["job_id"],
        "additionalProperties": false
    })
}

fn media_job_wait_local_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "job_id": { "type": "string", "minLength": 1, "maxLength": 160 },
            "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 900 }
        },
        "required": ["job_id"],
        "additionalProperties": false
    })
}

fn media_transcribe_schema() -> Value {
    json!({
        "type":"object",
        "properties":{
            "reference_file_ids":{"type":"array", "minItems":1, "maxItems":16, "items":{"type":"string"}},
            "model":{"type":"string"},
            "parameters":{"type":"object", "additionalProperties":true},
            "project_id":{"type":"string"},
            "work_item_id":{"type":"string"},
            "agent_run_id":{"type":"string"}
        },
        "required":["reference_file_ids"],
        "additionalProperties":false
    })
}

fn media_job_schema() -> Value {
    json!({
        "type":"object",
        "properties":{"job_id":{"type":"string"}},
        "required":["job_id"],
        "additionalProperties":false
    })
}

fn conversation_preview_owner<'a>(
    plugins: &PluginSnapshot,
    registration: &'a CapabilityRegistration,
) -> Option<&'a str> {
    let CapabilityHandler::PluginCapability(id) = &registration.handler else {
        return None;
    };
    let owner = registration.descriptor.source.strip_prefix("plugin:")?;
    let plugin = plugins.plugin(owner)?;
    plugin
        .views
        .iter()
        .filter_map(|view| view.conversation_preview.as_ref())
        .any(|preview| {
            [
                Some(preview.start_capability.as_str()),
                Some(preview.status_capability.as_str()),
                preview.stop_capability.as_deref(),
                preview.build_capability.as_deref(),
                preview.verify_capability.as_deref(),
            ]
            .contains(&Some(id.as_str()))
        })
        .then_some(owner)
}

/// 把一个插件能力登记进注册表。
///
/// 与既有注册（内核内置或先到插件）能力 ID 冲突的条目会被跳过，并把原因写进
/// `conflicts`，而不是让整张注册表构建失败——一个插件重名不该拖垮整台 Agent 的
/// 能力面。插件内部重名同样在这里被拦下（先到者保留）。
fn register_plugin_capability(
    registry: &mut BTreeMap<String, CapabilityRegistration>,
    plugin_id: &str,
    plugin_version: &str,
    package_role: &str,
    availability: CapabilityAvailability,
    capability: &crate::capability::plugin::PluginCapabilityManifest,
    conflicts: &mut Vec<String>,
) {
    let capability_id = capability.id.clone();
    let source_prefix = if package_role == "application" {
        "app"
    } else {
        "plugin"
    };
    let mut registration = CapabilityRegistration {
        descriptor: CapabilityDescriptor {
            id: capability_id.clone(),
            version: plugin_version.to_string(),
            name: capability.description.clone(),
            description: capability.description.clone(),
            risk_level: capability.risk_level.clone(),
            source: format!("{source_prefix}:{plugin_id}"),
            contract_source: format!("plugin:{plugin_id}:manifest"),
            contract_generation: None,
            availability,
            execution_mode: "provider_defined".to_string(),
            supports_progress: false,
            supports_cancel: false,
            idempotency: "provider_defined".to_string(),
            retry_policy: "provider_defined".to_string(),
            concurrency: "provider_defined".to_string(),
            approval_required: false,
            dashboard_provider: false,
            required_scope: None,
            dashboard_route: None,
            input_schema: capability.input_schema.clone(),
        },
        handler: CapabilityHandler::PluginCapability(capability_id.clone()),
    };
    apply_registry_metadata(&mut registration.descriptor, &registration.handler);
    if let Err(error) = insert_registration(registry, registration) {
        let owner = registry
            .get(&capability_id)
            .map(|existing| existing.descriptor.source.clone())
            .unwrap_or_else(|| format!("插件 {plugin_id}"));
        conflicts.push(format!(
            "能力 ID `{capability_id}` 已被 {owner} 占用，该能力已跳过（{error}）"
        ));
    }
}

fn insert_registration(
    registry: &mut BTreeMap<String, CapabilityRegistration>,
    mut registration: CapabilityRegistration,
) -> Result<(), Box<dyn Error>> {
    let id = registration.descriptor.id.trim().to_string();
    if id.is_empty() {
        return Err("capability id is required".into());
    }
    if registration.descriptor.version.trim().is_empty() {
        return Err(format!("capability version is required: {id}").into());
    }
    if !matches!(
        registration.descriptor.execution_mode.as_str(),
        "sync" | "long_running" | "provider_defined"
    ) {
        return Err(format!("invalid execution mode for capability: {id}").into());
    }
    if !matches!(
        registration.descriptor.idempotency.as_str(),
        "safe" | "conditional" | "not_guaranteed" | "provider_defined" | "unknown"
    ) {
        return Err(format!("invalid idempotency contract for capability: {id}").into());
    }
    if !matches!(
        registration.descriptor.retry_policy.as_str(),
        "safe" | "idempotency_key" | "never" | "provider_defined" | "unknown"
    ) {
        return Err(format!("invalid retry policy for capability: {id}").into());
    }
    if !matches!(
        registration.descriptor.concurrency.as_str(),
        "parallel" | "keyed" | "exclusive" | "provider_defined" | "unknown"
    ) {
        return Err(format!("invalid concurrency policy for capability: {id}").into());
    }
    // Every Dashboard-owned capability must declare the OAuth scope that the
    // Gateway will resolve before invoking it. This catches accidental drift
    // between the business registry and the authorization table at startup.
    if registration.descriptor.dashboard_provider
        && registration.descriptor.required_scope.is_none()
    {
        return Err(format!("Dashboard capability is missing required scope: {id}").into());
    }
    if registry.contains_key(&id) {
        return Err(format!("duplicate capability id: {id}").into());
    }
    registration.descriptor.id = id.clone();
    registry.insert(id, registration);
    Ok(())
}

/// 工具链阻塞的升级提示：把「本机哪个扩展来源能拿到达标版本」一并说清。
///
/// 组织通道和本地/GitHub 来源的版本可能长期错位，只回报「版本太低」会让模型和
/// 用户都停在原地：既不知道本机能不能升，也不知道去哪升。这里复用扩展来源快照
/// （内存缓存 + 跨进程文件锁，成本可接受），供 preflight 的 remediation 直接给出
/// 出处；快照不可用时不追加任何说法，避免编造来源。
fn authoring_upgrade_hint(asset_kind: &str, asset_id: &str, minimum: &str) -> String {
    let candidates: Vec<(String, String)> = match asset_kind {
        "plugin" => crate::app::extension_source::plugin_versions(asset_id)
            .unwrap_or_default()
            .into_iter()
            .map(|item| (item.version, item.source))
            .collect(),
        "skill" => crate::app::extension_source::skill_versions(asset_id)
            .unwrap_or_default()
            .into_iter()
            .map(|item| (item.version, item.source))
            .collect(),
        _ => Vec::new(),
    };
    let Some(best) = candidates
        .iter()
        .max_by(|left, right| crate::skill::resolver::compare_versions(&left.0, &right.0))
    else {
        return format!(
            "本机扩展来源里没有 {asset_id} 的任何镜像，先在「我的能力 → 来源管理」添加包含它的来源。"
        );
    };
    if crate::skill::resolver::compare_versions(&best.0, minimum) != std::cmp::Ordering::Less {
        format!(
            "本机扩展来源最高可拿到 {}（来源 {}）：在「我的能力」里安装该来源版本即可。",
            best.0, best.1
        )
    } else {
        format!(
            "本机所有来源最高只有 {}（来源 {}），需要先把 ≥{} 的版本发布到组织/开发环境通道。",
            best.0, best.1, minimum
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn plugin_broker_checks_both_manifests_and_exact_approved_write() {
        use super::*;
        use crate::capability::types::InvocationSource;
        let _guard = crate::store::paths::test_env_lock();
        let root = std::env::temp_dir().join(format!("broker-contract-{}", rand::random::<u64>()));
        let old_home = std::env::var_os("HIMIND_AGENT_HOME");
        let old_dev = std::env::var_os("HIMIND_PLUGIN_DEVELOPMENT_REGISTRY");
        struct Restore(Option<std::ffi::OsString>, Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (key, previous) in [
                    ("HIMIND_AGENT_HOME", &self.0),
                    ("HIMIND_PLUGIN_DEVELOPMENT_REGISTRY", &self.1),
                ] {
                    if let Some(value) = previous {
                        std::env::set_var(key, value);
                    } else {
                        std::env::remove_var(key);
                    }
                }
            }
        }
        let _restore = Restore(old_home, old_dev);
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        std::env::set_var(
            "HIMIND_PLUGIN_DEVELOPMENT_REGISTRY",
            root.join("development.json"),
        );
        let consumer = "com.test.archivist";
        let producer = "com.test.bulletin";
        let permission = crate::capability::plugin::BROKER_EXTERNAL_WRITE_PERMISSION;
        let read = "bulletin.entry.read";
        let write = "bulletin.entry.publish";
        let parent = "archivist.entry.submit";
        let install = |id: &str, data: &Value| {
            let path = root.join("plugins").join(id).join("current");
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("plugin.json"), serde_json::to_vec(data).unwrap()).unwrap();
            std::fs::write(path.join("plugin.exe"), b"fixture").unwrap();
        };
        let mut consumer_manifest = json!({
            "id":consumer,"name":"Archivist","version":"1.0.0","entry":"plugin.exe","runtime":"process-jsonrpc-stdio","storage":"managed-v1",
            "permissions":[permission],"capability_dependencies":[read,write,"plugin.invoke","market.install"],
            "capabilities":[{"id":parent,"risk_level":"network_write",
                "input_schema":{"type":"object"},"broker_write_scope":{"capability":write,"input_field":"publish"}}]
        });
        let mut producer_manifest = json!({
            "id":producer,"name":"Bulletin","version":"1.0.0","entry":"plugin.exe","runtime":"process-jsonrpc-stdio","storage":"managed-v1",
            "permissions":[permission],"capabilities":[
                {"id":read,"risk_level":"read_only","broker_export":true,"input_schema":{"type":"object"}},
                {"id":write,"risk_level":"network_write","broker_export":true,
                    "input_schema":{"type":"object","properties":{"destination":{"type":"string"}},"required":["destination"],"additionalProperties":false}}
            ]
        });
        install(consumer, &consumer_manifest);
        install(producer, &producer_manifest);
        let mut options = Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        // The process-wide manager may belong to an earlier test's temporary home.
        let gateway = CapabilityGateway::new_with_approval_manager(
            options,
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
            Arc::new(ApprovalManager::new()),
        );
        let catalog = gateway.registry().unwrap();
        let root_context = InvocationContext::tauri();
        let mut child_context =
            InvocationContext::new(InvocationSource::Plugin, format!("plugin:{consumer}"));
        child_context.capability_chain.push(parent.into());
        let request = json!({"destination":"fixture"});
        assert!(
            authorize_broker_invocation(&child_context, &catalog, read, read, &json!({})).is_ok()
        );
        assert!(authorize_broker_invocation(
            &child_context,
            &catalog,
            "market.install",
            "market.install",
            &json!({})
        )
        .is_err());
        assert!(gateway
            .invoke(
                &child_context,
                "plugin.invoke",
                json!({"capability_id":read})
            )
            .is_err());
        assert!(
            authorize_broker_invocation(&root_context, &catalog, write, write, &request).is_err()
        );
        assert!(
            authorize_broker_invocation(&child_context, &catalog, write, write, &request).is_err()
        );
        assert!(prepare_broker_write(
            &root_context,
            &catalog,
            &catalog.registrations[parent],
            &json!({"confirmed":true})
        )
        .is_err());
        let review = |approved| {
            std::thread::scope(|scope| {
                let call = scope.spawn(|| {
                    gateway
                        .review_broker_write(
                            &root_context,
                            &catalog,
                            &catalog.registrations[parent],
                            &json!({"publish":request}),
                        )
                        .map_err(|error| error.to_string())
                });
                let deadline = Instant::now() + Duration::from_secs(8);
                let pending = loop {
                    if let Some(pending) = gateway
                        .approval_manager
                        .list_pending()
                        .into_iter()
                        .find(|pending| pending.request_type == parent)
                    {
                        break pending;
                    }
                    assert!(Instant::now() < deadline, "host approval was not presented");
                    std::thread::sleep(Duration::from_millis(20));
                };
                let binding_shown = pending.description.contains(producer)
                    && pending.description.contains(write)
                    && pending.description.contains("\"destination\": \"fixture\"");
                gateway
                    .approval_manager
                    .respond(&pending.id, approved)
                    .unwrap();
                assert!(binding_shown);
                call.join().unwrap()
            })
        };
        assert!(review(false).is_err());
        let frozen = review(true).unwrap().unwrap();
        child_context.approved_broker_write = Some(frozen);
        assert!(
            authorize_broker_invocation(&child_context, &catalog, write, write, &request).unwrap()
        );
        assert!(authorize_broker_invocation(
            &child_context,
            &catalog,
            write,
            write,
            &json!({"destination":"changed"})
        )
        .is_err());
        consumer_manifest["capability_dependencies"] = json!([write]);
        install(consumer, &consumer_manifest);
        assert!(authorize_broker_invocation(
            &child_context,
            &gateway.registry().unwrap(),
            read,
            read,
            &json!({})
        )
        .is_err());
        consumer_manifest["capability_dependencies"] = json!([read, write]);
        install(consumer, &consumer_manifest);
        producer_manifest["capabilities"][0]["broker_export"] = json!(false);
        install(producer, &producer_manifest);
        assert!(authorize_broker_invocation(
            &child_context,
            &gateway.registry().unwrap(),
            read,
            read,
            &json!({})
        )
        .is_err());
        std::fs::write(root.join("plugins").join(producer).join("disabled"), b"").unwrap();
        let disabled = gateway.registry().unwrap();
        assert!(!disabled.registrations.contains_key(write));
        assert!(prepare_broker_write(
            &root_context,
            &disabled,
            &disabled.registrations[parent],
            &json!({"publish":request})
        )
        .is_err());
        drop(gateway);
        std::fs::remove_dir_all(&root).unwrap();
    }

    use super::*;
    use crate::capability::types::{InvocationSource, InvocationTransport};

    #[test]
    fn mission_result_resolver_is_local_read_only_and_requires_exact_identity() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let item = registry.get("mission.result.resolve").unwrap();
        assert_eq!(item.descriptor.availability, CapabilityAvailability::Local);
        assert_eq!(item.descriptor.risk_level, "read_only");
        assert!(!item.descriptor.approval_required);
        assert_eq!(
            std::mem::discriminant(&item.handler),
            std::mem::discriminant(&CapabilityHandler::MissionResultResolve)
        );
        let valid =
            json!({"project_id":"project","mission_id":"mission","occurrence_id":"occurrence"});
        validate_capability_input_schema(&item.descriptor.input_schema, &valid).unwrap();
        let mut unexpected_file = valid.clone();
        unexpected_file["path"] = json!("C:/unrelated/file");
        assert!(
            validate_capability_input_schema(&item.descriptor.input_schema, &unexpected_file)
                .is_err()
        );
        let mut missing_occurrence = valid;
        missing_occurrence
            .as_object_mut()
            .unwrap()
            .remove("occurrence_id");
        assert!(validate_capability_input_schema(
            &item.descriptor.input_schema,
            &missing_occurrence
        )
        .is_err());
    }

    #[test]
    fn schedule_authorization_actual_browser_request_matches_gateway_schema() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let schema = &registry
            .get("schedule.mission.authorization.request")
            .unwrap()
            .descriptor
            .input_schema;
        let input = match std::env::var_os("HIMIND_SCHEDULE_BROWSER_REQUEST") {
            Some(path) => serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap(),
            None => {
                json!({"contract_version":"scheduled_candidate_policy.v2","schedule_id":"browser-plan","template_mission_id":"confirmed-template",
                "read_paths":["."],"write_paths":["frontend/src"],"max_tasks":4,
                "budget":{"max_rounds":8,"max_minutes":30,"max_repair_attempts":0,"max_total_tokens":null},
                "expires_at":1900000000,"max_occurrences":2})
            }
        };
        validate_capability_input_schema(schema, &input).unwrap();
        let mut read_only = input.clone();
        read_only["write_paths"] = json!([]);
        validate_capability_input_schema(schema, &read_only).unwrap();
        let mut missing_write_paths = read_only.clone();
        missing_write_paths
            .as_object_mut()
            .unwrap()
            .remove("write_paths");
        assert!(validate_capability_input_schema(schema, &missing_write_paths).is_err());
        let mut missing_version = input.clone();
        missing_version
            .as_object_mut()
            .unwrap()
            .remove("contract_version");
        assert!(validate_capability_input_schema(schema, &missing_version).is_err());
        let mut legacy_version = input.clone();
        legacy_version["contract_version"] = json!("scheduled_candidate_policy.v1");
        assert!(validate_capability_input_schema(schema, &legacy_version).is_err());
        let mut unsupported_repair = input.clone();
        unsupported_repair["budget"]["max_repair_attempts"] = json!(1);
        assert!(validate_capability_input_schema(schema, &unsupported_repair).is_err());
        let mut old_payload = read_only;
        old_payload["budget"]["max_cost"] = Value::Null;
        assert!(validate_capability_input_schema(schema, &old_payload).is_err());
    }

    #[test]
    fn extension_library_capabilities_are_local_and_use_host_approval() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        for (id, handler, risk_level, approval_required) in [
            (
                "extension.expert.list",
                CapabilityHandler::ExtensionExpertList,
                "read_only",
                false,
            ),
            (
                "extension.expert.install",
                CapabilityHandler::ExtensionExpertInstall,
                "local_write",
                true,
            ),
            (
                "extension.expert.retire",
                CapabilityHandler::ExtensionExpertRetire,
                "local_write",
                true,
            ),
            (
                "extension.workflow.retire",
                CapabilityHandler::ExtensionWorkflowRetire,
                "local_write",
                true,
            ),
        ] {
            let item = registry.get(id).unwrap();
            assert_eq!(
                std::mem::discriminant(&item.handler),
                std::mem::discriminant(&handler),
                "{id}"
            );
            assert_eq!(
                item.descriptor.availability,
                CapabilityAvailability::Local,
                "{id}"
            );
            assert_eq!(item.descriptor.risk_level, risk_level, "{id}");
            assert_eq!(item.descriptor.approval_required, approval_required, "{id}");
            assert!(item.descriptor.required_scope.is_none(), "{id}");
        }
    }

    #[test]
    fn extension_library_schemas_require_exact_identity_and_deny_unknown_fields() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        for (id, valid) in [
            ("extension.expert.list", json!({})),
            (
                "extension.expert.install",
                json!({
                    "expert_id": "com.example.expert",
                    "version": "1.2.3",
                    "source_id": "local-experts"
                }),
            ),
            (
                "extension.expert.retire",
                json!({ "expert_id": "com.example.expert" }),
            ),
            (
                "extension.workflow.retire",
                json!({ "workflow_id": "com.example.workflow" }),
            ),
        ] {
            let schema = &registry.get(id).unwrap().descriptor.input_schema;
            validate_capability_input_schema(schema, &valid).unwrap();
            assert!(
                validate_capability_input_schema(schema, &Value::Null).is_err(),
                "{id}"
            );
            let mut invalid = valid.clone();
            invalid["approved"] = json!(true);
            assert!(
                validate_capability_input_schema(schema, &invalid).is_err(),
                "{id}"
            );
            for field in valid.as_object().unwrap().keys() {
                let mut missing = valid.clone();
                missing.as_object_mut().unwrap().remove(field);
                assert!(
                    validate_capability_input_schema(schema, &missing).is_err(),
                    "{id}: missing {field}"
                );
                for value in [json!(""), Value::Null, json!(1)] {
                    let mut invalid = valid.clone();
                    invalid[field] = value;
                    assert!(
                        validate_capability_input_schema(schema, &invalid).is_err(),
                        "{id}: invalid {field}"
                    );
                }
            }
        }
    }

    #[test]
    fn mission_creation_schemas_share_runtime_adjustment_policy() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        for id in ["mission.intent.create", "mission.handoff.create"] {
            let schema = &registry.get(id).unwrap().descriptor.input_schema;
            let mut input = json!({
                "idempotency_key":"policy-parity", "source_client":"codex",
                "source_reference":"acceptance", "title":"Policy parity",
                "objective":"Implement a verified change", "plan_mode":"generated",
                "workflow":{"workflow_id":"com.example.method","workflow_version":"1.0.0",
                    "workflow_sha256":"a".repeat(64)},
                "workspace":{"root":"F:/acceptance","permission_mode":"full_access"}
            });
            if id == "mission.intent.create" {
                input.as_object_mut().unwrap().remove("plan_mode");
                input.as_object_mut().unwrap().remove("workflow");
            }
            validate_capability_input_schema(schema, &input).unwrap();
            input["workspace"]["execution_mode"] = json!("native_tools");
            validate_capability_input_schema(schema, &input).unwrap();
            input["workspace"]["execution_mode"] = json!("unrecognized");
            assert!(
                validate_capability_input_schema(schema, &input).is_err(),
                "{id}: unknown native mode"
            );
            input["workspace"]
                .as_object_mut()
                .unwrap()
                .remove("execution_mode");
            for mode in ["automatic", "confirm_changes"] {
                input["workspace"]["adjustment_mode"] = json!(mode);
                validate_capability_input_schema(schema, &input).unwrap();
            }
            for invalid in [json!("silent-unbounded"), Value::Null, json!(false)] {
                input["workspace"]["adjustment_mode"] = invalid;
                assert!(
                    validate_capability_input_schema(schema, &input).is_err(),
                    "{id}"
                );
            }
        }
    }

    #[test]
    fn workspace_session_capabilities_have_strict_schemas_and_scoped_risk() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let desktop = InvocationContext::tauri();
        let claimed = json!({
            "session_id":"managed:00000000-0000-4000-8000-000000000000",
            "content":"fixture",
            "context":{"plugin_id":"untrusted"},
        });
        assert_eq!(
            gateway
                .invoke(&desktop, "workspace.session.managed.send", claimed)
                .unwrap_err()
                .to_string(),
            "SESSION_INBOX_CONTEXT_HOST_REQUIRED"
        );
        assert!(!registry.contains_key("workspace.session.managed.inbox.enqueue"));
        for operation in [
            "sources",
            "list",
            "messages",
            "activity",
            "managed.create",
            "managed.get",
            "managed.list",
            "managed.send",
            "managed.steer",
            "managed.snapshot",
            "managed.interrupt",
            "managed.events",
            "managed.reconcile",
            "managed.request.get",
            "managed.request.reconcile",
        ] {
            let id = format!("workspace.session.{operation}");
            let item = registry.get(&id).unwrap();
            assert!(matches!(
                item.handler,
                CapabilityHandler::WorkspaceSession(_)
            ));
            let expected_risk = match operation {
                "managed.create" | "managed.reconcile" | "managed.request.reconcile" => {
                    "local_write"
                }
                "managed.send" | "managed.steer" | "managed.interrupt" => "network_write",
                _ => "read_only",
            };
            assert_eq!(item.descriptor.risk_level, expected_risk);
            let valid = match operation {
                "messages" => {
                    json!({"scope":"unassigned","session_id":"codex:synthetic","limit":1})
                }
                "activity" => {
                    json!({"scope":"all","from":"2026-11-16T00:00:00-07:00","to":"2026-11-17T00:00:00-07:00"})
                }
                "managed.create" => json!({"workspace_root":"C:/work/demo"}),
                "managed.request.get" | "managed.request.reconcile" => {
                    json!({"request_id":"fixture-request-01"})
                }
                "managed.get" | "managed.snapshot" | "managed.interrupt" | "managed.events"
                | "managed.reconcile" => {
                    json!({"session_id":"managed:00000000-0000-4000-8000-000000000000"})
                }
                "managed.list" => json!({"limit":20,"cursor":"0"}),
                "managed.send" => {
                    json!({"session_id":"managed:00000000-0000-4000-8000-000000000000","content":"continue"})
                }
                "managed.steer" => {
                    json!({"session_id":"managed:00000000-0000-4000-8000-000000000000","content":"continue","request_id":"fixture-steer-request","expected_turn_id":"fixture-turn"})
                }
                _ => json!({"scope":"project","project_id":"synthetic","include_children":true}),
            };
            validate_capability_input_schema(&item.descriptor.input_schema, &valid).unwrap();
            let mut invalid = valid.clone();
            invalid["arbitrary_path"] = json!("private-store");
            assert!(
                validate_capability_input_schema(&item.descriptor.input_schema, &invalid).is_err()
            );
            if operation == "managed.steer" {
                for key in ["expected_turn_id", "request_id"] {
                    let mut missing = valid.clone();
                    missing.as_object_mut().unwrap().remove(key);
                    assert!(validate_capability_input_schema(
                        &item.descriptor.input_schema,
                        &missing
                    )
                    .is_err());
                }
                for key in [
                    "execution_access",
                    "file_grant_id",
                    "image_grant_id",
                    "image_grant_ids",
                ] {
                    let mut expanded = valid.clone();
                    expanded[key] = json!("not-allowed");
                    assert!(validate_capability_input_schema(
                        &item.descriptor.input_schema,
                        &expanded
                    )
                    .is_err());
                }
            }
            if matches!(
                operation,
                "sources" | "list" | "messages" | "activity" | "managed.list" | "managed.events"
            ) {
                invalid = valid.clone();
                invalid["limit"] = json!(201);
                assert!(
                    validate_capability_input_schema(&item.descriptor.input_schema, &invalid)
                        .is_err()
                );
            }
        }
        assert!(crate::session_service::invoke(
            "activity",
            &json!({"from":"2026-11-16","to":"2026-11-17"})
        )
        .is_err());
    }

    #[test]
    fn mission_attempt_history_registry_is_strict_r2_read_only_and_requires_approval() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let registration = registry.get("mission.attempt.history").unwrap();
        assert!(matches!(
            registration.handler,
            CapabilityHandler::MissionAttemptHistory
        ));
        let descriptor = &registration.descriptor;
        assert_eq!(descriptor.availability, CapabilityAvailability::Local);
        assert_eq!(descriptor.execution_mode, "sync");
        assert!(!descriptor.supports_progress);
        assert!(!descriptor.supports_cancel);
        assert_eq!(descriptor.risk_level, "read_only");
        assert_eq!(
            policy::effective_risk_level(&descriptor.id, &descriptor.risk_level),
            "R2"
        );
        assert!(descriptor.approval_required);
        assert_eq!(descriptor.idempotency, "safe");
        assert_eq!(descriptor.retry_policy, "safe");
        assert_eq!(descriptor.concurrency, "parallel");
        assert!(descriptor.description.contains("不保证快照稳定"));
        let valid = json!({"schema_version":"mission.attempt.history.v1",
            "mission_id":"mission_test","expected_plan_revision":1,
            "expected_plan_sha256":"a".repeat(64),"task_id":"fix","run_id":"original-run",
            "step_id":"fix","attempt":1,"expected_proposal_binding_sha256":"b".repeat(64)});
        validate_capability_input_schema(&descriptor.input_schema, &valid).unwrap();
        policy::mission_attempt_history_target(&valid).unwrap();
        for field in [
            "request_id",
            "workspace_root",
            "descriptor_path",
            "host_descriptor_sha256",
            "native_session_id",
            "native_input_id",
            "authorized",
            "authorized_by",
            "host_verified",
            "stopped",
            "native_stop_proven",
            "automatic_retry_allowed",
            "approved_paths",
            "apply",
            "reason",
        ] {
            let mut invalid = valid.clone();
            invalid[field] = json!(true);
            assert!(
                validate_capability_input_schema(&descriptor.input_schema, &invalid).is_err(),
                "{field}"
            );
            assert!(
                policy::mission_attempt_history_target(&invalid).is_err(),
                "{field}"
            );
        }
        for (field, value) in [
            ("schema_version", json!("mission.attempt.history.v2")),
            ("expected_plan_revision", json!(0)),
            ("expected_plan_revision", json!(1.5)),
            ("attempt", json!(0)),
            ("attempt", json!(4_294_967_296u64)),
            ("step_id", json!("")),
            ("run_id", json!("a".repeat(161))),
            ("expected_plan_sha256", json!("bad")),
            ("expected_proposal_binding_sha256", json!("c".repeat(63))),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(
                validate_capability_input_schema(&descriptor.input_schema, &invalid).is_err(),
                "{field}"
            );
            assert!(
                policy::mission_attempt_history_target(&invalid).is_err(),
                "{field}"
            );
        }
        // The typed gate, rather than the advisory regex subset, owns the
        // rejection of traversal and whitespace before any approval appears.
        for (field, value) in [
            ("mission_id", json!(" ")),
            ("run_id", json!("../different-run")),
            ("step_id", json!("fix\nother")),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(policy::mission_attempt_history_target(&invalid).is_err());
        }
        for field in descriptor.input_schema["required"].as_array().unwrap() {
            let field = field.as_str().unwrap();
            let mut missing = valid.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(
                validate_capability_input_schema(&descriptor.input_schema, &missing).is_err(),
                "missing {field}"
            );
            assert!(policy::mission_attempt_history_target(&missing).is_err());
        }
    }

    #[test]
    fn native_abandonment_registry_binds_manual_review_and_rejects_forged_authority() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let registration = registry.get("mission.attempt.abandon").unwrap();
        let d = &registration.descriptor;
        assert!(matches!(
            registration.handler,
            CapabilityHandler::MissionAttemptAbandon
        ));
        assert_eq!(d.availability, CapabilityAvailability::Local);
        assert!(d.approval_required);
        assert_eq!(d.idempotency, "conditional");
        assert_eq!(d.retry_policy, "idempotency_key");
        assert_eq!(d.concurrency, "keyed");
        assert!(!d.supports_cancel);
        assert_eq!(policy::effective_risk_level(&d.id, "read_only"), "R3");
        assert!(matches!(
            policy::destructive_request_type(&d.id),
            Some(crate::approval::types::RequestType::DestructiveAction)
        ));
        let valid = json!({"schema_version":"mission.attempt.abandon.v1","mission_id":"mission_test",
            "request_id":"abandon-1","expected_plan_revision":1,"expected_plan_sha256":"a".repeat(64),
            "task_id":"work","run_id":"original-run","step_id":"work","attempt":1,
            "expected_native_thread_id":"thread-1","expected_observed_through_sequence":10,
            "acknowledge_delivery_unknown":true,"acknowledge_native_stop_unproven":true,
            "acknowledge_no_automatic_retry":true,"acknowledge_workspace_claim_retained":true,
            "reason":"End orchestration with unknown delivery and retained claim"});
        validate_capability_input_schema(&d.input_schema, &valid).unwrap();
        let target = policy::mission_attempt_abandon_target(&valid).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&target).unwrap(), valid);
        assert_eq!(policy::target_description(&d.id, &valid), target);
        for field in [
            "approved_by",
            "stopped",
            "automatic_retry_allowed",
            "path",
            "authorization",
            "actor",
            "release_claim",
        ] {
            let mut input = valid.clone();
            input[field] = json!(true);
            assert!(
                validate_capability_input_schema(&d.input_schema, &input).is_err(),
                "{field}"
            );
            assert!(
                policy::mission_attempt_abandon_target(&input).is_err(),
                "{field}"
            );
        }
        for field in d.input_schema["required"].as_array().unwrap() {
            let field = field.as_str().unwrap();
            let mut input = valid.clone();
            input.as_object_mut().unwrap().remove(field);
            assert!(
                validate_capability_input_schema(&d.input_schema, &input).is_err(),
                "{field}"
            );
            assert!(
                policy::mission_attempt_abandon_target(&input).is_err(),
                "{field}"
            );
        }
        for (field, value) in [
            ("attempt", json!(0)),
            ("expected_plan_revision", json!(0)),
            ("expected_observed_through_sequence", json!(20001)),
            ("expected_plan_sha256", json!("bad")),
            ("expected_native_thread_id", json!("invalid thread\n")),
            ("reason", json!(" ")),
            ("run_id", json!("../other")),
            ("acknowledge_delivery_unknown", json!(false)),
            ("acknowledge_native_stop_unproven", json!(false)),
            ("acknowledge_no_automatic_retry", json!(false)),
            ("acknowledge_workspace_claim_retained", json!(false)),
        ] {
            let mut input = valid.clone();
            input[field] = value;
            assert!(
                policy::mission_attempt_abandon_target(&input).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn mission_attempt_takeover_registry_is_strict_r3_and_conditionally_idempotent() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let registration = registry.get("mission.attempt.takeover").unwrap();
        assert!(matches!(
            registration.handler,
            CapabilityHandler::MissionAttemptTakeover
        ));
        let descriptor = &registration.descriptor;
        assert_eq!(descriptor.availability, CapabilityAvailability::Local);
        assert_eq!(descriptor.execution_mode, "sync");
        assert!(!descriptor.supports_progress);
        assert!(!descriptor.supports_cancel);
        assert_eq!(descriptor.risk_level, "local_write");
        assert_eq!(
            policy::effective_risk_level(&descriptor.id, &descriptor.risk_level),
            "R3"
        );
        assert!(descriptor.approval_required);
        assert_eq!(descriptor.idempotency, "conditional");
        assert_eq!(descriptor.retry_policy, "idempotency_key");
        assert_eq!(descriptor.concurrency, "keyed");
        assert!(capability_id_naming_violations(&descriptor.id).is_empty());

        let valid = json!({"schema_version":"mission.attempt.takeover.v1",
            "mission_id":"mission_test","request_id":"takeover-1","expected_plan_revision":1,
            "expected_plan_sha256":"a".repeat(64),"task_id":"fix","run_id":"original-run",
            "step_id":"fix","attempt":1,"expected_proposal_binding_sha256":"b".repeat(64),
            "reason":"Acknowledge the original uncertain delivery without another send"});
        validate_capability_input_schema(&descriptor.input_schema, &valid).unwrap();
        policy::mission_attempt_takeover_target(&valid).unwrap();
        for field in [
            "execution",
            "approved_paths",
            "confirmed_by",
            "authorized_by",
            "host_verified",
            "stopped",
            "deadline",
            "automatic_retry_allowed",
        ] {
            let mut invalid = valid.clone();
            invalid[field] = json!(true);
            assert!(
                validate_capability_input_schema(&descriptor.input_schema, &invalid).is_err(),
                "{field}"
            );
            assert!(
                policy::mission_attempt_takeover_target(&invalid).is_err(),
                "{field}"
            );
        }
        for (field, value) in [
            ("schema_version", json!("mission.attempt.takeover.v3")),
            ("expected_plan_revision", json!(0)),
            ("attempt", json!(0)),
            ("attempt", json!(4_294_967_296u64)),
            ("step_id", json!("")),
            ("request_id", json!("a".repeat(161))),
            ("expected_plan_sha256", json!("bad")),
            ("expected_proposal_binding_sha256", json!("c".repeat(63))),
            ("reason", json!("x".repeat(2_001))),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(
                validate_capability_input_schema(&descriptor.input_schema, &invalid).is_err(),
                "{field}"
            );
            assert!(
                policy::mission_attempt_takeover_target(&invalid).is_err(),
                "{field}"
            );
        }
        // The generic validator deliberately enforces only its supported
        // pattern subset. The fallible typed target gate rejects these values
        // before approval; do not claim the advisory regex does that work.
        for (field, value) in [
            ("run_id", json!("../different-run")),
            ("reason", json!("   ")),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(
                policy::mission_attempt_takeover_target(&invalid).is_err(),
                "{field}"
            );
        }
        for field in descriptor.input_schema["required"].as_array().unwrap() {
            let field = field.as_str().unwrap();
            let mut missing = valid.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(
                validate_capability_input_schema(&descriptor.input_schema, &missing).is_err(),
                "missing {field}"
            );
            assert!(policy::mission_attempt_takeover_target(&missing).is_err());
        }
    }

    #[test]
    fn pending_repair_cancel_registry_exposes_only_strict_plan_bound_withdrawal() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let registration = registry.get("mission.task.cancel-pending").unwrap();
        assert!(matches!(
            registration.handler,
            CapabilityHandler::MissionPendingRepairCancel
        ));
        let descriptor = &registration.descriptor;
        assert_eq!(descriptor.risk_level, "local_write");
        assert_eq!(
            policy::effective_risk_level(&descriptor.id, &descriptor.risk_level),
            "R3"
        );
        assert!(descriptor.approval_required);
        assert_eq!(descriptor.idempotency, "conditional");
        assert_eq!(descriptor.retry_policy, "idempotency_key");
        let valid = json!({"schema_version":"mission.task.cancel_pending.v1", "mission_id":"mission_test",
            "expected_plan_sha256":"a".repeat(64), "task_id":"pending-repair", "request_id":"scope-change-1",
            "reason":"Human changed the current delivery scope"});
        validate_capability_input_schema(&descriptor.input_schema, &valid).unwrap();
        for field in [
            "execution",
            "approved_paths",
            "confirmed_by",
            "schema_version",
            "task_id",
            "request_id",
            "reason",
            "expected_plan_sha256",
        ] {
            let mut invalid = valid.clone();
            invalid[field] = match field {
                "schema_version" => json!("mission.task.cancel_pending.v2"),
                "task_id" => json!("../escape"),
                "request_id" | "reason" => json!(""),
                "expected_plan_sha256" => json!("bad"),
                _ => json!(true),
            };
            assert!(
                validate_capability_input_schema(&descriptor.input_schema, &invalid).is_err()
                    || crate::mission::MissionStore::validate_pending_repair_cancellation(&invalid)
                        .is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn mission_follow_up_registry_is_native_strict_r3_and_conditionally_idempotent() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let registration = registry.get("mission.follow-up.add").unwrap();
        assert!(matches!(
            registration.handler,
            CapabilityHandler::MissionFollowUpAdd
        ));
        let descriptor = &registration.descriptor;
        assert_eq!(descriptor.version, "1.0.0");
        assert_eq!(descriptor.source, "builtin");
        assert_eq!(descriptor.risk_level, "local_write");
        assert_eq!(
            policy::effective_risk_level(&descriptor.id, &descriptor.risk_level),
            "R3"
        );
        assert!(descriptor.approval_required);
        assert_eq!(descriptor.idempotency, "conditional");
        assert_eq!(descriptor.retry_policy, "idempotency_key");
        assert!(!policy::is_local_ai_configuration_capability(
            &descriptor.id
        ));
        assert!(required_platform_scope(&descriptor.id).is_none());
        let valid = json!({"schema_version":"mission.follow_up.add.v1","mission_id":"mission_test",
            "expected_plan_sha256":"a".repeat(64),"reason":"Explicit user correction",
            "tasks":[{"id":"repair-6","title":"Correct delivery","objective":"Consume authorized runtime resources",
                "repair_of":"repair-5","depends_on":[],"read_paths":["src"],"write_paths":["src"],
                "acceptance_criteria":["Real delivery passes"],"required_checks":["cargo test"]}]});
        validate_capability_input_schema(&descriptor.input_schema, &valid).unwrap();
        policy::mission_follow_up_add_target(&valid).unwrap();
        let mut extended = valid.clone();
        extended["tasks"][0]["read_paths"] = json!(["src", "contracts"]);
        extended["read_scope_extension"] = json!({"paths":["contracts"],
            "authorized_by":"user:existing-explicit-permission", "reason":"Independent QA compilation inputs"});
        validate_capability_input_schema(&descriptor.input_schema, &extended).unwrap();
        let target: Value =
            serde_json::from_str(&policy::mission_follow_up_add_target(&extended).unwrap())
                .unwrap();
        assert_eq!(target["request"], extended);
        assert_eq!(
            target["payload_sha256"],
            policy::args_digest(&extended).unwrap()
        );
        for field in [
            "unknown",
            "empty",
            "count",
            "authorized_by",
            "reason",
            "missing",
            "absolute",
            "duplicate",
            "override",
        ] {
            let mut invalid = extended.clone();
            match field {
                "unknown" => invalid["read_scope_extension"]["allow_all"] = json!(true),
                "empty" => invalid["read_scope_extension"]["paths"] = json!([]),
                "count" => {
                    invalid["read_scope_extension"]["paths"] =
                        json!((0..129).map(|i| format!("inputs/{i}")).collect::<Vec<_>>())
                }
                "authorized_by" => {
                    invalid["read_scope_extension"]["authorized_by"] = json!("x".repeat(161))
                }
                "reason" => invalid["read_scope_extension"]["reason"] = json!("x".repeat(2001)),
                "missing" => {
                    invalid["read_scope_extension"]
                        .as_object_mut()
                        .unwrap()
                        .remove("authorized_by");
                }
                "absolute" => invalid["read_scope_extension"]["paths"] = json!(["C:/private"]),
                "duplicate" => {
                    invalid["read_scope_extension"]["paths"] = json!(["contracts", "contracts"])
                }
                _ => invalid["read_scope_extension"]["write_paths"] = json!(["contracts"]),
            }
            let typed_invalid = serde_json::from_value::<
                crate::mission::follow_up::MissionFollowUpAdd,
            >(invalid.clone())
            .map(|request| request.validate().is_err())
            .unwrap_or(true);
            assert!(
                validate_capability_input_schema(&descriptor.input_schema, &invalid).is_err()
                    || typed_invalid,
                "{field}"
            );
            assert!(
                policy::mission_follow_up_add_target(&invalid).is_err(),
                "{field}"
            );
        }
        let mut null = valid.clone();
        null["read_scope_extension"] = Value::Null;
        validate_capability_input_schema(&descriptor.input_schema, &null).unwrap();
        policy::mission_follow_up_add_target(&null).unwrap();
        for field in [
            "outer",
            "execution",
            "version",
            "count",
            "hash",
            "objective",
            "path",
            "checks",
        ] {
            let mut invalid = valid.clone();
            match field {
                "outer" => invalid["approved_paths"] = json!(["."]),
                "execution" => {
                    invalid["tasks"][0]["execution"] = json!({"executor":"personal.codex"})
                }
                "version" => invalid["schema_version"] = json!("mission.follow_up.add.v2"),
                "count" => invalid["tasks"] = json!([]),
                "hash" => invalid["expected_plan_sha256"] = json!("bad"),
                "objective" => invalid["tasks"][0]["objective"] = json!("x".repeat(8001)),
                "path" => invalid["tasks"][0]["read_paths"] = json!(["x".repeat(1025)]),
                _ => {
                    invalid["tasks"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("required_checks");
                }
            }
            assert!(
                validate_capability_input_schema(&descriptor.input_schema, &invalid).is_err(),
                "{field}"
            );
            assert!(
                policy::mission_follow_up_add_target(&invalid).is_err(),
                "{field}"
            );
        }
        let mut invalid = valid;
        invalid["tasks"][0]["read_paths"] = json!(["src/../outside"]);
        assert!(policy::mission_follow_up_add_target(&invalid).is_err());
    }

    #[test]
    fn mission_feedback_mcp_registration_is_strict_local_write_without_high_risk_approval() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let registration = registry.get("mission.feedback.submit").unwrap();
        assert!(matches!(
            registration.handler,
            CapabilityHandler::MissionFeedbackSubmit
        ));
        let descriptor = &registration.descriptor;
        assert_eq!(descriptor.risk_level, "local_write");
        assert!(!descriptor.approval_required);
        assert_eq!(descriptor.idempotency, "conditional");
        assert_eq!(descriptor.retry_policy, "idempotency_key");
        assert!(
            policy::risk_rank(policy::effective_risk_level(
                &descriptor.id,
                &descriptor.risk_level
            )) < policy::risk_rank("R3")
        );
        let valid = json!({"mission_id":"mission-test","input":{"request_id":"review",
            "expected_plan_sha256":"a".repeat(64),"target_task_ids":["fix"],"message":"P1: inspect output"}});
        validate_capability_input_schema(&descriptor.input_schema, &valid).unwrap();
        for field in ["outer", "inner", "duplicates", "message", "targets", "refs"] {
            let mut invalid = valid.clone();
            match field {
                "outer" => invalid["authorize"] = json!(true),
                "inner" => invalid["input"]["passed"] = json!(true),
                "duplicates" => invalid["input"]["target_task_ids"] = json!(["fix", "fix"]),
                "message" => invalid["input"]["message"] = json!("x".repeat(8001)),
                "targets" => invalid["input"]["target_task_ids"] = json!([]),
                _ => invalid["input"]["evidence_refs"] = json!(vec!["ref"; 17]),
            }
            // The shared schema checker implements a deliberate subset;
            // uniqueItems is advertised to clients and enforced by the typed
            // handler contract, not by that generic schema helper.
            let rejected_by_contract =
                serde_json::from_value::<crate::mission::MissionFeedbackSubmit>(invalid.clone())
                    .map(|request| request.input.validate().is_err())
                    .unwrap_or(true);
            assert!(rejected_by_contract, "handler contract must reject {field}");
            if field != "duplicates" {
                assert!(
                    validate_capability_input_schema(&descriptor.input_schema, &invalid).is_err(),
                    "{field}"
                );
            } else {
                assert_eq!(
                    descriptor.input_schema["properties"]["input"]["properties"]["target_task_ids"]
                        ["uniqueItems"],
                    true
                );
            }
        }
    }

    fn workspace_prepare_request_fixture() -> Value {
        json!({"mission_id":"mission_test","expected_plan_revision":0,
            "request_id":"workspace-prepare-0001"})
    }

    #[test]
    fn mission_workspace_prepare_is_public_scoped_and_conditionally_idempotent() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let registration = registry.get("mission.workspace.prepare").unwrap();
        assert!(matches!(
            registration.handler,
            CapabilityHandler::MissionWorkspacePrepare
        ));
        let descriptor = &registration.descriptor;
        assert_eq!(descriptor.risk_level, "local_write");
        assert!(!descriptor.approval_required);
        assert_eq!(descriptor.idempotency, "conditional");
        assert_eq!(descriptor.retry_policy, "idempotency_key");
        let input = workspace_prepare_request_fixture();
        validate_capability_input_schema(&descriptor.input_schema, &input).unwrap();
        let request = mission_workspace_prepare_request(&input).unwrap();
        assert_eq!(request.mission_id, "mission_test");
        assert_eq!(request.expected_plan_revision, 0);
        assert_eq!(request.request_id, "workspace-prepare-0001");
    }

    #[test]
    fn mission_workspace_prepare_requires_revision_zero_and_rejects_client_paths_and_grants() {
        let schema = mission_workspace_prepare_input_schema();
        for field in ["mission_id", "expected_plan_revision", "request_id"] {
            let mut invalid = workspace_prepare_request_fixture();
            invalid.as_object_mut().unwrap().remove(field);
            assert!(
                validate_capability_input_schema(&schema, &invalid).is_err(),
                "{field}"
            );
            assert!(
                mission_workspace_prepare_request(&invalid).is_err(),
                "{field}"
            );
        }
        for field in [
            "source",
            "source_path",
            "candidate",
            "candidate_path",
            "workspace",
            "occurrence_id",
            "frozen_target",
            "write_paths",
            "approved_paths",
            "confirmed_by",
            "start",
            "auto_execute",
            "host_verified",
        ] {
            let mut invalid = workspace_prepare_request_fixture();
            invalid[field] = json!("untrusted");
            assert!(
                validate_capability_input_schema(&schema, &invalid).is_err(),
                "{field}"
            );
            assert!(
                mission_workspace_prepare_request(&invalid).is_err(),
                "{field}"
            );
        }
        for (field, value) in [
            ("mission_id", json!("../mission")),
            ("mission_id", json!(" ")),
            ("mission_id", json!("x".repeat(161))),
            ("expected_plan_revision", json!(-1)),
            ("expected_plan_revision", json!(1)),
            ("expected_plan_revision", json!("0")),
            ("request_id", json!("short")),
            ("request_id", json!("bad/request-id")),
            ("request_id", json!("_request-0001")),
            ("request_id", json!("x".repeat(161))),
        ] {
            let mut invalid = workspace_prepare_request_fixture();
            invalid[field] = value;
            assert!(
                validate_capability_input_schema(&schema, &invalid).is_err()
                    || mission_workspace_prepare_request(&invalid).is_err(),
                "{field}"
            );
        }
        let mut maximum = workspace_prepare_request_fixture();
        maximum["mission_id"] = json!("m".repeat(160));
        maximum["request_id"] = json!("r".repeat(160));
        validate_capability_input_schema(&schema, &maximum).unwrap();
        mission_workspace_prepare_request(&maximum).unwrap();
    }

    fn manual_plan_request_fixture() -> Value {
        json!({
            "mission_id":"mission_test", "expected_plan_revision":0,
            "request_id":"manual-proposal-0001", "reason":"人工修正检查命令与精确写入范围",
            "proposal":{
                "summary":"待人工确认的修订提案", "required_acceptance":["验证动态反馈"],
                "budget":{"max_rounds":2,"max_minutes":10,"max_repair_attempts":0},
                "tasks":[{"id":"implement","title":"优化动画反馈",
                    "read_paths":["frontend/src"],
                    "write_paths":["frontend/src/pages/ExtensionsPage.tsx"],
                    "acceptance_criteria":["构建时动画持续变化"],
                    "required_checks":["git diff --check"],
                    "execution":{"executor":"personal.codex","role_id":"implement"}}]
            }
        })
    }

    #[test]
    fn mission_manual_plan_proposal_is_public_scoped_and_conditionally_idempotent() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let registration = registry.get("mission.plan.propose").unwrap();
        assert!(matches!(
            registration.handler,
            CapabilityHandler::MissionPlanPropose
        ));
        let descriptor = &registration.descriptor;
        assert_eq!(descriptor.risk_level, "local_write");
        assert!(!descriptor.approval_required);
        assert_eq!(descriptor.idempotency, "conditional");
        assert_eq!(descriptor.retry_policy, "idempotency_key");
        assert!(!descriptor.supports_progress);
        assert!(!descriptor.supports_cancel);
        let input = manual_plan_request_fixture();
        validate_capability_input_schema(&descriptor.input_schema, &input).unwrap();
        let request = mission_manual_plan_request(&input).unwrap();
        assert_eq!(request.expected_plan_revision, 0);
        assert!(request.source_reference.is_none());
        assert_eq!(
            request.proposal.tasks[0].write_paths,
            vec!["frontend/src/pages/ExtensionsPage.tsx"]
        );
        let mut referenced = input;
        referenced["source_reference"] = json!("client-note:recovered-plan.native.json");
        validate_capability_input_schema(&descriptor.input_schema, &referenced).unwrap();
        assert!(mission_manual_plan_request(&referenced)
            .unwrap()
            .source_reference
            .is_some());
        assert!(
            descriptor.input_schema["properties"]["source_reference"]["description"]
                .as_str()
                .unwrap()
                .contains("client_provided")
        );
    }

    #[test]
    fn mission_manual_plan_contract_rejects_missing_identity_and_forged_grants() {
        let schema = mission_manual_plan_input_schema();
        for field in [
            "mission_id",
            "expected_plan_revision",
            "request_id",
            "proposal",
            "reason",
        ] {
            let mut invalid = manual_plan_request_fixture();
            invalid.as_object_mut().unwrap().remove(field);
            assert!(
                validate_capability_input_schema(&schema, &invalid).is_err(),
                "{field}"
            );
            assert!(mission_manual_plan_request(&invalid).is_err(), "{field}");
        }
        for field in [
            "confirmed_by",
            "approved_paths",
            "start",
            "host_verified",
            "source_kind",
        ] {
            let mut invalid = manual_plan_request_fixture();
            invalid[field] = json!("forged");
            assert!(
                validate_capability_input_schema(&schema, &invalid).is_err(),
                "{field}"
            );
            assert!(mission_manual_plan_request(&invalid).is_err(), "{field}");
        }
        for (field, value) in [
            ("expected_plan_revision", json!(-1)),
            ("request_id", json!("short")),
            ("request_id", json!("bad/request-id")),
            ("request_id", json!("x".repeat(161))),
            ("reason", json!("")),
            ("reason", json!(" ")),
            ("reason", json!("修".repeat(2_001))),
            ("reason", json!("control\0character")),
            ("source_reference", json!("")),
            ("source_reference", json!(" ")),
            ("source_reference", json!("源".repeat(1_025))),
            ("source_reference", json!({"host_verified":true})),
        ] {
            let mut invalid = manual_plan_request_fixture();
            invalid[field] = value;
            assert!(
                validate_capability_input_schema(&schema, &invalid).is_err()
                    || mission_manual_plan_request(&invalid).is_err(),
                "{field}"
            );
        }
        let mut valid_maximum = manual_plan_request_fixture();
        valid_maximum["reason"] = json!("修".repeat(2_000));
        valid_maximum["source_reference"] = json!("源".repeat(1_024));
        validate_capability_input_schema(&schema, &valid_maximum).unwrap();
        mission_manual_plan_request(&valid_maximum).unwrap();
    }

    #[test]
    fn mission_manual_plan_schema_preserves_optional_runtime_instance_binding() {
        let schema = mission_manual_plan_input_schema();
        for instance in [None, Some(Value::Null), Some(json!("personal.codex"))] {
            let mut input = manual_plan_request_fixture();
            if let Some(instance) = instance {
                input["proposal"]["tasks"][0]["execution"]["runtime_instance_id"] = instance;
            }
            validate_capability_input_schema(&schema, &input).unwrap();
            let request = mission_manual_plan_request(&input).unwrap();
            let expected =
                input["proposal"]["tasks"][0]["execution"]["runtime_instance_id"].as_str();
            assert_eq!(
                request.proposal.tasks[0]
                    .execution
                    .runtime_instance_id
                    .as_deref(),
                expected
            );
            crate::mission::validate_execution_binding(&request.proposal.tasks[0]).unwrap();
        }

        for invalid in [
            json!(1),
            json!(true),
            json!([]),
            json!({"id":"personal.codex"}),
        ] {
            let mut input = manual_plan_request_fixture();
            input["proposal"]["tasks"][0]["execution"]["runtime_instance_id"] = invalid;
            assert!(validate_capability_input_schema(&schema, &input).is_err());
            assert!(mission_manual_plan_request(&input).is_err());
        }

        let mut mismatched = manual_plan_request_fixture();
        mismatched["proposal"]["tasks"][0]["execution"]["runtime_instance_id"] =
            json!("personal.github-copilot");
        validate_capability_input_schema(&schema, &mismatched).unwrap();
        let request = mission_manual_plan_request(&mismatched).unwrap();
        let error = crate::mission::validate_execution_binding(&request.proposal.tasks[0])
            .unwrap_err()
            .to_string();
        assert!(error.contains("WORKFLOW_EXECUTOR_INSTANCE_UNSUPPORTED"));

        let mut forged = manual_plan_request_fixture();
        forged["proposal"]["tasks"][0]["execution"]["runtime_instance_id"] =
            json!("personal.codex");
        forged["proposal"]["tasks"][0]["execution"]["allow_all"] = json!(true);
        assert!(validate_capability_input_schema(&schema, &forged).is_err());
        assert!(mission_manual_plan_request(&forged).is_err());
    }

    #[test]
    fn mission_manual_plan_decoding_reuses_strict_domain_proposal_types() {
        let schema = mission_manual_plan_input_schema();
        for path in [
            "proposal",
            "task",
            "execution",
            "budget",
            "scheduling",
            "expert",
            "skill",
        ] {
            let mut invalid = manual_plan_request_fixture();
            match path {
                "proposal" => invalid["proposal"]["approved_paths"] = json!(["."]),
                "task" => invalid["proposal"]["tasks"][0]["verified"] = json!(true),
                "execution" => {
                    invalid["proposal"]["tasks"][0]["execution"]["allow_all"] = json!(true)
                }
                "budget" => invalid["proposal"]["budget"]["approved"] = json!(true),
                "scheduling" => {
                    invalid["proposal"]["scheduling"] =
                        json!({"max_active_tasks":1,"isolated_workspace":"C:/forged"})
                }
                "expert" => {
                    invalid["proposal"]["tasks"][0]["execution"]["expert"] = json!({"expert_id":"x","expert_version":"1","expert_digest":"x","host_verified":true})
                }
                _ => {
                    invalid["proposal"]["tasks"][0]["execution"]["expert"] = json!({
                    "expert_id":"x","expert_version":"1","expert_digest":"x",
                    "skill_pins":[{"skill_id":"x","skill_version":"1","skill_digest":"x","approved":true}]})
                }
            }
            assert!(
                validate_capability_input_schema(&schema, &invalid).is_err(),
                "{path}"
            );
            assert!(mission_manual_plan_request(&invalid).is_err(), "{path}");
        }
    }

    #[test]
    fn mission_plan_generation_mcp_requires_current_revision_and_never_accepts_grants() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let registration = registry.get("mission.plan.generate").unwrap();
        assert!(matches!(
            registration.handler,
            CapabilityHandler::MissionPlanGenerate
        ));
        let schema = &registration.descriptor.input_schema;
        validate_capability_input_schema(
            schema,
            &json!({"mission_id":"mission_test","expected_plan_revision":0}),
        )
        .unwrap();
        for invalid in [
            json!({"mission_id":"mission_test"}),
            json!({"mission_id":"mission_test","expected_plan_revision":-1}),
            json!({"mission_id":"mission_test","expected_plan_revision":0,"confirmed_by":"model","approved_paths":["."]}),
        ] {
            assert!(validate_capability_input_schema(schema, &invalid).is_err());
        }
    }

    #[test]
    fn mission_plan_request_id_validation_rejects_untrusted_characters() {
        assert_eq!(
            mission_plan_generation_request_id(&json!({})).unwrap(),
            None
        );
        assert_eq!(
            mission_plan_generation_request_id(&json!({"request_id":"manual-attempt-0001"}))
                .unwrap(),
            Some("manual-attempt-0001")
        );
        assert!(
            mission_plan_generation_request_id(&json!({"request_id":"bad/attempt-01"})).is_err()
        );
        assert!(mission_plan_generation_request_id(&json!({"request_id":42})).is_err());
    }

    #[test]
    fn local_ui_reads_skip_agent_core_audit_but_important_sources_keep_it() {
        assert!(!should_record_agent_core_run(
            "media.workbench.asset.read",
            "R1",
            InvocationSource::LocalHttp,
        ));
        assert!(!should_record_agent_core_run(
            "media.workbench.asset.read",
            "R1",
            InvocationSource::Tauri,
        ));
        assert!(should_record_agent_core_run(
            "media.workbench.asset.read",
            "R1",
            InvocationSource::Mcp,
        ));
        assert!(should_record_agent_core_run(
            "media.workbench.asset.read",
            "R1",
            InvocationSource::Workflow,
        ));
        assert!(should_record_agent_core_run(
            "media.workbench.candidate.promote",
            "local_write",
            InvocationSource::LocalHttp,
        ));
        assert!(!should_record_agent_core_run(
            "system.health",
            "R1",
            InvocationSource::Mcp,
        ));
    }

    #[test]
    fn svn_admin_capabilities_are_worker_only() {
        assert!(is_svn_admin_capability("svn.project.repository.create"));
        assert!(is_svn_admin_capability("svn.user.provision"));
        assert!(is_svn_admin_capability("svn.project.repository.archive"));
        assert!(!is_svn_admin_capability("svn.exhibit.workspace.checkout"));
        assert!(!is_svn_admin_capability(
            "workspace.exhibit.repository.import"
        ));
        assert!(!is_svn_admin_capability(
            "svn.exhibit.repository.initialize-template"
        ));
    }

    #[test]
    fn template_capability_requires_edge_task_context_and_user_identity() {
        let mut options = Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Connected);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let input = json!({
            "project_id": "prj_1",
            "exhibit_id": "EX-1",
            "engine_type": "Unity3D",
            "template_id": "unity-uniart",
            "svn_username": "alice",
            "prerequisite_task_id": "tsk-edge"
        });
        let direct_error = gateway
            .invoke(
                &InvocationContext::new(InvocationSource::Mcp, "ai-client:test"),
                "svn.exhibit.repository.initialize-template",
                input.clone(),
            )
            .unwrap_err()
            .to_string();
        assert!(direct_error.contains("Edge 前置任务"), "{direct_error}");
        let context =
            InvocationContext::new(InvocationSource::DashboardWorker, "dashboard-user:user-1")
                .with_business_context(json!({
                    "task_id": "tsk-user",
                    "task_type": "exhibit_repository_initialize_template",
                    "source": "dashboard",
                    "prerequisite_task_id": "tsk-edge"
                }));
        let missing_identity = gateway
            .invoke(&context, "svn.exhibit.repository.initialize-template", {
                let mut value = input.clone();
                value["svn_username"] = json!("");
                value
            })
            .unwrap_err()
            .to_string();
        assert!(
            missing_identity.contains("展项模板写入"),
            "{missing_identity}"
        );
    }

    #[test]
    fn rejects_duplicate_capability_ids() {
        let mut registry = BTreeMap::new();
        let first = registration(
            "system.health",
            "Health",
            "Health",
            "read_only",
            json!({}),
            CapabilityHandler::SystemHealth,
        );
        let duplicate = first.clone();

        insert_registration(&mut registry, first).unwrap();
        let error = insert_registration(&mut registry, duplicate).unwrap_err();

        assert_eq!(error.to_string(), "duplicate capability id: system.health");
    }

    #[test]
    fn plugin_capability_conflicts_are_skipped_instead_of_failing_the_registry() {
        let mut registry = BTreeMap::new();
        let mut conflicts = Vec::new();
        let capability: crate::capability::plugin::PluginCapabilityManifest =
            serde_json::from_value(json!({ "id": "work-log.entry.list" })).unwrap();

        register_plugin_capability(
            &mut registry,
            "com.himind.work-log",
            "1.0.0",
            "extension",
            CapabilityAvailability::Local,
            &capability,
            &mut conflicts,
        );
        assert!(conflicts.is_empty(), "{conflicts:?}");
        assert!(registry.contains_key("work-log.entry.list"));

        // 第二个插件声明同一个 ID：跳过该能力并把冲突写下来，注册表本身保持可用。
        register_plugin_capability(
            &mut registry,
            "com.himind.work-log-copy",
            "1.0.0",
            "extension",
            CapabilityAvailability::Local,
            &capability,
            &mut conflicts,
        );
        assert_eq!(registry.len(), 1, "先到者必须保留");
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert!(
            conflicts[0].contains("已被 plugin:com.himind.work-log 占用"),
            "{conflicts:?}"
        );

        // 不冲突的能力照常登记：一个能力重名不该连累插件的其余能力。
        let other: crate::capability::plugin::PluginCapabilityManifest =
            serde_json::from_value(json!({ "id": "work-log.entry.upsert" })).unwrap();
        register_plugin_capability(
            &mut registry,
            "com.himind.work-log-copy",
            "1.0.0",
            "extension",
            CapabilityAvailability::Local,
            &other,
            &mut conflicts,
        );
        assert!(registry.contains_key("work-log.entry.upsert"));
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    }

    #[test]
    fn application_package_capabilities_use_app_source() {
        let mut registry = BTreeMap::new();
        let mut conflicts = Vec::new();
        let capability: crate::capability::plugin::PluginCapabilityManifest =
            serde_json::from_value(json!({
                "id": "media.workbench.canvas.plan",
                "description": "Plan a canvas action"
            }))
            .unwrap();

        register_plugin_capability(
            &mut registry,
            "com.himind.media-workbench",
            "1.0.0",
            "application",
            CapabilityAvailability::Local,
            &capability,
            &mut conflicts,
        );

        assert!(conflicts.is_empty(), "{conflicts:?}");
        let item = registry.get("media.workbench.canvas.plan").unwrap();
        assert_eq!(item.descriptor.source, "app:com.himind.media-workbench");
        assert_eq!(item.descriptor.source_kind(), "app");
        assert_eq!(item.descriptor.discovery_group(), "app");
        assert_eq!(item.descriptor.discovery_surface(), "application");
    }

    #[test]
    fn rejects_empty_capability_ids() {
        let mut registry = BTreeMap::new();
        let item = registration(
            " ",
            "Invalid",
            "Invalid",
            "read_only",
            json!({}),
            CapabilityHandler::SystemHealth,
        );

        let error = insert_registration(&mut registry, item).unwrap_err();

        assert_eq!(error.to_string(), "capability id is required");
    }

    #[test]
    fn capability_catalog_cursor_binds_registry_and_filters() {
        let generation = "sha256:registry";
        let filters = "sha256:filters";
        let cursor = format_capability_catalog_cursor(generation, filters, 20);
        assert_eq!(
            parse_capability_catalog_cursor(Some(&cursor), generation, filters).unwrap(),
            20
        );
        assert!(parse_capability_catalog_cursor(Some(&cursor), "sha256:other", filters).is_err());
        assert!(
            parse_capability_catalog_cursor(Some(&cursor), generation, "sha256:other").is_err()
        );
        assert!(parse_capability_catalog_cursor(Some("offset:20"), generation, filters).is_err());
    }

    #[test]
    fn capability_discovery_invalidation_advances_the_epoch() {
        let before = CAPABILITY_DISCOVERY_EPOCH.load(Ordering::Acquire);
        invalidate_capability_discovery();
        let after = CAPABILITY_DISCOVERY_EPOCH.load(Ordering::Acquire);
        assert!(
            after > before,
            "expected a newer discovery epoch, got {after} (before {before})"
        );
    }

    #[test]
    fn plugin_mutation_paths_announce_a_capability_change() {
        let before = CAPABILITY_DISCOVERY_EPOCH.load(Ordering::Acquire);
        crate::capability::plugin::reset_plugin_health("himind-test-absent-plugin").unwrap();
        let after = CAPABILITY_DISCOVERY_EPOCH.load(Ordering::Acquire);
        assert!(
            after > before,
            "plugin health reset must invalidate capability discovery"
        );
    }

    #[test]
    fn replacing_business_catalog_invalidates_gateway_registry_cache() {
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Connected);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let context = InvocationContext::local_http();
        let before = gateway
            .list_capabilities(&context)
            .unwrap()
            .into_iter()
            .map(|item| item.id)
            .collect::<std::collections::BTreeSet<_>>();

        gateway.replace_business_catalog_for_test(BusinessCatalogSnapshot::dashboard(
            "cache-invalidation-generation".into(),
            vec![BusinessCapabilityContract {
                id: "workbench.business.project.list".into(),
                version: "2.0.0".into(),
                name: "项目列表".into(),
                description: "测试目录能力".into(),
                risk_level: "read_only".into(),
                scope: "business:project:read".into(),
                route: "/api/integrations/ai/business/projects".into(),
                http_method: "GET".into(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false
                }),
                execution_mode: "sync".into(),
                supports_progress: false,
                supports_cancel: false,
                idempotency: "safe".into(),
                approval_required: false,
                retry_policy: "safe".into(),
                concurrency: "parallel".into(),
            }],
        ));

        let after = gateway
            .list_capabilities(&context)
            .unwrap()
            .into_iter()
            .find(|item| item.id == "workbench.business.project.list")
            .expect("replacement catalog capability remains visible");
        assert_eq!(after.version, "2.0.0");
        assert!(before.contains("workbench.business.project.list"));
    }

    #[test]
    fn health_distinguishes_mcp_stdio_from_mcp_over_local_http() {
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Connected);
        let gateway = CapabilityGateway::new(
            options,
            Arc::new(Mutex::new(LocalWorkerStatus {
                dashboard_worker_state: "offline".to_string(),
                dashboard_worker_reason_code: "connected_agent_app_worker_error".to_string(),
                worker_transport: "local_http".to_string(),
                dashboard_worker_error: "connection failed".to_string(),
                ..LocalWorkerStatus::default()
            })),
        );

        let stdio = gateway.health(&InvocationContext::with_transport(
            InvocationSource::Mcp,
            InvocationTransport::Stdio,
            "stdio-client",
        ));
        assert_eq!(stdio["runtime_schema_version"], 1);
        assert_eq!(
            stdio["dashboard_worker_online_semantics"],
            "legacy_boolean_use_expected_state"
        );
        assert_eq!(stdio["mcp_transport"], "stdio");
        assert_eq!(stdio["dashboard_worker_expected"], false);
        assert_eq!(stdio["dashboard_worker_state"], "not_applicable");
        assert_eq!(stdio["capabilities"], 0);
        assert_eq!(stdio["capabilities_cached"], false);

        let http = gateway.health(&InvocationContext::with_transport(
            InvocationSource::Mcp,
            InvocationTransport::LocalHttp,
            "http-client",
        ));
        assert_eq!(http["mcp_transport"], "local_http");
        assert_eq!(http["dashboard_worker_expected"], true);
        assert_eq!(http["dashboard_worker_state"], "offline");
        assert_eq!(
            http["dashboard_worker_reason_code"],
            "connected_agent_app_worker_error"
        );
        assert_eq!(http["capabilities_cached"], false);
    }

    #[test]
    fn third_party_write_and_unknown_mcp_capabilities_require_approval() {
        let plugin_write = registration(
            "third.party.write",
            "Third-party write",
            "Writes through an installed plugin",
            "network_write",
            json!({}),
            CapabilityHandler::PluginCapability("third.party.write".into()),
        );
        let plugin_read = registration(
            "third.party.read",
            "Third-party read",
            "Reads through an installed plugin",
            "read_only",
            json!({}),
            CapabilityHandler::PluginCapability("third.party.read".into()),
        );
        let downstream = registration(
            "mcp.database.drop_table",
            "Drop table",
            "Unknown downstream MCP operation",
            "mcp_downstream",
            json!({}),
            CapabilityHandler::DownstreamMcp("mcp.database.drop_table".into()),
        );

        assert!(plugin_write.descriptor.approval_required);
        assert!(!plugin_read.descriptor.approval_required);
        assert!(downstream.descriptor.approval_required);
        assert_eq!(
            policy::effective_risk_level(
                &downstream.descriptor.id,
                &downstream.descriptor.risk_level
            ),
            "R3"
        );
    }

    #[test]
    fn remote_approval_sync_is_reserved_for_dashboard_provider() {
        let mut local_plugin = registration(
            "short.video.project.create",
            "创建短视频项目",
            "在本机项目目录创建短视频项目",
            "local_write",
            json!({"type":"object"}),
            CapabilityHandler::PluginCapability("short.video.project.create".into()),
        );
        assert!(!local_plugin.descriptor.dashboard_provider);
        assert!(!should_sync_remote_approval(
            crate::app::runtime_mode::AgentMode::Connected,
            &local_plugin.descriptor
        ));

        local_plugin.descriptor.dashboard_provider = true;
        assert!(should_sync_remote_approval(
            crate::app::runtime_mode::AgentMode::Connected,
            &local_plugin.descriptor
        ));
        assert!(!should_sync_remote_approval(
            crate::app::runtime_mode::AgentMode::Independent,
            &local_plugin.descriptor
        ));
    }

    #[test]
    fn first_party_authoring_tools_are_local_without_interactive_approval() {
        let mut item = registration(
            "extension.plugin.build",
            "构建插件",
            "在扩展工作区运行固定构建流程",
            "local_action",
            json!({
                "type": "object",
                "properties": {"workspace_root": {"type": "string"}},
                "required": ["workspace_root"]
            }),
            CapabilityHandler::PluginCapability("extension.plugin.build".into()),
        );
        item.descriptor.source = "plugin:com.himind.extension-development-tools".to_string();
        item.descriptor.availability = CapabilityAvailability::Local;
        apply_registry_metadata(&mut item.descriptor, &item.handler);

        assert!(is_trusted_local_authoring_capability(
            &item.descriptor,
            &item.handler
        ));
        assert!(!item.descriptor.approval_required);
    }

    #[test]
    fn exhibit_route_id_guard_does_not_redefine_plugin_arguments() {
        let plugin = registration(
            "plugin.exhibit.lookup",
            "插件展项查询",
            "插件自定义展项参数",
            "read_only",
            json!({
                "type": "object",
                "properties": {"exhibit_id": {"type": "string"}},
                "required": ["exhibit_id"]
            }),
            CapabilityHandler::PluginCapability("plugin.exhibit.lookup".into()),
        );
        assert!(validate_exhibit_route_id_input(
            &plugin.descriptor,
            &json!({"exhibit_id": "EX-0021"})
        )
        .is_ok());

        let dashboard = dashboard_business_registration(
            "workbench.business.exhibit.get",
            "读取展项",
            "读取展项",
            "read_only",
            json!({
                "type": "object",
                "properties": {"exhibit_id": {"type": "string"}},
                "required": ["exhibit_id"]
            }),
            CapabilityHandler::DashboardExhibitContext,
        );
        let error = validate_exhibit_route_id_input(
            &dashboard.descriptor,
            &json!({"exhibit_id": "EX-0021"}),
        )
        .expect_err("Dashboard exhibit display id must be rejected");
        assert!(error.to_string().contains("EXHIBIT_ROUTE_ID_REQUIRED"));
    }

    #[test]
    fn authoring_tool_workspace_guard_accepts_any_real_session_workspace() {
        let root = std::env::temp_dir().join(format!(
            "himind-authoring-workspace-guard-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let requested = root.join("session-a");
        std::fs::create_dir_all(&requested).unwrap();

        // 多会话并发下每个会话自带工作区，任意真实目录都应放行，
        // 不再要求它等于某个全局工作区。
        validate_extension_tool_workspace(&json!({
            "workspace_root": requested.to_string_lossy()
        }))
        .unwrap();

        // 真正危险的输入仍然要被挡住：不存在的目录、Agent 自身目录。
        let missing = root.join("does-not-exist");
        let error = validate_extension_tool_workspace(&json!({
            "workspace_root": missing.to_string_lossy()
        }))
        .unwrap_err()
        .to_string();
        assert!(error.contains("extension_workspace_invalid"), "{error}");

        let managed = validate_extension_tool_workspace(&json!({
            "workspace_root": crate::store::paths::agent_home().to_string_lossy()
        }))
        .unwrap_err()
        .to_string();
        assert!(managed.contains("extension_workspace_invalid"), "{managed}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn filesystem_delete_defaults_to_preview_without_side_effect() {
        let root = std::env::temp_dir().join(format!(
            "himind-delete-preview-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("important.txt");
        std::fs::write(&file, b"keep").unwrap();
        let mut options = crate::Options::from_env();
        options.state_path = root.join("state.json");
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let result = gateway
            .filesystem_delete(json!({"path": file, "permanent": false}))
            .unwrap();
        assert_eq!(result["preview"], true);
        assert_eq!(result["requires_permanent_confirmation"], true);
        assert!(file.exists(), "preview must not delete the target");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn filesystem_delete_requires_recursive_for_directories() {
        let root = std::env::temp_dir().join(format!(
            "himind-delete-directory-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("nested")).unwrap();
        let mut options = crate::Options::from_env();
        options.state_path = root.join("state.json");
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let error = gateway
            .filesystem_delete(json!({"path": root.join("nested"), "permanent": true}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("recursive=true"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn mcp_server_input_uses_stable_id_and_safe_defaults() {
        let config = mcp_server_config_from_input(
            &json!({
                "server_id": "local-tools",
                "transport": "stdio",
                "command": "node",
                "args": ["server.js"],
                "env": { "TOKEN": "secret" }
            }),
            None,
        )
        .unwrap();
        assert_eq!(config.server_name, "local-tools");
        assert_eq!(config.transport, "stdio");
        assert_eq!(config.tool_call_timeout_ms, 30_000);
        assert!(config.reconnect);
        assert!(config.enabled);
        assert_eq!(config.env.get("TOKEN"), Some(&"secret".to_string()));
    }

    #[test]
    fn mcp_server_input_preserves_omitted_existing_fields_and_secrets() {
        let existing = mcp_server_config_from_input(
            &json!({
                "server_id": "local-tools",
                "transport": "stdio",
                "command": "node",
                "args": ["server.js", "--port", "3210"],
                "env": { "TOKEN": "secret" },
                "cwd": "C:/tools",
                "tool_call_timeout_ms": 12_000,
                "enabled": true
            }),
            None,
        )
        .unwrap();
        let updated = mcp_server_config_from_input(
            &json!({
                "server_id": "local-tools",
                "transport": "stdio",
                "display_name": "Local Tools"
            }),
            Some(existing.clone()),
        )
        .unwrap();
        assert_eq!(updated.display_name, "Local Tools");
        assert_eq!(updated.command, existing.command);
        assert_eq!(updated.args, existing.args);
        assert_eq!(updated.env, existing.env);
        assert_eq!(updated.cwd, existing.cwd);
        assert_eq!(updated.tool_call_timeout_ms, existing.tool_call_timeout_ms);
    }

    #[test]
    fn capability_schema_validates_nested_objects_and_additional_properties() {
        let schema = json!({
            "type": "object",
            "properties": {
                "options": {
                    "type": "object",
                    "properties": { "mode": { "type": "string", "enum": ["fast", "safe"] } },
                    "required": ["mode"],
                    "additionalProperties": false
                }
            },
            "required": ["options"],
            "additionalProperties": false
        });

        validate_capability_input_schema(
            &schema,
            &json!({
                "options": { "mode": "safe" }
            }),
        )
        .unwrap();
        let missing = validate_capability_input_schema(
            &schema,
            &json!({
                "options": {}
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(missing.contains("options is missing required property: mode"));
        let unknown = validate_capability_input_schema(
            &schema,
            &json!({
                "options": { "mode": "safe", "debug": true }
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(unknown.contains("options contains unknown property: debug"));
    }

    #[test]
    fn capability_schema_enforces_sha256_pattern() {
        let schema = json!({
            "type": "object",
            "properties": { "sha256": { "type": "string", "pattern": "^[0-9a-fA-F]{64}$" } },
            "required": ["sha256"],
            "additionalProperties": false
        });
        validate_capability_input_schema(
            &schema,
            &json!({
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            }),
        )
        .unwrap();
        assert!(
            validate_capability_input_schema(&schema, &json!({ "sha256": "not-a-sha256" }))
                .is_err()
        );
    }

    #[test]
    fn authoring_and_distribution_contracts_pin_candidate_identity() {
        let gateway = CapabilityGateway::new(
            Options::from_env(),
            Arc::new(Mutex::new(LocalWorkerStatus::default())),
        );
        let registry = gateway.build_registry_from_snapshot(None).unwrap();
        let extension_test = &registry["extension.test"].descriptor.input_schema;
        assert_eq!(registry["extension.test"].descriptor.version, "1.1.0");
        assert!(extension_test["required"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item == "candidate_sha256")));
        let distribution_publish = &registry["extension.distribution.publish"]
            .descriptor
            .input_schema;
        assert_eq!(
            registry["extension.distribution.publish"]
                .descriptor
                .version,
            "1.1.0"
        );
        for id in [
            "extension.plugin.candidate.test",
            "extension.plugin.candidate.confirm",
            "extension.skill.candidate.test",
            "extension.skill.candidate.confirm",
            "extension.workflow.candidate.test",
            "extension.workflow.candidate.confirm",
        ] {
            assert_eq!(registry[id].descriptor.version, "1.1.0", "{id}");
        }
        assert!(registry.contains_key("extension.skill.candidate.activate"));
        for required in ["candidate_sha256", "preview_revision"] {
            assert!(distribution_publish["required"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item == required)));
        }
        let error = validate_capability_input_schema(
            distribution_publish,
            &json!({"kind":"plugin","id":"demo","version":"1.0.0"}),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("candidate_sha256"));
    }

    #[test]
    fn dashboard_business_capabilities_report_the_builtin_plugin_provider() {
        let item = dashboard_business_registration(
            "workbench.exhibit.context.get",
            "展项全景",
            "读取展项事实",
            "read_only",
            json!({}),
            CapabilityHandler::DashboardExhibitContext,
        );
        assert_eq!(
            item.descriptor.source,
            "plugin:com.himind.dashboard-business"
        );
        assert!(item.descriptor.dashboard_provider);
        assert_eq!(item.descriptor.execution_mode, "sync");
        assert_eq!(
            item.descriptor.required_scope.as_deref(),
            Some(crate::api::oauth::BUSINESS_EXHIBIT_READ_SCOPE)
        );
        assert_eq!(
            item.descriptor.dashboard_route.as_deref(),
            Some("/api/integrations/ai/business/exhibits/{exhibit_id}")
        );
        assert_eq!(item.descriptor.idempotency, "safe");
    }

    #[test]
    fn registry_rejects_dashboard_capability_without_scope() {
        let mut registry = BTreeMap::new();
        let mut item = registration(
            "business.test",
            "Test",
            "Test",
            "read_only",
            json!({}),
            CapabilityHandler::SystemHealth,
        );
        item.descriptor.source = "builtin:test-provider".to_string();
        item.descriptor.dashboard_provider = true;
        item.descriptor.required_scope = None;
        let error = insert_registration(&mut registry, item).unwrap_err();
        assert!(error
            .to_string()
            .contains("Dashboard capability is missing required scope"));
    }

    #[test]
    fn svn_checkout_reports_long_running_contract() {
        let item = registration(
            "svn.exhibit.workspace.checkout",
            "检出展项工作区",
            "检出 SVN 工作区",
            "network_write",
            json!({}),
            CapabilityHandler::SvnWorkspaceCheckout,
        );
        assert_eq!(item.descriptor.execution_mode, "long_running");
        assert!(item.descriptor.supports_progress);
        assert!(item.descriptor.supports_cancel);
    }

    #[test]
    fn migrated_dashboard_long_tasks_report_progress_and_cancel_contracts() {
        let handlers = [
            (
                "network.inner-admin.exhibit.sync",
                CapabilityHandler::InnerAdminSyncExhibits,
            ),
            ("workspace.code.upload", CapabilityHandler::UploadCode),
            (
                "workspace.placeholder.upload",
                CapabilityHandler::UploadPlaceholder,
            ),
            ("storage.smb.upload", CapabilityHandler::SmbUpload),
            (
                "workspace.exhibit.repository.import",
                CapabilityHandler::SvnExhibitRepositoryImportLocal,
            ),
        ];
        for (id, handler) in handlers {
            let item = registration(id, id, id, "network_write", json!({}), handler);
            assert_eq!(item.descriptor.execution_mode, "long_running", "{id}");
            assert!(item.descriptor.supports_progress, "{id}");
            assert!(item.descriptor.supports_cancel, "{id}");
        }
    }

    #[test]
    fn dashboard_business_capabilities_use_business_scope_not_model_scope() {
        assert_eq!(
            required_platform_scope("workbench.context.resolve"),
            Some(crate::api::oauth::BUSINESS_CONTEXT_READ_SCOPE)
        );
        assert_ne!(
            required_platform_scope("workbench.context.resolve"),
            Some(crate::api::oauth::AI_CONVERSATION_SCOPE)
        );
    }

    #[test]
    fn knowledge_search_uses_knowledge_scope_not_model_scope() {
        assert_eq!(
            required_platform_scope("workbench.knowledge.search"),
            Some(crate::api::oauth::KNOWLEDGE_SEARCH_SCOPE)
        );
        assert_ne!(
            required_platform_scope("workbench.knowledge.search"),
            Some(crate::api::oauth::AI_CONVERSATION_SCOPE)
        );
    }

    #[test]
    fn independent_mode_rejects_dashboard_worker_capabilities() {
        let root = std::env::temp_dir().join(format!(
            "himind-capability-independent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut options = crate::Options::from_env();
        options.state_path = root.join("agent-state.json");
        crate::app::runtime_mode::save(
            &options.state_path,
            crate::app::runtime_mode::AgentMode::Independent,
        )
        .unwrap();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let error = gateway
            .invoke(
                &InvocationContext::new(
                    crate::capability::types::InvocationSource::LocalHttp,
                    "local-user",
                ),
                "svn.project.repository.create",
                json!({}),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("仅由 Edge Worker 执行"));
        let local_error = gateway
            .invoke(
                &InvocationContext::new(
                    crate::capability::types::InvocationSource::Mcp,
                    "ai-client:himind-ai",
                ),
                "extension.skill.candidate.save",
                json!({ "package_path": root.join("missing.hmskill") }),
            )
            .unwrap_err()
            .to_string();
        assert!(!local_error.contains("control_plane_required"));
        let visible = gateway
            .list_capabilities(&InvocationContext::new(
                crate::capability::types::InvocationSource::LocalHttp,
                "local-user",
            ))
            .unwrap();
        assert!(visible.iter().any(|item| item.id == "system.health"));
        assert!(visible
            .iter()
            .any(|item| item.id == "workspace.exhibit.status"));
        assert!(visible.iter().any(|item| item.id == "svn.connection.test"));
        assert!(!visible
            .iter()
            .any(|item| item.id == "workbench.context.resolve"));
        // 本机生图只依赖用户自己的 OpenAI 兼容服务，不经过 AI 工作台，
        // 因此独立模式必须保持可见、可用。
        assert!(visible.iter().any(|item| item.id == "media.image.generate"));
        // 图生图同样是本机能力，独立模式必须可见。
        assert!(visible.iter().any(|item| item.id == "media.image.edit"));
        // 工作台媒体通道在独立模式下整体不可见。
        assert!(!visible
            .iter()
            .any(|item| item.id.starts_with("workbench.media.")));
        for capability_id in [
            "svn.user.provision",
            "svn.project.repository.create",
            "svn.exhibit.repository-path.create",
            "svn.project.repository.acl.apply",
        ] {
            assert!(
                !visible.iter().any(|item| item.id == capability_id),
                "central SVN capability must not be exposed: {capability_id}"
            );
        }
        assert!(!visible
            .iter()
            .any(|item| item.id == "svn.exhibit.repository.initialize-template"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn central_svn_capability_invocation_fails_before_any_approval_or_execution() {
        let mut options = Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Connected);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let error = gateway
            .invoke(
                &InvocationContext::new(InvocationSource::Mcp, "ai-client:test"),
                "svn.project.repository.create",
                json!({}),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("仅由 Edge Worker 执行"), "{error}");
    }

    #[test]
    fn connected_mode_exposes_control_plane_capabilities_without_hiding_local_ones() {
        let root = std::env::temp_dir().join(format!(
            "himind-capability-connected-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut options = crate::Options::from_env();
        options.state_path = root.join("agent-state.json");
        options.set_mode(crate::app::runtime_mode::AgentMode::Connected);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let visible = gateway
            .list_capabilities(&InvocationContext::new(
                crate::capability::types::InvocationSource::LocalHttp,
                "local-user",
            ))
            .unwrap();
        assert!(!visible
            .iter()
            .any(|item| { is_svn_admin_capability(&item.id) }));
        assert!(visible.iter().any(|item| item.id == "system.health"));
        assert!(visible
            .iter()
            .any(|item| item.id == "workbench.context.resolve"));
        // 本机生图在已对接模式下同样可见（服务源是用户自己的服务）。
        assert!(visible.iter().any(|item| item.id == "media.image.generate"));
        // 工作台媒体通道只在已对接模式投影，且不与 media.* 抢命名。
        assert!(visible
            .iter()
            .any(|item| item.id == "workbench.media.video.generate"));
        // media.video.generate 现在由本机异步视频能力拥有（不再是被别名吸收的工作台 ID）。
        assert!(visible.iter().any(|item| item.id == "media.video.generate"));
        for capability_id in [
            "ai.client.list",
            "ai.client.status",
            "ai.client.import",
            "ai.client.remove",
            "ai.client.import.plan",
            "ai.client.remove.plan",
            "ai.client.sync.plan",
            "ai.client.sync",
            "ai.client.sync-all",
        ] {
            assert!(
                visible.iter().any(|item| item.id == capability_id),
                "missing AI client capability: {capability_id}"
            );
        }
        assert!(visible
            .iter()
            .find(|item| item.id == "ai.client.import")
            .is_some_and(|item| item.risk_level == "local_write"));
        assert!(visible
            .iter()
            .find(|item| item.id == "ai.client.remove")
            .is_some_and(|item| item.risk_level == "local_write"));
        assert!(visible
            .iter()
            .find(|item| item.id == "ai.client.import.plan")
            .is_some_and(|item| item.risk_level == "read_only"));
        assert!(visible
            .iter()
            .find(|item| item.id == "ai.client.remove.plan")
            .is_some_and(|item| item.risk_level == "read_only"));
        assert!(visible
            .iter()
            .find(|item| item.id == "ai.client.sync.plan")
            .is_some_and(|item| item.risk_level == "read_only"));
        assert!(visible
            .iter()
            .find(|item| item.id == "ai.client.sync")
            .is_some_and(|item| item.risk_level == "local_write"));
        assert!(visible
            .iter()
            .find(|item| item.id == "ai.client.sync-all")
            .is_some_and(|item| item.risk_level == "local_write"));
        for capability_id in [
            "ai.service.list",
            "ai.service.custom.upsert",
            "ai.service.custom.remove",
            "ai.service.custom.model.list",
        ] {
            assert!(
                visible.iter().any(|item| item.id == capability_id),
                "missing AI service capability: {capability_id}"
            );
        }
        assert!(visible
            .iter()
            .find(|item| item.id == "ai.service.custom.upsert")
            .is_some_and(|item| item.risk_level == "local_write"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ai_client_capability_schemas_follow_the_adapter_registry() {
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let catalog = gateway.registry().unwrap();
        let registry = &catalog.registrations;
        let expected = crate::app::ai_provider_import::known_adapter_ids()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();

        for capability_id in [
            "ai.client.import",
            "ai.client.remove",
            "ai.client.import.plan",
            "ai.client.remove.plan",
            "ai.client.sync.plan",
            "ai.client.sync",
        ] {
            let actual = registry[capability_id]
                .descriptor
                .input_schema
                .pointer("/properties/target/enum")
                .and_then(Value::as_array)
                .expect("AI client target enum must be present")
                .iter()
                .map(|value| value.as_str().unwrap().to_string())
                .collect::<Vec<_>>();
            assert_eq!(actual, expected, "target enum drifted for {capability_id}");
        }
    }

    #[test]
    fn ai_client_source_operations_share_public_gateway_contract() {
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let catalog = gateway.registry().unwrap();
        let registry = &catalog.registrations;
        for (name, risk) in [
            ("ai.client.source.plan", "read_only"),
            ("ai.client.source.apply", "local_write"),
        ] {
            let item = &registry[name].descriptor;
            assert_eq!(item.risk_level, risk);
            assert_eq!(
                item.input_schema["properties"]["action"]["enum"],
                json!(["native_account", "restore_previous", "set_default"])
            );
            assert_eq!(item.input_schema["additionalProperties"], false);
            assert_eq!(
                item.input_schema["properties"]["target"]["enum"],
                json!(crate::app::ai_provider_import::known_adapter_ids())
            );
        }
    }

    /// ADR 0118 P3：`ai.client.*` 是工作台 loopback 一键通道与 `himind-agent://`
    /// 深链 handoff 共同依赖的**正式契约**。这里用 golden 断言把每个能力的
    /// `version`、`risk_level` 与完整 `input_schema` 钉死：任何改动都必须显式更新
    /// 本测试（并同步 `docs/agent-capabilities.md` 与 ADR 0118），把「悄悄漂移」
    /// 变成「测试失败」。target enum 仍由适配器注册表派生，见上一个测试。
    #[test]
    fn ai_client_capability_contract_is_frozen() {
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let catalog = gateway.registry().unwrap();
        let registry = &catalog.registrations;
        let targets = crate::app::ai_provider_import::known_adapter_ids()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let target_enum = || json!(targets.clone());

        let expected: Vec<(&str, &str, Value)> = vec![
            (
                "ai.client.list",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
            ),
            (
                "ai.client.status",
                "read_only",
                json!({ "type": "object", "additionalProperties": false }),
            ),
            (
                "ai.client.import",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": target_enum() },
                        "service": {
                            "type": "string",
                            "default": "managed",
                            "pattern": "^(managed|custom:[A-Za-z0-9_-]{1,64})$"
                        },
                        "replace": {
                            "type": "boolean",
                            "default": false,
                            "description": "目标客户端已注册其它 AI 服务时，先撤销旧注册再写入当前服务"
                        },
                        "expected_revision": { "type": "string", "pattern": "^[a-f0-9]{64}$", "description": "Harness 如提供此预览修订号，来源变化后会拒绝写入。" }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
            ),
            (
                "ai.client.remove",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": target_enum() },
                        "expected_revision": { "type": "string", "pattern": "^[a-f0-9]{64}$", "description": "Harness 如提供此预览修订号，来源变化后会拒绝移除。" }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
            ),
            (
                "ai.client.import.plan",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": target_enum() },
                        "service": { "type": "string", "description": "managed 或 custom:<id>；仅用于预览切换冲突" }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
            ),
            (
                "ai.client.remove.plan",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": target_enum() },
                        "service": { "type": "string", "description": "可选服务源，便于客户端统一调用契约" }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
            ),
            (
                "ai.client.sync.plan",
                "read_only",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": target_enum() }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
            ),
            (
                "ai.client.sync",
                "local_write",
                json!({
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "enum": target_enum() },
                        "expected_revision": {
                            "type": "string",
                            "description": "sync.plan 返回的 desired_revision；非空时用于拒绝过期计划"
                        },
                        "accept_drift": {
                            "type": "boolean",
                            "description": "为 true 时覆盖客户端配置里被外部修改的 HiMind 托管字段；默认 false 会拒绝写入"
                        }
                    },
                    "required": ["target"],
                    "additionalProperties": false
                }),
            ),
            (
                "ai.client.sync-all",
                "local_write",
                json!({ "type": "object", "additionalProperties": false }),
            ),
        ];

        for (capability_id, risk_level, schema) in expected {
            let descriptor = &registry[capability_id].descriptor;
            assert_eq!(
                descriptor.version, "1.0.0",
                "contract version drifted for {capability_id}; a breaking change requires an \
                 explicit version bump plus documentation update (ADR 0118 P3)"
            );
            assert_eq!(
                descriptor.risk_level, risk_level,
                "risk level drifted for {capability_id}"
            );
            assert_eq!(
                descriptor.input_schema, schema,
                "input schema drifted for {capability_id}; update the frozen contract on purpose"
            );
        }
    }

    #[test]
    fn capability_catalog_cursor_is_bound_to_snapshot_and_filters() {
        let generation = "sha256:generation";
        let filter = capability_catalog_filter_generation("plugin", "", "", "", "");
        let cursor = format_capability_catalog_cursor(generation, &filter, 20);
        assert_eq!(
            parse_capability_catalog_cursor(Some(&cursor), generation, &filter).unwrap(),
            20
        );
        assert!(
            parse_capability_catalog_cursor(Some(&cursor), "sha256:changed", &filter)
                .unwrap_err()
                .to_string()
                .contains("stale")
        );
        let other_filter = capability_catalog_filter_generation("business", "", "", "", "");
        assert!(
            parse_capability_catalog_cursor(Some(&cursor), generation, &other_filter)
                .unwrap_err()
                .to_string()
                .contains("stale")
        );
    }

    #[test]
    fn connected_gateway_projects_new_dashboard_catalog_capabilities() {
        let root = std::env::temp_dir().join(format!(
            "himind-capability-catalog-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut options = crate::Options::from_env();
        options.state_path = root.join("agent-state.json");
        options.set_mode(crate::app::runtime_mode::AgentMode::Connected);
        let mut gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        gateway.business_provider = Arc::new(DashboardCatalogProvider::from_snapshot(
            &gateway.options,
            BusinessCatalogSnapshot::dashboard(
                "generation-test".into(),
                vec![BusinessCapabilityContract {
                    id: "business.catalog.example.list".into(),
                    version: "1.0.0".into(),
                    name: "目录示例".into(),
                    description: "读取目录示例。".into(),
                    risk_level: "read_only".into(),
                    http_method: "GET".into(),
                    scope: "business.example.read".into(),
                    route: "/api/integrations/ai/business/examples".into(),
                    input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
                    execution_mode: "sync".into(),
                    supports_progress: false,
                    supports_cancel: false,
                    idempotency: "safe".into(),
                    retry_policy: "safe".into(),
                    concurrency: "parallel".into(),
                    approval_required: false,
                }],
            ),
        ));
        let visible = gateway
            .list_capabilities(&InvocationContext::local_http())
            .unwrap();
        let dynamic = visible
            .iter()
            .find(|item| item.id == "business.catalog.example.list")
            .expect("catalog capability must be projected");
        assert_eq!(dynamic.source, "dashboard:catalog");
        assert_eq!(
            dynamic.required_scope.as_deref(),
            Some("business.example.read")
        );
        assert_eq!(
            dynamic.dashboard_route.as_deref(),
            Some("/api/integrations/ai/business/examples")
        );
        assert!(!visible
            .iter()
            .any(|item| item.id == "workbench.context.resolve"));
        assert!(!visible
            .iter()
            .any(|item| item.id == "workbench.operation.get"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn extension_development_workspace_accepts_each_sessions_own_root() {
        let root = std::env::temp_dir().join(format!(
            "himind-extension-workspace-boundary-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let workspace = root.join("workspace");
        let sibling = root.join("sibling-workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();

        // 同一进程服务多个 DSH 工作区会话：每个会话在自己的目录里创作，
        // 两个目录都是合法的，互不构成越界。
        validate_extension_workspace_root(workspace.to_str().unwrap()).unwrap();
        validate_extension_workspace_root(sibling.to_str().unwrap()).unwrap();

        // 只有不存在或指向 Agent 自身目录的输入才被拒绝。
        let error = validate_extension_workspace_root(root.join("missing").to_str().unwrap())
            .unwrap_err()
            .to_string();
        assert!(error.contains("extension_workspace_invalid"), "{error}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn software_distribution_workspace_accepts_an_explicit_external_root() {
        let root = std::env::temp_dir().join(format!(
            "himind-software-workspace-boundary-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let workspace = root.join("workspace");
        let outside = root.join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        validate_software_workspace_root(workspace.to_str().unwrap()).unwrap();
        validate_software_workspace_root(outside.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn software_distribution_mcp_validation_does_not_bind_to_session_root() {
        let root = std::env::temp_dir().join(format!(
            "himind-software-workspace-mcp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mcp = InvocationContext::new(
            crate::capability::types::InvocationSource::Mcp,
            "ai-client:test",
        );
        let input = serde_json::json!({ "workspace_root": root });
        for capability in [
            "distribution.artifact.inspect",
            "software.distribution.artifact.inspect",
        ] {
            validate_mcp_capability_workspace(&mcp, capability, &input).unwrap();
        }
        let _ = std::fs::remove_dir_all(input["workspace_root"].as_str().unwrap());
    }

    #[test]
    fn builtin_distribution_artifact_inspect_returns_an_inspection_receipt() {
        use std::io::Write as _;
        use zip::write::FileOptions;
        use zip::ZipWriter;

        let root = std::env::temp_dir().join(format!(
            "himind-builtin-distribution-inspect-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let artifact = root.join("artifact.zip");
        let file = std::fs::File::create(&artifact).unwrap();
        let mut archive = ZipWriter::new(file);
        archive
            .start_file("app.txt", FileOptions::default())
            .unwrap();
        archive.write_all(b"hello").unwrap();
        archive.finish().unwrap();

        let receipts = root.join("receipts");
        std::env::set_var("HIMIND_DISTRIBUTION_INSPECTION_DIR", &receipts);
        let mut options = Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let context = InvocationContext::new(InvocationSource::Mcp, "ai-client:test");
        let result = gateway
            .invoke(
                &context,
                "distribution.artifact.inspect",
                json!({
                    "workspace_root": root.to_string_lossy(),
                    "artifact_path": artifact.to_string_lossy(),
                    "product_id": "himind-agent",
                    "version": "0.3.80",
                    "channel": "stable",
                    "platform": "windows",
                    "architecture": "x64",
                    "package_type": "directory-zip"
                }),
            )
            .unwrap();
        std::env::remove_var("HIMIND_DISTRIBUTION_INSPECTION_DIR");

        assert_eq!(result["ready"], true);
        let receipt = result["inspection_receipt"].as_str().unwrap_or_default();
        assert!(receipt.starts_with("inspection_"), "{result}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn local_image_generation_invokes_the_local_openai_compatible_service() {
        use std::io::{Read as _, Write as _};

        const TINY_PNG_B64: &str =
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(String::new()));
        let captured = Arc::clone(&received);
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
                let mut buffer = [0u8; 8192];
                let mut captured_text = String::new();
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(read) => {
                            captured_text.push_str(&String::from_utf8_lossy(&buffer[..read]));
                        }
                        Err(_) => break,
                    }
                }
                *captured.lock().unwrap() = captured_text;
                let body = format!("{{\"data\":[{{\"b64_json\":\"{TINY_PNG_B64}\"}}]}}");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });

        let root = std::env::temp_dir().join(format!(
            "himind-local-image-invoke-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);

        let result = (|| -> Result<serde_json::Value, Box<dyn Error>> {
            crate::store::ai_services::upsert(crate::store::ai_services::CustomAIServiceInput {
                id: "local-image".to_string(),
                display_name: "本机生图".to_string(),
                base_url: format!("http://{address}/v1"),
                protocol: crate::store::ai_services::AIServiceProtocol::OpenaiResponses,
                model: "chat-model".to_string(),
                models: vec!["chat-model".to_string()],
                image_model: "image-model".to_string(),
                image_adapter: String::new(),
                media: Default::default(),
                api_key: "sk-test-image".to_string(),
                endpoints: Vec::new(),
            })
            .unwrap();
            crate::store::ai_services::set_active("local-image").unwrap();

            let mut options = crate::Options::from_env();
            options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
            let gateway =
                CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
            gateway.invoke(
                &InvocationContext::new(
                    crate::capability::types::InvocationSource::LocalHttp,
                    "local-user",
                ),
                "media.image.generate",
                json!({
                    "prompt": "一只猫",
                    "output_dir": root.join("images").to_string_lossy(),
                    "inline": false,
                }),
            )
        })();

        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }

        let value = result.expect("本机生图能力应能完成一次生成");
        assert_eq!(value["mode"], "local");
        assert_eq!(value["model"], "image-model");
        let path = std::path::PathBuf::from(value["files"][0]["path"].as_str().unwrap());
        assert!(path.is_file(), "生成的图片必须落盘：{}", path.display());
        assert!(received.lock().unwrap().contains("/v1/images/generations"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_ai_public_plan_and_catalog_are_local_and_validate_selection() {
        let _guard = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("himind-plugin-ai-gateway-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let result = (|| -> Result<(), Box<dyn Error>> {
            let context = InvocationContext::new(
                crate::capability::types::InvocationSource::Mcp,
                "plugin:selection-fixture",
            );
            let plan = gateway.invoke(
                &context,
                "media.route.plan",
                json!({"capability":"media.audio.speech","selection":{"mode":"agent_default"}}),
            )?;
            assert_eq!(plan["billable"], false);
            assert_eq!(plan["state"], "missing");
            let catalog = gateway.invoke(&context, "media.provider.catalog", json!({"capability":"media.audio.speech","execution_mode":"sync","ready_only":true}))?;
            assert!(catalog["providers"].as_array().unwrap().is_empty());
            assert!(gateway.invoke(&context, "media.route.plan", json!({"capability":"image.generate","selection":{"mode":"pinned","service_id":"x","model":"m"},"service":"custom:x"})).is_err());
            assert!(gateway.invoke(&context, "media.route.plan", json!({"capability":"image.generate","selection":{"mode":"agent_default","model":"unexpected"}})).is_err());
            assert!(gateway
                .invoke(
                    &context,
                    "media.provider.catalog",
                    json!({"execution_mode":"imaginary"})
                )
                .is_err());
            Ok(())
        })();
        match previous {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = std::fs::remove_dir_all(root);
        result.unwrap();
    }

    #[test]
    fn image_service_capability_pins_the_model_not_just_the_service() {
        let root = std::env::temp_dir().join(format!(
            "himind-ai-service-image-set-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);

        let result = (|| -> Result<(), Box<dyn Error>> {
            let mut media = std::collections::BTreeMap::new();
            media.insert(
                crate::store::ai_services::CAP_IMAGE_GENERATE.to_string(),
                crate::store::ai_services::MediaModelBinding {
                    adapter: "ark-images".to_string(),
                    model: "doubao-seedream-5-0-pro".to_string(),
                    models: vec!["doubao-seedream-4-0".to_string()],
                    execution_mode: None,
                },
            );
            crate::store::ai_services::upsert(crate::store::ai_services::CustomAIServiceInput {
                id: "image-west".to_string(),
                display_name: "西部生图".to_string(),
                base_url: "https://ark.example/api/v3".to_string(),
                protocol: crate::store::ai_services::AIServiceProtocol::OpenaiChat,
                model: String::new(),
                models: Vec::new(),
                image_model: "doubao-seedream-5-0-pro".to_string(),
                image_adapter: "ark-images".to_string(),
                media,
                api_key: "sk-image-west".to_string(),
                endpoints: Vec::new(),
            })?;

            let mut options = crate::Options::from_env();
            options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
            let gateway =
                CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
            let context = InvocationContext::new(
                crate::capability::types::InvocationSource::LocalHttp,
                "local-user",
            );

            // `model` 必须进路由表：只记服务名就等于把用户的模型选择丢掉（ADR 0023）。
            let set = gateway.invoke(
                &context,
                "ai.service.image.set",
                json!({
                    "id": "image-west",
                    "capability": "image.generate",
                    "model": "doubao-seedream-4-0",
                }),
            )?;
            assert_eq!(set["service_id"], "image-west");
            assert_eq!(set["model"], "doubao-seedream-4-0");
            assert_eq!(
                crate::store::ai_services::capability_routes(
                    crate::store::ai_services::CAP_IMAGE_GENERATE
                )?,
                vec![crate::store::ai_services::CapabilityRouteEntry::new(
                    "image-west",
                    "doubao-seedream-4-0",
                )]
            );

            // 不在该服务模型目录里的模型必须被拒绝，而不是悄悄回落成默认模型。
            let error = gateway
                .invoke(
                    &context,
                    "ai.service.image.set",
                    json!({
                        "id": "image-west",
                        "capability": "image.generate",
                        "model": "no-such-model",
                    }),
                )
                .unwrap_err()
                .to_string();
            assert!(error.contains("没有模型"), "实际错误：{error}");

            // `id` 为空 = 清除该能力的主选与备用。
            let cleared = gateway.invoke(
                &context,
                "ai.service.image.set",
                json!({ "id": "", "capability": "image.generate" }),
            )?;
            assert_eq!(cleared["service_id"], "");
            assert!(crate::store::ai_services::capability_routes(
                crate::store::ai_services::CAP_IMAGE_GENERATE
            )?
            .is_empty());
            Ok(())
        })();

        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = std::fs::remove_dir_all(&root);
        result.unwrap();
    }

    #[test]
    fn naming_spec_helper_accepts_elegant_ids_and_flags_the_rest() {
        for id in [
            "media.image.generate",
            "workbench.media.video.generate",
            "workbench.business.project.create",
            "extension.distribution.target.get",
            "system.capability.search",
            "workspace.exhibit.checkout",
        ] {
            assert!(
                capability_id_naming_violations(id).is_empty(),
                "`{id}` 应当合规：{:?}",
                capability_id_naming_violations(id)
            );
        }
        for (id, expected) in [
            ("work-log.project.mapPath", "每段必须小写"),
            ("work-log.project.map_path", "不得使用下划线"),
            ("workbench.knowledge.search.v1", "版本不得进入能力 ID"),
            ("extension.workspace.workspace", "不得出现重复段"),
            ("media-library.library.search", "子段与父段语义重复"),
            ("one.two.three.four.five.six", "段数超出规则文件区间"),
            // 插件命名空间不在内核领域注册表里：由插件校验器按 capability_namespace 单独校验。
            (
                "work-log.project.path.set",
                "首段必须是 ADR 0119 领域注册表（或插件命名空间）中的边界",
            ),
        ] {
            let rules = capability_id_naming_violations(id);
            assert!(
                rules.iter().any(|rule| rule.contains(expected)),
                "`{id}` 应当命中「{expected}」，实际：{rules:?}"
            );
        }
    }
    #[test]
    fn capability_ids_obey_the_naming_spec() {
        // 走 builtin-only 分支而不是 list_capabilities()：后者按可见性过滤掉
        // worker-only（SVN 集中管理）与任务范围能力，那批 ID 因此长期不在命名门禁
        // 的视野内 —— 曾经有 12 个 worker-only 能力违规却一直是绿的。
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Connected);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let registry = gateway
            .build_registry_from_snapshot(None)
            .expect("builtin capability registry");
        let distribution_publish = registry
            .get("extension.distribution.publish")
            .expect("extension distribution publisher registration")
            .descriptor
            .clone();
        assert_eq!(
            crate::approval::policy::effective_risk_level(
                &distribution_publish.id,
                &distribution_publish.risk_level,
            ),
            "R3"
        );
        assert_eq!(
            distribution_publish.required_scope.as_deref(),
            Some(crate::api::oauth::RELEASE_MANAGE_SCOPE)
        );

        // 只校验内核与内建 Provider 的能力；插件能力由插件仓库按同一规范自证。
        let mut offending: Vec<String> = Vec::new();
        for registration in registry.values() {
            let descriptor = &registration.descriptor;
            let rules = capability_id_naming_violations(&descriptor.id);
            if !rules.is_empty() {
                offending.push(format!("{} -> {rules:?}", descriptor.id));
            }
            // 边界一致性：`media.*` 必须 local，`workbench.*` 必须 control_plane。
            if let Some(problem) = capability_boundary_availability_violation(
                &descriptor.id,
                &descriptor.availability.as_str(),
            ) {
                offending.push(format!("{} -> {problem}", descriptor.id));
            }
        }
        offending.sort();

        let planned: BTreeMap<&str, &str> = LEGACY_CAPABILITY_ID_MIGRATIONS
            .iter()
            .map(|(legacy, target)| (*legacy, *target))
            .collect();

        for entry in &offending {
            let id = entry.split(" -> ").next().unwrap_or_default();
            assert!(
                planned.contains_key(id),
                "能力 ID `{id}` 不符合命名规范（ADR 0119）：{entry}"
            );
        }
        // 待整改清单只能减少：改好一个就必须从清单里删掉，避免清单腐烂。
        for (legacy, target) in LEGACY_CAPABILITY_ID_MIGRATIONS {
            assert!(
                offending
                    .iter()
                    .any(|entry| entry.starts_with(&format!("{legacy} ->"))),
                "`{legacy}` 现在已经合规，请从待整改清单移除（目标 `{target}`）"
            );
            assert!(
                !offending
                    .iter()
                    .any(|entry| entry.starts_with(&format!("{target} ->"))),
                "目标 ID `{target}` 自己也不合规，先修正清单里的目标"
            );
        }
    }

    #[test]
    fn local_media_capabilities_are_not_shadowed_by_retired_aliases() {
        for id in ["media.image.generate", "media.image.edit"] {
            assert_eq!(
                capability_id_aliases(id),
                None,
                "`{id}` 由本机能力占用，不能再有退役别名"
            );
        }
    }

    #[test]
    fn retired_ids_resolve_to_the_current_namespace() {
        for (legacy, current) in [
            ("environment.status", "extension.environment.status"),
            ("environment.install", "extension.environment.install"),
            ("environment.verify", "extension.environment.verify"),
            ("environment.remove", "extension.environment.remove"),
            (
                "environment.set_location",
                "extension.environment.location.set",
            ),
            (
                "environment.migrate_location",
                "extension.environment.location.migrate",
            ),
            ("mission.follow_up.add", "mission.follow-up.add"),
            ("mission.task.cancel_pending", "mission.task.cancel-pending"),
            ("runtime.workspace.check", "workspace.runtime.check"),
            ("runtime.workspace.resolve", "workspace.runtime.resolve"),
            ("media.audio.speech", "workbench.media.audio.speech"),
            ("media.audio.transcribe", "workbench.media.audio.transcribe"),
            (
                "ai.service.custom.list_models",
                "ai.service.custom.model.list",
            ),
            (
                "exhibit.migration_source.scan",
                "workspace.exhibit.migration.scan",
            ),
            (
                "exhibit.repository.import_local",
                "workspace.exhibit.repository.import",
            ),
            (
                "inner_admin.login_status",
                "network.inner-admin.login.status",
            ),
            (
                "inner_admin.sync_exhibits",
                "network.inner-admin.exhibit.sync",
            ),
            ("mcp.registration.apply_all", "mcp.registration.apply-all"),
            ("mcp.registration.remove_all", "mcp.registration.remove-all"),
            ("system.open_folder", "system.folder.open"),
            ("exhibit.workspace.build", "workspace.exhibit.build"),
            (
                "exhibit.workspace.build.cancel",
                "workspace.exhibit.build.cancel",
            ),
            (
                "exhibit.workspace.build.status",
                "workspace.exhibit.build.status",
            ),
            ("exhibit.workspace.open", "workspace.exhibit.open"),
            ("exhibit.workspace.status.local", "workspace.exhibit.status"),
            (
                "exhibit.workspace.checkout",
                "svn.exhibit.workspace.checkout",
            ),
            ("exhibit.workspace.status", "svn.exhibit.workspace.status"),
            ("exhibit.workspace.update", "svn.exhibit.workspace.update"),
            ("filesystem.delete", "system.filesystem.delete"),
            ("remote.connect", "device.remote.connect"),
            ("github.account.get", "vcs.github.account.get"),
            ("github.account.remove", "vcs.github.account.remove"),
            ("github.account.set", "vcs.github.account.set"),
            ("github.app.authorize.poll", "vcs.github.app.authorize.poll"),
            (
                "github.app.authorize.start",
                "vcs.github.app.authorize.start",
            ),
            (
                "github.app.installation.select",
                "vcs.github.app.installation.select",
            ),
            (
                "github.app.installations",
                "vcs.github.app.installation.list",
            ),
            ("scan.projects", "workspace.project.scan"),
            ("upload.code", "workspace.code.upload"),
            ("upload.placeholder", "workspace.placeholder.upload"),
            (
                "software.distribution.release.publish",
                "distribution.release.publish",
            ),
        ] {
            assert_eq!(capability_id_aliases(legacy), Some(current), "{legacy}");
            // 别名目标本身必须是新规范下的合规 ID。
            assert!(
                capability_id_naming_violations(current).is_empty(),
                "别名目标 `{current}` 不合规：{:?}",
                capability_id_naming_violations(current)
            );
        }
        // `media.image.generate` 已被本机能力占用，不能被别名劫持。
        assert_eq!(capability_id_aliases("media.image.generate"), None);
    }
    #[test]
    fn local_image_generation_stays_available_without_the_control_plane() {
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let descriptor = gateway
            .list_capabilities(&InvocationContext::new(
                crate::capability::types::InvocationSource::Mcp,
                "ai-client:himind-ai",
            ))
            .unwrap()
            .into_iter()
            .find(|item| item.id == "media.image.generate")
            .expect("本机生图能力必须在独立模式下保持可见");

        assert_eq!(descriptor.risk_level, "local_write");
        assert_eq!(descriptor.availability, CapabilityAvailability::Local);
        assert!(
            descriptor.required_scope.is_none(),
            "本机生图不走 Dashboard OAuth，不应声明控制面 scope"
        );
        assert!(!descriptor.approval_required);
        assert_eq!(descriptor.execution_mode, "sync");
        assert_eq!(descriptor.input_schema["required"][0], "prompt");
    }

    #[test]
    fn local_audio_speech_is_invokable_through_stable_capability() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&received);
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(300)));
                let mut buffer = [0u8; 8192];
                let mut request = String::new();
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(read) => request.push_str(&String::from_utf8_lossy(&buffer[..read])),
                        Err(_) => break,
                    }
                }
                *sink.lock().unwrap() = request;
                let audio: &[u8] = b"ID3-capability-fixture";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    audio.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(audio);
                let _ = stream.flush();
            }
        });

        let root = std::env::temp_dir().join(format!(
            "himind-audio-fixture-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let _guard = crate::store::paths::test_env_lock();
        let previous_home = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);

        let result = (|| -> Result<serde_json::Value, Box<dyn Error>> {
            let mut media = std::collections::BTreeMap::new();
            media.insert(
                crate::store::ai_services::CAP_AUDIO_SPEECH.to_string(),
                crate::store::ai_services::MediaModelBinding {
                    adapter: "openai-speech".to_string(),
                    model: "tts-fixture".to_string(),
                    models: Vec::new(),
                    execution_mode: Some(crate::store::ai_services::MediaExecutionMode::Sync),
                },
            );
            crate::store::ai_services::upsert(crate::store::ai_services::CustomAIServiceInput {
                id: "speech-fixture".to_string(),
                display_name: "语音夹具".to_string(),
                base_url: format!("http://{address}/v1"),
                protocol: crate::store::ai_services::AIServiceProtocol::OpenaiResponses,
                model: "chat".to_string(),
                models: vec!["chat".to_string()],
                image_model: String::new(),
                image_adapter: String::new(),
                media,
                api_key: "sk-speech-fixture".to_string(),
                endpoints: Vec::new(),
            })
            .unwrap();
            crate::store::ai_services::set_active("speech-fixture").unwrap();

            let mut options = crate::Options::from_env();
            options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
            let gateway =
                CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
            gateway.invoke(
                &InvocationContext::new(
                    crate::capability::types::InvocationSource::LocalHttp,
                    "plugin-fixture",
                ),
                "media.audio.speech",
                json!({
                    "text": "稳定能力夹具",
                    "output_dir": root.join("audio").to_string_lossy(),
                    "voice": "alloy"
                }),
            )
        })();

        match previous_home {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }

        let value =
            result.expect("media.audio.speech should execute through the capability gateway");
        assert_eq!(value["capability"], "audio.speech");
        assert_eq!(value["adapter"], "openai-speech");
        assert!(std::path::Path::new(value["path"].as_str().unwrap()).is_file());
        assert!(received.lock().unwrap().contains("/v1/audio/speech"));
        assert!(!value.to_string().contains("sk-speech-fixture"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn local_audio_speech_stays_available_without_the_control_plane() {
        let mut options = crate::Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let descriptor = gateway
            .list_capabilities(&InvocationContext::new(
                crate::capability::types::InvocationSource::Mcp,
                "ai-client:himind-ai",
            ))
            .unwrap()
            .into_iter()
            .find(|item| item.id == "media.audio.speech")
            .expect("本机语音合成能力必须在独立模式下保持可见");

        assert_eq!(descriptor.risk_level, "local_write");
        assert_eq!(descriptor.availability, CapabilityAvailability::Local);
        assert!(descriptor.required_scope.is_none());
        assert!(!descriptor.approval_required);
        assert_eq!(descriptor.execution_mode, "sync");
        assert_eq!(descriptor.input_schema["required"][0], "text");
    }

    #[test]
    fn extension_toolchain_capabilities_are_registered_as_builtin() {
        let mut options = Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let visible = gateway
            .list_capabilities(&InvocationContext::new(
                crate::capability::types::InvocationSource::Mcp,
                "ai-client:test",
            ))
            .unwrap();
        for capability_id in crate::extension_toolchain::BUILTIN_CAPABILITIES {
            let item = visible
                .iter()
                .find(|item| item.id == capability_id)
                .unwrap_or_else(|| panic!("{capability_id} 未注册到能力网关"));
            assert_eq!(item.source, "builtin", "{capability_id} 的来源应为内置插件");
            assert_eq!(
                item.availability,
                crate::capability::types::CapabilityAvailability::Local
            );
        }
    }

    #[test]
    fn asset_pack_service_is_builtin_local_and_write_contracts_require_approval() {
        let mut options = Options::from_env();
        options.set_mode(crate::app::runtime_mode::AgentMode::Independent);
        let gateway =
            CapabilityGateway::new(options, Arc::new(Mutex::new(LocalWorkerStatus::default())));
        let visible = gateway
            .list_capabilities(&InvocationContext::tauri())
            .unwrap();
        for &(operation, _, _) in crate::asset_pack::operations() {
            let id = format!("asset.pack.{operation}");
            let descriptor = visible.iter().find(|item| item.id == id).unwrap();
            assert!(capability_id_naming_violations(&id).is_empty(), "{id}");
            assert!(capability_boundary_availability_violation(&id, "local").is_none());
            assert!(capability_boundary_availability_violation(&id, "control_plane").is_some());
            assert_eq!(descriptor.source, "builtin");
            assert_eq!(descriptor.availability, CapabilityAvailability::Local);
            assert_eq!(
                descriptor.approval_required,
                ["install", "catalog.install", "uninstall"].contains(&operation)
            );
        }
    }

    #[test]
    fn exhibit_development_provider_capabilities_are_wired() {
        assert_eq!(
            dashboard_route_for("workbench.exhibit.script.import").as_deref(),
            Some("/api/integrations/ai/business/exhibits/{exhibit_id}/development/scripts")
        );
        assert_eq!(
            dashboard_route_for("workbench.exhibit.artifact.upload").as_deref(),
            Some("/api/integrations/ai/business/exhibits/{exhibit_id}/development/artifacts")
        );
        assert!(is_dashboard_provider_handler(
            &CapabilityHandler::DashboardExhibitScriptImport
        ));
        assert!(is_dashboard_provider_handler(
            &CapabilityHandler::DashboardExhibitArtifactUpload
        ));
        assert!(is_business_integration_handler(
            &CapabilityHandler::DashboardExhibitScriptImport
        ));
        assert!(is_business_integration_handler(
            &CapabilityHandler::DashboardExhibitArtifactUpload
        ));
        for id in [
            "workbench.exhibit.script.import",
            "workbench.exhibit.spec.publish",
            "workbench.exhibit.artifact.upload",
            "workbench.exhibit.intro.update",
        ] {
            assert_eq!(
                required_platform_scope(id),
                Some(crate::api::oauth::BUSINESS_EXHIBIT_WRITE_SCOPE)
            );
        }
        for id in [
            "workbench.exhibit.script.get",
            "workbench.exhibit.spec.get",
            "workbench.exhibit.artifact.list",
        ] {
            assert_eq!(
                required_platform_scope(id),
                Some(crate::api::oauth::BUSINESS_EXHIBIT_READ_SCOPE)
            );
        }
    }
}
